pub mod auctions;
pub mod auth;
pub mod bus;
pub mod claims;
pub mod config;
pub mod error;
pub mod expiry;
pub mod forwarded;
pub mod frontend;
pub mod image_storage;
pub mod live;
pub mod oidc;
pub mod provisioning;
pub mod rate_limit;
pub mod session;
pub mod state;
pub mod store;
pub mod userinfo;

use std::sync::Arc;

use axum::Extension;
use axum::Router;
use axum::extract::DefaultBodyLimit;
use axum::http::StatusCode;
use axum::middleware;
use axum::routing::{get, post};
use tower_sessions::cookie::Key;

pub use bus::BusHandle;
pub use config::{AppConfig, Environment, ProviderType};
pub use error::WebshellError;
pub use state::AppState;

// Matches the SvelteKit adapter-node BODY_SIZE_LIMIT=30M; Kestrel's
// default ~28.6 MiB would reject uploads in the gap between them.
const MAX_BODY_SIZE: usize = 30 * 1024 * 1024;

pub fn build_router(state: AppState) -> Router {
    let key = session::signing_key(&state.config);
    build_router_with_session_key(state, key)
}

pub fn build_router_with_session_key(state: AppState, key: Key) -> Router {
    // Session parsing and rate limiting stay scoped to /api: page views and
    // static assets must be neither session-parsed nor rate-limited. Nesting
    // (instead of merging) keeps unmatched /api/* answered with the nested
    // router's default 404 instead of falling through to the proxy.
    let api = Router::new()
        .route("/healthz", get(healthz))
        .route("/events/stream", get(live::events_stream))
        .route("/login", get(oidc::login))
        .route("/signin-oidc", get(oidc::signin_oidc))
        .route("/logout", post(oidc::logout))
        .route("/userinfo/me", get(userinfo::me))
        .nest("/auctions", auctions::router())
        .route("/profilepictures/{id}", get(auctions::profile_picture))
        // Required: nesting only honors this router's fallback when it is
        // set explicitly; otherwise unmatched /api/* would fall through to
        // the proxy fallback instead of the webshell's 404.
        .fallback(|| async { StatusCode::NOT_FOUND })
        .layer(middleware::from_fn(
            session::restore_absolute_expiry_middleware,
        ))
        .layer(middleware::from_fn(rate_limit::rate_limit))
        .layer(Extension(Arc::new(rate_limit::RateLimiter::new())))
        .layer(session::session_layer(key, state.config.environment));

    let mut app = Router::new().nest("/api", api);

    if let Some(root) = &state.config.static_root {
        app = app.nest_service("/_app/immutable", frontend::static_service(root));
    }
    if let Some(addr) = state.config.frontend_url {
        app = app.fallback(frontend::proxy_fallback(
            addr,
            state.config.public_url.clone(),
        ));
    }

    let app = app
        .layer(DefaultBodyLimit::max(MAX_BODY_SIZE))
        .with_state(state);

    // Outermost so every response — static, proxied, API, 404 — gets the
    // baseline security headers, overwriting whatever handlers set.
    app.layer(middleware::from_fn(frontend::request_logging))
        .layer(middleware::from_fn(frontend::security_headers))
}

