<div align="center">

# ScrcpyBar

<img src="https://img.shields.io/badge/License-ApacheNC--1.0-red.svg" alt="ApacheNC-1.0 License">
<img src="https://img.shields.io/badge/platform-Windows%2010%2019041%2B-0078D6.svg" alt="Windows 10 19041+">
<img src="https://img.shields.io/badge/Android-3DDC84.svg" alt="Android">
<img src="https://img.shields.io/badge/Bridge-Rust-DEA584.svg" alt="Rust">

**Phone music — right in your Xbox Game Bar overlay.**

[English](README.md) · [Русский](README.ru.md)

</div>

---

Playing on your PC while the music plays on your Android phone? ScrcpyBar shows the
current track, album art and karaoke lyrics in an Xbox Game Bar widget (`Win + G`) on
top of your game, and lets you control playback right from the overlay: seek with the
mouse, pause, skip, change volume.

The phone talks to the PC **over USB only** (no Wi-Fi, no network between phone and PC).
Lyrics and Discord presence do use the internet on the PC when available.

<div align="center">

## ⚡ Quick start: one file

### 1. Download `ScrcpyBar.Bridge.exe`

From [Releases](https://github.com/bmarcnhii1-max/scrcpybar/releases/latest) — a single
native Rust executable (~12.6 MB). No .NET runtime is required; the widget package,
Android companion APK and web dashboard are embedded inside.

### 2. Run it

Double-click. A tray icon appears; there is no window or console. To watch logs in a
console, run `ScrcpyBar.Bridge.exe --console`.

### 3. Let initial setup do the rest

Right-click the tray icon → **Первоначальная настройка…** (Initial setup). It installs
the Game Bar widget (one UAC prompt) and the companion app to the phone over USB.
Nothing else to configure.

Manual alternatives: `ScrcpyBar.Bridge.exe --setup`, `--setup-widget`,
`--setup-companion`, `--setup-status`, or `install-widget.ps1` from the release.

### 4. Open Win + G → Widgets → Scrcpy Music

### 5. LAN dashboard (optional)

By default the bridge listens on `127.0.0.1` only. To open the dashboard from a phone
or tablet over Wi-Fi:

1. Run `start_bridge_lan.bat` **as administrator once** — it adds the firewall rule for
   TCP 39281. After that run it normally (keep the console window open).
2. On the phone open `http://PC-IP:39281` — your IP and the LAN token are in
   `%LOCALAPPDATA%\ScrcpyBar\bridge.log` (lines `LAN mode`).
3. Stop it by closing the console window or exiting from the tray icon.

</div>

<details>
<summary><b>Screenshot</b></summary>

<p>
  <img src="docs/screenshot.png" width="49%" alt="ScrcpyBar widget — player">
  <img src="docs/screenshot-lyrics.png" width="49%" alt="ScrcpyBar widget — synced lyrics">
</p>
<p align="center"><sub>Left — player with album art and phone controls. Right — karaoke lyrics with the current line highlighted.</sub></p>

</details>

<details>
<summary><b>Screenshots are illustrative; UI is Russian/English/Ukrainian</b></summary>

Widget and dashboard UI are localized in Russian, English and Ukrainian. The lyrics
translation follows the selected widget language.

</details>

---

## How it works

```
┌──────────────────────────┐        USB / adb          ┌────────────────────────────┐
│  Android phone           │  ──────────────────────▶ │  ScrcpyBar.Bridge.exe      │
│  ScrcpyBar Companion     │   adb forward            │  one native exe, tray app  │
│  Notification Listener   │   tcp:39282 → tcp:38080  │  HTTP API: 127.0.0.1:39281 │
│  MediaSessionManager     │                           └─────────────┬──────────────┘
└──────────────────────────┘                                         │ SMTC
                                                                       ▼
                                                          ┌────────────────────────────┐
                                                          │  Xbox Game Bar widget     │
                                                          │  «Scrcpy Music» (Win + G) │
                                                          │  cover · track · lyrics   │
                                                          └────────────────────────────┘
```

| Component | What it does | Tech |
|---|---|---|
| **ScrcpyBar Companion** | Reads the active `MediaSession`, serves metadata, artwork and accepts playback commands. Needs only Notification Access — no root, no accessibility service. | Kotlin, `NotificationListenerService` |
| **ScrcpyBar.Bridge** | Polls the companion over the USB tunnel, caches artwork and lyrics, publishes the session to Windows, serves the HTTP API and tray. | Rust (tokio/axum), single native exe |
| **ScrcpyBar Widget** | Game Bar overlay: cover, title, artist, karaoke lyrics, mouse seek, ⏮ ⏯ ⏭, volume. | C# UWP XAML, `Microsoft.Gaming.XboxGameBar` |

Traffic does not leave the USB cable: the companion listens only on `127.0.0.1` on the
phone, and the port is forwarded to the PC via `adb forward`.

<details>
<summary><b>Protocol details</b></summary>

* The companion binds its HTTP API to `127.0.0.1:38080` inside the phone.
* The bridge runs `adb forward tcp:39282 tcp:38080` and listens on `127.0.0.1:39281`.
* The widget talks to the bridge over HTTP and requests a loopback exemption
  (`CheckNetIsolation LoopbackExempt`) — without it a UWP widget cannot reach a local port.
* Metadata is published through **SMTC** (`Windows.Media.MediaPlayback`), so the track is
  also visible in the Windows Media Controls panel (`Win + ↑`) and on media keys.

</details>

### Features

| | |
|---|---|
| **Cover art** | Taken from `MediaSession`, cached on disk. In Discord presence — real album art via a public URL (see below). |
| **Karaoke lyrics** | Synced lines from five providers in random order: lrc.red, better-lyrics, lrcmux, synclrc, lrclib (details below). Word-level timing when available; plain-text fallback; cached. |
| **Click to seek** | Click any lyric line to jump to that moment. |
| **Mouse seek** | Drag the progress bar right in the widget. |
| **Controls** | ⏮ ⏯ ⏭, volume, pause — all from the overlay. |
| **Single phone** | Device selection is pinned in `device.txt` or via `SCRCPYBAR_DEVICE`. |
| **Translation** | Lyrics translation to Russian, English or Ukrainian (follows the widget language). Optional: toggle **Переводить слова** in the tray menu or **Переводить** in the dashboard; when off, lyrics stay in the original language regardless of the widget language. |
| **Discord Rich Presence** | Current track, artist, progress and album cover in your Discord status. Works out of the box with Discord Desktop running. |
| **LAN dashboard** | Optional web remote with token protection; loopback-only by default. |

---

## Karaoke lyrics sources

ScrcpyBar tries several lyrics providers and picks the best synced result. Before any
network lookup it checks embedded lyrics and pinned ISRCs, then queries providers in a
**random order** (to spread load and avoid hammering one service).

| Source | API | What it gives | Notes |
|---|---|---|---|
| **lrc.red** | `lrc.red` | Search by title+artist, then ISRC lookup: TTML word-by-word karaoke, LRC fallback | Also used for pinned ISRCs; TTML and LRC supported |
| **better-lyrics** | `api.betterlyrics.org` | TTML word-level karaoke; Kugou fallback (LRC) | Primary `/getLyrics`, fallback `/kugou/getLyrics` |
| **lrcmux** | `lrcmux-api.fly.dev` | Word-level JSON with per-word start/end | Requests `level=word&format=json`, duration sent when known |
| **synclrc** | `api.synclrc.dev` | Karaoke LRC | Requests `type=karaoke&format=lrc`, duration sent when known |
| **lrclib** | `lrclib.net` | Synced LRC and plain lyrics | Exact `/api/get` (with duration), then `/api/search`; sends the registered `Lrclib-App-Id` header |

**How lookup works**

1. **Embedded/pinned files** — bundled `.lrc`/`.ttml` files matched by normalized track title (source reported as `файл`).
2. **`pins.json`** — manual title → ISRC map in `%LOCALAPPDATA%\ScrcpyBar\pins.json`; pinned tracks are fetched from lrc.red by ISRC (one pin is built in).
3. **Providers** — the five providers above are shuffled and tried; word-level synced results win over line-synced, which win over plain text.
4. **Resilience** — 429/5xx and `Retry-After` put a provider on backoff; failures are never cached as "not found". Results are cached in memory and in `%LOCALAPPDATA%\ScrcpyBar\lyrics-cache`; misses are cached for 10 minutes, failed lookups retry after 2 minutes. A warmup prefetches lyrics for the current track.
5. **Translation** — `GET /api/lyrics?lang=ru|en|uk` translates lines via Google Translate (unofficial `translate.googleapis.com` endpoint), with MyMemory fallback for Russian; translations are cached separately.

Lyrics are fetched from the internet on the PC. If no synced lyrics exist for a track,
plain lyrics are shown; if none are found, the widget shows a "not found" state.

---

## Discord Rich Presence

1. The ScrcpyBar application Client ID (`1578780835404841000`) is built in — nothing to configure.
2. Just run the bridge with Discord Desktop open — presence connects automatically.
3. Custom ID precedence: `SCRCPYBAR_DISCORD_CLIENT_ID` env var → `appsettings.json` `"Discord": { "ClientId": "<id>" }` → `%LOCALAPPDATA%\ScrcpyBar\discord.json` `{ "enabled": true, "clientId": "<id>" }`.
4. Toggle: tray → **Discord Rich Presence**, or `POST /api/discord?enabled=false`; status: `GET /api/discord`. Fully disable: `SCRCPYBAR_DISCORD_ENABLED=0`.

What the status shows: track title, `▶ artist` (or paused state with position/duration),
live progress timestamps, and **album cover art**. The cover is resolved in this order:
public `https://` artwork URI from the player when available → YouTube Music search
(first song result = album art, not a music-video frame) → plain YouTube search fallback
→ built-in ScrcpyBar logo. Only public HTTPS image URLs work because Discord downloads
them itself.

> Presence works through the local Discord IPC (`\\.\pipe\discord-ipc-*`): Discord
> Desktop must be running; the web version will not work. The desktop client currently
> ignores the documented link/button fields (`details_url`/`state_url`/`buttons`) over
> local RPC — the bridge still sends them for forward compatibility.

---

## Blood PoC (experimental)

The blood/ folder contains a small experiment: the LRC/TTML parsers and a tiny CLI
client for the bridge API reimplemented in the [Blood](https://github.com/anomalyco/blood)
language. It is **not part of releases** — the production bridge remains Rust. Blood is
pre-alpha (no Windows binary in releases yet; verified under WSL2/Linux), so this is a
technology probe only. See blood/README.md.

---

## Build & development

Build instructions, repository layout, scripts and the HTTP API live in
[docs/BUILDING.md](docs/BUILDING.md).

---

## Requirements

* **PC:** Windows 10 19041 (20H1) or newer. No .NET runtime needed — the bridge is a native Rust executable.
* **Phone:** Android 5.0+ with USB debugging enabled.
* **Cable:** USB cable where the phone is visible in `adb devices`.
* **Widget:** installed by the initial setup (`--setup` / tray menu, needs UAC) or `install-widget.ps1`.

---

## Troubleshooting

The "symptom → fix" table is in [docs/TROUBLESHOOTING.md](docs/TROUBLESHOOTING.md).

---

## Supported players

Any app with an active `MediaSession`. Tested with YouTube Music; also supported:
Spotify, Yandex Music, VK Music, SoundCloud, Apple Music, Deezer and Android system players.

---

## License

[ApacheNC License, Version 1.0 (Apache-2.0 + No Anthropic)](LICENSE) © ScrcpyBar contributors