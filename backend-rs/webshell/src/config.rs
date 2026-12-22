use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::str::FromStr;

use appcore::config::AuctionConfig;
use openidconnect::url::Url;
use rust_decimal::Decimal;

/// How long an auction stays listed after its closing event records; see
/// `MERCURY_LISTING_RECENTLY_CLOSED_DAYS`.
const DEFAULT_LISTING_RECENTLY_CLOSED_DAYS: u32 = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Environment {
    Development,
    Production,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderType {
    Zitadel,
    Entra,
    Generic,
}

impl ProviderType {
    fn parse(value: &str) -> Result<Self, String> {
        match value.trim().to_ascii_lowercase().as_str() {
            "zitadel" => Ok(Self::Zitadel),
            "entra" => Ok(Self::Entra),
            "generic" => Ok(Self::Generic),
            _ => Err(format!(
                "MERCURY_OIDC_PROVIDER_TYPE must be one of: zitadel, entra or generic, got '{value}'."
            )),
        }
    }
}

// No Debug: the client secret must not leak into logs. AppConfig is not
// Debug either, so the whole config stays safe to log cheaply.
#[derive(Clone)]
pub struct OidcConfig {
    pub authority_url: String,
    pub client_id: String,
    pub client_secret: String,
    pub provider_type: ProviderType,
}

#[derive(Clone)]
pub struct AppConfig {
    pub bind_addr: SocketAddr,
    pub database_url: String,
    pub trusted_proxies: Vec<IpAddr>,
    pub environment: Environment,
    pub oidc: OidcConfig,
    pub image_storage_base_path: String,
    pub auction_config: AuctionConfig,
    pub listing_recently_closed_days: u32,
    pub session_signing_key: Option<String>,
    pub static_root: Option<PathBuf>,
    pub frontend_url: Option<SocketAddr>,
    pub public_url: Option<String>,
}

#[derive(Clone, Copy, Default)]
pub struct RawConfig<'a> {
    pub bind_url: Option<&'a str>,
    pub database_url: Option<&'a str>,
    pub trusted_proxies: Option<&'a str>,
    pub environment: Option<&'a str>,
    pub image_storage_base_path: Option<&'a str>,
    pub auction_min_bid_increment: Option<&'a str>,
    pub listing_recently_closed_days: Option<&'a str>,
    pub oidc_authority_url: Option<&'a str>,
    pub oidc_client_id: Option<&'a str>,
    pub oidc_client_secret: Option<&'a str>,
    pub oidc_provider_type: Option<&'a str>,
    pub session_signing_key: Option<&'a str>,
    pub static_root: Option<&'a str>,
    pub frontend_url: Option<&'a str>,
    pub public_url: Option<&'a str>,
}

impl AppConfig {
    pub fn from_env() -> Result<Self, String> {
        Self::from_raw(&RawConfig {
            bind_url: std::env::var("MERCURY_BIND_URL").ok().as_deref(),
            database_url: std::env::var("MERCURY_DATABASE_URL").ok().as_deref(),
            trusted_proxies: std::env::var("MERCURY_TRUSTED_PROXIES").ok().as_deref(),
            environment: std::env::var("MERCURY_ENVIRONMENT").ok().as_deref(),
            image_storage_base_path: std::env::var("MERCURY_IMAGE_STORAGE_BASE_PATH")
                .ok()
                .as_deref(),
            auction_min_bid_increment: std::env::var("MERCURY_AUCTION_MIN_BID_INCREMENT")
                .ok()
                .as_deref(),
            listing_recently_closed_days: std::env::var("MERCURY_LISTING_RECENTLY_CLOSED_DAYS")
                .ok()
                .as_deref(),
            oidc_authority_url: std::env::var("MERCURY_OIDC_AUTHORITY_URL").ok().as_deref(),
            oidc_client_id: std::env::var("MERCURY_OIDC_CLIENT_ID").ok().as_deref(),
            oidc_client_secret: std::env::var("MERCURY_OIDC_CLIENT_SECRET").ok().as_deref(),
            oidc_provider_type: std::env::var("MERCURY_OIDC_PROVIDER_TYPE").ok().as_deref(),
            session_signing_key: std::env::var("MERCURY_SESSION_SIGNING_KEY").ok().as_deref(),
            static_root: std::env::var("MERCURY_STATIC_ROOT").ok().as_deref(),
            frontend_url: std::env::var("MERCURY_FRONTEND_URL").ok().as_deref(),
            public_url: std::env::var("MERCURY_PUBLIC_URL").ok().as_deref(),
        })
    }

