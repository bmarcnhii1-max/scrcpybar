use serde_json::{Map, Value};
use scrcpybar_parsers::PresenceTrack;

/// C# Truncate: at most `max` chars, last char becomes an ellipsis when cut.
pub fn truncate(value: &str, max: usize) -> String {
    if value.chars().count() <= max {
        return value.to_string();
    }
    let mut out: String = value.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

fn trim_space_dot(s: &str) -> &str {
    s.trim_matches(|c| c == ' ' || c == '·')
}

fn percent_encode_query(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

fn is_known_app(app: &str) -> bool {
    matches!(
        app,
        "YouTube Music"
            | "Spotify"
            | "Яндекс Музыка"
            | "VK"
            | "VK Музыка"
            | "SoundCloud"
            | "Apple Music"
            | "Deezer"
    )
}

/// Clickable track link for Discord (like Spotify native presence).
/// The companion exposes no media URI, so build the service search URL
/// from artist + title; unknown players fall back to a web search.
pub fn track_url(track: &PresenceTrack) -> String {
    let q_raw = format!("{} {}", track.artist.trim(), track.title.trim());
    let q = percent_encode_query(q_raw.trim());
    match track.app_name.trim() {
        "YouTube Music" => format!("https://music.youtube.com/search?q={q}"),
        "Spotify" => format!("https://open.spotify.com/search/{q}"),
        "Яндекс Музыка" => format!("https://music.yandex.ru/search?text={q}"),
        "VK" | "VK Музыка" => format!("https://vk.com/audio?q={q}"),
        "SoundCloud" => format!("https://soundcloud.com/search?q={q}"),
        "Apple Music" => format!("https://music.apple.com/us/search?term={q}"),
        "Deezer" => format!("https://www.deezer.com/search/{q}"),
        _ => format!("https://www.google.com/search?q={q}"),
    }
}

fn track_button_label(track: &PresenceTrack) -> String {
    let app = track.app_name.trim();
    if is_known_app(app) {
        truncate(&format!("Слушать в {app}"), 32)
    } else {
        "Открыть трек".to_string()
    }
}

/// C# BuildActivity: null for idle/disconnected/title-less tracks.
pub fn build_activity(track: &PresenceTrack) -> Option<Value> {
    if !track.connected || !track.has_track || track.title.trim().is_empty() {
        return None;
    }

    let details = truncate(track.title.trim(), 128);
    let artist_raw = if track.artist.trim().is_empty() {
        track.app_name.as_str()
    } else {
        track.artist.as_str()
    };

    let state: String = if track.is_playing {
        truncate(format!("▶ {artist_raw}").trim(), 128)
    } else {
        let dur_s = (track.duration_ms / 1000).max(0);
        let pos_s = (track.position_ms / 1000).clamp(0, dur_s);
        let raw = format!(
            "❚❚ {} / {} · {}",
            scrcpybar_parsers::format_min_sec(pos_s),
            scrcpybar_parsers::format_min_sec(dur_s),
            artist_raw
        );
        truncate(trim_space_dot(&raw), 128)
    };
    let state = if state.trim().is_empty() {
        if track.is_playing { "Playing" } else { "Paused" }.to_string()
    } else {
        state
    };

    let mut activity = Map::new();
    activity.insert("name".to_string(), Value::String("ScrcpyBar".to_string()));
    activity.insert("type".to_string(), Value::Number(2.into()));
    activity.insert("details".to_string(), Value::String(details));
    activity.insert("state".to_string(), Value::String(state));

    if track.is_playing && track.duration_ms > 0 && track.position_ms >= 0 {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        let elapsed = (track.position_ms / 1000).clamp(0, track.duration_ms / 1000);
        let start = now - elapsed;
        let end = start + (track.duration_ms / 1000).max(1);
        let mut ts = Map::new();
        ts.insert("start".to_string(), Value::Number(start.into()));
        ts.insert("end".to_string(), Value::Number(end.into()));
        activity.insert("timestamps".to_string(), Value::Object(ts));
    }
    // Paused: no timestamps key at all (Discord rejects explicit nulls).

    let large_text_raw = if track.album.trim().is_empty() {
        track.app_name.clone()
    } else {
        trim_space_dot(&format!("{} · {}", track.album, track.app_name)).to_string()
    };
    let mut assets = Map::new();
    let large_image = if track.cover_url.starts_with("https://") {
        track.cover_url.clone()
    } else {
        "logo".to_string()
    };
    assets.insert("large_image".to_string(), Value::String(large_image));
    assets.insert("large_text".to_string(), Value::String(truncate(&large_text_raw, 128)));
    assets.insert(
        "small_image".to_string(),
        Value::String(if track.is_playing { "play" } else { "pause" }.to_string()),
    );
    assets.insert(
        "small_text".to_string(),
        Value::String(if track.is_playing { "Playing" } else { "Paused" }.to_string()),
    );
    activity.insert("assets".to_string(), Value::Object(assets));
    // Clickable track: details/state links (like Spotify presence) + button.
    // NOTE: documented for gateway/Social SDK, but the desktop client's
    // local-RPC handler drops *_url/buttons entirely (the strings are absent
    // from all its native binaries, verified on client 1.0.9271: owner and
    // viewers alike never see them). Kept for forward compatibility if
    // Discord ever forwards them over local RPC.
    let url = track_url(track);
    activity.insert("details_url".to_string(), Value::String(url.clone()));
    activity.insert("state_url".to_string(), Value::String(url.clone()));
    let mut button = Map::new();
    button.insert("label".to_string(), Value::String(track_button_label(track)));
    button.insert("url".to_string(), Value::String(url));
    activity.insert("buttons".to_string(), Value::Array(vec![Value::Object(button)]));
    activity.insert("instance".to_string(), Value::Bool(false));

    Some(Value::Object(activity))
}

pub fn build_envelope(activity: Option<Value>, nonce: &str) -> Value {
    let mut args = Map::new();
    args.insert("pid".to_string(), Value::Number(std::process::id().into()));
    args.insert("activity".to_string(), activity.unwrap_or(Value::Null));
    let mut envelope = Map::new();
    envelope.insert("cmd".to_string(), Value::String("SET_ACTIVITY".to_string()));
    envelope.insert("args".to_string(), Value::Object(args));
    envelope.insert("nonce".to_string(), Value::String(nonce.to_string()));
    Value::Object(envelope)
}

pub fn new_nonce() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let t = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    let mut x = t ^ ((std::process::id() as u64) << 32) ^ n.wrapping_mul(0x9E3779B97F4A7C15);
    let mut bytes = [0u8; 16];
    for i in 0..2 {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        bytes[i * 8..(i + 1) * 8].copy_from_slice(&x.to_le_bytes());
    }
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}