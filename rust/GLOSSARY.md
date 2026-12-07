# ScrcpyBar Rust Port — GLOSSARY

Original term -> meaning -> Rust name (filled as units land).

- TrackInfo (C# record) -> phone track snapshot served by /api/track -> Track (app core types; snake_case field names)
- Companion -> Android app com.scrcpybar.companion serving HTTP on 127.0.0.1:38080 -> companion module (adb unit)
- Forwarded (companionForwarded) -> adb forward 39282->38080 currently healthy -> forwarded: AtomicBool (adb unit)
- PresenceKey -> Discord resend key: title|artist|album|playing|duration/15s|position/5s buckets -> presence_key(track) -> String (parsers)
- Backoff (ProviderBackoff) -> per-provider pause-until + strikes for lyrics providers -> ProviderBackoff (lyrics unit)
- GoldenSet -> recorded HTTP cases in rust/app-cases/http -> app-cases
- FrontDoor -> Rust axum entry owning flags/env, proxying unmigrated routes -> app crate main
- Lift -> removal of C# fallback; Rust binds 39281 directly -> app lift
- Owner (phone) -> the one process polling adb/phone state at a time (ADR-008) -> role, not a type
- Token (companion) -> bearer token read via adb run-as shared_prefs or SCRCPYBAR_COMPANION_TOKEN -> companion_token (adb unit)

## Signatures (fixed in Task 3, crate scrcpybar-parsers)

- parse_lrc(&str) -> Vec<LyricLine>; parse_ttml(&str) -> Vec<LyricLine>
- parse_inline_word_stamps(&str) -> Vec<LyricWord>
- try_parse_ttml_time(&str) -> Option<i64>
- clean(&str) -> String; clean_names(Option<&str>, Option<&str>) -> (String, String)
- normalize(&str) -> String; name_similarity_raw(&str, &str) -> i32
- extract_markers(&str) -> BTreeSet<String>; candidate_marker_penalty(&str) -> i32; query_marker_penalty(&str) -> i32
- build_key(artist: &str, title: &str, duration_ms: i64) -> String (8-byte SHA-256, uppercase hex)
- parse_duration_from_seekbar(&str) -> i64; parse_album_art_bounds(&str) -> Option<(i32,i32,i32,i32)>
- parse_media_session(&str) -> TrackFacts (serde camelCase)
- presence_key(&PresenceTrack) -> String; format_min_sec(i64) -> String
- LyricLine { time_ms, text, words } / LyricWord { time_ms, end_ms, text } (serde camelCase)