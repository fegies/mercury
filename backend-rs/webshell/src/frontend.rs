use std::future::Future;
use std::net::SocketAddr;
use std::path::Path;
use std::pin::Pin;
use std::sync::LazyLock;
use std::time::Instant;

use axum::Router;
use axum::body::Body;
use axum::extract::Request;
use axum::http::header::{
    CACHE_CONTROL, CONNECTION, CONTENT_LENGTH, HOST, PROXY_AUTHENTICATE, PROXY_AUTHORIZATION,
    REFERRER_POLICY, TE, TRAILER, TRANSFER_ENCODING, UPGRADE, X_CONTENT_TYPE_OPTIONS,
    X_FRAME_OPTIONS,
};
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use tower_http::services::fs::ServeDir;

// The TLS terminator owns the forwarded headers; nginx set them via
// proxy_set_header. They overwrite any incoming values. X-Forwarded-For
// is passed through untouched and dropped when absent — never appended.
static X_FORWARDED_PROTO: LazyLock<HeaderName> =
    LazyLock::new(|| HeaderName::from_static("x-forwarded-proto"));
static X_FORWARDED_HOST: LazyLock<HeaderName> =
    LazyLock::new(|| HeaderName::from_static("x-forwarded-host"));

// Baseline headers stamped on every response, mirroring the nginx
// `add_header ... always` semantics they replace (including 404s). They
// overwrite any value set by inner handlers.
pub async fn request_logging(request: Request, next: Next) -> Response {
    let method = request.method().clone();
    let uri = request.uri().clone();
    let started = Instant::now();
    let response = next.run(request).await;
    tracing::debug!(
        method = %method,
        uri = %uri,
        status = response.status().as_u16(),
        latency_ms = started.elapsed().as_millis() as u64,
        "incoming http request"
    );
    response
}

