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
    extract::{Query, Request, State},
    http::{header::HeaderName, HeaderMap, StatusCode},
    middleware::{from_fn_with_state, Next},
    response::Response,
    routing::get,
    Router,
};

struct AppState {
    upstream: String,
    client: reqwest::Client,
    lyrics: scrcpybar_lyrics::LyricsService,
    discord: Arc<scrcpybar_discord::DiscordService>,
    #[allow(dead_code)]
    smtc: Arc<scrcpybar_smtc::SmtcHandle>,
}

#[derive(serde::Deserialize)]
struct DiscordPostQuery {
    enabled: Option<bool>,
}

async fn discord_get(State(state): State<Arc<AppState>>) -> Response {
    axum::Json(serde_json::json!({
        "configured": state.discord.configured(),
        "enabled": state.discord.enabled(),
        "connected": state.discord.connected(),
        "clientId": state.discord.client_id(),
    }))
    .into_response()
}

async fn discord_post(State(state): State<Arc<AppState>>, Query(q): Query<DiscordPostQuery>) -> Response {
    if !state.discord.configured() {
        return json_error(StatusCode::BAD_REQUEST, "Discord client ID is not configured");
    }
    let next = q.enabled.unwrap_or(!state.discord.enabled());
    state.discord.set_enabled(next);
    axum::Json(serde_json::json!({"ok": true, "enabled": state.discord.enabled()})).into_response()
}

async fn presence_pump(state: Arc<AppState>, tx: tokio::sync::watch::Sender<Option<scrcpybar_discord::PresenceTrack>>) {
    loop {
        let track = fetch_presence_track(&state).await;
        let _ = tx.send(Some(track));
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
    }
}

async fn fetch_presence_track(state: &AppState) -> scrcpybar_discord::PresenceTrack {
    use scrcpybar_discord::PresenceTrack;
    let url = format!("{}/api/track", state.upstream.trim_end_matches('/'));
    let value: Option<serde_json::Value> = async {
        let resp = state.client.get(&url).send().await.ok()?;
        if !resp.status().is_success() {
            return None;
        }
        resp.json().await.ok()
    }
    .await;
    match value {
        Some(v) => PresenceTrack {
            connected: v.get("connected").and_then(|x| x.as_bool()).unwrap_or(false),
            has_track: v.get("hasTrack").and_then(|x| x.as_bool()).unwrap_or(false),
            title: v.get("title").and_then(|x| x.as_str()).unwrap_or("").to_string(),
            artist: v.get("artist").and_then(|x| x.as_str()).unwrap_or("").to_string(),
            album: v.get("album").and_then(|x| x.as_str()).unwrap_or("").to_string(),
            is_playing: v.get("isPlaying").and_then(|x| x.as_bool()).unwrap_or(false),
            app_name: v.get("appName").and_then(|x| x.as_str()).unwrap_or("").to_string(),
            duration_ms: v.get("durationMs").and_then(|x| x.as_i64()).unwrap_or(0),
            position_ms: v.get("positionMs").and_then(|x| x.as_i64()).unwrap_or(0),
        },
        None => PresenceTrack::default(),
    }
}

fn read_appsettings() -> (Option<String>, Option<bool>) {
    let mut candidates: Vec<std::path::PathBuf> = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join("appsettings.json"));
        }
    }
    candidates.push(std::path::PathBuf::from("appsettings.json"));
    for p in candidates {
        if let Ok(text) = std::fs::read_to_string(&p) {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) {
                let id = v
                    .get("Discord")
                    .and_then(|d| d.get("ClientId"))
                    .and_then(|x| x.as_str())
                    .map(|s| s.to_string());
                let en = v
                    .get("Discord")
                    .and_then(|d| d.get("Enabled"))
                    .and_then(|x| x.as_bool());
                return (id, en);
            }
        }
    }
    (None, None)
}

#[derive(serde::Deserialize)]
struct LyricsQuery {
    #[allow(dead_code)]
    t: Option<String>,
    refresh: Option<String>,
    title: Option<String>,
    artist: Option<String>,
    #[serde(rename = "durationMs")]
    duration_ms: Option<i64>,
    lang: Option<String>,
}