    fn from_raw(raw: &RawConfig<'_>) -> Result<Self, String> {
        let bind_url = raw.bind_url.ok_or(
            "MERCURY_BIND_URL is required. Set it to the address to serve on, e.g. http://127.0.0.1:5023.",
        )?;
        let bind_addr = parse_bind_addr(bind_url)?;

        let database_url = raw.database_url.ok_or(
            "MERCURY_DATABASE_URL is required. Set it to a PostgreSQL connection string, e.g. postgres://mercury:secret@db:5432/mercury.",
        )?;
        if database_url.trim().is_empty() {
            return Err(
                "MERCURY_DATABASE_URL is required. Set it to a PostgreSQL connection string, e.g. postgres://mercury:secret@db:5432/mercury."
                    .into(),
            );
        }
        tokio_postgres::Config::from_str(database_url).map_err(|error| {
            format!("MERCURY_DATABASE_URL is not a valid PostgreSQL connection string: {error}.")
        })?;

        let mut proxies = Vec::new();
        for entry in raw
            .trusted_proxies
            .unwrap_or("")
            .split(',')
            .map(str::trim)
            .filter(|entry| !entry.is_empty())
        {
            let Ok(ip) = entry.parse::<IpAddr>() else {
                return Err(format!(
                    "MERCURY_TRUSTED_PROXIES contains an invalid IP address: '{entry}'."
                ));
            };
            proxies.push(ip);
        }

        let environment = match raw
            .environment
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            None => {
                return Err(
                    "MERCURY_ENVIRONMENT is required. Set it to 'development' or 'production'."
                        .into(),
                );
            }
            Some(value) if value.eq_ignore_ascii_case("development") => Environment::Development,
            Some(value) if value.eq_ignore_ascii_case("production") => Environment::Production,
            Some(value) => {
                return Err(format!(
                    "MERCURY_ENVIRONMENT must be 'development' or 'production', got '{value}'."
                ));
            }
        };

        let authority_url = parse_authority(raw.oidc_authority_url, environment)?;
        let client_id = require_secret(raw.oidc_client_id, "MERCURY_OIDC_CLIENT_ID")?;
        let client_secret = require_secret(raw.oidc_client_secret, "MERCURY_OIDC_CLIENT_SECRET")?;
        let provider_type = match raw
            .oidc_provider_type
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            None => Err(
                "MERCURY_OIDC_PROVIDER_TYPE is required. Set it to one of: zitadel, entra or generic."
                    .into(),
            ),
            Some(value) => ProviderType::parse(value),
        }?;

        let image_storage_base_path = match raw.image_storage_base_path {
            None => "data/images".to_string(),
            Some(value) if value.trim().is_empty() => {
                return Err("MERCURY_IMAGE_STORAGE_BASE_PATH must not be empty.".into());
            }
            Some(value) => value.to_string(),
        };

        let auction_config = match raw
            .auction_min_bid_increment
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            None => AuctionConfig::default(),
            Some(value) => AuctionConfig {
                min_bid_increment: Decimal::from_str(value).map_err(|_| {
                    format!(
                        "MERCURY_AUCTION_MIN_BID_INCREMENT is not a valid decimal number, got '{value}'."
                    )
                })?,
            },
        };

        // Auctions leave the listing once their closing event is older than
        // this many days; the listing query selects creations not in
        // closures recorded before now minus this window.
        let listing_recently_closed_days = match raw
            .listing_recently_closed_days
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            None => DEFAULT_LISTING_RECENTLY_CLOSED_DAYS,
            Some(value) => value.parse::<u32>().map_err(|_| {
                format!(
                    "MERCURY_LISTING_RECENTLY_CLOSED_DAYS must be a non-negative number of days, got '{value}'."
                )
            })?,
        };

        let session_signing_key = match raw
            .session_signing_key
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            Some(value) => decode_signing_key(value)?,
            None if environment == Environment::Production => {
                return Err(
                    "MERCURY_SESSION_SIGNING_KEY is required outside development. Set it to 128 hex characters (64 bytes); sessions reset on restart otherwise."
                        .into(),
                );
            }
            None => None,
        };

        let static_root = match raw
            .static_root
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            None => None,
            Some(value) if Path::new(value).is_absolute() => Some(PathBuf::from(value)),
            Some(value) => {
                return Err(format!(
                    "MERCURY_STATIC_ROOT must be an absolute filesystem path to the SvelteKit client build output, e.g. /srv/mercury/frontend/build/client, got '{value}'."
                ));
            }
        };

        let frontend_url = match raw
            .frontend_url
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            None => None,
            Some(value) => Some(parse_frontend_url(value)?),
        };

        let public_url = match raw
            .public_url
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            None => None,
            Some(value) => Some(parse_public_url(value, environment)?),
        };

        Ok(Self {
            bind_addr,
            database_url: database_url.to_string(),
            trusted_proxies: proxies,
            environment,
            oidc: OidcConfig {
                authority_url,
                client_id,
                client_secret,
                provider_type,
            },
            image_storage_base_path,
            auction_config,
            listing_recently_closed_days,
            session_signing_key,
            static_root,
            frontend_url,
            public_url,
        })
    }
}

