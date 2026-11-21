pub mod claims;
pub mod config;
pub mod error;
pub mod forwarded;
pub mod image_storage;
pub mod provisioning;

use axum::{Json, Router, extract::DefaultBodyLimit, response::IntoResponse, routing::get};

pub use config::{AppConfig, Environment};
pub use error::WebshellError;

// Matches the 30 MiB ceiling the proxies ahead advertise (nginx
// client_max_body_size 30m, SvelteKit BODY_SIZE_LIMIT=30M); Kestrel's
// default ~28.6 MiB would reject uploads in the gap between them.
const MAX_BODY_SIZE: usize = 30 * 1024 * 1024;

pub fn build_router(_config: &AppConfig) -> Router {
    Router::new()
        .route("/api/healthz", get(healthz))
        .layer(DefaultBodyLimit::max(MAX_BODY_SIZE))
}

async fn healthz() -> impl IntoResponse {
    Json("ok")
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::{Request, StatusCode, header};
    use std::net::{IpAddr, Ipv4Addr, SocketAddr};
    use tower::ServiceExt;

    fn test_config() -> AppConfig {
        AppConfig {
            bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 5023),
            database_url: String::new(),
            trusted_proxies: Vec::new(),
            environment: Environment::Development,
        }
    }

    #[tokio::test]
    async fn healthz_returns_json_ok_anonymously() {
        let response = build_router(&test_config())
            .oneshot(
                Request::builder()
                    .uri("/api/healthz")
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers().get(header::CONTENT_TYPE).unwrap(),
            "application/json"
        );
        let body = axum::body::to_bytes(response.into_body(), 64)
            .await
            .unwrap();
        assert_eq!(body.as_ref(), b"\"ok\"");
    }

    #[tokio::test]
    async fn unknown_paths_are_not_routed() {
        let response = build_router(&test_config())
            .oneshot(
                Request::builder()
                    .uri("/api/nope")
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }
}