async fn lyrics_handler(State(state): State<Arc<AppState>>, Query(q): Query<LyricsQuery>) -> Response {
    let (title, artist, duration_ms) = if let Some(t) = &q.title {
        if !t.trim().is_empty() {
            (t.clone(), q.artist.clone().unwrap_or_default(), q.duration_ms.unwrap_or(0))
        } else {
            match fetch_upstream_track(&state).await {
                Some(v) => v,
                None => return lyrics_no_track(),
            }
        }
    } else {
        match fetch_upstream_track(&state).await {
            Some(v) => v,
            None => return lyrics_no_track(),
        }
    };

    let force = q.refresh.as_deref() == Some("true");
    match state
        .lyrics
        .get(&title, &artist, duration_ms, force, q.lang.as_deref(), &tokio_util::sync::CancellationToken::new())
        .await
    {
        Ok(result) => {
            let lines_text = result
                .lines
                .iter()
                .map(|l| format!("{}\t{}", l.time_ms, l.text))
                .collect::<Vec<_>>()
                .join("\n");
            let body = serde_json::json!({
                "ok": result.found,
                "instrumental": result.instrumental,
                "synced": !result.lines.is_empty(),
                "plain": result.plain,
                "source": result.source,
                "version": result.version,
                "linesText": lines_text,
                "lines": result.lines.iter().map(|l| serde_json::json!({
                    "timeMs": l.time_ms,
                    "text": l.text,
                    "words": l.words.iter().map(|w| serde_json::json!({"t": w.time_ms, "e": w.end_ms, "text": w.text})).collect::<Vec<_>>()
                })).collect::<Vec<_>>()
            });
            axum::Json(body).into_response()
        }
        Err(_) => json_error(StatusCode::INTERNAL_SERVER_ERROR, "lyrics lookup cancelled"),
    }
}

fn lyrics_no_track() -> Response {
    axum::Json(serde_json::json!({"ok": false, "reason": "no track", "lines": []})).into_response()
}

async fn fetch_upstream_track(state: &AppState) -> Option<(String, String, i64)> {
    let url = format!("{}/api/track", state.upstream.trim_end_matches('/'));
    let resp = state.client.get(&url).send().await.ok()?;
    let value: serde_json::Value = resp.json().await.ok()?;
    if value.get("hasTrack").and_then(|v| v.as_bool()).unwrap_or(false) {
        let title = value.get("title").and_then(|v| v.as_str()).unwrap_or("").to_string();
        if title.trim().is_empty() {
            return None;
        }
        let artist = value.get("artist").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let duration = value.get("durationMs").and_then(|v| v.as_i64()).unwrap_or(0);
        return Some((title, artist, duration));
    }
    None
}

use axum::response::IntoResponse as _;

async fn warmup_loop(state: Arc<AppState>) {
    let mut last_key = String::new();
    loop {
        tokio::time::sleep(std::time::Duration::from_secs(10)).await;
        let Some((title, artist, duration_ms)) = fetch_upstream_track(&state).await else {
            last_key.clear();
            continue;
        };
        let key = format!("{title}|{artist}");
        if key == last_key {
            continue;
        }
        last_key = key.clone();
        let ct = tokio_util::sync::CancellationToken::new();
        if let Ok(result) = state.lyrics.get(&title, &artist, duration_ms, false, None, &ct).await {
            if !result.found && result.source == "unavailable" {
                // Bounded retry: max 3, 2 minutes apart, same track only (C# parity).
                for _attempt in 0..3 {
                    tokio::time::sleep(std::time::Duration::from_secs(120)).await;
                    let Some((t2, a2, d2)) = fetch_upstream_track(&state).await else { break };
                    if format!("{t2}|{a2}") != key {
                        break;
                    }
                    match state.lyrics.get(&t2, &a2, d2, true, None, &ct).await {
                        Ok(r) if r.found || r.source != "unavailable" => break,
                        Ok(_) => continue,
                        Err(_) => break,
                    }
                }
            }
        }
    }
}

const SILENCE_BYTES: &[u8] = include_bytes!("../../../ScrcpyBar.Bridge/silence.wav");

fn ensure_silence(data_dir: &std::path::Path) -> std::path::PathBuf {
    let target = data_dir.join("silence.wav");
    if !target.exists() {
        if let Some(parent) = target.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::write(&target, SILENCE_BYTES);
    }
    target
}

async fn fetch_smtc_track(state: &AppState) -> scrcpybar_smtc::SmtcTrack {
    let url = format!("{}/api/track", state.upstream.trim_end_matches('/'));
    let value: Option<serde_json::Value> = async {
        let resp = state.client.get(&url).send().await.ok()?;
        if !resp.status().is_success() {
            return None;
        }
        resp.json().await.ok()
    }
    .await;
    match value {
        Some(v) => {
            let art = v.get("albumArtPath").and_then(|x| x.as_str()).unwrap_or("");
            scrcpybar_smtc::SmtcTrack {
                connected: v.get("connected").and_then(|x| x.as_bool()).unwrap_or(false),
                title: v.get("title").and_then(|x| x.as_str()).unwrap_or("").to_string(),
                artist: v.get("artist").and_then(|x| x.as_str()).unwrap_or("").to_string(),
                album: v.get("album").and_then(|x| x.as_str()).unwrap_or("").to_string(),
                album_artist: v.get("appName").and_then(|x| x.as_str()).unwrap_or("").to_string(),
                thumbnail_path: if art.is_empty() { None } else { Some(std::path::PathBuf::from(art)) },
                is_playing: v.get("isPlaying").and_then(|x| x.as_bool()).unwrap_or(false),
                duration_ms: v.get("durationMs").and_then(|x| x.as_i64()).unwrap_or(0),
                position_ms: v.get("positionMs").and_then(|x| x.as_i64()).unwrap_or(0),
            }
        }
        None => scrcpybar_smtc::SmtcTrack::default(),
    }
}

