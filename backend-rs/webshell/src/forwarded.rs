use std::net::IpAddr;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Forwarded {
    pub scheme: String,
    pub host: String,
    pub client_ip: IpAddr,
}

pub fn resolve_forwarded(
    x_forwarded_for: Option<&str>,
    x_forwarded_proto: Option<&str>,
    x_forwarded_host: Option<&str>,
    peer_ip: IpAddr,
    direct_scheme: &str,
    direct_host: &str,
    trusted_proxies: &[IpAddr],
) -> Forwarded {
    let for_entries = entries(x_forwarded_for);
    let proto_entries = entries(x_forwarded_proto);
    let host_entries = entries(x_forwarded_host);
    let entry_count = for_entries
        .len()
        .max(proto_entries.len())
        .max(host_entries.len());

    let mut client_ip = peer_ip;
    let mut scheme = direct_scheme.to_string();
    let mut host = direct_host.to_string();
    let mut check_ip = peer_ip;

    for index in 0..entry_count {
        if !is_trusted(check_ip, trusted_proxies) {
            break;
        }
        if let Some(text) = for_entries.get(index) {
            if let Some(ip) = parse_forwarded_ip(text) {
                client_ip = ip;
                check_ip = ip;
            } else {
                break;
            }
        }
        if let Some(text) = proto_entries.get(index)
            && is_valid_scheme(text)
        {
            scheme = text.to_string();
        }
        if let Some(text) = host_entries.get(index)
            && is_valid_host(text)
        {
            host = text.to_string();
        }
    }

    Forwarded {
        scheme,
        host,
        client_ip,
    }
}

fn entries(value: Option<&str>) -> Vec<&str> {
    value
        .unwrap_or("")
        .split(',')
        .map(str::trim)
        .filter(|entry| !entry.is_empty())
        .rev()
        .collect()
}

fn is_trusted(ip: IpAddr, trusted_proxies: &[IpAddr]) -> bool {
    if let IpAddr::V6(v6) = ip
        && let Some(mapped) = v6.to_ipv4_mapped()
        && (mapped.is_loopback() || trusted_proxies.contains(&IpAddr::V4(mapped)))
    {
        return true;
    }
    ip.is_loopback() || trusted_proxies.contains(&ip)
}

fn parse_forwarded_ip(entry: &str) -> Option<IpAddr> {
    if let Ok(ip) = entry.parse() {
        return Some(ip);
    }
    let last_colon = entry.rfind(':')?;
    let bracketed = last_colon > 0 && entry.as_bytes()[last_colon - 1] == b']';
    if bracketed || !entry[..last_colon].contains(':') {
        entry[last_colon + 1..].parse::<u16>().ok()?;
        let address = &entry[..last_colon];
        return strip_brackets(address).unwrap_or(address).parse().ok();
    }
    strip_brackets(entry).and_then(|address| address.parse().ok())
}

fn strip_brackets(value: &str) -> Option<&str> {
    value
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
}

fn is_valid_scheme(scheme: &str) -> bool {
    !scheme.is_empty()
        && scheme
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'-' | b'.'))
}

fn is_valid_host(host: &str) -> bool {
    let Some(&first) = host.as_bytes().first() else {
        return false;
    };
    if first == b'[' {
        return is_valid_ipv6_host(host);
    }
    if first == b':' {
        return false;
    }
    match host.bytes().position(|byte| !is_host_char(byte)) {
        None => true,
        Some(index) => is_valid_port(&host[index..]),
    }
}

fn is_valid_port(text: &str) -> bool {
    match text.strip_prefix(':') {
        None => false,
        Some(digits) => !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit()),
    }
}

fn is_valid_ipv6_host(host: &str) -> bool {
    let Some(close) = host.find(']') else {
        return false;
    };
    let inner = &host[1..close];
    inner.len() >= 3
        && inner
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f' | b'A'..=b'F' | b':' | b'.'))
        && (close + 1 == host.len() || is_valid_port(&host[close + 1..]))
}

