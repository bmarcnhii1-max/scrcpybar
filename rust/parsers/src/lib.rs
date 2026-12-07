//! Pure parsing functions ported from ScrcpyBar.Bridge (LyricsService,
//! AdbService, DiscordRpcService). No I/O: every function is total and
//! fixture-parity tested against the C# original (tests/parity.rs).
//!
//! Glossary names mirror the C# originals; see rust/GLOSSARY.md.

pub mod lyrics;
pub mod presence;
pub mod session;

pub use lyrics::{
    build_key, candidate_marker_penalty, clean, clean_names, extract_markers,
    name_similarity_raw, normalize, parse_inline_word_stamps, parse_lrc, parse_ttml,
    query_marker_penalty, LyricLine, LyricWord,
};
pub use presence::{format_min_sec, presence_key, PresenceTrack};
pub use session::{
    friendly_app_name, parse_album_art_bounds, parse_duration_from_seekbar, parse_media_session,
    TrackFacts,
};