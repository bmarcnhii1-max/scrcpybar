// ScrcpyBar front door (transition executable during the Rust port).
//
// Binds 127.0.0.1:FRONTDOOR_PORT (default 39283) and proxies every route to the
// frozen C# bridge on 127.0.0.1:39281 (SCRCpyBAR_UPSTREAM). Migrated units are
// registered as explicit routes in later tasks and take precedence over the
// fallback. At lift (Task 9) this binary binds 39281 directly and the proxy
// disappears. The browser guard layer mirrors Program.cs: Host allowlist,
// Origin/Sec-Fetch-Site rejection for /api/*.

use std::sync::Arc;
use axum::{
    body::{Body, Bytes},
    extract::{Request, State},
    http::{header::HeaderName, HeaderMap, StatusCode},
    middleware::{from_fn_with_state, Next},
    response::Response,
    routing::get,
    Router,
};

struct AppState {
    upstream: String,
    client: reqwest::Client,
}

fn is_hop_by_hop(name: &HeaderName) -> bool {
    matches!(
        name.as_str().to_ascii_lowercase().as_str(),
        "connection"
            | "keep-alive"
            | "proxy-authenticate"
            | "proxy-authorization"
            | "te"
            | "trailer"
            | "transfer-encoding"
            | "upgrade"
            | "host"
            | "content-length"
    )
}

fn is_allowed_host(host: &str) -> bool {
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    if host.parse::<std::net::IpAddr>().is_ok() {
        return true;
    }
    if let Ok(name) = std::env::var("COMPUTERNAME") {
        if host.eq_ignore_ascii_case(&name) {
            return true;
        }
    }
    false
}

async fn guard(State(_state): State<Arc<AppState>>, req: Request, next: Next) -> Response {
    let path = req.uri().path().to_owned();
    let host = req
        .headers()
        .get("host")
        .and_then(|v| v.to_str().ok())
        .map(|h| h.rsplit(':').next_back().unwrap_or(h).trim_matches(|c| c == '[' || c == ']').to_owned())
        .or_else(|| req.uri().host().map(|h| h.to_owned()))
        .unwrap_or_default();

    if !is_allowed_host(&host) {
        return json_error(StatusCode::BAD_REQUEST, "unrecognized host");
    }

    if path.starts_with("/api") {
        if let Some(origin) = req.headers().get("origin").and_then(|v| v.to_str().ok()) {
            if let Ok(uri) = origin.parse::<axum::http::Uri>() {
                if let Some(origin_host) = uri.host() {
                    if !origin_host.eq_ignore_ascii_case(&host) {
                        return json_error(StatusCode::FORBIDDEN, "cross-origin request rejected");
                    }
                }
            }
        }
        if let Some(site) = req.headers().get("sec-fetch-site").and_then(|v| v.to_str().ok()) {
            if site.eq_ignore_ascii_case("cross-site") {
                return json_error(StatusCode::FORBIDDEN, "cross-site request rejected");
            }
        }
    }

    next.run(req).await
}

fn json_error(status: StatusCode, message: &str) -> Response {
    let body = format!("{{\"ok\":false,\"error\":\"{message}\"}}");
    Response::builder()
        .status(status)
        .header("content-type", "application/json")
        .body(Body::from(body))
        .expect("valid response")
}

async fn proxy(State(state): State<Arc<AppState>>, req: Request) -> Response {
    let method = req.method().clone();
    let path_and_query = req
        .uri()
        .path_and_query()
        .map(|p| p.as_str().to_owned())
        .unwrap_or_else(|| "/".to_string());
    let url = format!("{}{path_and_query}", state.upstream.trim_end_matches('/'));

    let mut builder = state.client.request(method, &url);
    for (name, value) in req.headers().iter() {
        if !is_hop_by_bop(name) {
            builder = builder.header(name, value);
        }
    }

    let body: Bytes = match axum::body::to_bytes(req.into_body(), 16 * 1024 * 1024).await {
        Ok(bytes) => bytes,
        Err(_) => return json_error(StatusCode::BAD_REQUEST, "request body too large"),
    };
    let response = builder.body(body).send().await;

    match response {
        Ok(resp) => {
            let status = resp.status();
            let mut headers = HeaderMap::new();
            for (name, value) in resp.headers().iter() {
                if !is_hop_by_bop(name) {
                    headers.insert(name.clone(), value.clone());
                }
            }
            match resp.bytes().await {
                Ok(bytes) => {
                    let mut out = Response::builder().status(status).body(Body::from(bytes)).expect("valid response");
                    out.headers_mut().extend(headers);
                    out
                }
                Err(_) => json_error(StatusCode::BAD_GATEWAY, "upstream body unreadable"),
            }
        }
        Err(e) => {
            eprintln!("front-door proxy error for {url}: {e}");
            json_error(StatusCode::BAD_GATEWAY, "upstream unavailable")
        }
    }
}

fn is_hop_by_bop(name: &HeaderName) -> bool {
    is_hop_by_hop(name)
}

#[tokio::main]
async fn main() {
    let port: u16 = std::env::var("FRONTDOOR_PORT").ok().and_then(|v| v.parse().ok()).unwrap_or(39283);
    let upstream = std::env::var("SCRCPYBAR_UPSTREAM").unwrap_or_else(|_| "http://127.0.0.1:39281".to_string());

    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .connect_timeout(std::time::Duration::from_secs(5))
        .build()
        .expect("http client");

    let state = Arc::new(AppState { upstream: upstream.clone(), client });

    let app = Router::new()
        .route("/__frontdoor_health", get(|| async { "front-door" }))
        .fallback(proxy)
        .layer(from_fn_with_state(state.clone(), guard))
        .with_state(state);

    let addr = format!("127.0.0.1:{port}");
    let listener = tokio::net::TcpListener::bind(&addr).await.expect("bind front door");
    eprintln!("front-door listening on {addr}, upstream {upstream}");
    axum::serve(listener, app)
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await
        .expect("server");
}