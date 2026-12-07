# ScrcpyBar Rust Port — DECISIONS (ADR)

## ADR-001: Approach A+ (front-door + golden set + fixtures + live checklist)
Status: accepted (2026-12-07)
Context: Bridge behavior is stateful (Discord/SMTC/adb timing, caches); user chose maximum parity over speed.
Decision: rust-anything whole-app front-door method; golden HTTP record before front door; parser fixture parity; manual live checklist as lift gate.
Consequences: longest path; app runnable at every step; C# frozen as reference until lift.

## ADR-002: Scope
Status: accepted (2026-12-07)
Decision: all Bridge subsystems port; widget and Android companion untouched.

## ADR-003: Setup without GUI window
Status: accepted (2026-12-07)
Decision: console setup flow instead of the WinForms SetupForm; same operations (extract payloads, elevated widget install with SHA-256 verification via -EncodedCommand, loopback exemption check, companion install via adb, setup.done marker). Tray menu keeps the actions.
Consequences: first-run UX changes (console instead of window).

## ADR-004: Compatibility kept whole
Status: accepted (2026-12-07)
Decision: ports 39281/39282, SCRCPYBAR_* env, %LOCALAPPDATA%\ScrcpyBar files, --console/--lan flags, on-disk cache formats, HTTP routes/statuses/JSON shapes identical (field order free).

## ADR-005: Stack (to confirm by research)
Status: proposed (2026-12-07)
Decision candidate: tokio + axum, reqwest, serde/serde_json, regex, sha2, tracing + file logger, windows crate (pipes, WinRT SMTC), tray-icon + muda. Verify every API via Context7 before use.

## ADR-006: Target
Status: accepted (2026-12-07)
Decision: Windows 10 19041+ only, single exe distribution like today. Size is a bonus, not a requirement.

## ADR-007: Cutover and soak
Status: accepted (2026-12-07)
Decision: front-door throughout; after lift, 7-day soak on the user's PC as sole bridge; rollback to C# v1.1.10 on any P1; C# sources removed from repo only after soak + explicit user sign-off.

## ADR-008: Single phone poller (builder-check Q1)
Status: accepted (2026-12-07)
Decision: exactly one process polls the phone at any time (owner of the adb wave); other consumers read /api/track from the owner. No internal state API.
Consequences: discord+smtc migrate BEFORE adb (ADR-014) because C# polls AdbService in-process.

## ADR-009: Golden record on the real phone (Q2)
Status: accepted (2026-12-07)
Decision: capture on the user's physical Android (YouTube Music) via bridge-endpoint choreography; Discord cases with Desktop started manually; no fake companion harness.

## ADR-010: Payload pipeline and debug APK (Q3)
Status: accepted (2026-12-07)
Decision: build order widget MSBuild -> gradle APK -> cargo; embedding in build.rs with degraded mode; artifacts built from source, never committed; debug-signed APK kept deliberately (install compatibility).

## ADR-011: C# freeze (Q4)
Status: accepted (2026-12-07)
Decision: C# Bridge frozen at a25d2b1 until lift. Widget/companion fixes allowed. A needed C# bridge change stops the port for a golden-set re-baseline procedure.

## ADR-012: SMTC spike and shim fallback (Q5)
Status: accepted (2026-12-07)
Decision: early spike of windows-rs MediaPlayer hosting (Task 0). Pre-authorized fallback: thin C++/WinRT shim crate for SMTC only. Degraded SMTC only by explicit user decision after spike results; lift blocked until then.

## ADR-013: Soak criteria (Q6)
Status: accepted (2026-12-07)
Decision: 7 days daily use, Rust sole bridge; rollback triggers: phone control broken, wrong Discord presence, widget offline. Removal of C# from repo is a separate post-soak commit after user sign-off.

## ADR-014: Wave order discord/smtc before adb
Status: accepted (2026-12-07, executor ruling under ADR-008)
Context: C# Discord/SMTC poll AdbService in-process; after an adb cutover they cannot consume Rust state while C# runs, and two pollers would fight over adb forward.
Decision: order parsers -> lyrics -> discord -> smtc -> adb -> tray/setup -> lift. During discord wave C# runs with SCRCPYBAR_DISCORD_ENABLED=0; SMTC duplication during its dev wave is tolerated (identified by AppId); adb cutover stops the C# process entirely.
Consequences: design doc wave list superseded on this point; Q1 single-poller principle unchanged.

## ADR-015: SMTC spike outcome — windows-rs direct path works
Status: accepted (2026-12-07, Task 0 spike)
Context: ADR-012 required an early spike before committing the wave order.
Decision: use windows crate 0.62.2 directly (MediaPlayer + SMTC on a dedicated RoInitialize(MTA) thread, events forwarded as owned values). No C++/WinRT shim.
Evidence: rust/spikes/smtc-spike — session visible via check_smtc_sessions.ps1 (title + thumbnail); timeline call succeeds (script also reports timeline=<null> for the C# bridge session, parity of observable behavior).
Traps found (for Task 6): WinRT path APIs reject "."/".." segments and "\?"-prefixed paths — normalize with std::path::absolute; TypedEventHandler lives in windows::Foundation; event args via Ref::ok(); COM init is per-thread (dedicated thread, never tokio workers).