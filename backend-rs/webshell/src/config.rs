use std::net::{IpAddr, SocketAddr};
use std::str::FromStr;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Environment {
    Development,
    Production,
}

#[derive(Clone)]
pub struct AppConfig {
    pub bind_addr: SocketAddr,
    pub database_url: String,
    pub trusted_proxies: Vec<IpAddr>,
    pub environment: Environment,
}

impl AppConfig {
    pub fn from_env() -> Result<Self, String> {
        Self::from_raw(
            std::env::var("MERCURY_BIND_URL").ok().as_deref(),
            std::env::var("MERCURY_DATABASE_URL").ok().as_deref(),
            std::env::var("MERCURY_TRUSTED_PROXIES").ok().as_deref(),
            std::env::var("MERCURY_ENVIRONMENT").ok().as_deref(),
        )
    }

    fn from_raw(
        bind_url: Option<&str>,
        database_url: Option<&str>,
        trusted_proxies: Option<&str>,
        environment: Option<&str>,
    ) -> Result<Self, String> {
        let bind_url = bind_url.ok_or(
            "MERCURY_BIND_URL is required. Set it to the address to serve on, e.g. http://127.0.0.1:5023.",
        )?;
        let bind_addr = parse_bind_addr(bind_url)?;

        let database_url = database_url.ok_or(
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
        for entry in trusted_proxies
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

        let environment = match environment.map(str::trim).filter(|value| !value.is_empty()) {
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

        Ok(Self {
            bind_addr,
            database_url: database_url.to_string(),
            trusted_proxies: proxies,
            environment,
        })
    }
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

    fn parse_config(
        bind_url: Option<&str>,
        database_url: Option<&str>,
        trusted_proxies: Option<&str>,
        environment: Option<&str>,
    ) -> AppConfig {
        AppConfig::from_raw(bind_url, database_url, trusted_proxies, environment)
            .expect("config should parse")
    }

    const DB: &str = "postgres://mercury:secret@db:5432/mercury";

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
        let error = AppConfig::from_raw(None, Some(DB), None, Some("production"))
            .err()
            .expect("config should fail");
        assert!(error.contains("MERCURY_BIND_URL"), "{error}");
    }

    #[test]
    fn rejects_bind_url_without_scheme() {
        let error = AppConfig::from_raw(Some("127.0.0.1:5023"), Some(DB), None, Some("production"))
            .err()
            .expect("config should fail");
        assert!(error.contains("MERCURY_BIND_URL"), "{error}");
    }

    #[test]
    fn rejects_bind_url_without_port() {
        let error =
            AppConfig::from_raw(Some("http://127.0.0.1"), Some(DB), None, Some("production"))
                .err()
                .expect("config should fail");
        assert!(error.contains("MERCURY_BIND_URL"), "{error}");
    }

    #[test]
    fn rejects_https_bind_url() {
        let error = AppConfig::from_raw(
            Some("https://127.0.0.1:5023"),
            Some(DB),
            None,
            Some("production"),
        )
        .err()
        .expect("config should fail");
        assert!(error.contains("MERCURY_BIND_URL"), "{error}");
    }

    #[test]
    fn requires_database_url() {
        let error = AppConfig::from_raw(
            Some("http://127.0.0.1:5023"),
            None,
            None,
            Some("production"),
        )
        .err()
        .expect("config should fail");
        assert!(error.contains("MERCURY_DATABASE_URL"), "{error}");

        let error = AppConfig::from_raw(
            Some("http://127.0.0.1:5023"),
            Some("  "),
            None,
            Some("production"),
        )
        .err()
        .expect("config should fail");
        assert!(error.contains("MERCURY_DATABASE_URL"), "{error}");
    }

    #[test]
    fn rejects_invalid_database_url() {
        let error = AppConfig::from_raw(
            Some("http://127.0.0.1:5023"),
            Some("not a connection string"),
            None,
            Some("production"),
        )
        .err()
        .expect("config should fail");
        assert!(error.contains("MERCURY_DATABASE_URL"), "{error}");
    }

    #[test]
    fn rejects_invalid_trusted_proxy() {
        let error = AppConfig::from_raw(
            Some("http://127.0.0.1:5023"),
            Some(DB),
            Some("10.0.0.1, nope"),
            Some("production"),
        )
        .err()
        .expect("config should fail");
        assert!(error.contains("nope"), "{error}");
    }

    #[test]
    fn requires_environment() {
        let error = AppConfig::from_raw(Some("http://127.0.0.1:5023"), Some(DB), None, None)
            .err()
            .expect("config should fail");
        assert!(error.contains("MERCURY_ENVIRONMENT"), "{error}");

        let error = AppConfig::from_raw(
            Some("http://127.0.0.1:5023"),
            Some(DB),
            None,
            Some("staging"),
        )
        .err()
        .expect("config should fail");
        assert!(error.contains("MERCURY_ENVIRONMENT"), "{error}");
    }
}