async fn healthz() -> &'static str {
    "ok"
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::OidcConfig;
    use crate::provisioning::UserProvisioner;
    use appcore::config::AuctionConfig;
    use async_trait::async_trait;
    use axum::body::Body;
    use axum::http::{Request, StatusCode, header};
    use axum::middleware::Next;
    use futures_util::StreamExt;
    use openidconnect::{
        AuthUrl, ClientId, ClientSecret, IssuerUrl, JsonWebKeySet, RedirectUrl, TokenUrl,
        UserInfoUrl,
    };
    use std::net::{IpAddr, Ipv4Addr, SocketAddr};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use time::{Duration, OffsetDateTime};
    use tokio::io::AsyncRead;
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
            auction_config: AuctionConfig::default(),
            listing_recently_closed_days: 3,
            session_signing_key: None,
            static_root: None,
            frontend_url: None,
            public_url: None,
        }
    }

    fn with_public_url(mut config: AppConfig, public_url: &str) -> AppConfig {
        config.public_url = Some(public_url.to_string());
        config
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

    #[derive(Default)]
    struct StubImageStorage {
        stored: Mutex<Vec<(String, Uuid)>>,
        deleted: Mutex<Vec<(String, Uuid)>>,
    }

    #[async_trait]
    impl crate::image_storage::ImageStorage for StubImageStorage {
        async fn store(
            &self,
            area: &str,
            _source: &mut (dyn AsyncRead + Unpin + Send),
        ) -> Result<Uuid, WebshellError> {
            let id = Uuid::new_v4();
            self.stored.lock().unwrap().push((area.to_string(), id));
            Ok(id)
        }

        fn resolve_path(&self, _area: &str, _id: Uuid) -> Option<PathBuf> {
            None
        }

        async fn delete(&self, area: &str, id: Uuid) {
            self.deleted.lock().unwrap().push((area.to_string(), id));
        }
    }

    fn test_state() -> AppState {
        test_state_with_config(test_config())
    }

    fn test_state_with_storage(
        image_storage: Arc<dyn crate::image_storage::ImageStorage>,
    ) -> AppState {
        let mut state = test_state();
        state.image_storage = image_storage;
        state
    }

    fn test_state_with_config(config: AppConfig) -> AppState {
        AppState {
            config,
            store: crate::store::StoreHandle::start(test_pool(), AuctionConfig::default()),
            bus: crate::bus::BusHandle::new(),
            hub: crate::live::LiveEventHub::new(),
            shutdown: tokio::sync::watch::channel(()).1,
            oidc: test_oidc_client(),
            end_session: None,
            http: reqwest::Client::new(),
            provisioner: Arc::new(StubProvisioner),
            image_storage: Arc::new(StubImageStorage::default()),
            auction_config: AuctionConfig::default(),
        }
    }

    fn with_static_root(mut config: AppConfig, root: &std::path::Path) -> AppConfig {
        config.static_root = Some(root.to_path_buf());
        config
    }

    fn with_frontend_url(mut config: AppConfig, addr: SocketAddr) -> AppConfig {
        config.frontend_url = Some(addr);
        config
    }

    fn signed_session_cookie(
        key: &Key,
        data: serde_json::Map<String, serde_json::Value>,
    ) -> String {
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
        signed_cookie_with_roles(key, user_id, serde_json::json!(["Admin"]))
    }

    fn signed_user_cookie(key: &Key, user_id: Uuid) -> String {
        signed_cookie_with_roles(key, user_id, serde_json::json!([]))
    }

    fn signed_cookie_with_roles(key: &Key, user_id: Uuid, roles: serde_json::Value) -> String {
        let mut data = serde_json::Map::new();
        data.insert(
            crate::session::LOCAL_USERID_KEY.to_string(),
            serde_json::Value::String(user_id.to_string()),
        );
        data.insert(crate::session::ROLES_KEY.to_string(), roles);
        signed_session_cookie(key, data)
    }

    async fn get_response(
        state: AppState,
        key: &Key,
        method: &str,
        path: &str,
        cookie: Option<&str>,
    ) -> axum::http::Response<Body> {
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .header(header::HOST, "127.0.0.1:5023");
        if let Some(cookie) = cookie {
            request = request.header(header::COOKIE, cookie);
        }
        build_router_with_session_key(state, key.clone())
            .oneshot(request.body(Body::empty()).unwrap())
            .await
            .unwrap()
    }

    async fn post_body(
        state: AppState,
        key: &Key,
        method: &'static str,
        path: &str,
        cookie: &str,
        content_type: &str,
        body: Vec<u8>,
    ) -> axum::http::Response<Body> {
        build_router_with_session_key(state, key.clone())
            .oneshot(
                Request::builder()
                    .method(method)
                    .uri(path)
                    .header(header::HOST, "127.0.0.1:5023")
                    .header(header::COOKIE, cookie)
                    .header(header::CONTENT_TYPE, content_type)
                    .body(Body::from(body))
                    .unwrap(),
            )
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
    async fn healthz_returns_ok_anonymously() {
        let response =
            get_response(test_state(), &Key::generate(), "GET", "/api/healthz", None).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers().get(header::CONTENT_TYPE).unwrap(),
            "text/plain; charset=utf-8"
        );
        let body = axum::body::to_bytes(response.into_body(), 64)
            .await
            .unwrap();
        assert_eq!(body.as_ref(), b"ok");
    }

    #[tokio::test]
    async fn unknown_paths_are_not_routed() {
        let response = get_response(test_state(), &Key::generate(), "GET", "/api/nope", None).await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn anonymous_me_is_challenged_to_the_authorize_url() {
        let response = get_response(
            test_state(),
            &Key::generate(),
            "GET",
            "/api/userinfo/me",
            None,
        )
        .await;
        assert_eq!(response.status(), StatusCode::FOUND);
        let target = location(&response);
        assert!(
            target.starts_with("https://idp.example.com/authorize?"),
            "{target}"
        );
        assert!(target.contains("response_type=code"), "{target}");
        assert!(target.contains("scope=openid+profile+email"), "{target}");
        assert!(target.contains("state="), "{target}");
        assert!(target.contains("nonce="), "{target}");
        assert!(
            target.contains(&format!(
                "redirect_uri={}",
                "http%3A%2F%2F127.0.0.1%3A5023%2Fapi%2Fsignin-oidc"
            )),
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
    async fn public_url_pins_the_oidc_redirect_uri() {
        let state = test_state_with_config(with_public_url(
            test_config(),
            "https://auctions.example.org",
        ));
        let response = get_response(state, &Key::generate(), "GET", "/api/userinfo/me", None).await;
        assert_eq!(response.status(), StatusCode::FOUND);
        let target = location(&response);
        assert!(
            target.contains("redirect_uri=https%3A%2F%2Fauctions.example.org%2Fapi%2Fsignin-oidc"),
            "{target}"
        );
    }

    #[tokio::test]
    async fn anonymous_login_is_challenged() {
        let response =
            get_response(test_state(), &Key::generate(), "GET", "/api/login", None).await;
        assert_eq!(response.status(), StatusCode::FOUND);
        assert!(location(&response).contains("state="));
    }

    // The challenge stamps return_to from the PUBLIC request path, not the
    // nested router's prefix-stripped inner one: /api/auctions lives in the
    // doubly nested /api + /auctions scope and its handler sees "/". A
    // stamped inner path would redirect the freshly signed-in browser onto
    // a frontend 404.
    fn session_return_to(response: &axum::http::Response<Body>) -> serde_json::Value {
        let set_cookie = response
            .headers()
            .get(header::SET_COOKIE)
            .expect("challenge should set the session cookie")
            .to_str()
            .expect("cookie should be ascii");
        let prefix = format!("{}=", session::SESSION_COOKIE_NAME);
        let value = set_cookie
            .split(';')
            .next()
            .expect("cookie has no name=value part")
            .strip_prefix(&prefix)
            .expect("the session cookie name");
        let (_, payload) = value
            .split_once('=')
            .expect("the signed cookie value splits at the signature boundary");
        let record = tower_sessions_cookie_store::format::decode_record(payload)
            .expect("the session cookie should decode");
        record
            .data
            .get(session::RETURN_TO_KEY)
            .cloned()
            .unwrap_or(serde_json::Value::Null)
    }

    #[tokio::test]
    async fn challenges_carry_the_public_request_path() {
        // The doubly nested auction route: the challenge must stamp the
        // full public path.
        let response =
            get_response(test_state(), &Key::generate(), "GET", "/api/auctions", None).await;
        assert_eq!(response.status(), StatusCode::FOUND);
        assert_eq!(
            session_return_to(&response),
            serde_json::json!("/api/auctions")
        );

        // The plain single-nested one (with its query string, which the
        // return_to keeps).
        let response = get_response(
            test_state(),
            &Key::generate(),
            "GET",
            "/api/userinfo/me?verbose=1",
            None,
        )
        .await;
        assert_eq!(response.status(), StatusCode::FOUND);
        assert_eq!(
            session_return_to(&response),
            serde_json::json!("/api/userinfo/me?verbose=1")
        );
    }

    #[tokio::test]
    async fn the_login_challenge_returns_the_callers_target() {
        // The frontend's auth hook redirects anonymous pages to
        // /api/login?return_to=...; the challenge must stamp that target,
        // not /api/login itself — otherwise the signed-in browser lands
        // right back on the login route.
        let response = get_response(
            test_state(),
            &Key::generate(),
            "GET",
            "/api/login?return_to=%2Fauctions",
            None,
        )
        .await;
        assert_eq!(response.status(), StatusCode::FOUND);
        assert_eq!(session_return_to(&response), serde_json::json!("/auctions"));
    }

    #[tokio::test]
    async fn the_anonymous_login_rejects_a_foreign_return_to() {
        let response = get_response(
            test_state(),
            &Key::generate(),
            "GET",
            "/api/login?return_to=https%3A%2F%2Fevil.example",
            None,
        )
        .await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let body = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        assert_eq!(body.as_ref(), b"return_to must be a local URL.");
    }

    #[tokio::test]
    async fn signed_in_login_redirects_to_a_local_return_to() {
        let user_id = Uuid::new_v4();
        let key = Key::generate();
        let cookie = signed_in_cookie(&key, user_id);
        let response = get_response(
            test_state(),
            &key,
            "GET",
            "/api/login?return_to=%2Fsomewhere",
            Some(&cookie),
        )
        .await;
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
        let body = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        assert_eq!(body.as_ref(), b"return_to must be a local URL.");
    }

    #[tokio::test]
    async fn signed_in_login_returns_the_grouped_claims() {
        let user_id = Uuid::new_v4();
        let key = Key::generate();
        let cookie = signed_in_cookie(&key, user_id);
        let response = get_response(test_state(), &key, "GET", "/api/login", Some(&cookie)).await;
        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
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
        let response =
            get_response(test_state(), &Key::generate(), "POST", "/api/logout", None).await;
        assert_eq!(response.status(), StatusCode::FOUND);
        assert!(location(&response).contains("state="));
    }

    #[tokio::test]
    async fn signed_in_logout_clears_the_session_and_lands_on_signedout() {
        let user_id = Uuid::new_v4();
        let key = Key::generate();
        let cookie = signed_in_cookie(&key, user_id);
        let response = get_response(test_state(), &key, "POST", "/api/logout", Some(&cookie)).await;
        assert_eq!(response.status(), StatusCode::FOUND);
        assert_eq!(location(&response), "/signedout");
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
        let response = get_response(
            test_state(),
            &key,
            "GET",
            "/api/userinfo/me",
            Some(&tampered),
        )
        .await;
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
        let response =
            get_response(test_state(), &key, "GET", "/api/userinfo/me", Some(&cookie)).await;
        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    }

    fn multipart_body(parts: &[(&str, &[u8])]) -> (String, Vec<u8>) {
        const BOUNDARY: &str = "----webshell-tests";
        let mut body = Vec::new();
        for (name, content) in parts {
            body.extend_from_slice(format!("--{BOUNDARY}\r\n").as_bytes());
            body.extend_from_slice(
                format!(
                    "Content-Disposition: form-data; name=\"{name}\"; filename=\"file.bin\"\r\n\r\n"
                )
                .as_bytes(),
            );
            body.extend_from_slice(content);
            body.extend_from_slice(b"\r\n");
        }
        body.extend_from_slice(format!("--{BOUNDARY}--\r\n").as_bytes());
        (format!("multipart/form-data; boundary={BOUNDARY}"), body)
    }

    fn auction_id() -> String {
        Uuid::new_v4().to_string()
    }

    const IMAGE_ID: &str = "e3b0c442-98fc-1c14-9afb-f4c8996fb924";

    #[tokio::test]
    async fn anonymous_auction_routes_are_challenged() {
        let id = auction_id();
        let routes = [
            ("POST", "/api/auctions".to_string()),
            ("GET", "/api/auctions".to_string()),
            ("GET", format!("/api/auctions/{id}")),
            ("PATCH", format!("/api/auctions/{id}")),
            ("POST", format!("/api/auctions/{id}/bid")),
            ("POST", format!("/api/auctions/{id}/extend-close")),
            ("POST", format!("/api/auctions/{id}/images")),
            ("DELETE", format!("/api/auctions/{id}/images/{IMAGE_ID}")),
            ("GET", format!("/api/auctions/{id}/images/{IMAGE_ID}")),
            ("POST", format!("/api/auctions/{id}/close")),
            ("POST", format!("/api/auctions/{id}/cancel")),
            ("GET", format!("/api/profilepictures/{IMAGE_ID}")),
        ];
        for (method, path) in routes {
            let response = get_response(test_state(), &Key::generate(), method, &path, None).await;
            assert_eq!(response.status(), StatusCode::FOUND, "{method} {path}");
            assert!(
                location(&response).starts_with("https://idp.example.com/authorize?"),
                "{method} {path}"
            );
        }
    }

    #[tokio::test]
    async fn non_admins_are_forbidden_on_admin_auction_routes() {
        let id = auction_id();
        let routes = [
            ("POST", "/api/auctions".to_string()),
            ("PATCH", format!("/api/auctions/{id}")),
            ("POST", format!("/api/auctions/{id}/extend-close")),
            ("POST", format!("/api/auctions/{id}/images")),
            ("DELETE", format!("/api/auctions/{id}/images/{IMAGE_ID}")),
            ("POST", format!("/api/auctions/{id}/close")),
            ("POST", format!("/api/auctions/{id}/cancel")),
        ];
        for (method, path) in routes {
            let key = Key::generate();
            let cookie = signed_user_cookie(&key, Uuid::new_v4());
            let response = get_response(test_state(), &key, method, &path, Some(&cookie)).await;
            assert_eq!(response.status(), StatusCode::FORBIDDEN, "{method} {path}");
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 1)]
    async fn signed_in_users_reach_the_read_auction_routes() {
        // The read routes (and bidding) are open to any signed-in user; the
        // dead pool surfaces the store-backed handlers as a 500, proving the
        // routes are not admin-gated.
        let key = Key::generate();
        let cookie = signed_user_cookie(&key, Uuid::new_v4());
        let id = auction_id();
        for path in [
            "/api/auctions".to_string(),
            format!("/api/auctions/{id}"),
            format!("/api/auctions/{id}/images/{IMAGE_ID}"),
        ] {
            let response = get_response(test_state(), &key, "GET", &path, Some(&cookie)).await;
            assert_eq!(
                response.status(),
                StatusCode::INTERNAL_SERVER_ERROR,
                "{path}"
            );
        }

        let response = post_body(
            test_state(),
            &key,
            "POST",
            &format!("/api/auctions/{id}/bid"),
            &cookie,
            "application/json",
            br#"{"maximumAmount":1.5}"#.to_vec(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    }

    #[tokio::test]
    async fn malformed_auction_bodies_are_rejected_before_the_store() {
        let key = Key::generate();
        let cookie = signed_in_cookie(&key, Uuid::new_v4());
        let state = test_state();

        let response = post_body(
            state.clone(),
            &key,
            "POST",
            "/api/auctions",
            &cookie,
            "application/json",
            b"{}".to_vec(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);

        let response = post_body(
            state.clone(),
            &key,
            "POST",
            "/api/auctions",
            &cookie,
            "application/json",
            b"not json".to_vec(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);

        let (content_type, body) = multipart_body(&[("Other", b"x")]);
        let response = post_body(
            state,
            &key,
            "POST",
            &format!("/api/auctions/{}/images", auction_id()),
            &cookie,
            &content_type,
            body,
        )
        .await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let text = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        assert_eq!(text.as_ref(), b"No files uploaded.");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 1)]
    async fn failed_image_uploads_clean_up_the_stored_blobs() {
        let storage = Arc::new(StubImageStorage::default());
        let key = Key::generate();
        let cookie = signed_in_cookie(&key, Uuid::new_v4());

        let (content_type, body) = multipart_body(&[("Files", b"png-bytes")]);
        let response = post_body(
            test_state_with_storage(storage.clone()),
            &key,
            "POST",
            &format!("/api/auctions/{}/images", auction_id()),
            &cookie,
            &content_type,
            body,
        )
        .await;
        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);

        let stored = storage.stored.lock().unwrap().clone();
        assert_eq!(stored.len(), 1);
        assert_eq!(stored[0].0, "auctions");
        assert_eq!(*storage.deleted.lock().unwrap(), stored);
    }

    fn login_request(cookie: &str) -> Request<Body> {
        Request::builder()
            .method("GET")
            .uri("/api/login")
            .header(header::HOST, "127.0.0.1:5023")
            .header(header::COOKIE, cookie)
            .body(Body::empty())
            .unwrap()
    }

    fn assert_security_headers(response: &axum::http::Response<Body>) {
        let headers = response.headers();
        assert_eq!(
            headers.get(header::X_CONTENT_TYPE_OPTIONS).unwrap(),
            "nosniff"
        );
        assert_eq!(
            headers.get(header::REFERRER_POLICY).unwrap(),
            "strict-origin-when-cross-origin"
        );
        assert_eq!(headers.get(header::X_FRAME_OPTIONS).unwrap(), "DENY");
    }

    // Mirrors the real layout: MERCURY_STATIC_ROOT is the SvelteKit client
    // build output, which contains the _app/immutable directory the router
    // mounts static_service at.
    fn static_test_dir(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("webshell-tests-{}-{}", name, std::process::id()));
        std::fs::create_dir_all(dir.join("_app/immutable/chunks"))
            .expect("static dir should create");
        dir
    }

    fn write_static_asset(dir: &std::path::Path, name: &str, contents: &[u8]) {
        let path = dir.join("_app/immutable/chunks").join(name);
        std::fs::write(path, contents).expect("static asset should write");
    }

    async fn spawn_echo_server() -> (SocketAddr, Arc<AtomicUsize>) {
        let requests = Arc::new(AtomicUsize::new(0));
        let counter = requests.clone();
        let count = middleware::from_fn(move |request: axum::extract::Request, next: Next| {
            let counter = counter.clone();
            async move {
                counter.fetch_add(1, Ordering::SeqCst);
                next.run(request).await
            }
        });
        let app = Router::new()
            .route(
                "/echo",
                get(echo_headers).post(|body: axum::body::Bytes| async move {
                    String::from_utf8_lossy(&body).into_owned()
                }),
            )
            .route(
                "/redirect",
                get(|| async {
                    (
                        StatusCode::FOUND,
                        [("location", "/redirected")],
                        "redirecting",
                    )
                }),
            )
            .route("/redirected", get(|| async { "redirected" }))
            .route("/signedout", get(|| async { "signed-out" }))
            .layer(count);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app)
                .await
                .expect("echo server should serve");
        });
        (addr, requests)
    }

    async fn echo_headers(headers: axum::http::HeaderMap) -> axum::Json<serde_json::Value> {
        let pick = |name: &str| {
            headers
                .get(name)
                .and_then(|value| value.to_str().ok())
                .map(|value| value.to_string())
        };
        axum::Json(serde_json::json!({
            "connection": pick("connection"),
            "cookie": pick("cookie"),
            "x_custom": pick("x-custom"),
            "x_drop_me": pick("x-drop-me"),
            "x_forwarded_for": pick("x-forwarded-for"),
            "x_forwarded_host": pick("x-forwarded-host"),
            "x_forwarded_proto": pick("x-forwarded-proto"),
        }))
    }

    #[tokio::test]
    async fn immutable_assets_are_served_compressed_and_cacheable() {
        let dir = static_test_dir("gzip");
        write_static_asset(&dir, "test-abc123.js", b"console.log('hi');\n");
        // gzip magic bytes suffice: ServeDir hands the file through verbatim
        // under content-encoding without validating the payload.
        write_static_asset(
            &dir,
            "test-abc123.js.gz",
            b"\x1f\x8b\x08\x00\x00\x00\x00\x00\x00\x03gzipped",
        );

        let state = test_state_with_config(with_static_root(test_config(), &dir));
        let response = build_router_with_session_key(state, Key::generate())
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/_app/immutable/chunks/test-abc123.js")
                    .header(header::HOST, "127.0.0.1:5023")
                    .header(header::ACCEPT_ENCODING, "gzip")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers().get(header::CONTENT_ENCODING).unwrap(),
            "gzip"
        );
        assert_eq!(
            response.headers().get(header::CACHE_CONTROL).unwrap(),
            "public, max-age=31536000, immutable"
        );
        assert!(
            response
                .headers()
                .get(header::CONTENT_TYPE)
                .unwrap()
                .to_str()
                .unwrap()
                .contains("javascript")
        );
        assert_security_headers(&response);
        let body = axum::body::to_bytes(response.into_body(), 1024)
            .await
            .unwrap();
        assert_eq!(
            body.as_ref(),
            b"\x1f\x8b\x08\x00\x00\x00\x00\x00\x00\x03gzipped"
        );
    }

    #[tokio::test]
    async fn head_requests_negotiate_the_precompressed_gzip_variant() {
        let dir = static_test_dir("head-gzip");
        write_static_asset(&dir, "test-abc123.js", b"console.log('hi');\n");
        write_static_asset(
            &dir,
            "test-abc123.js.gz",
            b"\x1f\x8b\x08\x00\x00\x00\x00\x00\x00\x03gzipped",
        );

        let state = test_state_with_config(with_static_root(test_config(), &dir));
        let response = build_router_with_session_key(state, Key::generate())
            .oneshot(
                Request::builder()
                    .method("HEAD")
                    .uri("/_app/immutable/chunks/test-abc123.js")
                    .header(header::HOST, "127.0.0.1:5023")
                    .header(header::ACCEPT_ENCODING, "gzip")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers().get(header::CONTENT_ENCODING).unwrap(),
            "gzip"
        );
        assert_eq!(
            response.headers().get(header::CACHE_CONTROL).unwrap(),
            "public, max-age=31536000, immutable"
        );
        assert!(
            response
                .headers()
                .get(header::CONTENT_TYPE)
                .unwrap()
                .to_str()
                .unwrap()
                .contains("javascript")
        );
        assert_security_headers(&response);
        let body = axum::body::to_bytes(response.into_body(), 1024)
            .await
            .unwrap();
        assert!(
            body.is_empty(),
            "HEAD responses must not carry a body, got {} bytes",
            body.len()
        );
    }

    #[tokio::test]
    async fn uncompressed_clients_get_the_plain_asset() {
        let dir = static_test_dir("plain");
        write_static_asset(&dir, "test-abc123.js", b"console.log('hi');\n");
        write_static_asset(
            &dir,
            "test-abc123.js.gz",
            b"\x1f\x8b\x08\x00\x00\x00\x00\x00\x00\x03gzipped",
        );

        let state = test_state_with_config(with_static_root(test_config(), &dir));
        let response = get_response(
            state,
            &Key::generate(),
            "GET",
            "/_app/immutable/chunks/test-abc123.js",
            None,
        )
        .await;

        assert_eq!(response.status(), StatusCode::OK);
        assert!(response.headers().get(header::CONTENT_ENCODING).is_none());
        assert_eq!(
            response.headers().get(header::CACHE_CONTROL).unwrap(),
            "public, max-age=31536000, immutable"
        );
        assert_security_headers(&response);
        let body = axum::body::to_bytes(response.into_body(), 1024)
            .await
            .unwrap();
        assert_eq!(body.as_ref(), b"console.log('hi');\n");
    }

    #[tokio::test]
    async fn missing_static_assets_are_404_without_cache_headers() {
        let dir = static_test_dir("missing");
        write_static_asset(&dir, "present.js", b"present\n");

        let state = test_state_with_config(with_static_root(test_config(), &dir));
        let response = get_response(
            state,
            &Key::generate(),
            "GET",
            "/_app/immutable/chunks/absent.js",
            None,
        )
        .await;

        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        assert!(response.headers().get(header::CACHE_CONTROL).is_none());
        assert_security_headers(&response);
    }

    #[tokio::test]
    async fn missing_static_assets_are_404_for_head_without_cache_headers() {
        let dir = static_test_dir("missing-head");
        write_static_asset(&dir, "present.js", b"present\n");

        let state = test_state_with_config(with_static_root(test_config(), &dir));
        let response = get_response(
            state,
            &Key::generate(),
            "HEAD",
            "/_app/immutable/chunks/absent.js",
            None,
        )
        .await;

        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        assert!(response.headers().get(header::CACHE_CONTROL).is_none());
        assert_security_headers(&response);
    }

    #[tokio::test]
    async fn api_responses_carry_the_baseline_security_headers() {
        let response =
            get_response(test_state(), &Key::generate(), "GET", "/api/healthz", None).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_security_headers(&response);
    }

    #[tokio::test]
    async fn page_views_are_proxied_to_the_frontend() {
        let (addr, _) = spawn_echo_server().await;
        let state = test_state_with_config(with_frontend_url(test_config(), addr));
        let response = get_response(state, &Key::generate(), "GET", "/signedout", None).await;

        assert_eq!(response.status(), StatusCode::OK);
        assert_security_headers(&response);
        assert_eq!(
            response.headers().get(header::CONTENT_LENGTH).unwrap(),
            "10"
        );
        let body = axum::body::to_bytes(response.into_body(), 64)
            .await
            .unwrap();
        assert_eq!(body.as_ref(), b"signed-out");
    }

    #[tokio::test]
    async fn proxied_requests_reach_the_frontend_with_forwarded_headers() {
        let (addr, _) = spawn_echo_server().await;
        let state = test_state_with_config(with_frontend_url(test_config(), addr));
        let response = build_router_with_session_key(state, Key::generate())
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/echo")
                    .header(header::HOST, "127.0.0.1:5023")
                    .header(header::COOKIE, "session=abc123")
                    .header("x-custom", "hello")
                    .header(header::CONNECTION, "x-drop-me")
                    .header("x-drop-me", "goodbye")
                    .header("x-forwarded-for", "203.0.113.7")
                    // Must be overwritten with the request Host below.
                    .header("x-forwarded-host", "evil.example")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        let echoed: serde_json::Value = serde_json::from_slice(body.as_ref()).unwrap();
        assert_eq!(echoed["x_forwarded_proto"], "http");
        assert_eq!(echoed["x_forwarded_host"], "127.0.0.1:5023");
        assert_eq!(echoed["x_forwarded_for"], "203.0.113.7");
        assert_eq!(echoed["cookie"], "session=abc123");
        assert_eq!(echoed["x_custom"], "hello");
        assert_eq!(echoed["connection"], serde_json::Value::Null);
        assert_eq!(echoed["x_drop_me"], serde_json::Value::Null);
    }

    #[tokio::test]
    async fn proxied_requests_use_the_public_url_origin() {
        let (addr, _) = spawn_echo_server().await;
        let state = test_state_with_config(with_public_url(
            with_frontend_url(test_config(), addr),
            "https://auctions.example.org",
        ));
        let response = build_router_with_session_key(state, Key::generate())
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/echo")
                    .header(header::HOST, "127.0.0.1:5023")
                    .header("x-forwarded-proto", "http")
                    .header("x-forwarded-host", "spoofed.example")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        let echoed: serde_json::Value = serde_json::from_slice(body.as_ref()).unwrap();
        assert_eq!(echoed["x_forwarded_proto"], "https");
        assert_eq!(echoed["x_forwarded_host"], "auctions.example.org");
    }

    #[tokio::test]
    async fn proxied_requests_pass_through_the_incoming_forwarded_proto() {
        let (addr, _) = spawn_echo_server().await;
        let state = test_state_with_config(with_frontend_url(test_config(), addr));
        let response = build_router_with_session_key(state, Key::generate())
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/echo")
                    .header(header::HOST, "127.0.0.1:5023")
                    .header("x-forwarded-proto", "https")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        let echoed: serde_json::Value = serde_json::from_slice(body.as_ref()).unwrap();
        assert_eq!(echoed["x_forwarded_proto"], "https");
    }

    #[tokio::test]
    async fn proxied_post_bodies_stream_to_the_frontend() {
        let (addr, _) = spawn_echo_server().await;
        let state = test_state_with_config(with_frontend_url(test_config(), addr));
        let response = build_router_with_session_key(state, Key::generate())
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/echo")
                    .header(header::HOST, "127.0.0.1:5023")
                    .header(header::CONTENT_TYPE, "text/plain")
                    .body(Body::from(b"post-body-123".to_vec()))
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), 64)
            .await
            .unwrap();
        assert_eq!(body.as_ref(), b"post-body-123");
    }

    #[tokio::test]
    async fn upstream_redirects_are_passed_through_unfollowed() {
        let (addr, _) = spawn_echo_server().await;
        let state = test_state_with_config(with_frontend_url(test_config(), addr));
        let response = get_response(state, &Key::generate(), "GET", "/redirect", None).await;

        assert_eq!(response.status(), StatusCode::FOUND);
        assert_eq!(location(&response), "/redirected");
        assert_security_headers(&response);
    }

    #[tokio::test]
    async fn unmatched_api_paths_stay_404_with_a_fallback_configured() {
        let (addr, requests) = spawn_echo_server().await;
        let state = test_state_with_config(with_frontend_url(test_config(), addr));
        let key = Key::generate();

        let response = get_response(state.clone(), &key, "GET", "/api/healthz", None).await;
        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), 64)
            .await
            .unwrap();
        assert_eq!(body.as_ref(), b"ok");

        let response = get_response(state, &key, "GET", "/api/nope", None).await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        assert_eq!(requests.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn unreachable_frontends_surface_as_bad_gateways() {
        let dead = "127.0.0.1:1".parse::<SocketAddr>().unwrap();
        let state = test_state_with_config(with_frontend_url(test_config(), dead));
        let response = get_response(state, &Key::generate(), "GET", "/", None).await;

        assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
        assert_security_headers(&response);
    }

    #[tokio::test]
    async fn proxied_and_static_paths_are_not_rate_limited() {
        let (addr, _) = spawn_echo_server().await;
        let dir = static_test_dir("budget");
        write_static_asset(&dir, "present.js", b"present\n");
        let mut config = with_frontend_url(test_config(), addr);
        config.static_root = Some(dir);

        let key = Key::generate();
        let cookie = signed_in_cookie(&key, Uuid::new_v4());
        let router = build_router_with_session_key(test_state_with_config(config), key.clone());

        for count in 0..crate::rate_limit::PERMIT_LIMIT {
            let response = router
                .clone()
                .oneshot(login_request(&cookie))
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK, "request {count}");
        }
        let response = router
            .clone()
            .oneshot(login_request(&cookie))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);

        for path in ["/signedout", "/_app/immutable/chunks/present.js"] {
            let response = router
                .clone()
                .oneshot(
                    Request::builder()
                        .method("GET")
                        .uri(path)
                        .header(header::HOST, "127.0.0.1:5023")
                        .header(header::COOKIE, &cookie)
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK, "{path}");
        }
    }

    #[tokio::test]
    async fn signed_in_requests_over_the_per_user_budget_get_429_while_anonymous_ones_pass() {
        let key = Key::generate();
        let cookie = signed_in_cookie(&key, Uuid::new_v4());
        let router = build_router_with_session_key(test_state(), key.clone());

        for count in 0..crate::rate_limit::PERMIT_LIMIT {
            let response = router
                .clone()
                .oneshot(login_request(&cookie))
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK, "request {count}");
        }

        let response = router
            .clone()
            .oneshot(login_request(&cookie))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);

        // Anonymous requests take the NoLimiter partition: no cookie, no
        // budget, and an exhausted budget elsewhere must not touch them.
        let response = router
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/api/healthz")
                    .header(header::HOST, "127.0.0.1:5023")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn connecting_over_the_hub_cap_surfaces_as_429() {
        let state = test_state();
        let user_id = Uuid::new_v4();

        // The guards live inside the response bodies: bodies held open keep
        // their connections registered.
        let mut responses = Vec::new();
        for _ in 0..crate::live::MAX_CONNECTIONS_PER_USER {
            let response = crate::live::events_stream(
                axum::extract::State(state.clone()),
                crate::auth::CurrentUser(user_id),
            )
            .await
            .expect("connections under the cap should succeed");
            responses.push(response);
        }

        match crate::live::events_stream(
            axum::extract::State(state.clone()),
            crate::auth::CurrentUser(user_id),
        )
        .await
        {
            Err(WebshellError::TooManyRequests(_)) => {}
            other => panic!("the capped connection should surface a 429, got {other:?}"),
        }

        // Releasing the bodies runs the disconnect cleanup.
        drop(responses);
        assert!(!state.hub.has_connections());
    }

    #[tokio::test]
    async fn the_shutdown_watch_ends_the_stream_body() {
        let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(());
        let mut state = test_state();
        state.shutdown = shutdown_rx;
        let user_id = Uuid::new_v4();

        let response = crate::live::events_stream(
            axum::extract::State(state.clone()),
            crate::auth::CurrentUser(user_id),
        )
        .await
        .expect("an uncapped connect should succeed");

        // The C# linked ApplicationStopping: an open body must end when the
        // server stops, or axum's graceful shutdown would wait on it forever
        // (the hub channel never closes and no frame ever arrives).
        shutdown_tx.send(()).expect("the watch keeps its receiver");
        let mut body = response.into_body().into_data_stream();
        let done = tokio::time::timeout(std::time::Duration::from_secs(2), body.next()).await;

        assert!(
            matches!(done, Ok(None)),
            "the stream should end after the shutdown watch fires, got {done:?}"
        );
        // The ended body ran its disconnect cleanup.
        assert!(!state.hub.has_connections());
    }
}
