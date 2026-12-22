#[derive(Debug, Clone, PartialEq)]
pub struct PresenceTrack {
    pub connected: bool,
    pub has_track: bool,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub is_playing: bool,
    pub app_name: String,
    pub duration_ms: i64,
    pub position_ms: i64,
    /// Public https image URL used as Discord large_image; empty = app logo asset.
    pub cover_url: String,
}

/// Discord resend-cache key. Bool interpolates C#-style: "True"/"False".
/// Buckets: duration 15s, position 5s (seek/track change forces resend).
impl Default for PresenceTrack {
    fn default() -> Self {
        PresenceTrack {
            connected: false,
            has_track: false,
            title: String::new(),
            artist: String::new(),
            album: String::new(),
            is_playing: false,
            app_name: String::new(),
            duration_ms: 0,
            position_ms: 0,
            cover_url: String::new(),
        }
    }
}

pub fn presence_key(track: &PresenceTrack) -> String {
    if !track.connected || !track.has_track {
        return "idle".to_string();
    }
    let base = format!(
        "{}|{}|{}|{}|{}|{}",
        track.title,
        track.artist,
        track.album,
        if track.is_playing { "True" } else { "False" },
        track.duration_ms / 15000,
        track.position_ms / 5000
    );
    if track.cover_url.is_empty() {
        base
    } else {
        format!("{base}|{}", track.cover_url)
    }
}

pub fn format_min_sec(total_seconds: i64) -> String {
    let total = total_seconds.max(0);
    format!("{}:{:02}", total / 60, total % 60)
}