fn is_host_char(byte: u8) -> bool {
    matches!(
        byte,
        b'!' | b'$'
            | b'&'
            | b'\''
            | b'('
            | b')'
            | b'-'
            | b'.'
            | b'0'..=b'9'
            | b'A'..=b'Z'
            | b'_'
            | b'a'..=b'z'
            | b'~'
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{Ipv4Addr, Ipv6Addr};

    const PEER: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);
    const CLIENT: IpAddr = IpAddr::V4(Ipv4Addr::new(203, 0, 113, 9));
    const UNTRUSTED_PEER: IpAddr = IpAddr::V4(Ipv4Addr::new(203, 0, 113, 5));
    const PROXY: IpAddr = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1));
    const SCHEME: &str = "http";
    const HOST: &str = "backend.internal";

    fn resolved(
        xff: Option<&str>,
        proto: Option<&str>,
        host: Option<&str>,
        peer: IpAddr,
        trusted: &[IpAddr],
    ) -> Forwarded {
        resolve_forwarded(xff, proto, host, peer, SCHEME, HOST, trusted)
    }

    #[test]
    fn untrusted_peer_falls_back_to_direct_values() {
        let result = resolved(
            Some("203.0.113.9"),
            Some("https"),
            Some("auctions.example.com"),
            UNTRUSTED_PEER,
            &[PROXY],
        );
        assert_eq!(
            result,
            Forwarded {
                scheme: "http".into(),
                host: "backend.internal".into(),
                client_ip: UNTRUSTED_PEER,
            }
        );
    }

    #[test]
    fn untrusted_peer_ignores_spoofed_loopback_xff() {
        let result = resolved(Some("127.0.0.1"), None, None, UNTRUSTED_PEER, &[PROXY]);
        assert_eq!(result.client_ip, UNTRUSTED_PEER);
    }

    #[test]
    fn loopback_peer_adopts_forwarded_values() {
        let result = resolved(
            Some("203.0.113.9"),
            Some("https"),
            Some("auctions.example.com"),
            PEER,
            &[],
        );
        assert_eq!(
            result,
            Forwarded {
                scheme: "https".into(),
                host: "auctions.example.com".into(),
                client_ip: CLIENT,
            }
        );
    }

    #[test]
    fn missing_headers_fall_back_to_direct_values() {
        let result = resolved(None, None, None, PEER, &[]);
        assert_eq!(
            result,
            Forwarded {
                scheme: "http".into(),
                host: "backend.internal".into(),
                client_ip: PEER,
            }
        );
    }

    #[test]
    fn forwarded_proto_and_host_without_for_entry() {
        let result = resolved(None, Some("https"), Some("auctions.example.com"), PEER, &[]);
        assert_eq!(result.scheme, "https");
        assert_eq!(result.host, "auctions.example.com");
        assert_eq!(result.client_ip, PEER);
    }

    #[test]
    fn walks_proxy_chain_through_configured_proxies() {
        let result = resolved(
            Some("203.0.113.9, 10.0.0.1"),
            Some("https"),
            Some("auctions.example.com"),
            PEER,
            &[PROXY],
        );
        assert_eq!(result.client_ip, CLIENT);
        assert_eq!(result.scheme, "https");
    }

    #[test]
    fn unconfigured_outer_proxy_truncates_chain() {
        let result = resolved(Some("203.0.113.9, 203.0.113.8"), None, None, PEER, &[]);
        assert_eq!(result.client_ip, "203.0.113.8".parse::<IpAddr>().unwrap());
    }

    #[test]
    fn whitespace_and_empty_entries_are_tolerated() {
        let result = resolved(
            Some(" 203.0.113.9 , , 10.0.0.1 "),
            Some("https"),
            None,
            PEER,
            &[PROXY],
        );
        assert_eq!(result.client_ip, CLIENT);
        assert_eq!(result.scheme, "https");
    }

    #[test]
    fn malformed_ip_stops_walk_but_keeps_consumed_values() {
        let result = resolved(Some("not-an-ip, 10.0.0.1"), None, None, PEER, &[PROXY]);
        assert_eq!(result.client_ip, PROXY);
    }

    #[test]
    fn malformed_rightmost_ip_applies_nothing() {
        let result = resolved(
            Some("garbage"),
            Some("https"),
            Some("auctions.example.com"),
            PEER,
            &[],
        );
        assert_eq!(
            result,
            Forwarded {
                scheme: "http".into(),
                host: "backend.internal".into(),
                client_ip: PEER,
            }
        );
    }

    #[test]
    fn ip_port_entries_are_parsed() {
        let result = resolved(
            Some("203.0.113.9:54321, 10.0.0.1:443"),
            None,
            None,
            PEER,
            &[PROXY],
        );
        assert_eq!(result.client_ip, CLIENT);
    }

    #[test]
    fn rejects_out_of_range_and_garbage_ports() {
        let result = resolved(
            Some("203.0.113.9:99999, 10.0.0.1:443"),
            None,
            None,
            PEER,
            &[PROXY],
        );
        assert_eq!(result.client_ip, PROXY);

        let result = resolved(
            Some("203.0.113.9:x, 10.0.0.1:443"),
            None,
            None,
            PEER,
            &[PROXY],
        );
        assert_eq!(result.client_ip, PROXY);
    }

    #[test]
    fn ipv6_loopback_peer_is_trusted() {
        let peer = IpAddr::V6(Ipv6Addr::LOCALHOST);
        let result = resolved(Some("203.0.113.9"), Some("https"), None, peer, &[]);
        assert_eq!(result.client_ip, CLIENT);
        assert_eq!(result.scheme, "https");
    }

    #[test]
    fn ipv4_mapped_ipv6_entries_and_peers_are_matched() {
        let peer = "::ffff:10.0.0.1".parse::<IpAddr>().unwrap();
        let result = resolved(Some("::ffff:203.0.113.9"), None, None, peer, &[PROXY]);
        assert_eq!(
            result.client_ip,
            "::ffff:203.0.113.9".parse::<IpAddr>().unwrap()
        );
    }

    #[test]
    fn paired_proto_values_follow_consumed_entries() {
        let result = resolved(
            Some("203.0.113.9, 10.0.0.1"),
            Some("https, http"),
            None,
            PEER,
            &[PROXY],
        );
        assert_eq!(result.scheme, "https");
        assert_eq!(result.client_ip, CLIENT);

        let result = resolved(
            Some("203.0.113.9, 203.0.113.8"),
            Some("https, http"),
            None,
            PEER,
            &[],
        );
        assert_eq!(result.scheme, "http");
    }

    #[test]
    fn invalid_proto_values_are_rejected() {
        let result = resolved(None, Some("https://evil"), None, PEER, &[]);
        assert_eq!(result.scheme, "http");

        let result = resolved(None, Some("https evil"), None, PEER, &[]);
        assert_eq!(result.scheme, "http");
    }

    #[test]
    fn valid_host_forms_are_accepted() {
        let result = resolved(None, None, Some("auctions.example.com:8443"), PEER, &[]);
        assert_eq!(result.host, "auctions.example.com:8443");

        let result = resolved(None, None, Some("[2001:db8::1]:443"), PEER, &[]);
        assert_eq!(result.host, "[2001:db8::1]:443");

        let result = resolved(None, None, Some("[::1]"), PEER, &[]);
        assert_eq!(result.host, "[::1]");
    }

    #[test]
    fn invalid_host_forms_are_rejected() {
        for host in [
            "bad host",
            ":8080",
            "[::1]junk",
            "auctions.example.com:port",
            "%ff",
        ] {
            let result = resolved(None, None, Some(host), PEER, &[]);
            assert_eq!(
                result.host, "backend.internal",
                "host form '{host}' must be rejected"
            );
        }
    }
}
