# Axum front door — research findings (ScrcpyBar.Bridge → Rust)

Date: 2026-12-07. Method: Context7 (`/tokio-rs/axum`, `/websites/rs_tokio_tokio`, `/seanmonstar/reqwest`) first, then primary docs.rs / crate-repo pages (URLs cited inline per claim). Versions observed on crates.io at research time: axum 0.8.9, tokio 1.54.1, reqwest 0.13.5, tokio-util 0.7.20 (`https://crates.io/api/v1/crates/axum`, `.../tokio`, `.../reqwest`, `.../tokio-util`). C# behaviour below is read from `ScrcpyBar.Bridge/Program.cs` (frozen reference, ADR-011 in `rust/DECISIONS.md`).

## 0. What the C# front door must replicate (from Program.cs)

Route inventory (all paths exact; ASP.NET minimal-API):

| Route | Shape |
|---|---|
| `GET /` | Inline HTML dashboard, `text/html; charset=utf-8` (`GetHtmlDashboard()`) |
| `GET /manifest.webmanifest` | JSON `{name,short_name,start_url,display,background_color,theme_color,icons[{src,sizes,type}]}` |
| `GET /icon-192.png`, `GET /icon-512.png` | Lazily rendered/resized PNG from embedded `applogo.png`, cached in a locked `Dictionary<int,byte[]>`, `image/png`, 404 if render fails |
| `GET /api/track` | `TrackInfo` JSON |
| `GET /api/cover` | Album-art file stream, `image/png` or `image/jpeg` by extension, empty 404 if none/missing |
| `GET /api/lyrics?refresh&title&artist&durationMs&lang` | `{ok,instrumental,synced,plain,source,version,linesText,lines[{timeMs,text,words[{t,e,text}]}]}`; `{ok:false,reason:"no track",lines:[]}` when no track |
| `GET /api/discord` | `{configured,enabled,connected,clientId}` |
| `POST /api/discord?enabled` | `{ok:false,error:"Discord client ID is not configured"}` 400, else `{ok:true,enabled}` |
| `POST /api/play-pause|next|prev|rewind|fast-forward|vol-up|vol-down` | No body; returns full `TrackInfo` after 100–350 ms settle delay |
| `POST /api/like?value` | `{ok:applied,track}` |
| `POST /api/seek?seconds` (clamped −300..300, default 5) | `TrackInfo` |
| `POST /api/seek-position?positionMs&durationMs` | 400 `{ok:false,error:"positionMs/durationMs must be >= 0"}` on negatives, else `{ok:applied,track}` |
| `POST /api/volume?level` (0..15) | 400 `{ok:false,error:"level must be 0..15"}`, else `TrackInfo` |

Two consequences for the proxy design: (1) all current POST clients send **query parameters, not bodies** (dashboard JS in Program.cs: `fetch('/api/volume?level='+…)`, `fetch('/api/seek-position?positionMs=…&durationMs=…')`, token also via `?token=`), so the proxy must preserve the raw query string byte-for-byte; (2) bodies are small JSON, except `/api/cover` images (≤ ~10 MB) — buffering is acceptable (see §1).

Global middleware order in C# (both always relevant): first the Host allowlist + Origin/Sec-Fetch-Site guard, then (LAN mode only) the bearer-token guard. Deliberately no CORS. Bind: `http://127.0.0.1:39281` by default, `http://0.0.0.0:39281` with `--lan` (Program.cs `UseUrls`). Single-instance mutex before serving.

## 1. Reverse proxy: catch-all fallback + buffered reqwest hop

**Recommended pattern.** Register migrated routes explicitly, register the proxy as the router **fallback**, and put the security middleware as a `Router::layer` applied *after* the fallback is registered:

```rust
let mut router = Router::new()
    .route("/", get(dashboard))
    .route("/api/track", get(track))            // migrated routes, as they land
    .route("/manifest.webmanifest", get(manifest))
    .route("/icon-192.png", get(icon192))
    .route("/icon-512.png", get(icon512));
if let Some(_upstream) = upstream {             // front-door mode only; absent at lift
    router = router.fallback(proxy);
}
let app = router
    .layer(middleware::from_fn_with_state(state.clone(), guard))
    .with_state(state);
```

