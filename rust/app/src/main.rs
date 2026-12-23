// ScrcpyBar front door (transition executable during the Rust port).
//
// Binds 127.0.0.1:FRONTDOOR_PORT (default 39283) and proxies every route to the
// frozen C# bridge on 127.0.0.1:39281 (SCRCpyBAR_UPSTREAM). Migrated units are
// registered as explicit routes in later tasks and take precedence over the
// fallback. At lift (Task 9) this binary binds 39281 directly and the proxy
// disappears. The browser guard layer mirrors Program.cs: Host allowlist,
// Origin/Sec-Fetch-Site rejection for /api/*.

#![windows_subsystem = "windows"]

mod cover;
mod payloads;
mod setup;
mod tray;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use axum::{
    body::Body,
    extract::{Query, Request, State},
    http::StatusCode,
    middleware::{from_fn_with_state, Next},
    response::Response,
    routing::get,
    Router,
};

struct AppState {
    self_base: String,
    client: reqwest::Client,
    lyrics: scrcpybar_lyrics::LyricsService,
    discord: Arc<scrcpybar_discord::DiscordService>,
    translate: Arc<TranslateSettings>,
    #[allow(dead_code)]
    smtc: Arc<scrcpybar_smtc::SmtcHandle>,
    adb: Arc<scrcpybar_adb::AdbService>,
    lan_token: Option<String>,
    #[allow(dead_code)]
    lan_mode: bool,
}

async fn not_found_handler() -> StatusCode {
    StatusCode::NOT_FOUND
}

async fn dashboard_handler() -> Response {
    Response::builder()
        .header("content-type", "text/html; charset=utf-8")
        .body(Body::from(include_str!("../assets/dashboard.html")))
        .expect("valid response")
}

async fn manifest_handler() -> Response {
    axum::Json(serde_json::json!({
        "name": "Scrcpy Bar",
        "short_name": "ScrcpyBar",
        "start_url": "/",
        "display": "standalone",
        "background_color": "#0a0e14",
        "theme_color": "#16a34a",
        "icons": [
            {"src": "/icon-192.png", "sizes": "192x192", "type": "image/png"},
            {"src": "/icon-512.png", "sizes": "512x512", "type": "image/png"}
        ]
    }))
    .into_response()
}

fn render_icon(size: u32) -> Option<Vec<u8>> {
    static CACHE: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<u32, Vec<u8>>>> =
        std::sync::OnceLock::new();
    let cache = CACHE.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()));
    if let Some(v) = cache.lock().unwrap().get(&size) {
        return Some(v.clone());
    }
    let png = payloads::applogo_png()?;
    let img = image::load_from_memory(png).ok()?;
    let resized = img.resize(size, size, image::imageops::FilterType::CatmullRom);
    let mut buf: Vec<u8> = Vec::new();
    use image::ImageEncoder as _;
    let mut cursor = std::io::Cursor::new(&mut buf);
    image::codecs::png::PngEncoder::new(&mut cursor)
        .write_image(resized.to_rgba8().as_raw(), resized.width(), resized.height(), image::ExtendedColorType::Rgba8)
        .ok()?;
    cache.lock().unwrap().insert(size, buf.clone());
    Some(buf)
}

