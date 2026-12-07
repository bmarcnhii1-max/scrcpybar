# ScrcpyBar Bridge Rust Port Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Replace the C# Bridge (ScrcpyBar.Bridge) with a single Rust exe that is externally indistinguishable: same HTTP contract, same Discord presence, same SMTC session, same files/env/flags. Widget and Android companion untouched.

**Architecture:** rust-anything whole-app front-door method, strengthened (A+): record a golden HTTP set from the frozen C# bridge, put a Rust axum front door in front of it, migrate units wave by wave with 100% replay, lift the C# fallback at the end. One phone poller at any moment; everyone else reads state via the owner's `/api/track`.

**Tech Stack:** Rust 1.100, tokio, axum, reqwest, serde/serde_json, regex, sha2, tracing, windows crate (named pipes, WinRT SMTC), tray-icon + muda. Tooling: rust-anything CLI (app record/replay/front-door/lift), cargo test.

**Spec:** docs/superpowers/specs/2026-12-07-rust-bridge-design.md

## Global Constraints

- C# Bridge frozen at commit a25d2b1 for the whole port. Work happens on branch `rust-port` created from that commit in Task 0. If a C# bridge change becomes necessary: stop, re-baseline the golden set on the new commit (recorded procedure, its own commit).
- Exactly one phone poller at any time. Until the adb wave passes its live gate, C# owns the phone; migrated Rust units consume state via `GET /api/track` on the owner's port. Never run two adb forwards/`adb forward tcp:39282` owners concurrently.
- HTTP parity: same routes, status codes, JSON shapes (field order free, log text free). Replay 100% is a gate from Task 2 onward (full set at lift).
- Compatibility kept whole: ports 39281/39282, env `SCRCPYBAR_*`, files under `%LOCALAPPDATA%\ScrcpyBar\` (lan.token, discord.json, device.txt, cover-cache, lyrics-cache, bridge.log), flags `--console`/`--lan`, on-disk cache formats readable without reset.
- Security parity: loopback bind by default; `--lan` bearer token; no CORS; browser guard rejects cross-origin `POST`s, `Sec-Fetch-Site: cross-site` API calls and unrecognized Host values; LAN token never logged in full.
- Discord parity: activity type 2, asset keys `logo`/`play`/`pause`, no timestamps at all while paused, nonce-matched replies, PING answered with PONG, bounded handshake/reply waits with reconnect on mid-frame timeout.
- Payloads: build order widget MSBuild -> gradle APK -> cargo. Embedding via `build.rs` with C#-style degraded mode (absent artifact disables the corresponding setup action). Artifacts are built from source, never committed. Debug-signed companion APK kept on purpose (release key would break updates on installed phones).
- Before using any library API (axum, tokio, windows, tray-icon, muda, reqwest), verify signatures/defaults via Context7 docs. Do not guess API shapes.
- Every task: its tests green + relevant replay subset green, then one commit on `rust-port`. No task merges to master before lift + soak criteria in Task 9.
- Wave-order ruling (from builder-check Q1): discord and smtc migrate BEFORE adb. Reason: C# Discord/SMTC poll `AdbService` in-process, not via HTTP, so they cannot consume Rust state after an adb cutover while C# still runs. Discord is disabled in the C# process via `SCRCPYBAR_DISCORD_ENABLED=0` from its cutover; SMTC duplication during its dev wave is tolerated and identified by exe/AppId in checks; the adb cutover stops the C# process entirely.

## Review Focus

- Phone disconnects mid-play: SMTC session clears (no phantom track), Discord goes idle, widget shows offline — same as C#.
- Track switch race: lyrics, cover and Discord presence/key all follow the new track; no previous-track artist/duration leaks into new lookups.
- Companion token rotation or companion death: bridge re-reads token, re-creates forward once, falls back to dumpsys; no duplicate installs/forwards.
- LAN dashboard from a phone browser: token prompt appears once, cover/manifest/icon subresources load, cross-site POSTs and rebound hosts are rejected.
- Provider failure (timeout/429/5xx) or app shutdown mid-lookup: backoff parity, "unavailable" never cached as "not found", shutdown not delayed by provider timeouts (ct cancelled through).

---

### Task 0: Branch, workspace, research, SMTC spike

**Files:**
- Create: branch `rust-port` from `master` (a25d2b1)
- Create: `rust/MAP.md`, `rust/DECISIONS.md`, `rust/GLOSSARY.md`
- Create: `rust/research/windows-smtc.md`, `rust/research/windows-named-pipe.md`, `rust/research/tray-icon.md`, `rust/research/axum-front-door.md`
- Create: `rust/spikes/smtc-spike/` (throwaway-probe crate, deleted in Task 7 if spike succeeds)

**Interfaces:**
- Consumes: design doc ADRs (001-007) + builder-check decisions Q1-Q6.
- Produces: populated `rust/DECISIONS.md` (ADR-001..007 + spike outcome), `rust/GLOSSARY.md` seed terms (Track, Companion, PresenceKey, Backoff, Forwarded), research files cited per claim.

- [ ] **Step 1: Create branch and workspace docs**

Run: `git switch -c rust-port master`
Write `rust/MAP.md` (goal, wave index with states), `rust/DECISIONS.md` (ADR-001..007 from spec + Q1-Q6 outcomes), `rust/GLOSSARY.md` (seed terms).

- [ ] **Step 2: Install and doctor the CLI**

Run: `cargo install rust-anything && rust-anything setup && rust-anything doctor`
Expected: doctor reports all checks OK (record the output in MAP.md; if setup needs a shell restart, do it before Step 3).

- [ ] **Step 3: Research (parallel subagents, primary sources only)**

Four background agents write the four `rust/research/*.md` files: windows crate SMTC/MediaPlayer hosting + looping silent source; windows crate named-pipe client; tray-icon+muda on Windows; axum proxy/front-door patterns. Each cites docs.rs / crate repo / specs per claim and lists semantic traps for the port.

Context7 lookups (in the implementing session, before any API use in later tasks): axum routing/state, tokio process/time, windows crate `MediaPlayer` + `SystemMediaTransportControls`, `NamedPipeClientStream` equivalent, tray-icon events.

- [ ] **Step 4: SMTC spike (decision gate)**

Build `rust/spikes/smtc-spike`: windows-rs `MediaPlayer` with looping `silence.wav`, `DisplayUpdater` set (title/artist/thumbnail), timeline update, Play/Pause. Run it and check `powershell -File .\check_smtc_sessions.ps1` shows the spike session with metadata; press flyout buttons and confirm events arrive.
Expected: spike works OR fails with a named error. Record outcome + chosen path in DECISIONS (windows-rs direct / C++/WinRT shim crate authorized). Degraded SMTC is NOT authorized here.

- [ ] **Step 5: Commit**

`git add rust/MAP.md rust/DECISIONS.md rust/GLOSSARY.md rust/research/ rust/spikes/ && git commit -m "rust port: branch, workspace, research, smtc spike"`

### Task 1: Golden HTTP record

**Files:**
- Create: `rust/app-cases/http/` (recorded cases)
- Create: `rust/scripts/record-inputs.jsonl` (curl-line inputs for `app record --inputs`)

**Interfaces:**
- Consumes: running C# bridge on 127.0.0.1:39281 + real phone (user's Android, YouTube Music), Discord Desktop started manually for discord cases.
- Produces: `rust/app-cases/http/` such that `rust-anything app replay` against the ORIGINAL passes 100%; this set is the parity contract for every later task.

- [ ] **Step 1: Write the input set**

One JSON line per case (`{"method","path","headers","body"}`), covering: `/api/track` in states (playing, paused, no phone — phone unplugged step done manually between record runs), `/api/cover` 200 + 404, `/api/lyrics` synced/plain/miss/instrumental/`?lang=ru`/title-scoped with phone disconnected, control POSTs (play-pause, next, prev, seek ±5, seek-position, volume, vol-up/down, like), validation errors (bad level, negative seek-position), `/api/discord` GET + POST toggle, `/` dashboard 200, manifest/icons 200.
Auth/browser-guard cases: LAN mode run (bridge started with `--lan`): no-token API 401, token header 200, `Origin: https://evil.example` POST 403, `Sec-Fetch-Site: cross-site` 403, `Host: evil.example` 400, cover/manifest/icon without token 200.

- [ ] **Step 2: Record (two runs, noise classification)**

Run: `rust-anything app record . --http --port 39281 --inputs rust/scripts/record-inputs.jsonl`
Review the noise report per case (values/order/lines); narrow wildcards by hand where behavior is actually unstable (positions, timestamps). Never normalize in the port, only in cases.

- [ ] **Step 3: Replay against the original**

Run: `rust-anything app replay .`
Expected: 100%. Commit cases + inputs.

### Task 2: Front door

**Files:**
- Create: `rust/app/` (axum front-door crate, scaffolded by `rust-anything app front-door`)
- Create: `rust/app/src/proxy.rs` (fallback proxy to C# on 127.0.0.1:39281)

**Interfaces:**
- Consumes: golden set (Task 1); C# bridge running on 39281 (started externally by the dev, NOT spawned by the front door — ruling: C# port is hardcoded and C# is frozen, so the front door listens on `FRONTDOOR_PORT` (default 39283) and proxies there; final cutover flips bind to 39281 in Task 9).
- Produces: front door that owns flags/env parsing (`--console`, `--lan`, `SCRCPYBAR_*`), logs startup like C#, and proxies every unmigrated route. Fallback rate = 100% initially.

- [ ] **Step 1: Scaffold and wire proxy**

Scaffold via `rust-anything app front-door`; hand-edit only the listen port + upstream (39281). Proxy preserves method/path/query/headers/body/status.

- [ ] **Step 2: Replay against the front door**

Run: `rust-anything app replay .` pointed at the front door port.
Expected: 100% (identical to original). Record fallback rate in MAP.md. Commit.

### Task 3: Parsers crate (pure functions, fixture parity)

**Files:**
- Create: `rust/parsers/` (`scrcpybar-parsers`: lrc, ttml, names, duration, dumpsys, uiautomator-xml, presence)
- Create: `rust/parsers/fixtures/` (inputs + expected outputs)

**Interfaces:**
- Produces: `parse_lrc(text) -> Vec<LyricLine>`, `parse_ttml(text) -> Vec<LyricLine>`, `clean_names(title, artist)`, `normalize_name`, `name_similarity(a, b)`, `parse_duration_from_seekbar(xml) -> i64`, `parse_media_session(dump) -> TrackFacts`, `parse_album_art_bounds(xml)`, `presence_key(track)`, `format_min_sec(secs)` — exact signatures fixed at implementation time and recorded in GLOSSARY; later tasks consume these names only.

- [ ] **Step 1: Capture fixtures**

Save real provider responses (lrclib get/search, better-lyrics TTML, lrc.red TTML+LRC, lrcmux JSON, synclrc JSON), `dumpsys media_session` output (playing + paused phone), uiautomator XML with SeekBar content-desc (short + long tracks). Generate expected outputs with a throwaway C# harness (reflection over private statics is acceptable for fixture generation; harness is not committed).

- [ ] **Step 2: Write failing parity tests**

One test per fixture asserting Rust output == recorded C# output (lines, word timings incl. missing-EndMs cases, durations incl. H:MM:SS, presence keys incl. frozen-pause formatting inputs: position/duration clamping).

- [ ] **Step 3: Run tests (expect RED), implement parsers, GREEN.**

Run: `cargo test -p scrcpybar-parsers`
Expected: PASS with all fixtures. Commit crate + fixtures.

### Task 4: Lyrics unit + `/api/lyrics` route

**Files:**
- Create: `rust/lyrics/` (providers lrclib/better-lyrics/lrc.red/lrcmux/synclrc, per-provider backoff, memory+disk caches with atomic writes and oldest-first eviction, warmup retry policy, RU translation via Google/MyMemory)
- Modify: `rust/app/` (serve `GET /api/lyrics` in Rust; title/artist/duration from query or internal `GET /api/track` to the C# owner per Q1)

**Interfaces:**
- Consumes: `scrcpybar-parsers`; track state via owner `/api/track`.
- Produces: route parity for synced/plain/instrumental/miss/`lang=ru`, disk-cache compatibility (reads C#-written `.lyrics` files), warmup behavior (max 3 retries, definitive-not-found exit).

- [ ] **Step 1: Failing tests**

Provider-response fixture tests (backoff transitions on 404/429/503 + Retry-After), cache tests (negative TTL, "unavailable" not cached, RU negative-cache 2 min, atomic-write-keeps-old-on-crash simulation), route test: same request/response shape as golden cases for lyrics subset.

- [ ] **Step 2: Run (RED), implement unit + route switch, GREEN + replay subset.**

Run: `cargo test -p scrcpybar-lyrics` + `rust-anything app replay .` filtered to lyrics cases (full set must still pass via proxy for the rest).
Expected: PASS; fallback rate drops by the lyrics cases. Commit.

### Task 5: Discord unit

**Files:**
- Create: `rust/discord/` (named-pipe IPC: connect/handshake, SET_ACTIVITY loop, nonce matching, PING→PONG, reconnect backoff)
- Modify: `rust/app/` (serve `GET/POST /api/discord`; start unit consuming owner `/api/track` every 2s)

**Interfaces:**
- Consumes: track via owner `/api/track`; client-id resolution order env > appsettings Discord:ClientId > discord.json > built-in default; enabled resolution env/appsettings/discord.json.
- Produces: presence parity: type 2, name ScrcpyBar, details/state formatting (playing `▶ artist`, paused frozen `❚❚ mm:ss / mm:ss · artist`), assets logo/play/pause, timestamps only while playing, resend 5s/15s with 5s position bucket forcing immediate send.

- [ ] **Step 1: Failing tests**

Unit tests: presence-key bucketing, state-line formatting (pause clamp, empty artist fallback), envelope JSON shape (null timestamps omitted, idle clear sends literal `"activity":null`), client-id precedence table. (Pipe I/O itself is covered by the live checklist, not unit tests.)

- [ ] **Step 2: Implement; cut over**

From this task's first live run, launch the C# bridge under the front door with `SCRCPYBAR_DISCORD_ENABLED=0` so exactly one presence exists.
Live gate: Discord Desktop shows Listening status; play/pause/seek/track-change/disconnect all match C# behavior from the handoff doc; `bridge.log` equivalent shows no `rejected SET_ACTIVITY`. Rust unit tests + discord golden cases green. Commit.

### Task 6: SMTC unit

**Files:**
- Create: `rust/smtc/` (MediaPlayer + silence source once, DisplayUpdater sync, timeline updates, button/seek handlers forwarding to owner control routes)
- Modify: `rust/app/` (start unit; consumes owner `/api/track` 1s poll)

**Interfaces:**
- Consumes: Task 0 spike outcome (windows-rs direct or authorized C++/WinRT shim crate — shim lives at `rust/smtc-shim/` if needed).
- Produces: parity: metadata + thumbnail set/clear per track, paused/playing status, timeline from duration/position, session cleared on disconnect, errors logged rate-limited (never swallowed silently).

- [ ] **Step 1: Failing tests**

Logic tests around the update decision (what counts as changed, thumbnail-set bookkeeping: remember path only after successful set, clear-on-no-art). WinRT calls themselves: live gate only.

- [ ] **Step 2: Implement; live gate**

Gate: `powershell -File .\check_smtc_sessions.ps1` shows the Rust session with correct title/thumbnail/timeline; flyout buttons (play/pause/next/prev/seek) drive the phone; disconnect clears the session. C# SMTC duplication during this dev wave is expected; identify Rust session by exe/AppId. Commit (delete `rust/spikes/smtc-spike` if the direct path won).

### Task 7: Adb unit (phone ownership cutover)

**Files:**
- Create: `rust/adb/` (device selection + preferred device, forward lifecycle under one mutex, companion auto-start/token pickup via `run-as`, `/state`+`/control` client, artwork fetch+cache, dumpsys fallback, volume, UI-snapshot duration probe + art crop)
- Modify: `rust/app/` (serve track/control/cover/volume routes; internal `/api/track` now served by Rust)

**Interfaces:**
- Consumes: `scrcpybar-parsers` (dumpsys/UI XML), companion HTTP contract (bearer, `/health`, `/state`, `/control`, `/artwork`).
- Produces: single-owner phone state; at cutover the C# process is stopped entirely (its Discord/SMTC already migrated in Tasks 5-6, lyrics in Task 4) — from here Rust is the only poller, frontend routes no longer proxy.

- [ ] **Step 1: Failing tests**

State-machine tests with a fake adb on PATH (scripted `adb` stub executable in tests): device selection/preference, forward remove+create sequence, companion-not-forwarded retry/backoff, token change swaps client without disposing in-flight requests, cache TTLs (800ms playing / 4s paused), control invalidation. Golden replay subset for track/control/cover/volume against a stub companion HTTP server.

- [ ] **Step 2: Implement; cutover; live gate**

Gate: real phone — play/pause/next/prev/seek ±/seek-position/volume/like all work from front-door routes; companion killed → dumpsys fallback serves track; phone unplug/replug recovers forward exactly once; `verify.ps1` (non-transport + `-Transport`) green against the front door. Commit.

### Task 8: Tray + setup + payload embedding

**Files:**
- Create: `rust/tray/` (tray-icon + muda menu: status, open dashboard, autorun registry toggle, Discord checkbox synced from service state incl. on menu-open, setup, exit; single-instance mutex parity)
- Create: `rust/setup/` (console first-run flow: extract embedded payloads, elevated widget install via `-EncodedCommand` with SHA-256 verification of msix/cer before install, loopback-exemption exit-code check, companion install via adb, `setup.done` marker; degraded mode when payloads absent)
- Create: `rust/app/build.rs` (embeds widget msix/cer, companion apk, pinned lyrics, silence.wav, logo when present; emits `HAS_*` flags otherwise)
- Create: `build/release-rust.ps1` (MSBuild widget -> gradle assembleDebug -> cargo build --release; produces single exe)

**Interfaces:**
- Consumes: payload paths/semantics from C# `SetupResources` (widget.msix/.cer, companion.apk, family name `ScrcpyBar.Widget_hbtnae4dbeyjp`, marker `setup.done`).
- Produces: lifted binary shape: one exe, `--console` attaches parent console, windowless mode = tray loop; setup actions behave identically incl. disabled-without-payload state.

- [ ] **Step 1: Failing tests**

Menu-state sync tests (checkbox derives from service state, re-synced on open), payload-presence matrix tests (each subset of artifacts present/absent -> correct enabled/disabled + messages), build.rs behavior test (missing APK still builds, flag false).

- [ ] **Step 2: Implement tray + setup + build script.**

Live gate: fresh-user simulation — delete setup dir + unregister widget + uninstall companion, run Rust exe, complete setup from tray, widget appears in Game Bar, companion serves `/state`. Commit.

### Task 9: Lift, full verification, soak gate

**Files:**
- Modify: `rust/app/` (remove proxy + C# spawning entirely; bind 39281 direct; front-door port concept deleted)
- Create: `rust/SOAK.md` (criteria + rollback triggers + sign-off line)

**Interfaces:**
- Consumes: all units; golden set; `verify.ps1`; live checklist from design.
- Produces: standalone `ScrcpyBar.Bridge.exe` (Rust). C# fallback removed from the binary path only; C# sources stay in repo until soak sign-off.

- [ ] **Step 1: Lift**

`rust-anything app lift .` (or manual equivalent per its docs): fallback rate must reach 0; no route proxies to C# anymore. Full golden replay 100% against the lifted binary.

- [ ] **Step 2: Full verification**

Run: `powershell -ExecutionPolicy Bypass -File .\verify.ps1` (and with `-Transport`) against Rust bridge — Expected: all PASS (21/21 baseline). Plus manual checklist: Discord playing/paused/seek/disconnect, SMTC flyout + buttons, LAN dashboard from phone (token prompt once, cover loads), companion-restart recovery. Fix-forward only in Rust; C# stays frozen as reference.

- [ ] **Step 3: Soak (7 days) and removal decision**

Criteria per `rust/SOAK.md`: 7 days daily use on the user's PC with Rust as the only bridge; rollback to v1.1.10 C# exe on any P1 (phone control broken, wrong Discord presence, widget offline). After soak passes AND user signs off in SOAK.md: separate commit removes C# bridge sources from the repo. Commit lift + verification now; removal commit only post-soak.