// The signing key is 64 bytes so it can seed both HMAC keys the cookie
// store derives (authentication + encryption), matching the C#
// DataProtection key size. Stays unlogged: AppConfig has no Debug derive.
fn decode_signing_key(value: &str) -> Result<Option<String>, String> {
    if value.len() != 128 || !value.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err("MERCURY_SESSION_SIGNING_KEY must be 128 hex characters (64 bytes).".into());
    }
    Ok(Some(value.to_string()))
}

fn require_secret(value: Option<&str>, variable: &str) -> Result<String, String> {
    match value.map(str::trim).filter(|value| !value.is_empty()) {
        None => Err(format!(
            "{variable} is required. Set it to the OIDC client registration value."
        )),
        Some(value) => Ok(value.to_string()),
    }
}

fn parse_authority(value: Option<&str>, environment: Environment) -> Result<String, String> {
    let Some(value) = value.map(str::trim).filter(|value| !value.is_empty()) else {
        return Err("MERCURY_OIDC_AUTHORITY_URL is required. Set it to the issuer URL of the OIDC provider, e.g. https://idp.example.com.".into());
    };
    let url = Url::parse(value)
        .map_err(|_| format!("MERCURY_OIDC_AUTHORITY_URL is not a valid URL, got '{value}'."))?;
    match url.scheme() {
        "https" => {}
        "http" if environment == Environment::Development => {}
        "http" => {
            return Err(
                "MERCURY_OIDC_AUTHORITY_URL uses plain HTTP, but the app runs outside development. \
                 Use an HTTPS OIDC authority (plain-HTTP authorities, e.g. the mock IdP, are only \
                 supported with MERCURY_ENVIRONMENT=development)."
                    .into(),
            );
        }
        scheme => {
            return Err(format!(
                "MERCURY_OIDC_AUTHORITY_URL must use the http or https scheme, got '{scheme}'."
            ));
        }
    }
    Ok(value.to_string())
}

fn parse_public_url(value: &str, environment: Environment) -> Result<String, String> {
    let url = Url::parse(value)
        .map_err(|_| format!("MERCURY_PUBLIC_URL is not a valid URL, got '{value}'."))?;
    match url.scheme() {
        "https" => {}
        "http" if environment == Environment::Development => {}
        "http" => {
            return Err(
                "MERCURY_PUBLIC_URL uses plain HTTP, but the app runs outside development. \
                 Use an HTTPS public URL (plain-HTTP URLs are only supported with \
                 MERCURY_ENVIRONMENT=development)."
                    .into(),
            );
        }
        scheme => {
            return Err(format!(
                "MERCURY_PUBLIC_URL must use the http or https scheme, got '{scheme}'."
            ));
        }
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(format!(
            "MERCURY_PUBLIC_URL must not include userinfo, got '{value}'."
        ));
    }
    let Some(host) = url.host_str().filter(|host| !host.is_empty()) else {
        return Err(format!(
            "MERCURY_PUBLIC_URL must include a host, got '{value}'."
        ));
    };
    if !matches!(url.path(), "" | "/") {
        return Err(format!(
            "MERCURY_PUBLIC_URL must not include a path, got '{value}'."
        ));
    }
    if url.query().is_some() {
        return Err(format!(
            "MERCURY_PUBLIC_URL must not include a query, got '{value}'."
        ));
    }
    if url.fragment().is_some() {
        return Err(format!(
            "MERCURY_PUBLIC_URL must not include a fragment, got '{value}'."
        ));
    }
    let mut normalized = format!("{}://{host}", url.scheme());
    if let Some(port) = url.port() {
        normalized.push(':');
        normalized.push_str(&port.to_string());
    }
    Ok(normalized)
}