Axum docs: `Router::fallback` "is only called when no route path matches" and a router with only a fallback accepts all paths/methods (`https://github.com/tokio-rs/axum/blob/main/axum/src/docs/routing/fallback.md`, via Context7). `Router::layer` wraps both the path router **and any user-registered fallback** — only the built-in default 404 is left unwrapped (`https://github.com/tokio-rs/axum/blob/main/axum/src/routing/mod.rs`, via Context7). That is exactly the parity property we need: in ASP.NET `app.Use(...)` runs before routing and covers even unmatched paths; with the proxy as user fallback, migrated + proxied routes all pass the guard. Post-lift, if no fallback is registered, guard-on-404 parity is lost for unmatched paths only — accept, or register an explicit 404 fallback at lift.

**Proxy handler (buffered).** One `Request` extractor avoids extractor-ordering pitfalls; destructure manually:

```rust
const MAX_BODY: usize = 16 * 1024 * 1024;
const HOP_BY_HOP: [&str; 10] = ["host","content-length","connection","keep-alive",
    "proxy-connection","te","trailer","transfer-encoding","upgrade","proxy-authorization"];

async fn proxy(State(s): State<AppState>, req: Request) -> Response {
    let (parts, body) = req.into_parts();
    let pq = parts.uri.path_and_query().map(|p| p.as_str()).unwrap_or("/");
    let url = format!("{}{}", s.upstream_base, pq);          // http://127.0.0.1:39281 + raw path?query
    let bytes = match axum::body::to_bytes(body, MAX_BODY).await {
        Ok(b) => b, Err(_) => return err_json(StatusCode::PAYLOAD_TOO_LARGE, "request body too large"),
    };
    let mut rb = s.client.request(parts.method, url);
    for (k, v) in parts.headers.iter() {
        if !HOP_BY_HOP.contains(&k.as_str()) { rb = rb.header(k, v); }
    }
    if !bytes.is_empty() { rb = rb.body(bytes); }
    match rb.send().await {
        Ok(resp) => {
            let status = resp.status();
            let mut headers = resp.headers().clone();
            let buf = resp.bytes().await.unwrap_or_default();
            let mut b = Response::builder().status(status);
            for (k, v) in headers.iter() {
                if !HOP_BY_HOP.contains(&k.as_str()) { b = b.header(k, v); }
            }
            b.body(Body::from(buf)).unwrap_or_else(|_| err_json(StatusCode::INTERNAL_SERVER_ERROR, "proxy response"))
        }
        Err(_) => err_json(StatusCode::BAD_GATEWAY, "upstream unavailable"),
    }
}
```

Why each piece (primary sources):

- `axum::body::to_bytes(body, limit)` "Converts Body into Bytes and limits the maximum size"; limit breaches surface as `LengthLimitError` (`https://docs.rs/axum/latest/axum/body/fn.to_bytes.html`).
- `Client::request(method, url)` "Starts building a Request with the given Method and Url. Returns a RequestBuilder for setting headers and body" (`https://docs.rs/reqwest/latest/reqwest/struct.Client.html`); `RequestBuilder::body` accepts `Bytes` (`https://github.com/seanmonstar/reqwest`, via Context7).
- `Response::bytes()` buffers the full body; `Response::status()` / `Response::headers()` expose status and header map (`https://docs.rs/reqwest/latest/reqwest/struct.Response.html`).
- `Body::from(Bytes)`, `Body::from(&'static [u8])`, `Body::from(Vec<u8>)` all exist (`https://docs.rs/axum/latest/axum/body/struct.Body.html`).
- `Uri::path_and_query()` returns the raw `PathAndQuery` (`https://docs.rs/axum/latest/axum/extract/struct.OriginalUri.html`, methods section) — concatenating it preserves percent-encoding and repeated keys exactly. Do **not** decode/re-encode via `serde_urlencoded`/`Query<HashMap>`: that rewrites `+`/`%20`/ordering and breaks golden parity. `OriginalUri` is only needed under `nest()` (same page: "Uri … will have the prefix stripped if used in a nested service"); at the root fallback plain `Uri` is the original.
- **Header gotchas.** Strip `host` (reqwest sets `Host` from the upstream URL — forwarding the client's would send `…:39283` upstream; C#'s allowlist accepts any IP literal so it would *pass*, but it is wrong and breaks at lift), `content-length` (reqwest recomputes it from the `Bytes` body; forwarding it is only safe while bodies are byte-identical), and the hop-by-hop set (`connection`, `keep-alive`, `proxy-connection`, `te`, `trailer`, `transfer-encoding`, `upgrade`) on both directions. Do **not** strip `authorization` / `x-scrcpybar-token` — upstream C# re-validates them (harmlessly, see Risk 1) and golden replay compares behaviour. Do not add/trust `X-Forwarded-For`: C# ignores it (uses `Connection.RemoteIpAddress`), and trusting it in Rust would create a spoofable loopback exemption.
- **Client configuration for fidelity:** build one client reused via `AppState` (reqwest docs: "The Client holds a connection pool internally … it is advised that you create one and reuse it. You do not have to wrap the Client in Rc or Arc … it already uses an Arc internally", `https://docs.rs/reqwest/latest/reqwest/struct.Client.html`). Configure:
  - `.redirect(reqwest::redirect::Policy::none())` — default policy "follows redirects up to a maximum of 10" (`https://docs.rs/reqwest/latest/reqwest/struct.ClientBuilder.html`); a proxy must return 3xx untouched.
  - `.no_proxy()` — the method exists on `ClientBuilder` (method list, same URL); `system-proxy` is in reqwest 0.13's default features (crates.io API above), and an `HTTP_PROXY` env var must never hijack the loopback upstream hop.
  - `.connect_timeout(...)` only, initially **no total `.timeout()`**: `connect_timeout` bounds only the connect phase and "requires a tokio runtime with a tokio timer enabled" (`https://docs.rs/reqwest/latest/reqwest/struct.ClientBuilder.html`). `/api/lyrics` in C# can legitimately take seconds (external lookups); a short total timeout would 502 golden-replayable requests. Revisit with measured timings.
  - `default-features = false` for the proxy client (plain HTTP, no TLS/decompression): reqwest's `content_length()` doc warns the decoded length differs when "the response is gzipped and automatically decoded" (`https://docs.rs/reqwest/latest/reqwest/struct.Response.html`) — auto-decompression would silently break `content-encoding`/`content-length` passthrough. Use a **separate** reqwest client with TLS later for lyrics' external HTTPS calls. (In 0.13, `default-tls` maps to rustls — crates.io API above.)

