# Golden set — recording / replay procedure

The golden set (rust/app-cases/http, 34 cases) is the parity contract for the
Rust port. It was recorded against the frozen C# bridge (build\ScrcpyBar.Bridge.exe
from a25d2b1) on the user's real phone.

## Before record or replay (start-state choreography)

The phone is stateful: cases drive real playback (play/pause/next/prev/seek/
volume/like). Both record and replay must start from the same state or
track-identity fields diverge:

1. Phone connected by USB, a track with artwork loaded, paused.
   (Start the bridge, GET /api/track; if no track/artwork, POST /api/next
   until albumArtPath is non-empty; if playing, POST /api/play-pause.)
2. Stop the bridge (the harness starts its own instance; single-instance mutex).
3. Run the command. Do not touch the phone during the run.

Record (only when intentionally re-baselining; destroys the previous set):
  rust-anything app record . --http --port 39281 --no-traps --inputs rust/scripts/record-inputs.jsonl --pace 1500 --timeout 900 --ready="GET /api/track" -- build\ScrcpyBar.Bridge.exe --console

Replay (the gate, used by every port task):
  rust-anything app replay .

## Normalizations already in the set

- Position/timestamps/duration values that differ between record runs are
  `[..]` wildcards written by the recorder.
- durationMs in input-009/010/011 (next/prev/seek) is masked by hand: right
  after a skip the companion often has not published the new duration within
  the bridge's 250 ms settle delay (recorded 112000 vs replay 0).
- Cover case (input-002) compares status only; artwork bytes depend on the
  currently playing track.
- Unscoped lyrics inputs were converted to title-scoped queries for
  "Ты не такая" / "Валентин Стрыкало" so they are start-track independent
  (served from the on-disk lyrics cache).

## Known gaps (covered by the Task 9 live checklist, not this set)

- No-phone state (cannot be triggered by HTTP inputs mid-sequence).
- LAN bearer-token 401 path (loopback inputs are exempt by design).
- Discord `connected:true` path (recorded with Discord Desktop off).
- SMTC panel and tray icon (not HTTP-visible).