// Baseline headers stamped on every response, mirroring the nginx
// `add_header ... always` semantics they replace (including 404s). They
// overwrite any value set by inner handlers.
pub async fn security_headers(request: Request, next: Next) -> Response {
    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    headers.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    headers.insert(
        REFERRER_POLICY,
        HeaderValue::from_static("strict-origin-when-cross-origin"),
    );
    headers.insert(X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    response
}

pub fn static_service(root: &Path) -> Router {
    // SvelteKit emits sibling .gz/.br files next to every asset; ServeDir
    // negotiates both (nginx only served gzip_static) and adds the Vary
    // header itself. Wrapped in a fallback router because nest_service
    // cannot take a bare service nested at "/". The mounted-at prefix is
    // part of the client build layout, not something to strip: axum's
    // nest_service rewrites the request URI below the mount point, so the
    // ServeDir base must already include _app/immutable to keep resolving
    // assets like entry/start.<hash>.js against the build root.
    let serve_dir = ServeDir::new(root.join("_app/immutable"))
        .precompressed_gzip()
        .precompressed_br();
    Router::new()
        .fallback_service(serve_dir)
        .layer(middleware::from_fn(immutable_cache_control))
}

// nginx add_header default semantics: only success statuses get the header,
// so a 404 for a missing asset stays cacheable-header-free.
async fn immutable_cache_control(request: Request, next: Next) -> Response {
    let response = next.run(request).await;
    let status = response.status();
    if status.is_success() || status.is_redirection() {
        let (mut parts, body) = response.into_parts();
        parts.headers.insert(
            CACHE_CONTROL,
            HeaderValue::from_static("public, max-age=31536000, immutable"),
        );
        Response::from_parts(parts, body)
    } else {
        response
    }
}

pub fn proxy_fallback(
    addr: SocketAddr,
    public_url: Option<String>,
) -> impl Clone + Fn(Request) -> Pin<Box<dyn Future<Output = Response> + Send>> {
    // Dedicated client: the proxy must hand 30x responses to the browser
    // unfollowed, independent of any future tuning of the shared client.
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("frontend proxy client should build");
    move |request| {
        let client = client.clone();
        Box::pin(proxy(client, addr, public_url.clone(), request))
    }
}

async fn proxy(
    client: reqwest::Client,
    addr: SocketAddr,
    public_url: Option<String>,
    request: Request,
) -> Response {
    let (parts, body) = request.into_parts();
    let path_and_query = parts
        .uri
        .path_and_query()
        .map(|path_and_query| path_and_query.as_str().to_owned())
        .unwrap_or_else(|| "/".to_owned());
    let headers = forwarded_request_headers(&parts.headers, public_url.as_deref());
    let body = reqwest::Body::wrap_stream(body.into_data_stream());

    let upstream = match client
        .request(parts.method, format!("http://{addr}{path_and_query}"))
        .headers(headers)
        .body(body)
        .send()
        .await
    {
        Ok(upstream) => upstream,
        // nginx Bad Gateway parity.
        Err(_) => return StatusCode::BAD_GATEWAY.into_response(),
    };
    to_response(upstream).await
}

fn forwarded_request_headers(original: &HeaderMap, public_url: Option<&str>) -> HeaderMap {
    let connection_named = connection_named_headers(original);
    let mut forwarded = HeaderMap::new();
    for (name, value) in original.iter() {
        if is_hop_by_hop(name, &connection_named) || name == HOST || name == CONTENT_LENGTH {
            continue;
        }
        forwarded.append(name, value.clone());
    }

    // The TLS terminator owns the forwarded headers: proto defaults to
    // http (the webshell always speaks plain HTTP), host mirrors the
    // request Host; x-forwarded-for is passed through untouched and
    // dropped when absent — never appended. A configured public URL pins
    // proto and host for the SSR origin instead.
    let public_origin = public_url.and_then(|url| url.split_once("://"));
    let proto = match public_origin {
        Some((scheme, _)) => {
            HeaderValue::from_str(scheme).expect("validated public URL scheme is header-safe")
        }
        None => original
            .get(&*X_FORWARDED_PROTO)
            .cloned()
            .unwrap_or_else(|| HeaderValue::from_static("http")),
    };
    forwarded.insert(&*X_FORWARDED_PROTO, proto);
    let host = match public_origin {
        Some((_, host)) => {
            Some(HeaderValue::from_str(host).expect("validated public URL host is header-safe"))
        }
        None => original.get(HOST).cloned(),
    };
    if let Some(host) = host {
        forwarded.insert(&*X_FORWARDED_HOST, host);
    }
    forwarded
}

async fn to_response(upstream: reqwest::Response) -> Response {
    let mut response = Response::builder().status(upstream.status());
    let headers = response.headers_mut().expect("fresh builder has headers");
    let connection_named = connection_named_headers(upstream.headers());
    for (name, value) in upstream.headers().iter() {
        // transfer-encoding stays dropped so hyper chunks streamed bodies;
        // content-length is copied verbatim when present.
        if is_hop_by_hop(name, &connection_named) {
            continue;
        }
        headers.append(name, value.clone());
    }
    let body = Body::from_stream(upstream.bytes_stream());
    response.body(body).expect("proxied response should build")
}

fn connection_named_headers(headers: &HeaderMap) -> Vec<HeaderName> {
    headers
        .get(CONNECTION)
        .and_then(|value| value.to_str().ok())
        .map(|value| {
            value
                .split(',')
                .map(str::trim)
                .filter_map(|name| HeaderName::from_bytes(name.as_bytes()).ok())
                .collect()
        })
        .unwrap_or_default()
}

fn is_hop_by_hop(name: &HeaderName, connection_named: &[HeaderName]) -> bool {
    connection_named.contains(name) || HOP_BY_HOP.contains(name)
}

static HOP_BY_HOP: LazyLock<[HeaderName; 8]> = LazyLock::new(|| {
    [
        CONNECTION,
        HeaderName::from_static("keep-alive"),
        PROXY_AUTHENTICATE,
        PROXY_AUTHORIZATION,
        TE,
        TRAILER,
        TRANSFER_ENCODING,
        UPGRADE,
    ]
});
