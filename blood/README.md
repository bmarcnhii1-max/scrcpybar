# Blood PoC (experimental)

A small experiment: parts of ScrcpyBar reimplemented in [Blood](https://github.com/anomalyco/blood)
(an early pre-alpha systems language by anomalyco). **This is not part of the release.**
The production bridge stays Rust (`rust/`); this folder only proves the parsers and an
HTTP client CLI against the live bridge API.

## What it does

`main.blood` is a single-file program (namespace `scrcpybar`) with:

- **LRC/TTML parsers** ported from `rust/parsers` (line stamps, inline word stamps,
  TTML `<p>`/`<span>` words, entity decoding, whitespace collapsing).
- **CLI client** for the bridge HTTP API (`http://127.0.0.1:39281` by default):
  typed JSON decoding (`std.json`) and HTTP via `pkg/http` (`ClientFetch`,
  cleartext loopback allowed explicitly for localhost).

Commands:

```
scrcpybar-blood status                 # current track from the bridge
scrcpybar-blood lyrics                 # synced lyrics (linesText) from the bridge
scrcpybar-blood parse-lrc FILE.lrc     # offline: print parsed LRC lines
scrcpybar-blood parse-ttml FILE.ttml   # offline: print parsed TTML lines
scrcpybar-blood --base http://127.0.0.1:39281 status
```

## Build & test

Blood has **no Windows binary in its releases yet** (Linux/macOS only; Windows support
is experimental and needs a source bootstrap). The PoC was built and tested with the
Linux toolchain under WSL2:

```sh
# get blood 0.0.19 (linux-x86_64) from an anomalyco/blood GitHub release
tar -xzf blood-0.0.19-linux-x86_64.tar.gz
export PATH=$PWD/blood/bin:$PATH   # adjust to the unpacked layout

cd blood/
blood pkg lock
blood check
blood test                                   # 6 tests: parsers + http stub
blood build scrcpybar.main -o scrcpybar-blood
./scrcpybar-blood status                     # needs the Rust bridge running
```

Verified on 2026-12-23 (Blood 0.0.19, WSL2 Debian): `blood check` ok, 6/6 tests pass,
binary ~1.7 MB; live `status`/`lyrics` against real bridge responses and offline
`parse-lrc`/`parse-ttml` on the `rust/parsers` fixtures all work.

## Why not port the whole bridge?

Blood is pre-alpha with no backward compatibility before 1.0, its TLS is unaudited,
and Windows support is experimental. The bridge also needs things Blood does not have
ready: Xbox Game Bar widget (UWP XAML + Gaming SDK), SMTC, tray, named-pipe Discord IPC,
adb process management and Android companion. Those stay Rust/C#/Kotlin.