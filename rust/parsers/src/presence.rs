#[derive(Debug, Clone, PartialEq)]
pub struct PresenceTrack {
    pub connected: bool,
    pub has_track: bool,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub is_playing: bool,
    pub duration_ms: i64,
    pub position_ms: i64,
}

/// Discord resend-cache key. Bool interpolates C#-style: "True"/"False".
/// Buckets: duration 15s, position 5s (seek/track change forces resend).
pub fn presence_key(track: &PresenceTrack) -> String {
    if !track.connected || !track.has_track {
        return "idle".to_string();
    }
    format!(
        "{}|{}|{}|{}|{}|{}",
        track.title,
        track.artist,
        track.album,
        if track.is_playing { "True" } else { "False" },
        track.duration_ms / 15000,
        track.position_ms / 5000
    )
}

pub fn format_min_sec(total_seconds: i64) -> String {
    let total = total_seconds.max(0);
    format!("{}:{:02}", total / 60, total % 60)
}