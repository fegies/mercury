use axum::extract::{ConnectInfo, FromRequestParts, OriginalUri};
use axum::http::StatusCode;
use axum::http::header::{self, HeaderName};
use axum::http::request::Parts;
use axum::response::{IntoResponse, Response};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use tower_sessions::Session;
use uuid::Uuid;

use crate::config::AppConfig;
use crate::error::WebshellError;
use crate::forwarded::resolve_forwarded;
use crate::oidc;
use crate::session;
use crate::state::AppState;

pub const ADMIN_ROLE: &str = "Admin";

const X_FORWARDED_FOR: HeaderName = HeaderName::from_static("x-forwarded-for");
const X_FORWARDED_PROTO: HeaderName = HeaderName::from_static("x-forwarded-proto");
const X_FORWARDED_HOST: HeaderName = HeaderName::from_static("x-forwarded-host");

pub fn redirect_to(location: impl Into<String>) -> Response {
    ([(header::LOCATION, location.into())], StatusCode::FOUND).into_response()
}

// Mirrors the C# Url.IsLocalUrl check the /api/login handler applies to
// return_to: a relative root path only, no protocol-relative or
// backslash-prefixed forms that browsers treat as external, and no
// control characters that could tamper with a header value.
pub fn is_local_url(value: &str) -> bool {
    value.starts_with('/')
        && !value.starts_with("//")
        && !value.contains('\\')
        && !value.contains(['\n', '\r'])
}

fn peer_ip(parts: &Parts) -> IpAddr {
    parts
        .extensions
        .get::<ConnectInfo<SocketAddr>>()
        .map(|connect_info| connect_info.0.ip())
        .unwrap_or(IpAddr::V4(Ipv4Addr::LOCALHOST))
}

fn header_str<'a>(parts: &'a Parts, name: &HeaderName) -> Option<&'a str> {
    parts
        .headers
        .get(name)
        .and_then(|value| value.to_str().ok())
}

pub fn forwarded_base_url(parts: &Parts, config: &AppConfig) -> String {
    if let Some(public_url) = &config.public_url {
        return public_url.clone();
    }
    let forwarded = resolve_forwarded(
        header_str(parts, &X_FORWARDED_FOR),
        header_str(parts, &X_FORWARDED_PROTO),
        header_str(parts, &X_FORWARDED_HOST),
        peer_ip(parts),
        "http",
        header_str(parts, &header::HOST).unwrap_or("localhost"),
        &config.trusted_proxies,
    );
    format!("{}://{}", forwarded.scheme, forwarded.host)
}

/// Starts the OIDC challenge. `return_to` is the post-login target; `None`
/// falls back to the request's own public path — the natural target for the
/// extractor-triggered challenges, whose target the caller could not know.
///
/// The request's own path needs care: nested routers strip their prefixes
/// from the URI this code sees (`/api` here, `/api` *and* `/auctions` for
/// the double-nested auction routes). The stamped `return_to` must be the
/// public path the browser asked for, or the post-login redirect lands on
/// the frontend's 404. axum stores the original, prefix-stripped URI in
/// the request extensions on every router dispatch (`OriginalUri`), so
/// the fallback only fires for hand-built parts (direct handler tests).
pub async fn challenge(
    session: &Session,
    parts: &Parts,
    state: &AppState,
    return_to: Option<String>,
) -> Result<Response, WebshellError> {
    let return_to = match return_to {
        Some(return_to) => return_to,
        None => {
            let original = parts
                .extensions
                .get::<OriginalUri>()
                .map(|original| &original.0)
                .unwrap_or(&parts.uri);
            original
                .path_and_query()
                .map(|path_and_query| path_and_query.as_str().to_owned())
                .unwrap_or_else(|| original.path().to_owned())
        }
    };

    session::stamp_absolute_expiry(session).await?;

    let (authorize_url, csrf, nonce) =
        oidc::build_authorize_url(&state.oidc, &forwarded_base_url(parts, &state.config))?;
    session::insert(session, session::CSRF_KEY, csrf.secret()).await?;
    session::insert(session, session::NONCE_KEY, nonce.secret()).await?;
    session::insert(session, session::RETURN_TO_KEY, return_to).await?;

    Ok(redirect_to(authorize_url.as_str()))
}

