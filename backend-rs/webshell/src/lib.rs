pub mod auth;
pub mod claims;
pub mod config;
pub mod error;
pub mod forwarded;
pub mod image_storage;
pub mod oidc;
pub mod provisioning;
pub mod session;
pub mod state;
pub mod store;
pub mod userinfo;

use axum::extract::DefaultBodyLimit;
use axum::middleware;
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::Router;
use tower_sessions::cookie::Key;

pub use config::{AppConfig, Environment, ProviderType};
pub use error::WebshellError;
pub use state::AppState;

// Matches the 30 MiB ceiling the proxies ahead advertise (nginx
// client_max_body_size 30m, SvelteKit BODY_SIZE_LIMIT=30M); Kestrel's
// default ~28.6 MiB would reject uploads in the gap between them.
const MAX_BODY_SIZE: usize = 30 * 1024 * 1024;

pub fn build_router(state: AppState) -> Router {
    build_router_with_session_key(state, Key::generate())
}

pub fn build_router_with_session_key(state: AppState, key: Key) -> Router {
    Router::new()
        .route("/api/healthz", get(healthz))
        .route("/api/login", get(oidc::login))
        .route("/api/signin-oidc", get(oidc::signin_oidc))
        .route("/api/logout", post(oidc::logout))
        .route("/api/userinfo/me", get(userinfo::me))
        .layer(DefaultBodyLimit::max(MAX_BODY_SIZE))
        .layer(middleware::from_fn(
            session::restore_absolute_expiry_middleware,
        ))
        .layer(session::session_layer(key, state.config.environment))
        .with_state(state)
}