async fn smtc_sync_loop(state: Arc<AppState>, handle: Arc<scrcpybar_smtc::SmtcHandle>, last_duration: Arc<std::sync::Mutex<i64>>) {
    loop {
        let track = fetch_smtc_track(&state).await;
        *last_duration.lock().unwrap() = track.duration_ms;
        handle.update(track);
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    }
}

async fn smtc_event_loop(
    state: Arc<AppState>,
    mut rx: tokio::sync::mpsc::UnboundedReceiver<scrcpybar_smtc::SmtcEvent>,
    last_duration: Arc<std::sync::Mutex<i64>>,
) {
    while let Some(ev) = rx.recv().await {
        let base = state.upstream.trim_end_matches('/').to_string();
        let post = |path: String| {
            let client = state.client.clone();
            async move {
                let _ = client.post(path).send().await;
            }
        };
        match ev {
            scrcpybar_smtc::SmtcEvent::Button(0) | scrcpybar_smtc::SmtcEvent::Button(1) => {
                post(format!("{base}/api/play-pause")).await;
            }
            scrcpybar_smtc::SmtcEvent::Button(3) => {
                post(format!("{base}/api/next")).await;
            }
            scrcpybar_smtc::SmtcEvent::Button(4) => {
                post(format!("{base}/api/prev")).await;
            }
            scrcpybar_smtc::SmtcEvent::Seek(pos_ms) => {
                let dur = *last_duration.lock().unwrap();
                if dur > 0 {
                    post(format!("{base}/api/seek-position?positionMs={pos_ms}&durationMs={dur}")).await;
                }
            }
            scrcpybar_smtc::SmtcEvent::Button(_) => {}
        }
    }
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

    let data_dir = std::env::var("SCRCPYBAR_DATA_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|_| {
            std::env::var("LOCALAPPDATA")
                .map(|a| std::path::PathBuf::from(a).join("ScrcpyBar"))
                .unwrap_or_else(|_| std::env::temp_dir().join("ScrcpyBar"))
        });
    let lyrics = scrcpybar_lyrics::LyricsService::new(data_dir.clone(), Vec::new());
    let (cfg_id, cfg_enabled) = read_appsettings();
    let discord = Arc::new(scrcpybar_discord::DiscordService::new(
        scrcpybar_discord::resolve_client_id(cfg_id.as_deref(), &data_dir),
        scrcpybar_discord::resolve_enabled(cfg_enabled, &data_dir),
        data_dir.clone(),
    ));
    let silence_path = ensure_silence(&data_dir);
    let smtc_handle = scrcpybar_smtc::SmtcHandle::start(silence_path);
    let smtc_events_std = smtc_handle.take_event_receiver();
    let smtc_handle = Arc::new(smtc_handle);
    let state = Arc::new(AppState { upstream: upstream.clone(), client, lyrics, discord, smtc: smtc_handle.clone() });
    let last_duration = Arc::new(std::sync::Mutex::new(0i64));
    tokio::spawn(smtc_sync_loop(state.clone(), smtc_handle, last_duration.clone()));
    if let Some(std_rx) = smtc_events_std {
        let (tokio_tx, tokio_rx) = tokio::sync::mpsc::unbounded_channel::<scrcpybar_smtc::SmtcEvent>();
        std::thread::spawn(move || {
            while let Ok(ev) = std_rx.recv() {
                if tokio_tx.send(ev).is_err() {
                    break;
                }
            }
        });
        tokio::spawn(smtc_event_loop(state.clone(), tokio_rx, last_duration));
    }
    tokio::spawn(warmup_loop(state.clone()));
    let (track_tx, track_rx) = tokio::sync::watch::channel(None);
    tokio::spawn(presence_pump(state.clone(), track_tx));
    if state.discord.configured() {
        let discord = state.discord.clone();
        tokio::spawn(async move {
            discord
                .run(track_rx, tokio_util::sync::CancellationToken::new())
                .await;
        });
    }

    let app = Router::new()
        .route("/__frontdoor_health", get(|| async { "front-door" }))
        .route("/api/lyrics", get(lyrics_handler))
        .route("/api/discord", get(discord_get).post(discord_post))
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