fn parse_bind_addr(value: &str) -> Result<SocketAddr, String> {
    let Some(address) = strip_http_scheme(value) else {
        return Err(format!(
            "MERCURY_BIND_URL must be an http:// URL, e.g. http://127.0.0.1:5023, got '{value}'."
        ));
    };
    address.parse().map_err(|_| {
        format!(
            "MERCURY_BIND_URL must be an http:// URL with an IP host and port, e.g. http://127.0.0.1:5023, got '{value}'."
        )
    })
}

fn parse_frontend_url(value: &str) -> Result<SocketAddr, String> {
    let Some(address) = strip_http_scheme(value) else {
        return Err(format!(
            "MERCURY_FRONTEND_URL must be an http:// URL, e.g. http://127.0.0.1:3000, got '{value}'."
        ));
    };
    address.parse().map_err(|_| {
        format!(
            "MERCURY_FRONTEND_URL must be an http:// URL with an IP host and port, e.g. http://127.0.0.1:3000, got '{value}'."
        )
    })
}

fn strip_http_scheme(value: &str) -> Option<&str> {
    let bytes = value.as_bytes();
    if bytes.len() >= 7 && bytes[..7].eq_ignore_ascii_case(b"http://") {
        value.get(7..)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw_with<'a>(
        bind_url: Option<&'a str>,
        database_url: Option<&'a str>,
        trusted_proxies: Option<&'a str>,
        environment: Option<&'a str>,
    ) -> RawConfig<'a> {
        RawConfig {
            bind_url,
            database_url,
            trusted_proxies,
            environment,
            oidc_authority_url: Some("https://idp.example.com"),
            oidc_client_id: Some("client"),
            oidc_client_secret: Some("secret"),
            oidc_provider_type: Some("generic"),
            session_signing_key: Some(TEST_SIGNING_KEY),
            ..RawConfig::default()
        }
    }

    fn parse_config(
        bind_url: Option<&str>,
        database_url: Option<&str>,
        trusted_proxies: Option<&str>,
        environment: Option<&str>,
    ) -> AppConfig {
        AppConfig::from_raw(&raw_with(
            bind_url,
            database_url,
            trusted_proxies,
            environment,
        ))
        .expect("config should parse")
    }

    const DB: &str = "postgres://mercury:secret@db:5432/mercury";
    const TEST_SIGNING_KEY: &str = "aa11bb22cc33dd44ee55ff6600778899112233445566778899aabbccddeeff00aa11bb22cc33dd44ee55ff6600778899112233445566778899aabbccddeeff00";

    #[test]
    fn parses_minimal_config() {
        let config = parse_config(
            Some("http://127.0.0.1:5023"),
            Some(DB),
            None,
            Some("production"),
        );
        assert_eq!(config.bind_addr.to_string(), "127.0.0.1:5023");
        assert_eq!(config.environment, Environment::Production);
        assert!(config.trusted_proxies.is_empty());
        assert_eq!(config.database_url, DB);
        assert_eq!(config.oidc.authority_url, "https://idp.example.com");
        assert_eq!(config.oidc.client_id, "client");
        assert_eq!(config.oidc.provider_type, ProviderType::Generic);
        assert_eq!(config.image_storage_base_path, "data/images");
        assert_eq!(config.static_root, None);
        assert_eq!(config.frontend_url, None);
        assert_eq!(config.public_url, None);
    }

    #[test]
    fn accepts_case_insensitive_scheme_and_environment() {
        let config = parse_config(
            Some("HTTP://127.0.0.1:5023"),
            Some(DB),
            None,
            Some(" Production "),
        );
        assert_eq!(config.environment, Environment::Production);
        assert_eq!(config.bind_addr.to_string(), "127.0.0.1:5023");
    }

    #[test]
    fn parses_trusted_proxy_list() {
        let config = parse_config(
            Some("http://127.0.0.1:5023"),
            Some(DB),
            Some("10.0.0.1, 10.0.0.2,,::1"),
            Some("production"),
        );
        assert_eq!(
            config.trusted_proxies,
            [
                "10.0.0.1".parse::<IpAddr>().unwrap(),
                "10.0.0.2".parse::<IpAddr>().unwrap(),
                "::1".parse::<IpAddr>().unwrap()
            ]
        );
    }

    #[test]
    fn requires_bind_url() {
        let error = AppConfig::from_raw(&raw_with(None, Some(DB), None, Some("production")))
            .err()
            .expect("config should fail");
        assert!(error.contains("MERCURY_BIND_URL"), "{error}");
    }

    #[test]
    fn rejects_bind_url_without_scheme() {
        let error = AppConfig::from_raw(&raw_with(
            Some("127.0.0.1:5023"),
            Some(DB),
            None,
            Some("production"),
        ))
        .err()
        .expect("config should fail");
        assert!(error.contains("MERCURY_BIND_URL"), "{error}");
    }

    #[test]
    fn rejects_bind_url_without_port() {
        let error = AppConfig::from_raw(&raw_with(
            Some("http://127.0.0.1"),
            Some(DB),
            None,
            Some("production"),
        ))
        .err()
        .expect("config should fail");
        assert!(error.contains("MERCURY_BIND_URL"), "{error}");
    }

    #[test]
    fn rejects_https_bind_url() {
        let error = AppConfig::from_raw(&raw_with(
            Some("https://127.0.0.1:5023"),
            Some(DB),
            None,
            Some("production"),
        ))
        .err()
        .expect("config should fail");
        assert!(error.contains("MERCURY_BIND_URL"), "{error}");
    }

    #[test]
    fn requires_database_url() {
        let error = AppConfig::from_raw(&raw_with(
            Some("http://127.0.0.1:5023"),
            None,
            None,
            Some("production"),
        ))
        .err()
        .expect("config should fail");
        assert!(error.contains("MERCURY_DATABASE_URL"), "{error}");

        let error = AppConfig::from_raw(&raw_with(
            Some("http://127.0.0.1:5023"),
            Some("  "),
            None,
            Some("production"),
        ))
        .err()
        .expect("config should fail");
        assert!(error.contains("MERCURY_DATABASE_URL"), "{error}");
    }

    #[test]
    fn rejects_invalid_database_url() {
        let error = AppConfig::from_raw(&raw_with(
            Some("http://127.0.0.1:5023"),
            Some("not a connection string"),
            None,
            Some("production"),
        ))
        .err()
        .expect("config should fail");
        assert!(error.contains("MERCURY_DATABASE_URL"), "{error}");
    }

    #[test]
    fn rejects_invalid_trusted_proxy() {
        let error = AppConfig::from_raw(&raw_with(
            Some("http://127.0.0.1:5023"),
            Some(DB),
            Some("10.0.0.1, nope"),
            Some("production"),
        ))
        .err()
        .expect("config should fail");
        assert!(error.contains("nope"), "{error}");
    }

    #[test]
    fn requires_environment() {
        let error = AppConfig::from_raw(&raw_with(
            Some("http://127.0.0.1:5023"),
            Some(DB),
            None,
            None,
        ))
        .err()
        .expect("config should fail");
        assert!(error.contains("MERCURY_ENVIRONMENT"), "{error}");

        let error = AppConfig::from_raw(&raw_with(
            Some("http://127.0.0.1:5023"),
            Some(DB),
            None,
            Some("staging"),
        ))
        .err()
        .expect("config should fail");
        assert!(error.contains("MERCURY_ENVIRONMENT"), "{error}");
    }

    #[test]
    fn requires_oidc_authority_url() {
        let mut raw = raw_with(
            Some("http://127.0.0.1:5023"),
            Some(DB),
            None,
            Some("production"),
        );
        raw.oidc_authority_url = None;
        let error = AppConfig::from_raw(&raw).err().expect("config should fail");
        assert!(error.contains("MERCURY_OIDC_AUTHORITY_URL"), "{error}");

        let mut raw = raw_with(
            Some("http://127.0.0.1:5023"),
            Some(DB),
            None,
            Some("production"),
        );
        raw.oidc_authority_url = Some("  ");
        let error = AppConfig::from_raw(&raw).err().expect("config should fail");
        assert!(error.contains("MERCURY_OIDC_AUTHORITY_URL"), "{error}");
    }

    #[test]
    fn rejects_invalid_oidc_authority_url() {
        let mut raw = raw_with(
            Some("http://127.0.0.1:5023"),
            Some(DB),
            None,
            Some("production"),
        );
        raw.oidc_authority_url = Some("not a url");
        let error = AppConfig::from_raw(&raw).err().expect("config should fail");
        assert!(error.contains("MERCURY_OIDC_AUTHORITY_URL"), "{error}");

        let mut raw = raw_with(
            Some("http://127.0.0.1:5023"),
            Some(DB),
            None,
            Some("production"),
        );
        raw.oidc_authority_url = Some("ftp://idp.example.com");
        let error = AppConfig::from_raw(&raw).err().expect("config should fail");
        assert!(error.contains("MERCURY_OIDC_AUTHORITY_URL"), "{error}");
    }

    #[test]
    fn requires_a_stable_session_signing_key_in_production() {
        let mut raw = raw_with(
            Some("http://127.0.0.1:5023"),
            Some(DB),
            None,
            Some("production"),
        );
        raw.session_signing_key = None;
        let error = AppConfig::from_raw(&raw).err().expect("config should fail");
        assert!(error.contains("MERCURY_SESSION_SIGNING_KEY"), "{error}");

        let mut raw = raw_with(
            Some("http://127.0.0.1:5023"),
            Some(DB),
            None,
            Some("production"),
        );
        raw.session_signing_key = Some("aabb");
        let error = AppConfig::from_raw(&raw).err().expect("config should fail");
        assert!(error.contains("MERCURY_SESSION_SIGNING_KEY"), "{error}");
    }

    #[test]
    fn session_signing_key_is_optional_in_development() {
        let mut raw = raw_with(
            Some("http://127.0.0.1:5023"),
            Some(DB),
            None,
            Some("development"),
        );
        raw.session_signing_key = None;
        let config = AppConfig::from_raw(&raw).expect("config should parse");
        assert_eq!(config.session_signing_key, None);
    }

    #[test]
    fn rejects_plain_http_authority_outside_development() {
        let mut raw = raw_with(
            Some("http://127.0.0.1:5023"),
            Some(DB),
            None,
            Some("production"),
        );
        raw.oidc_authority_url = Some("http://idp.example.com");
        let error = AppConfig::from_raw(&raw).err().expect("config should fail");
        assert!(
            error.contains("plain HTTP") && error.contains("outside development"),
            "{error}"
        );
    }

    #[test]
    fn allows_plain_http_authority_in_development() {
        let mut raw = raw_with(
            Some("http://127.0.0.1:5023"),
            Some(DB),
            None,
            Some("development"),
        );
        raw.oidc_authority_url = Some("http://idp.example.com");
        let config = AppConfig::from_raw(&raw).expect("config should parse");
        assert_eq!(config.oidc.authority_url, "http://idp.example.com");
    }

    #[test]
    fn requires_oidc_client_id_and_secret() {
        let mut raw = raw_with(
            Some("http://127.0.0.1:5023"),
            Some(DB),
            None,
            Some("production"),
        );
        raw.oidc_client_id = None;
        let error = AppConfig::from_raw(&raw).err().expect("config should fail");
        assert!(error.contains("MERCURY_OIDC_CLIENT_ID"), "{error}");

        let mut raw = raw_with(
            Some("http://127.0.0.1:5023"),
            Some(DB),
            None,
            Some("production"),
        );
        raw.oidc_client_secret = Some(" ");
        let error = AppConfig::from_raw(&raw).err().expect("config should fail");
        assert!(error.contains("MERCURY_OIDC_CLIENT_SECRET"), "{error}");
    }

    #[test]
    fn requires_oidc_provider_type() {
        let mut raw = raw_with(
            Some("http://127.0.0.1:5023"),
            Some(DB),
            None,
            Some("production"),
        );
        raw.oidc_provider_type = None;
        let error = AppConfig::from_raw(&raw).err().expect("config should fail");
        assert!(error.contains("MERCURY_OIDC_PROVIDER_TYPE"), "{error}");

        let mut raw = raw_with(
            Some("http://127.0.0.1:5023"),
            Some(DB),
            None,
            Some("production"),
        );
        raw.oidc_provider_type = Some("staging");
        let error = AppConfig::from_raw(&raw).err().expect("config should fail");
        assert!(error.contains("MERCURY_OIDC_PROVIDER_TYPE"), "{error}");
    }

    #[test]
    fn parses_provider_types_case_insensitively() {
        for (value, expected) in [
            ("zitadel", ProviderType::Zitadel),
            ("ENTRA", ProviderType::Entra),
            (" Generic ", ProviderType::Generic),
        ] {
            let mut raw = raw_with(
                Some("http://127.0.0.1:5023"),
                Some(DB),
                None,
                Some("production"),
            );
            raw.oidc_provider_type = Some(value);
            let config = AppConfig::from_raw(&raw).expect("config should parse");
            assert_eq!(config.oidc.provider_type, expected);
        }
    }

    #[test]
    fn parses_image_storage_base_path() {
        let mut raw = raw_with(
            Some("http://127.0.0.1:5023"),
            Some(DB),
            None,
            Some("production"),
        );
        raw.image_storage_base_path = Some("/var/lib/mercury/images");
        let config = AppConfig::from_raw(&raw).expect("config should parse");
        assert_eq!(config.image_storage_base_path, "/var/lib/mercury/images");

        let mut raw = raw_with(
            Some("http://127.0.0.1:5023"),
            Some(DB),
            None,
            Some("production"),
        );
        raw.image_storage_base_path = Some("   ");
        let error = AppConfig::from_raw(&raw).err().expect("config should fail");
        assert!(error.contains("MERCURY_IMAGE_STORAGE_BASE_PATH"), "{error}");
    }

    #[test]
    fn defaults_the_auction_min_bid_increment() {
        let config = parse_config(
            Some("http://127.0.0.1:5023"),
            Some(DB),
            None,
            Some("production"),
        );
        assert_eq!(
            config.auction_config.min_bid_increment,
            appcore::config::AuctionConfig::default().min_bid_increment
        );
    }

    #[test]
    fn parses_the_auction_min_bid_increment() {
        let mut raw = raw_with(
            Some("http://127.0.0.1:5023"),
            Some(DB),
            None,
            Some("production"),
        );
        raw.auction_min_bid_increment = Some(" 1.25 ");
        let config = AppConfig::from_raw(&raw).expect("config should parse");
        assert_eq!(config.auction_config.min_bid_increment.to_string(), "1.25");

        let mut raw = raw_with(
            Some("http://127.0.0.1:5023"),
            Some(DB),
            None,
            Some("production"),
        );
        raw.auction_min_bid_increment = Some("   ");
        let config = AppConfig::from_raw(&raw).expect("config should parse");
        assert_eq!(
            config.auction_config,
            appcore::config::AuctionConfig::default()
        );
    }

    #[test]
    fn rejects_an_invalid_auction_min_bid_increment() {
        let mut raw = raw_with(
            Some("http://127.0.0.1:5023"),
            Some(DB),
            None,
            Some("production"),
        );
        raw.auction_min_bid_increment = Some("not-a-decimal");
        let error = AppConfig::from_raw(&raw).err().expect("config should fail");
        assert!(
            error.contains("MERCURY_AUCTION_MIN_BID_INCREMENT") && error.contains("not-a-decimal"),
            "{error}"
        );
    }

    #[test]
    fn listing_recently_closed_days_defaults_to_the_constant() {
        let raw = raw_with(
            Some("http://127.0.0.1:5023"),
            Some(DB),
            None,
            Some("production"),
        );
        let config = AppConfig::from_raw(&raw).expect("config should parse");
        assert_eq!(
            config.listing_recently_closed_days,
            DEFAULT_LISTING_RECENTLY_CLOSED_DAYS
        );
    }

    #[test]
    fn parses_the_listing_recently_closed_days() {
        let mut raw = raw_with(
            Some("http://127.0.0.1:5023"),
            Some(DB),
            None,
            Some("production"),
        );
        raw.listing_recently_closed_days = Some(" 7 ");
        let config = AppConfig::from_raw(&raw).expect("config should parse");
        assert_eq!(config.listing_recently_closed_days, 7);
    }

    #[test]
    fn rejects_a_non_numeric_listing_recently_closed_days() {
        let mut raw = raw_with(
            Some("http://127.0.0.1:5023"),
            Some(DB),
            None,
            Some("production"),
        );
        raw.listing_recently_closed_days = Some("soon");
        let error = AppConfig::from_raw(&raw).err().expect("config should fail");
        assert!(
            error.contains("MERCURY_LISTING_RECENTLY_CLOSED_DAYS"),
            "{error}"
        );
    }

    #[test]
    fn parses_the_static_root() {
        let mut raw = raw_with(
            Some("http://127.0.0.1:5023"),
            Some(DB),
            None,
            Some("production"),
        );
        raw.static_root = Some(" /srv/mercury/frontend/build/client ");
        let config = AppConfig::from_raw(&raw).expect("config should parse");
        assert_eq!(
            config.static_root,
            Some(PathBuf::from("/srv/mercury/frontend/build/client"))
        );
    }

    #[test]
    fn rejects_a_relative_static_root() {
        let mut raw = raw_with(
            Some("http://127.0.0.1:5023"),
            Some(DB),
            None,
            Some("production"),
        );
        raw.static_root = Some("relative/build/client");
        let error = AppConfig::from_raw(&raw).err().expect("config should fail");
        assert!(error.contains("MERCURY_STATIC_ROOT"), "{error}");
    }

    #[test]
    fn parses_the_frontend_url() {
        let mut raw = raw_with(
            Some("http://127.0.0.1:5023"),
            Some(DB),
            None,
            Some("production"),
        );
        raw.frontend_url = Some(" http://127.0.0.1:3000 ");
        let config = AppConfig::from_raw(&raw).expect("config should parse");
        assert_eq!(
            config.frontend_url,
            Some("127.0.0.1:3000".parse::<SocketAddr>().unwrap())
        );
    }

    #[test]
    fn rejects_https_frontend_url() {
        let mut raw = raw_with(
            Some("http://127.0.0.1:5023"),
            Some(DB),
            None,
            Some("production"),
        );
        raw.frontend_url = Some("https://127.0.0.1:3000");
        let error = AppConfig::from_raw(&raw).err().expect("config should fail");
        assert!(error.contains("MERCURY_FRONTEND_URL"), "{error}");
    }

    #[test]
    fn rejects_frontend_url_without_scheme() {
        let mut raw = raw_with(
            Some("http://127.0.0.1:5023"),
            Some(DB),
            None,
            Some("production"),
        );
        raw.frontend_url = Some("127.0.0.1:3000");
        let error = AppConfig::from_raw(&raw).err().expect("config should fail");
        assert!(error.contains("MERCURY_FRONTEND_URL"), "{error}");
    }

    #[test]
    fn rejects_frontend_url_without_port() {
        let mut raw = raw_with(
            Some("http://127.0.0.1:5023"),
            Some(DB),
            None,
            Some("production"),
        );
        raw.frontend_url = Some("http://127.0.0.1");
        let error = AppConfig::from_raw(&raw).err().expect("config should fail");
        assert!(error.contains("MERCURY_FRONTEND_URL"), "{error}");
    }

    #[test]
    fn parses_and_normalizes_the_public_url() {
        let mut raw = raw_with(
            Some("http://127.0.0.1:5023"),
            Some(DB),
            None,
            Some("production"),
        );
        raw.public_url = Some(" https://auctions.example.org/ ");
        let config = AppConfig::from_raw(&raw).expect("config should parse");
        assert_eq!(
            config.public_url.as_deref(),
            Some("https://auctions.example.org")
        );

        let mut raw = raw_with(
            Some("http://127.0.0.1:5023"),
            Some(DB),
            None,
            Some("production"),
        );
        raw.public_url = Some("https://auctions.example.org:8443/");
        let config = AppConfig::from_raw(&raw).expect("config should parse");
        assert_eq!(
            config.public_url.as_deref(),
            Some("https://auctions.example.org:8443")
        );
    }

    #[test]
    fn blank_public_url_is_unset() {
        for value in [None, Some(""), Some("   ")] {
            let mut raw = raw_with(
                Some("http://127.0.0.1:5023"),
                Some(DB),
                None,
                Some("production"),
            );
            raw.public_url = value;
            let config = AppConfig::from_raw(&raw).expect("config should parse");
            assert_eq!(config.public_url, None);
        }
    }

    #[test]
    fn allows_plain_http_public_url_in_development() {
        let mut raw = raw_with(
            Some("http://127.0.0.1:5023"),
            Some(DB),
            None,
            Some("development"),
        );
        raw.public_url = Some("http://localhost:5023/");
        let config = AppConfig::from_raw(&raw).expect("config should parse");
        assert_eq!(config.public_url.as_deref(), Some("http://localhost:5023"));
    }

    #[test]
    fn rejects_plain_http_public_url_outside_development() {
        let mut raw = raw_with(
            Some("http://127.0.0.1:5023"),
            Some(DB),
            None,
            Some("production"),
        );
        raw.public_url = Some("http://auctions.example.org");
        let error = AppConfig::from_raw(&raw).err().expect("config should fail");
        assert!(
            error.contains("MERCURY_PUBLIC_URL") && error.contains("plain HTTP"),
            "{error}"
        );
    }

    #[test]
    fn rejects_invalid_public_urls() {
        for value in [
            "not a url",
            "ftp://auctions.example.org",
            "https://",
            "https://user:pass@auctions.example.org",
            "https://auctions.example.org/auctions",
            "https://auctions.example.org/?a=1",
            "https://auctions.example.org/#fragment",
        ] {
            let mut raw = raw_with(
                Some("http://127.0.0.1:5023"),
                Some(DB),
                None,
                Some("production"),
            );
            raw.public_url = Some(value);
            let error = AppConfig::from_raw(&raw).err().expect("config should fail");
            assert!(error.contains("MERCURY_PUBLIC_URL"), "{value}: {error}");
        }
    }
}
