# ScrcpyBar Rust Port — MAP

Goal: replace ScrcpyBar.Bridge (.NET 8) with a single Rust exe, externally identical.
Spec: docs/superpowers/specs/2026-12-07-rust-bridge-design.md
Plan: docs/superpowers/plans/2026-12-07-rust-bridge-port.md
BASE (frozen C#): a25d2b1 (master, release v1.1.10). Branch: rust-port.
Front-door port during transition: 39283 (proxies to C# on 39281). Lift binds 39281.

## Waves

| Task | Unit | State |
|---|---|---|
| 0 | Branch, workspace, research, SMTC spike | done 2026-12-07 (spike: windows-rs direct, ADR-015) |
| 1 | Golden HTTP record | open |
| 2 | Front door | done 2026-12-07 (hand-written; scaffold refused on hardcoded C# port) |
| 3 | parsers crate (fixture parity) | done 2026-12-07 (7/7 parity tests) |
| 4 | lyrics unit + route | done 2026-12-07 (8/8 tests + golden parity smoke) |
| 5 | discord unit | done 2026-12-07 (7/7 tests + live connected:true) |
| 6 | smtc unit | done 2026-12-07 (2/2 tests + live session visible) |
| 7 | adb unit (phone ownership cutover) | done 2026-12-07 (4/4 tests + live gate; discord recheck env-blocked) |
| 8 | tray + setup + payload embedding | done 2026-12-07 (release pipeline exe 12.4MB, setup-status OK) |
| 9 | lift + verification + soak gate | code done 2026-12-07 (golden compare 34/34, verify.ps1 21/21); SOAK ENDED EARLY by owner request 2026-12-08; C# Bridge sources removed from GitHub |

## Open questions

- SMTC path (windows-rs direct vs C++/WinRT shim): decided by Task 0 spike, recorded in DECISIONS.md.
- Exact Rust signatures for parsers: fixed in GLOSSARY during Task 3.

## Out of scope

Widget (UWP), Android companion (Kotlin), protocol/format changes, GUI setup window (console flow instead).