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