**Buffered vs streaming — decision: buffered for the front door.** Reqwest streaming exists (`Response::bytes_stream()`, feature `stream`, yields `Result<Bytes>` chunks — `https://github.com/seanmonstar/reqwest`, via Context7) and axum can re-stream it (`Body::from_stream`, `https://docs.rs/axum/latest/axum/body/struct.Body.html`), but that adds `futures-util` stream plumbing and loses exact `Content-Length` (must strip it and chunk). Given small JSON bodies and one local client, buffering ≤16 MB is simpler, fails before response headers are sent, and makes golden comparison byte-exact. Revisit streaming only for proxied `/api/cover` if profiling demands it — note `/api/cover` is proxied unchanged during transition, so its cost is identical either way.

**Upstream-down behaviour** is transitional-only (not in the C# golden set): return `502 {"ok":false,"error":"upstream unavailable"}` and log at error level; never leak the reqwest error text (may contain URLs) to the client.

## 2. Shared state, background workers, graceful shutdown

```rust
#[derive(Clone)]
struct AppState {
    client: reqwest::Client,          // Arc inside reqwest; clone is cheap (§1)
    upstream_base: Option<String>,    // "http://127.0.0.1:39281" in front-door mode
    lan_mode: bool,
    lan_token: Arc<String>,           // "" = fail-closed, mirrors C# LoadOrCreateLanToken error path
    cancel: CancellationToken,        // tokio_util::sync
    workers: Arc<Mutex<Vec<JoinHandle<()>>>>,
    // migrated services land here as Arc<AdbService> etc. (one owner of the adb wave, ADR-008)
}
```

- `Router<S>` requires `S: Clone + Send + Sync + 'static`, and only `Router<()>` (post-`with_state`) can be passed to `serve` (`https://docs.rs/axum/latest/axum/struct.Router.html`). So: single `#[derive(Clone)] AppState` (fields themselves `Arc`/`Clone`-cheap), handlers take `State<AppState>`, `.with_state(state)` once at the end.
- Background workers (C# `AddHostedService`: DiscordRpc, SmtcSync, LyricsWarmup) become `tokio::spawn` tasks at startup, each given a **child** `CancellationToken`: `CancellationToken::cancelled()` resolves when cancellation is requested, `cancel()` "will wake up all tasks which are waiting for cancellation", and `child_token()` cancels with the parent but not vice-versa (`https://docs.rs/tokio-util/latest/tokio_util/sync/struct.CancellationToken.html`). Workers should `tokio::select!` between their poll sleep/work and `token.cancelled()`, exactly as in that page's example. Keep `JoinHandle`s so main can await them after shutdown with a bounded `tokio::time::timeout`.
- Graceful shutdown: bind a `tokio::net::TcpListener`, serve with `.with_graceful_shutdown(shutdown_signal())` where the signal future selects on `tokio::signal::ctrl_c()`; on Windows SIGTERM doesn't exist, so the axum example's `#[cfg(not(unix))]` pending future is the pattern (`https://github.com/tokio-rs/axum/blob/main/examples/graceful-shutdown/src/main.rs`, via Context7; API also at `https://docs.rs/axum/latest/axum/fn.serve.html`). Sequence: ctrl-c → `cancel.cancel()` (workers stop) → serve drains in-flight requests → await worker handles with timeout → as last resort `Runtime::shutdown_timeout(duration)` "waiting for at most duration for all spawned work to stop" (`https://docs.rs/tokio/latest/tokio/runtime/struct.Runtime.html`, via Context7).
- **Remote address for the token guard** comes from `ConnectInfo<SocketAddr>`, which "requires you to use `Router::into_make_service_with_connect_info` … otherwise it will fail at runtime" (`https://docs.rs/axum/latest/axum/extract/struct.ConnectInfo.html`). So the serve call is `axum::serve(listener, app.into_make_service_with_connect_info::<SocketAddr>())`. In middleware, read it fail-closed from extensions: `req.extensions().get::<ConnectInfo<SocketAddr>>()`; missing ⇒ treat as non-loopback (mirrors C#'s null-remote fail-closed comment). Loopback test: `addr.ip().is_loopback()` (covers `127.0.0.0/8` and `::1`).
- **Windows console-close caveat:** `tokio::signal::ctrl_c()` "Completes when a 'ctrl-c' notification is sent" and is "a portable API" for both platforms (`https://docs.rs/tokio/latest/tokio/signal/fn.ctrl_c.html`) — but closing a console window / logoff is `CTRL_CLOSE_EVENT`, not ctrl-c, and tokio does not surface it. The tray-exit path must therefore trigger the same cancel explicitly (tray menu / window-destroy handler), and the console-close case needs a spike (e.g. `windows` crate `SetConsoleCtrlHandler`) during Task 2/8. Do not assume ctrl_c covers it.

## 3. Embedded dashboard, manifest, icons

- Dashboard: `static DASHBOARD: &str = include_str!("dashboard.html");` — `include_str!` yields a `&'static str` with file contents at compile time (`https://doc.rust-lang.org/std/macro.include_str.html`). Extract the C# raw string literal into `dashboard.html` **verbatim** (golden replay diffs the body). Handler: return the static str with an explicit content type to match C#'s `text/html; charset=utf-8` exactly:
  `([(header::CONTENT_TYPE, "text/html; charset=utf-8")], DASHBOARD)` — `Body: From<&'static str>` exists (`https://docs.rs/axum/latest/axum/body/struct.Body.html`). (`axum::response::Html` also works and sets `text/html`, `https://docs.rs/axum/latest/axum/response/struct.Html.html`, but verify header bytes against the golden set before preferring it.)
- Manifest: a `#[derive(Serialize)]` struct (or `serde_json::json!`) with the C# field set/order, returned as `Json(...)` — `Json` as a response "will automatically set Content-Type: application/json" (`https://docs.rs/axum/latest/axum/struct.Json.html`). Field order is free per ADR-004.
- Icons: C# renders lazily and caches. Rust equivalent without GDI: embed `applogo.png` once (`include_bytes!`, `&'static [u8]`) and resize lazily into `std::sync::OnceLock<Vec<u8>>` per size (render errors ⇒ 404, mirroring `IconOr404`), or pre-render 192/512 at build time. Handler returns `(image/png, &'static [u8])` (`Body: From<&'static [u8]>`, docs above). PNG byte-equality with GDI's bicubic resize is **not** required — golden criteria are routes/statuses/JSON shapes (ADR-004); note the decoded pixels should match, bytes will differ.

## 4. Middleware parity (Host allowlist, Origin/Sec-Fetch-Site, LAN token)

One `from_fn_with_state` middleware reproducing both C# `app.Use` blocks in order, short-circuiting with `(StatusCode, Json(json!({"ok":false,"error":…})))` (tuple `IntoResponse` is the documented error-shape pattern, `https://github.com/tokio-rs/axum/blob/main/examples/error-handling/src/main.rs`, via Context7). `from_fn_with_state(state, f)` bundles state into the layer so the middleware can take `State<AppState>` (`https://github.com/tokio-rs/axum/blob/main/axum/src/middleware/from_fn.rs`, via Context7). Reject-early idiom — return before `next.run(req)` — is the documented auth pattern (`https://github.com/tokio-rs/axum/blob/main/axum/src/docs/middleware.md`, via Context7).

Semantics to replicate exactly (Program.cs):

1. **Host allowlist (all requests, 400 `unrecognized host`):** allowed iff host is `localhost` (case-insensitive), parses as an IP literal (`std::net::IpAddr::from_str` on the port-stripped, bracket-stripped host — `Uri::host()` already strips both), or equals this machine's name (`COMPUTERNAME` env / `GetComputerNameW` via `windows` crate later; C# checks both `Environment.MachineName` and `Dns.GetHostName()`). Empty/missing Host ⇒ reject (fail closed).
2. **Origin check (`/api*` only, 403 `cross-origin request rejected`):** if `Origin` parses as an absolute URI whose host ≠ request host (case-insensitive) ⇒ reject. `Sec-Fetch-Site: cross-site` (case-insensitive) on `/api*` ⇒ 403 `cross-site request rejected`. Native clients send neither header — pass.
3. **LAN token (only when `lan_mode`, 401 `LAN token required`):** pass if remote is loopback, or path is exactly `/`, or (`GET` and path ∈ {`/manifest.webmanifest`, `/icon-192.png`, `/icon-512.png`, `/api/cover`}). Else token = `Authorization: Bearer …` (case-insensitive prefix, trimmed) else `X-ScrcpyBar-Token` header else `?token=` query (percent-decode the value; generated tokens are hex so this is belt-and-braces). Compare **constant-time** against the stored token (add the `subtle` crate for `ConstantTimeEq`; `==` on secrets is the known footgun — C# uses `CryptographicOperations.FixedTimeEquals`). Empty stored token ⇒ nothing matches (fail closed), mirroring `TokenMatches` returning false on empty expected.

Use `Router::layer`, **not** `route_layer`, for the guard: `route_layer` applies only to already-registered matched routes and unmatched paths still 404 without it (`https://github.com/tokio-rs/axum/blob/main/axum/src/docs/routing/route_layer.md`, via Context7), which would exempt the proxy fallback — precisely the path that must be guarded (Risk 1). The tower-http `ValidateRequestHeaderLayer::bearer` (same page) is insufficient alone: no loopback/exempt-path logic and no `X-ScrcpyBar-Token`/`?token=` fallbacks.

## 5. Binding, ports, versions

Bind resolution (one function, used in both modes):

```rust
let ip: IpAddr = if lan_mode { "0.0.0.0".parse().unwrap() } else { "127.0.0.1".parse().unwrap() };
let port: u16 = if front_door { 39283 } else { 39281 };   // lift = front_door:false, upstream:None
let listener = TcpListener::bind((ip, port)).await?;        // propagate error; never unwrap in prod
```

`axum::serve(listener, …)` accepts a tokio `TcpListener` directly (`https://docs.rs/axum/latest/axum/fn.serve.html`). During transition Rust is loopback-only on 39283 unless `--lan` (then `0.0.0.0:39283` — decision needed at Task 2: LAN testing of the front door presumably requires this, with §4 guarding it). At lift the same binary binds 39281 and the fallback/proxy registration disappears. Bind failure (port taken / second instance) must exit non-zero after logging — plus keep C#'s single-instance mutex equivalent before bind (outside axum scope, `windows` crate namespace mutex).

**Pin axum 0.8.x (observed latest 0.8.9), not 0.7.** The 0.8.0 breaking list that matters here (`https://raw.githubusercontent.com/tokio-rs/axum/main/axum/CHANGELOG.md`): path syntax `/:single`+`/*many` → `/{single}`+`/{*many}` (old syntax **panics**); handlers/services now require `Sync`; `Host` extractor moved to `axum-extra` (irrelevant — §4 reads headers manually); `serve` generic over listener/IO; content-length no longer set before middleware. 0.8.9 also raised MSRV to 1.80 (same changelog). State API (`with_state`, `State<>`, `from_fn_with_state`) is materially the same shape as 0.7, so 0.7-era code mostly ports except paths. Recommended `Cargo.toml` (commit `Cargo.lock`):

```toml
axum = { version = "0.8.9" }                                   # default features include json/query/tokio/http1 (crates.io API)
tokio = { version = "1", features = ["macros","rt-multi-thread","net","signal","sync","time","io-util"] }
# add "fs"/"process" when adb/file work lands; tokio docs advise `full` for apps but explicit features document intent
# (https://docs.rs/tokio/latest/tokio/index.html)
reqwest = { version = "0.13", default-features = false }       # proxy client: plain HTTP only, §1
tokio-util = "0.7"                                             # CancellationToken
serde = { version = "1", features = ["derive"] }
serde_json = "1"
tower = { version = "0.5", features = ["util"] }               # ServiceExt::oneshot in tests, §6
http-body-util = "0.2"                                         # BodyExt::collect in tests
```

Note axum 0.8.9's `tokio` feature itself enables `tokio/net`, `tokio/rt`, `tokio/macros` (crates.io API features) — still declare tokio explicitly; feature unification is not a plan.

## 6. Testing: oneshot units + bound-port golden replay

Both, with different jobs:

- **Unit (oneshot):** `Router` implements `tower::Service<Request<Body>>`, so tests call `app.oneshot(Request::get("/").body(Body::empty()).unwrap()).await` and collect with `BodyExt::collect` — no server needed (`https://github.com/tokio-rs/axum/blob/main/examples/testing/src/main.rs`, via Context7). Use for: migrated handlers, §4 guard matrix (host/origin/token cases are pure functions of headers+extensions), manifest/icon shapes. Caveat: `ConnectInfo` must be faked with the `MockConnectInfo` layer in oneshot tests (same example) — oneshot therefore **cannot** verify real loopback detection.
- **Golden replay (bound port, primary gate):** spawn on `127.0.0.1:0` (ephemeral), read `listener.local_addr()`, `tokio::spawn(axum::serve(...))`, then drive it with a real reqwest client — the axum testing example's "real deal" variant does exactly this with a hyper client (`https://github.com/tokio-rs/axum/blob/main/examples/testing/src/main.rs`, via Context7). The golden harness (ADR-001/009: external HTTP only, real phone) runs the same request choreography against (a) C# on 39281 (record) and (b) Rust front door on 39283 and later Rust on 39281 (replay), diffing status + headers (minus `date`) + body. Only the bound-port mode exercises: real `ConnectInfo` loopback logic, HTTP/1.1 Host parsing, query/body framing through the proxy hop, and 39281/39283 bind behaviour. Additionally, proxy fidelity can be tested phone-free against a stub upstream (a tiny second axum app echoing method/path/query/headers/body) before Task 5+ waves need the real phone.

## Top 3 risks

1. **LAN-token bypass through the loopback proxy hop (security, blocking).** C# sees the reqwest upstream connection as loopback and skips its token check. If the Rust front door binds `0.0.0.0:39283` (LAN mode) and the §4 guard does not cover proxied routes, *any* LAN host can drive the phone unauthenticated — worse than today's C# (which checks the true remote IP). Mitigation: single `Router::layer` guard applied after fallback registration (§1/§4), fail-closed `ConnectInfo` handling, and a golden case asserting 401 for a non-loopback tokenless `/api/track` against 39283.
2. **ConnectInfo plumbing silently breaks the loopback exemption.** Plain `axum::serve(listener, app)` compiles fine but `ConnectInfo` fails at runtime (§2); a guard coded as "missing ⇒ loopback" (the convenient default) converts that into an auth bypass, while "missing ⇒ reject" converts it into total LAN lockout. Oneshot tests mask both (hence `MockConnectInfo`). Mitigation: `into_make_service_with_connect_info::<SocketAddr>()` from day one + one bound-port test asserting a real loopback request passes tokenless and a mocked non-loopback one does not.
3. **Proxy framing/header fidelity drift.** Forwarding `host`/`content-length`/`connection`, following redirects (reqwest default: 10), auto-decompressing gzip, or re-encoding the query each break golden parity subtly (wrong `Host` upstream, hung keep-alive, mangled `?token=`/repeated params) rather than loudly. Mitigation: §1 denylist + `Policy::none()` + `default-features=false` + raw `path_and_query` passthrough, verified by the stub-upstream echo test before phone-dependent waves.

Secondary: Windows console-close (`CTRL_CLOSE_EVENT`) is not covered by `tokio::signal::ctrl_c` (§2) — tray exit must cancel workers explicitly; spike the console handler in Task 2/8. Icon PNG bytes will differ from GDI (§3) — confirm golden criteria exclude icon byte-equality.