pub async fn session_roles(session: &Session) -> Vec<String> {
    session
        .get::<Vec<String>>(session::ROLES_KEY)
        .await
        .ok()
        .flatten()
        .unwrap_or_default()
}

pub fn is_admin(roles: &[String]) -> bool {
    roles.iter().any(|role| role == ADMIN_ROLE)
}

// Binds the signed-in user's local id from the session. An anonymous request
// is challenged (the C# fallback policy); a malformed id surfaces as 403
// like the C# FromCurrentUser binder.
pub struct CurrentUser(pub Uuid);

impl FromRequestParts<AppState> for CurrentUser {
    type Rejection = Response;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let session = Session::from_request_parts(parts, state)
            .await
            .map_err(|(status, message)| (status, message).into_response())?;
        let local_userid = match session.get::<Uuid>(session::LOCAL_USERID_KEY).await {
            // A malformed id mirrors the C# Guid.TryParse failure (403);
            // session store faults surface on save, not on this read.
            Ok(Some(local_userid)) => Some(local_userid),
            Ok(None) => None,
            Err(_) => return Err(WebshellError::Forbid(None).into_response()),
        };
        match local_userid {
            Some(local_userid) => Ok(Self(local_userid)),
            None => Err(match challenge(&session, parts, state, None).await {
                Ok(response) => response,
                Err(error) => error.into_response(),
            }),
        }
    }
}

// C# IsAdmin policy: the session must carry the local "Admin" role stamp,
// which only the provisioning flow can produce.
pub struct AdminUser(pub Uuid);

impl FromRequestParts<AppState> for AdminUser {
    type Rejection = Response;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let current = CurrentUser::from_request_parts(parts, state).await?;
        let session = Session::from_request_parts(parts, state)
            .await
            .map_err(|(status, message)| (status, message).into_response())?;
        if is_admin(&session_roles(&session).await) {
            Ok(Self(current.0))
        } else {
            Err(WebshellError::Forbid(None).into_response())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parts(headers: &[(&str, &str)]) -> Parts {
        let mut builder = axum::http::Request::builder().uri("/");
        for (name, value) in headers {
            builder = builder.header(*name, *value);
        }
        builder.body(()).unwrap().into_parts().0
    }

    fn config(public_url: Option<&str>) -> AppConfig {
        AppConfig {
            bind_addr: "127.0.0.1:5023".parse().unwrap(),
            database_url: String::new(),
            trusted_proxies: Vec::new(),
            environment: crate::config::Environment::Development,
            oidc: crate::config::OidcConfig {
                authority_url: "https://idp.example.com".to_string(),
                client_id: "client".to_string(),
                client_secret: "secret".to_string(),
                provider_type: crate::config::ProviderType::Generic,
            },
            image_storage_base_path: "data/images".to_string(),
            auction_config: appcore::config::AuctionConfig::default(),
            listing_recently_closed_days: 3,
            session_signing_key: None,
            static_root: None,
            frontend_url: None,
            public_url: public_url.map(str::to_string),
        }
    }

    #[test]
    fn public_url_takes_precedence_over_forwarded_headers() {
        let parts = parts(&[
            ("host", "backend.internal:5023"),
            ("x-forwarded-host", "spoofed.example"),
            ("x-forwarded-proto", "http"),
        ]);
        assert_eq!(
            forwarded_base_url(&parts, &config(Some("https://auctions.example.org"))),
            "https://auctions.example.org"
        );
    }

    #[test]
    fn forwarded_headers_derive_the_base_url_without_public_url() {
        let parts = parts(&[("host", "auctions.example.com")]);
        assert_eq!(
            forwarded_base_url(&parts, &config(None)),
            "http://auctions.example.com"
        );
    }

    #[test]
    fn local_urls_are_accepted() {
        for value in ["/", "/auctions", "/auctions/1?sort=desc", "/signedout"] {
            assert!(is_local_url(value), "{value}");
        }
    }

    #[test]
    fn foreign_urls_are_rejected() {
        for value in [
            "https://evil.example",
            "//evil.example",
            "/\\evil.example",
            "auctions",
            "",
            "ftp://example.com",
        ] {
            assert!(!is_local_url(value), "{value}");
        }
    }
}