async fn healthz() -> impl IntoResponse {
    axum::Json("ok")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::OidcConfig;
    use crate::provisioning::UserProvisioner;
    use async_trait::async_trait;
    use axum::body::Body;
    use axum::http::{Request, StatusCode, header};
    use openidconnect::{
        AuthUrl, ClientId, ClientSecret, IssuerUrl, JsonWebKeySet, RedirectUrl, TokenUrl,
        UserInfoUrl,
    };
    use std::net::{IpAddr, Ipv4Addr, SocketAddr};
    use std::sync::Arc;
    use time::{Duration, OffsetDateTime};
    use tower::ServiceExt;
    use tower_sessions::cookie::{Cookie, CookieJar};
    use tower_sessions::session::{Id, Record};
    use tower_sessions_cookie_store::format::encode_record;
    use uuid::Uuid;

    const AUTHORITY: &str = "https://idp.example.com";

    fn test_config() -> AppConfig {
        AppConfig {
            bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 5023),
            database_url: String::new(),
            trusted_proxies: Vec::new(),
            environment: Environment::Development,
            oidc: OidcConfig {
                authority_url: AUTHORITY.to_string(),
                client_id: "client-id".to_string(),
                client_secret: "client-secret".to_string(),
                provider_type: crate::config::ProviderType::Generic,
            },
            image_storage_base_path: "data/images".to_string(),
        }
    }

    // The pool never connects in tests: store-backed paths fail lazily.
    fn test_pool() -> deadpool_postgres::Pool {
        deadpool_postgres::Config {
            url: Some("postgres://127.0.0.1:9/none".to_string()),
            ..Default::default()
        }
        .create_pool(
            Some(deadpool_postgres::Runtime::Tokio1),
            tokio_postgres::NoTls,
        )
        .expect("pool should build")
    }

    fn test_oidc_client() -> Arc<oidc::DiscoveredOidcClient> {
        Arc::new(
            oidc::OidcClient::new(
                ClientId::new("client-id".to_string()),
                IssuerUrl::new(AUTHORITY.to_string()).expect("issuer should parse"),
                JsonWebKeySet::new(Vec::new()),
            )
            .set_client_secret(ClientSecret::new("client-secret".to_string()))
            .set_auth_uri(
                AuthUrl::new("https://idp.example.com/authorize".to_string())
                    .expect("auth url should parse"),
            )
            .set_token_uri(
                TokenUrl::new("https://idp.example.com/token".to_string())
                    .expect("token url should parse"),
            )
            .set_user_info_url(
                UserInfoUrl::new("https://idp.example.com/userinfo".to_string())
                    .expect("userinfo url should parse"),
            )
            .set_redirect_uri(
                RedirectUrl::new("http://127.0.0.1:5023/api/signin-oidc".to_string())
                    .expect("redirect url should parse"),
            ),
        )
    }

    struct StubProvisioner;

    #[async_trait]
    impl UserProvisioner for StubProvisioner {
        async fn build_input(
            &self,
            _claims: &crate::claims::Claims,
            _access_token: Option<&str>,
        ) -> Result<appcore::evaluators::ProvisionUserInput, WebshellError> {
            unimplemented!("store-dependent paths are not exercised in router tests")
        }

        fn apply_claims(
            &self,
            _provisioned: &mut crate::provisioning::ProvisionedClaims,
            _input: &appcore::evaluators::ProvisionUserInput,
        ) {
            unimplemented!("store-dependent paths are not exercised in router tests")
        }
    }

    fn test_state() -> AppState {
        AppState {
            config: test_config(),
            pool: test_pool(),
            oidc: test_oidc_client(),
            end_session: None,
            http: reqwest::Client::new(),
            provisioner: Arc::new(StubProvisioner),
            image_storage: Arc::new(crate::image_storage::FsImageStorage::new("data/images")),
        }
    }

    fn signed_session_cookie(key: &Key, data: serde_json::Map<String, serde_json::Value>) -> String {
        let expiry = OffsetDateTime::now_utc() + Duration::hours(12);
        let mut data = data;
        data.insert(
            "expiry".to_string(),
            serde_json::Value::Number(expiry.unix_timestamp().into()),
        );
        let record = Record {
            id: Id::default(),
            data: data.into_iter().collect(),
            expiry_date: expiry,
        };
        let mut jar = CookieJar::new();
        jar.signed_mut(key).add(Cookie::new(
            crate::session::SESSION_COOKIE_NAME,
            encode_record(&record).expect("record should encode"),
        ));
        let signed = jar
            .get(crate::session::SESSION_COOKIE_NAME)
            .expect("cookie should be present");
        format!("{}={}", crate::session::SESSION_COOKIE_NAME, signed.value())
    }

    fn signed_in_cookie(key: &Key, user_id: Uuid) -> String {
        let mut data = serde_json::Map::new();
        data.insert(
            crate::session::LOCAL_USERID_KEY.to_string(),
            serde_json::Value::String(user_id.to_string()),
        );
        data.insert(
            crate::session::ROLES_KEY.to_string(),
            serde_json::json!(["Admin"]),
        );
        signed_session_cookie(key, data)
    }

    async fn get_response(
        state: AppState,
        key: &Key,
        method: &str,
        path: &str,
        cookie: Option<&str>,
    ) -> axum::http::Response<Body> {
        let mut request = Request::builder().method(method).uri(path).header(header::HOST, "127.0.0.1:5023");
        if let Some(cookie) = cookie {
            request = request.header(header::COOKIE, cookie);
        }
        build_router_with_session_key(state, key.clone())
            .oneshot(request.body(Body::empty()).unwrap())
            .await
            .unwrap()
    }

    fn location(response: &axum::http::Response<Body>) -> String {
        response
            .headers()
            .get(header::LOCATION)
            .unwrap()
            .to_str()
            .unwrap()
            .to_string()
    }

    #[tokio::test]
    async fn healthz_returns_json_ok_anonymously() {
        let response = get_response(test_state(), &Key::generate(), "GET", "/api/healthz", None).await;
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
        let response = get_response(test_state(), &Key::generate(), "GET", "/api/nope", None).await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn anonymous_me_is_challenged_to_the_authorize_url() {
        let response = get_response(test_state(), &Key::generate(), "GET", "/api/userinfo/me", None).await;
        assert_eq!(response.status(), StatusCode::FOUND);
        let target = location(&response);
        assert!(target.starts_with("https://idp.example.com/authorize?"), "{target}");
        assert!(target.contains("response_type=code"), "{target}");
        assert!(target.contains("scope=openid+profile+email"), "{target}");
        assert!(target.contains("state="), "{target}");
        assert!(target.contains("nonce="), "{target}");
        assert!(
            target.contains(&format!("redirect_uri={}", "http%3A%2F%2F127.0.0.1%3A5023%2Fapi%2Fsignin-oidc")),
            "{target}"
        );
        let set_cookie = response
            .headers()
            .get(header::SET_COOKIE)
            .expect("challenge should set the session cookie")
            .to_str()
            .unwrap();
        assert!(set_cookie.starts_with("session="), "{set_cookie}");
        assert!(set_cookie.contains("HttpOnly"), "{set_cookie}");
        assert!(set_cookie.contains("SameSite=Lax"), "{set_cookie}");
        assert!(set_cookie.contains("Max-Age="), "{set_cookie}");
    }

    #[tokio::test]
    async fn anonymous_login_is_challenged() {
        let response = get_response(test_state(), &Key::generate(), "GET", "/api/login", None).await;
        assert_eq!(response.status(), StatusCode::FOUND);
        assert!(location(&response).contains("state="));
    }

    #[tokio::test]
    async fn signed_in_login_redirects_to_a_local_return_to() {
        let user_id = Uuid::new_v4();
        let key = Key::generate();
        let cookie = signed_in_cookie(&key, user_id);
        let response = get_response(test_state(), &key, "GET", "/api/login?return_to=%2Fsomewhere", Some(&cookie)).await;
        assert_eq!(response.status(), StatusCode::FOUND);
        assert_eq!(location(&response), "/somewhere");
    }

    #[tokio::test]
    async fn signed_in_login_rejects_a_foreign_return_to() {
        let user_id = Uuid::new_v4();
        let key = Key::generate();
        let cookie = signed_in_cookie(&key, user_id);
        let response = get_response(
            test_state(),
            &key,
            "GET",
            "/api/login?return_to=https%3A%2F%2Fevil.example",
            Some(&cookie),
        )
        .await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let body = axum::body::to_bytes(response.into_body(), 4096).await.unwrap();
        assert_eq!(body.as_ref(), b"return_to must be a local URL.");
    }

    #[tokio::test]
    async fn signed_in_login_returns_the_grouped_claims() {
        let user_id = Uuid::new_v4();
        let key = Key::generate();
        let cookie = signed_in_cookie(&key, user_id);
        let response = get_response(test_state(), &key, "GET", "/api/login", Some(&cookie)).await;
        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), 4096).await.unwrap();
        let claims: serde_json::Value = serde_json::from_slice(body.as_ref()).unwrap();
        assert_eq!(
            claims,
            serde_json::json!({
                "local_userid": [user_id.to_string()],
                "mercury.role": ["Admin"],
            })
        );
    }

    #[tokio::test]
    async fn anonymous_logout_is_challenged() {
        let response = get_response(test_state(), &Key::generate(), "POST", "/api/logout", None).await;
        assert_eq!(response.status(), StatusCode::FOUND);
        assert!(location(&response).contains("state="));
    }

    #[tokio::test]
    async fn signed_in_logout_clears_the_session() {
        let user_id = Uuid::new_v4();
        let key = Key::generate();
        let cookie = signed_in_cookie(&key, user_id);
        let response = get_response(test_state(), &key, "POST", "/api/logout", Some(&cookie)).await;
        assert_eq!(response.status(), StatusCode::OK);
        let set_cookie = response
            .headers()
            .get(header::SET_COOKIE)
            .expect("logout should clear the session cookie")
            .to_str()
            .unwrap();
        assert!(set_cookie.starts_with("session=;"), "{set_cookie}");
        assert!(set_cookie.contains("Max-Age=0"), "{set_cookie}");
    }

    #[tokio::test]
    async fn tampered_session_cookie_is_cleared() {
        let user_id = Uuid::new_v4();
        let key = Key::generate();
        let cookie = signed_in_cookie(&key, user_id);
        let tampered = format!("{}tampered", cookie);
        let response = get_response(test_state(), &key, "GET", "/api/userinfo/me", Some(&tampered)).await;
        assert_eq!(response.status(), StatusCode::FOUND);
        assert!(location(&response).contains("state="));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 1)]
    async fn me_surfaces_store_failures_as_internal_errors() {
        // Store-backed: the pool cannot connect, so the request surfaces the
        // store failure as a 500 (compile- and wiring-tested only).
        let user_id = Uuid::new_v4();
        let key = Key::generate();
        let cookie = signed_in_cookie(&key, user_id);
        let response = get_response(test_state(), &key, "GET", "/api/userinfo/me", Some(&cookie)).await;
        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    }
}