async fn icon192_handler() -> Response {
    match render_icon(192) {
        Some(b) => Response::builder().header("content-type", "image/png").body(Body::from(b)).expect("valid response"),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn icon512_handler() -> Response {
    match render_icon(512) {
        Some(b) => Response::builder().header("content-type", "image/png").body(Body::from(b)).expect("valid response"),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

fn load_or_create_lan_token(data_dir: &std::path::Path) -> String {
    if let Ok(env) = std::env::var("SCRCPYBAR_LAN_TOKEN") {
        let t = env.trim().to_string();
        if !t.is_empty() {
            return t;
        }
    }
    let path = data_dir.join("lan.token");
    if let Ok(text) = std::fs::read_to_string(&path) {
        let t = text.trim().to_string();
        if !t.is_empty() {
            return t;
        }
    }
    let mut buf = [0u8; 16];
    let generated = unsafe {
        windows::Win32::Security::Cryptography::BCryptGenRandom(
            None,
            &mut buf,
            windows::Win32::Security::Cryptography::BCRYPT_USE_SYSTEM_PREFERRED_RNG,
        )
        .is_ok()
    };
    let token = if generated {
        buf.iter().map(|b| format!("{b:02x}")).collect::<String>()
    } else {
        use sha2::{Digest, Sha256};
        let mut h = Sha256::new();
        let seed = format!(
            "{}{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        );
        h.update(seed.as_bytes());
        h.finalize()[..16].iter().map(|b| format!("{b:02x}")).collect()
    };
    let _ = std::fs::create_dir_all(data_dir);
    let _ = std::fs::write(&path, &token);
    token
}

async fn lan_guard(State(state): State<Arc<AppState>>, req: Request, next: Next) -> Response {
    let Some(token) = &state.lan_token else {
        return next.run(req).await;
    };
    let path = req.uri().path().to_owned();
    let is_shell = path == "/";
    let is_public_read = req.method() == axum::http::Method::GET
        && (path == "/manifest.webmanifest"
            || path == "/icon-192.png"
            || path == "/icon-512.png"
            || path == "/api/cover");
    let remote_loopback = req
        .extensions()
        .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
        .map(|ci| ci.0.ip().is_loopback())
        .unwrap_or(false);
    if remote_loopback || is_shell || is_public_read {
        return next.run(req).await;
    }
    let provided = req
        .headers()
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|a| {
            a.strip_prefix("Bearer ")
                .or_else(|| a.strip_prefix("bearer "))
        })
        .map(|s| s.trim().to_string())
        .or_else(|| {
            req.headers()
                .get("x-scrcpybar-token")
                .and_then(|v| v.to_str().ok())
                .map(|s| s.to_string())
        })
        .or_else(|| {
            req.uri()
                .query()
                .and_then(|q| q.split('&').find_map(|p| p.strip_prefix("token=")))
                .map(|s| s.to_string())
        });
    let matches = provided
        .map(|p| {
            use sha2::{Digest, Sha256};
            let mut a = Sha256::new();
            a.update(token.as_bytes());
            let mut b = Sha256::new();
            b.update(p.as_bytes());
            a.finalize() == b.finalize()
        })
        .unwrap_or(false);
    if matches {
        next.run(req).await
    } else {
        json_error(StatusCode::UNAUTHORIZED, "LAN token required")
    }
}

fn primary_lan_ip() -> Option<std::net::IpAddr> {
    let sock = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    sock.connect("8.8.8.8:80").ok()?;
    Some(sock.local_addr().ok()?.ip())
}

#[derive(serde::Deserialize)]
struct SeekQuery {
    seconds: Option<i64>,
}

#[derive(serde::Deserialize)]
struct SeekPositionQuery {
    #[serde(rename = "positionMs")]
    position_ms: i64,
    #[serde(rename = "durationMs")]
    duration_ms: i64,
}

#[derive(serde::Deserialize)]
struct VolumeQuery {
    level: Option<i64>,
}

#[derive(serde::Deserialize)]
struct LikeQuery {
    value: Option<bool>,
}

async fn track_handler(State(state): State<Arc<AppState>>) -> Response {
    axum::Json(state.adb.get_now_playing(false).await).into_response()
}

async fn delay_ms(ms: u64) {
    tokio::time::sleep(std::time::Duration::from_millis(ms)).await;
}

async fn track_refreshed(state: &AppState) -> Response {
    axum::Json(state.adb.get_now_playing(true).await).into_response()
}

async fn play_pause_handler(State(state): State<Arc<AppState>>) -> Response {
    state.adb.play_pause().await;
    delay_ms(350).await;
    track_refreshed(&state).await
}

async fn next_handler(State(state): State<Arc<AppState>>) -> Response {
    state.adb.next_track().await;
    delay_ms(250).await;
    track_refreshed(&state).await
}

async fn prev_handler(State(state): State<Arc<AppState>>) -> Response {
    state.adb.previous_track().await;
    delay_ms(250).await;
    track_refreshed(&state).await
}

async fn like_handler(State(state): State<Arc<AppState>>, Query(q): Query<LikeQuery>) -> Response {
    let want = match q.value {
        Some(v) => v,
        None => !state.adb.get_now_playing(false).await.is_liked.unwrap_or(false),
    };
    let applied = state.adb.like(want).await;
    delay_ms(350).await;
    let track = state.adb.get_now_playing(true).await;
    axum::Json(serde_json::json!({"ok": applied, "track": track})).into_response()
}

async fn seek_handler(State(state): State<Arc<AppState>>, Query(q): Query<SeekQuery>) -> Response {
    let delta = q.seconds.unwrap_or(5).clamp(-300, 300);
    state.adb.seek_relative(delta).await;
    delay_ms(250).await;
    track_refreshed(&state).await
}

async fn rewind_handler(State(state): State<Arc<AppState>>) -> Response {
    state.adb.seek_relative(-5).await;
    delay_ms(250).await;
    track_refreshed(&state).await
}

async fn fast_forward_handler(State(state): State<Arc<AppState>>) -> Response {
    state.adb.seek_relative(5).await;
    delay_ms(250).await;
    track_refreshed(&state).await
}

async fn seek_position_handler(State(state): State<Arc<AppState>>, Query(q): Query<SeekPositionQuery>) -> Response {
    if q.position_ms < 0 || q.duration_ms < 0 {
        return json_error(StatusCode::BAD_REQUEST, "positionMs/durationMs must be >= 0");
    }
    let mut position_ms = q.position_ms;
    if q.duration_ms > 0 {
        position_ms = position_ms.clamp(0, q.duration_ms);
    }
    let applied = state.adb.seek_to_position(position_ms, q.duration_ms).await;
    delay_ms(250).await;
    let track = state.adb.get_now_playing(true).await;
    axum::Json(serde_json::json!({"ok": applied, "track": track})).into_response()
}

async fn vol_up_handler(State(state): State<Arc<AppState>>) -> Response {
    state.adb.volume_up().await;
    delay_ms(100).await;
    track_refreshed(&state).await
}

async fn vol_down_handler(State(state): State<Arc<AppState>>) -> Response {
    state.adb.volume_down().await;
    delay_ms(100).await;
    track_refreshed(&state).await
}

async fn volume_handler(State(state): State<Arc<AppState>>, Query(q): Query<VolumeQuery>) -> Response {
    if let Some(level) = q.level {
        if !(0..=15).contains(&level) {
            return json_error(StatusCode::BAD_REQUEST, "level must be 0..15");
        }
        state.adb.set_volume(level).await;
        delay_ms(100).await;
    }
    track_refreshed(&state).await
}

async fn cover_handler(State(state): State<Arc<AppState>>) -> Response {
    let track = state.adb.get_now_playing(false).await;
    if !track.has_track || track.album_art_path.trim().is_empty() {
        return StatusCode::NOT_FOUND.into_response();
    }
    match tokio::fs::read(&track.album_art_path).await {
        Ok(bytes) => {
            let ct = if track.album_art_path.to_lowercase().ends_with(".png") {
                "image/png"
            } else {
                "image/jpeg"
            };
            Response::builder()
                .header("content-type", ct)
                .body(Body::from(bytes))
                .expect("valid response")
        }
        Err(_) => StatusCode::NOT_FOUND.into_response(),
    }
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
    let t = state.adb.get_now_playing(false).await;
    let mut track = PresenceTrack {
        connected: t.connected,
        has_track: t.has_track,
        title: t.title,
        artist: t.artist,
        album: t.album,
        is_playing: t.is_playing,
        app_name: t.app_name,
        duration_ms: t.duration_ms,
        position_ms: t.position_ms,
        cover_url: String::new(),
    };
    if state.discord.enabled() && track.connected && track.has_track && !track.title.trim().is_empty() {
        if let Some(url) = cover::resolve_cover(&track.title, &track.artist, &t.artwork_uri).await {
            track.cover_url = url;
        }
    }
    track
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

pub struct TranslateSettings {
    enabled: AtomicBool,
    path: std::path::PathBuf,
}

impl TranslateSettings {
    pub fn load(data_dir: &std::path::Path) -> Self {
        let path = data_dir.join("settings.json");
        let enabled = std::fs::read_to_string(&path)
            .ok()
            .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
            .and_then(|v| v.get("translateLyrics").and_then(|x| x.as_bool()))
            .unwrap_or(true);
        TranslateSettings {
            enabled: AtomicBool::new(enabled),
            path,
        }
    }

    pub fn enabled(&self) -> bool {
        self.enabled.load(Ordering::SeqCst)
    }

    pub fn set_enabled(&self, on: bool) {
        self.enabled.store(on, Ordering::SeqCst);
        if let Some(parent) = self.path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let body = serde_json::json!({ "translateLyrics": on }).to_string();
        let tmp = self.path.with_extension("json.tmp");
        if std::fs::write(&tmp, body).is_ok() {
            let _ = std::fs::rename(&tmp, &self.path);
        }
    }
}

#[derive(serde::Deserialize)]
struct SettingsQuery {
    translate: Option<bool>,
}

async fn settings_get(State(state): State<Arc<AppState>>) -> Response {
    axum::Json(serde_json::json!({ "translateLyrics": state.translate.enabled() })).into_response()
}

async fn settings_post(State(state): State<Arc<AppState>>, Query(q): Query<SettingsQuery>) -> Response {
    if let Some(v) = q.translate {
        state.translate.set_enabled(v);
    }
    settings_get(State(state)).await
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
    // Translation is optional: when disabled (tray/dashboard), ignore lang.
    let effective_lang = if state.translate.enabled() { q.lang.as_deref() } else { None };
    match state
        .lyrics
        .get(&title, &artist, duration_ms, force, effective_lang, &tokio_util::sync::CancellationToken::new())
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
    let track = state.adb.get_now_playing(false).await;
    if track.has_track && !track.title.trim().is_empty() {
        Some((track.title, track.artist, track.duration_ms))
    } else {
        None
    }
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



fn ensure_silence(data_dir: &std::path::Path) -> std::path::PathBuf {
    let target = data_dir.join("silence.wav");
    if !target.exists() {
        if let Some(parent) = target.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::write(&target, payloads::silence_wav());
    }
    target
}

async fn fetch_smtc_track(state: &AppState) -> scrcpybar_smtc::SmtcTrack {
    let t = state.adb.get_now_playing(false).await;
    scrcpybar_smtc::SmtcTrack {
        connected: t.connected,
        title: t.title,
        artist: t.artist,
        album: t.album,
        album_artist: t.app_name,
        thumbnail_path: if t.album_art_path.trim().is_empty() {
            None
        } else {
            Some(std::path::PathBuf::from(t.album_art_path))
        },
        is_playing: t.is_playing,
        duration_ms: t.duration_ms,
        position_ms: t.position_ms,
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
        let base = state.self_base.clone();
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

fn build_runtime() -> tokio::runtime::Runtime {
    // Debug async state machines for the adb/lyrics call chains are stack-hungry;
    // default 2 MiB worker stacks overflow. Release builds shrink this a lot,
    // but keep headroom in dev too.
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_stack_size(16 * 1024 * 1024)
        .build()
        .expect("tokio runtime")
}

fn current_data_dir() -> std::path::PathBuf {
    if let Ok(v) = std::env::var("SCRCPYBAR_DATA_DIR") {
        if !v.trim().is_empty() {
            return std::path::PathBuf::from(v);
        }
    }
    std::env::var("LOCALAPPDATA")
        .map(|a| std::path::PathBuf::from(a).join("ScrcpyBar"))
        .unwrap_or_else(|_| std::env::temp_dir().join("ScrcpyBar"))
}

fn current_exe_dir() -> std::path::PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .unwrap_or_default()
}

fn acquire_single_instance(console_mode: bool) -> Option<windows::Win32::Foundation::HANDLE> {
    use windows::Win32::System::Threading::{CreateMutexW, OpenMutexW, SYNCHRONIZATION_ACCESS_RIGHTS};
    unsafe {
        let name_w: Vec<u16> = "ScrcpyBar.Bridge.SingleInstance".encode_utf16().chain(std::iter::once(0)).collect();
        if OpenMutexW(SYNCHRONIZATION_ACCESS_RIGHTS(0x0010_0000), false, windows::core::PCWSTR(name_w.as_ptr())).is_ok() {
            if console_mode {
                println!("ScrcpyBar Bridge already running — check the tray icon.");
            } else {
                use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONINFORMATION};
                let _ = MessageBoxW(
                    None,
                    windows::core::w!("ScrcpyBar Bridge уже запущен — значок в трее рядом с часами."),
                    windows::core::w!("ScrcpyBar"),
                    MB_ICONINFORMATION,
                );
            }
            return None;
        }
        CreateMutexW(None, true, windows::core::PCWSTR(name_w.as_ptr())).ok()
    }
}

fn ensure_console() {
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_WRITE, OPEN_EXISTING,
    };
    use windows::Win32::System::Console::{
        AllocConsole, AttachConsole, SetStdHandle, STD_ERROR_HANDLE, STD_OUTPUT_HANDLE,
    };
    unsafe {
        if AttachConsole(u32::MAX).is_err() {
            let _ = AllocConsole();
        }
        // GENERIC_WRITE as raw access mask (0x40000000), the signature takes u32.
        if let Ok(out) = CreateFileW(windows::core::w!("CONOUT$"), 0x4000_0000, FILE_SHARE_WRITE, None, OPEN_EXISTING, FILE_ATTRIBUTE_NORMAL, None) {
            let _ = SetStdHandle(STD_OUTPUT_HANDLE, out);
        }
        if let Ok(err) = CreateFileW(windows::core::w!("CONERR$"), 0x4000_0000, FILE_SHARE_WRITE, None, OPEN_EXISTING, FILE_ATTRIBUTE_NORMAL, None) {
            let _ = SetStdHandle(STD_ERROR_HANDLE, err);
        }
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let has = |flag: &str| args.iter().any(|a| a == flag);
    let console_mode = has("--console");
    let setup_mode = if has("--setup-status") {
        Some(crate::setup::SetupMode::StatusOnly)
    } else if has("--setup-widget") {
        Some(crate::setup::SetupMode::WidgetOnly)
    } else if has("--setup-companion") {
        Some(crate::setup::SetupMode::CompanionOnly)
    } else if has("--setup") {
        Some(crate::setup::SetupMode::Interactive)
    } else {
        None
    };

    if let Some(mode) = setup_mode {
        ensure_console();
        let data_dir = current_data_dir();
        let adb = Arc::new(scrcpybar_adb::AdbService::new(data_dir.clone(), current_exe_dir()));
        let code = build_runtime().block_on(crate::setup::run_setup(mode, data_dir, adb));
        std::process::exit(code);
    }

    let _instance = acquire_single_instance(console_mode);
    if _instance.is_none() {
        return;
    }

    if console_mode {
        ensure_console();
        let rt = build_runtime();
        rt.block_on(async_main(
            tokio_util::sync::CancellationToken::new(),
            None,
        ));
        return;
    }

    let rt = build_runtime();
    let cancel = tokio_util::sync::CancellationToken::new();
    let (discord_tx, discord_rx) = std::sync::mpsc::channel();
    let handle = rt.handle().clone();
    let cancel_spawn = cancel.clone();
    handle.spawn(async move {
        async_main(cancel_spawn, Some(discord_tx)).await;
    });
    let (discord, translate) = discord_rx.recv().unwrap_or_else(|_| {
        (
            Arc::new(scrcpybar_discord::DiscordService::new(
                String::new(),
                false,
                current_data_dir(),
            )),
            Arc::new(TranslateSettings::load(&current_data_dir())),
        )
    });
    tray::run_tray(Arc::new(tray::TrayShared { discord, translate, cancel }));
    std::process::exit(0);
}

async fn async_main(
    cancel: tokio_util::sync::CancellationToken,
    discord_out: Option<std::sync::mpsc::Sender<(Arc<scrcpybar_discord::DiscordService>, Arc<TranslateSettings>)>>,
) {
    let _ = tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .try_init();
    let lan_mode = std::env::args().any(|a| a == "--lan");
    let port: u16 = std::env::var("FRONTDOOR_PORT").ok().and_then(|v| v.parse().ok()).unwrap_or(39281);

    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .connect_timeout(std::time::Duration::from_secs(5))
        .build()
        .expect("http client");

    let data_dir = current_data_dir();
    let lyrics = scrcpybar_lyrics::LyricsService::new(data_dir.clone(), payloads::bundled_lyrics());
    let (cfg_id, cfg_enabled) = read_appsettings();
    let discord = Arc::new(scrcpybar_discord::DiscordService::new(
        scrcpybar_discord::resolve_client_id(cfg_id.as_deref(), &data_dir),
        scrcpybar_discord::resolve_enabled(cfg_enabled, &data_dir),
        data_dir.clone(),
    ));
    let translate = Arc::new(TranslateSettings::load(&data_dir));
    let silence_path = ensure_silence(&data_dir);
    let smtc_handle = scrcpybar_smtc::SmtcHandle::start(silence_path);
    let smtc_events_std = smtc_handle.take_event_receiver();
    let smtc_handle = Arc::new(smtc_handle);
    let adb = Arc::new(scrcpybar_adb::AdbService::new(data_dir.clone(), current_exe_dir()));
    let lan_token = if lan_mode {
        Some(load_or_create_lan_token(&data_dir))
    } else {
        None
    };
    let state = Arc::new(AppState {
        self_base: format!("http://127.0.0.1:{port}"),
        client,
        lyrics,
        discord,
        translate: translate.clone(),
        smtc: smtc_handle.clone(),
        adb,
        lan_token,
        lan_mode,
    });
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
    if let Some(tx) = &discord_out {
        let _ = tx.send((state.discord.clone(), state.translate.clone()));
    }
    if state.discord.configured() {
        let discord = state.discord.clone();
        let cancel2 = cancel.clone();
        tokio::spawn(async move {
            discord.run(track_rx, cancel2).await;
        });
    }

    let app = Router::new()
        .route("/", get(dashboard_handler))
        .route("/manifest.webmanifest", get(manifest_handler))
        .route("/icon-192.png", get(icon192_handler))
        .route("/icon-512.png", get(icon512_handler))
        .route("/api/lyrics", get(lyrics_handler))
        .route("/api/discord", get(discord_get).post(discord_post))
        .route("/api/settings", get(settings_get).post(settings_post))
        .route("/api/track", get(track_handler))
        .route("/api/play-pause", axum::routing::post(play_pause_handler))
        .route("/api/next", axum::routing::post(next_handler))
        .route("/api/prev", axum::routing::post(prev_handler))
        .route("/api/like", axum::routing::post(like_handler))
        .route("/api/seek", axum::routing::post(seek_handler))
        .route("/api/rewind", axum::routing::post(rewind_handler))
        .route("/api/fast-forward", axum::routing::post(fast_forward_handler))
        .route("/api/seek-position", axum::routing::post(seek_position_handler))
        .route("/api/volume", axum::routing::post(volume_handler))
        .route("/api/vol-up", axum::routing::post(vol_up_handler))
        .route("/api/vol-down", axum::routing::post(vol_down_handler))
        .route("/api/cover", get(cover_handler))
        .fallback(not_found_handler);
    let app = if lan_mode {
        app.layer(from_fn_with_state(state.clone(), lan_guard))
    } else {
        app
    };
    let lan_token_log = state.lan_token.clone();
    let app = app
        .layer(from_fn_with_state(state.clone(), guard))
        .with_state(state);

    let bind_ip = if lan_mode { "0.0.0.0" } else { "127.0.0.1" };
    let addr = format!("{bind_ip}:{port}");
    if lan_mode {
        if let Some(token) = &lan_token_log {
            let hint: String = token.chars().take(6).collect();
            tracing::info!(
                "LAN mode: token {hint}… (full value in {})",
                data_dir.join("lan.token").display()
            );
            if let Some(ip) = primary_lan_ip() {
                tracing::info!("  http://{ip}:{port}/ (append ?token=... from lan.token)");
            }
        }
    }
    let listener = tokio::net::TcpListener::bind(&addr).await.expect("bind bridge");
    tracing::info!("ScrcpyBar bridge listening on {addr}");
    axum::serve(listener, app.into_make_service_with_connect_info::<std::net::SocketAddr>())
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await
        .expect("server");
}
