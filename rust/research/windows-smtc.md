# Windows SMTC / MediaPlayer in Rust — research for the ScrcpyBar.Bridge port

Source of truth for behavior: `ScrcpyBar.Bridge/SmtcSyncService.cs` (read first).
Primary sources used: Context7 (`/websites/microsoft_github_io_windows-docs-rs_doc_windows`),
`microsoft.github.io/windows-docs-rs` (the docs.rs latest redirect target for the `windows`
crate), docs.rs, crates.io API, the `microsoft/windows-rs` and `microsoft/cppwinrt` GitHub repos,
and Microsoft Learn. Every factual claim below carries its source URL.

Version verified against: `windows 0.62.2` (the version served by windows-docs-rs; signatures
differ between minor versions, see §6). crates.io lists 0.101.0 as newest stable at time of
writing, so **pin the version and re-verify against that version's docs**.

## 0. C# behavior inventory (what must be reproduced)

From `SmtcSyncService.cs`:

- `new MediaPlayer()`, `CommandManager.IsEnabled = false`.
- `Source = MediaSource.CreateFromUri(new Uri(silencePath))`, `IsLoopingEnabled = true`, `Volume = 0.0`.
- Owns `player.SystemMediaTransportControls`: `IsEnabled/IsPlayEnabled/IsPauseEnabled/IsNextEnabled/IsPreviousEnabled = true`.
- Events: `ButtonPressed` → Play/Pause→toggle, Next, Previous; `PlaybackPositionChangeRequested` → seek (fire-and-forget: `_ = HandleSeekAsync(args)`).
- 1 s polling loop: `DisplayUpdater.Type = Music`; `MusicProperties.Title/Artist/AlbumArtist/AlbumTitle`;
  thumbnail from file via `StorageFile.GetFileFromPathAsync` + `RandomAccessStreamReference.CreateFromFile`,
  or `Thumbnail = null` when no art; `updater.Update()`.
- `PlaybackStatus = Playing|Paused|Closed`; `player.Play()/Pause()`.
- Timeline: `SystemMediaTransportControlsTimelineProperties{StartTime=0, EndTime=duration, MinSeekTime=0, MaxSeekTime=duration, Position=clamped}` via `UpdateTimelineProperties`.
- Shutdown: cancel polling → await loop (≤3 s) → `player.Pause()` → `player.Dispose()`.
- No STA thread anywhere; .NET thread-pool (MTA) threads touch the objects.

---

## 1. Creating MediaPlayer + SystemMediaTransportControls

Everything returns `windows::core::Result<T>`; property writes are `SetX(...)`, reads are `X()`.

    let player = MediaPlayer::new()?;                       // pub fn new() -> Result<Self>
    player.CommandManager()?.SetIsEnabled(false)?;          // CommandManager() -> Result<MediaPlaybackCommandManager>; SetIsEnabled(bool)

    let uri = Uri::CreateUri(&HSTRING::from("file:///C:/.../silence.wav"))?;  // pub fn CreateUri(uri: &HSTRING) -> Result<Uri>
    let source = MediaSource::CreateFromUri(&uri)?;         // pub fn CreateFromUri<P0>(uri: P0) -> Result<MediaSource> where P0: Param<Uri>
    player.SetSource(&source)?;                             // pub fn SetSource<P0>(&self, value: P0) -> Result<()> where P0: Param<IMediaPlaybackSource>
    player.SetIsLoopingEnabled(true)?;
    player.SetVolume(0.0)?;                                 // SetVolume(&self, value: f64)

    let smtc: SystemMediaTransportControls = player.SystemMediaTransportControls()?;
    smtc.SetIsEnabled(true)?;
    smtc.SetIsPlayEnabled(true)?;
    smtc.SetIsPauseEnabled(true)?;
    smtc.SetIsNextEnabled(true)?;
    smtc.SetIsPreviousEnabled(true)?;
    smtc.SetPlaybackStatus(MediaPlaybackStatus::Playing)?; // or ::Paused / ::Closed
    player.Play()?;  player.Pause()?;

Imports are the grouped paths `windows::{core::*, Foundation::Uri, Media::*, Media::Core::MediaSource, Media::Playback::MediaPlayer}`.

- `MediaPlayer::new() -> Result<Self>`, `Play() -> Result<()>`, `Pause() -> Result<()>`,
  `SetSource<P0: Param<IMediaPlaybackSource>>`, `SetIsLoopingEnabled(bool)`, `SetVolume(f64)`,
  `SystemMediaTransportControls() -> Result<SystemMediaTransportControls>`,
  `CommandManager() -> Result<MediaPlaybackCommandManager>`:
  https://microsoft.github.io/windows-docs-rs/doc/windows/Media/Playback/struct.MediaPlayer.html
- `MediaPlaybackCommandManager::SetIsEnabled(bool) -> Result<()>`:
  https://microsoft.github.io/windows-docs-rs/doc/windows/Media/Playback/struct.MediaPlaybackCommandManager.html
- `MediaSource::CreateFromUri<P0: Param<Uri>> -> Result<MediaSource>`:
  https://microsoft.github.io/windows-docs-rs/doc/windows/Media/Core/struct.MediaSource.html
  (Microsoft Learn: "CreateFromUri(Uri) Creates an instance of MediaSource from the provided Uri":
  https://learn.microsoft.com/en-us/uwp/api/windows.media.core.mediasource )
- `Uri::CreateUri(uri: &HSTRING) -> Result<Uri>`:
  https://microsoft.github.io/windows-docs-rs/doc/windows/Foundation/struct.Uri.html
- SMTC setters `SetIsEnabled/SetIsPlayEnabled/SetIsPauseEnabled/SetIsNextEnabled/SetIsPreviousEnabled/SetPlaybackStatus`,
  getter `DisplayUpdater() -> Result<SystemMediaTransportControlsDisplayUpdater>`:
  https://microsoft.github.io/windows-docs-rs/doc/windows/Media/struct.SystemMediaTransportControls.html
- `MediaPlaybackStatus` is **not an enum** in 0.62 — it is a transparent newtype over `i32`
  with associated consts `Closed, Changing, Stopped, Playing, Paused`
  (so matches on it can never be exhaustive; add `_`):
  https://microsoft.github.io/windows-docs-rs/doc/windows/Media/struct.MediaPlaybackStatus.html

> Warning: the C# code passes a bare filesystem path to `new Uri(silencePath)`. In Rust the value
> given to `Uri::CreateUri` must be a real URI — build `file:///` + the path with escaping
> (spaces, `#`, `%`, non-ASCII). Do not assume a raw `C:\...` path works. (Design trap,
> not a docs claim; test on the target path.)

## 2. DisplayUpdater, thumbnail, timeline

    let updater = smtc.DisplayUpdater()?;
    updater.SetType(MediaPlaybackType::Music)?;             // SetType(MediaPlaybackType); consts: Unknown/Music/Video/Image
    let music = updater.MusicProperties()?;                 // MusicProperties() -> Result<MusicDisplayProperties>
    music.SetTitle(&HSTRING::from(title))?;
    music.SetArtist(&HSTRING::from(artist))?;
    music.SetAlbumArtist(&HSTRING::from(app_name))?;
    music.SetAlbumTitle(&HSTRING::from(album))?;

    // thumbnail:
    let file = StorageFile::GetFileFromPathAsync(&HSTRING::from(art_path))?.await?;   // see 2.1
    let thumb = RandomAccessStreamReference::CreateFromFile(&file)?;
    updater.SetThumbnail(&thumb)?;                          // SetThumbnail<P0: Param<RandomAccessStreamReference>>
    // ...or clear it (C# Thumbnail = null):
    updater.SetThumbnail(None::<&RandomAccessStreamReference>)?;
    updater.Update()?;

- `Type()/SetType(MediaPlaybackType)`, `Thumbnail() -> Result<RandomAccessStreamReference>`,
  `SetThumbnail<P0: Param<RandomAccessStreamReference>>`, `MusicProperties() -> Result<MusicDisplayProperties>`,
  `CopyFromFileAsync(MediaPlaybackType, Param<StorageFile>) -> Result<IAsyncOperation<bool>>`,
  `ClearAll() -> Result<()>`, `Update() -> Result<()>`:
  https://microsoft.github.io/windows-docs-rs/doc/windows/Media/struct.SystemMediaTransportControlsDisplayUpdater.html
  (Learn: `ClearAll()` "Clears out all of the media metadata"; `Update()` "Updates the metadata":
  https://learn.microsoft.com/en-us/uwp/api/windows.media.systemmediatransportcontrolsdisplayupdater )
- `MusicDisplayProperties`: `Title()/SetTitle(&HSTRING)`, `Artist()/SetArtist(&HSTRING)`,
  `AlbumArtist()/SetAlbumArtist(&HSTRING)`, `AlbumTitle()/SetAlbumTitle(&HSTRING)`,
  plus `TrackNumber/SetTrackNumber(u32)`, `AlbumTrackCount/SetAlbumTrackCount(u32)`, `Genres() -> Result<IVector<HSTRING>>`:
  https://microsoft.github.io/windows-docs-rs/doc/windows/Media/struct.MusicDisplayProperties.html
- `MediaPlaybackType` newtype consts `Unknown, Music, Video, Image`:
  https://microsoft.github.io/windows-docs-rs/doc/windows/Media/struct.MediaPlaybackType.html
- `RandomAccessStreamReference::CreateFromFile<P0: Param<IStorageFile>> -> Result<RandomAccessStreamReference>`;
  also `CreateFromUri<P0: Param<Uri>>`, `CreateFromStream<P0: Param<IRandomAccessStream>>`:
  https://microsoft.github.io/windows-docs-rs/doc/windows/Storage/Streams/struct.RandomAccessStreamReference.html

### 2.1 Async: `.await` vs `.join()` vs `GetResults()`

`StorageFile::GetFileFromPathAsync(path: &HSTRING) -> Result<IAsyncOperation<StorageFile>>`
(associated function on `StorageFile`):
https://microsoft.github.io/windows-docs-rs/doc/windows/Storage/struct.StorageFile.html
(Learn: GetFileFromPathAsync returns a `StorageFile` for the specified file:
https://learn.microsoft.com/en-us/uwp/api/windows.storage.storagefile )

`IAsyncOperation<T>` (windows-future 0.3.2, the version paired with windows 0.62.2 — see section 5)
implements `IntoFuture`, and also offers `join() -> Result<T>` ("Waits for the IAsyncOperation
to finish"), `when(FnOnce(Result<T>))`, and the raw WinRT `GetResults() -> Result<T>`:
https://docs.rs/windows-future/0.3.2/windows_future/struct.IAsyncOperation.html

Rules from the windows-future README (master; same contract):

- `.await` = "Wait within a Rust async function"; `join()` = "Block a thread that does not need
  to pump UI work"; `when(callback)` = "Receive a result without blocking".
- "Choose one style per operation: WinRT permits assigning its completion handler only once.
  Do not block a UI thread with `join`."
  https://raw.githubusercontent.com/microsoft/windows-rs/master/crates/libs/future/readme.md

So: `.await?` inside an async fn, or `.join()?` on a dedicated blocking thread. Calling
`GetResults()` directly (before completion, or instead of await/join) is the classic trap.

### 2.2 Clearing the thumbnail

Yes — null is representable. `windows-core` implements `Param<T> for Option<&T>` where `None`
becomes a zeroed (null) interface pointer (`None => zeroed()`):
https://raw.githubusercontent.com/microsoft/windows-rs/master/crates/libs/core/src/param.rs

Hence `updater.SetThumbnail(None::<&RandomAccessStreamReference>)?` is the Rust spelling of
C# `updater.Thumbnail = null`. (Verify the exact `Option` spelling against the pinned
windows-core version — it is a generated-API detail.) For the disconnect path you can
alternatively call `updater.ClearAll()?` then `updater.Update()?` (Learn: ClearAll clears
all metadata — broader than just the thumbnail):
https://learn.microsoft.com/en-us/uwp/api/windows.media.systemmediatransportcontrolsdisplayupdater

Do **not** use the `Thumbnail()` getter to test emptiness — keep the Rust-side "last art path"
state exactly like the C# `_lastArtPath`.

### 2.3 Timeline

    let tl = SystemMediaTransportControlsTimelineProperties::new()?;
    tl.SetStartTime(TimeSpan::from(Duration::ZERO))?;
    tl.SetEndTime(TimeSpan::from(Duration::from_millis(duration_ms as u64)))?;
    tl.SetMinSeekTime(TimeSpan::from(Duration::ZERO))?;
    tl.SetMaxSeekTime(TimeSpan::from(Duration::from_millis(duration_ms as u64)))?;
    tl.SetPosition(TimeSpan::from(Duration::from_millis(position_ms.clamp(0, duration_ms) as u64)))?;
    smtc.UpdateTimelineProperties(&tl)?;

- `new() -> Result<Self>`; `StartTime/EndTime/MinSeekTime/MaxSeekTime/Position` getters all
  `-> Result<TimeSpan>` with matching `SetX(TimeSpan) -> Result<()>` setters:
  https://microsoft.github.io/windows-docs-rs/doc/windows/Media/struct.SystemMediaTransportControlsTimelineProperties.html
- `UpdateTimelineProperties<P0: Param<SystemMediaTransportControlsTimelineProperties>> -> Result<()>`:
  https://microsoft.github.io/windows-docs-rs/doc/windows/Media/struct.SystemMediaTransportControls.html
- `TimeSpan` is a struct with public field `Duration: i64` (100 ns ticks) with
  `From<Duration>` and `From<TimeSpan> for Duration`:
  https://microsoft.github.io/windows-docs-rs/doc/windows/Foundation/struct.TimeSpan.html
  Warning: there is no `from_millis`; convert via `Duration` (and do the C# clamp on the ms
  values before converting, with checked casts).

## 3. Events: ButtonPressed + PlaybackPositionChangeRequested

    let btn_token = smtc.ButtonPressed(TypedEventHandler::new(
        move |_sender: Ref<SystemMediaTransportControls>,
              args: Ref<SystemMediaTransportControlsButtonPressedEventArgs>| -> Result<()> {
            let _ = tx2.send(SmtcEvent::Button(args.Button()?));
            Ok(())
        }))?;

    let seek_token = smtc.PlaybackPositionChangeRequested(TypedEventHandler::new(
        move |_sender: Ref<SystemMediaTransportControls>,
              args: Ref<PlaybackPositionChangeRequestedEventArgs>| -> Result<()> {
            let pos = Duration::from(args.RequestedPlaybackPosition()?);
            let _ = tx3.send(SmtcEvent::Seek(pos));
            Ok(())
        }))?;
    // shutdown, in reverse order, before dropping smtc/player:
    smtc.RemoveButtonPressed(btn_token)?;
    smtc.RemovePlaybackPositionChangeRequested(seek_token)?;

- Registration signatures (both `-> Result<i64>`, token = i64) and removals
  `RemoveButtonPressed(token: i64)`, `RemovePlaybackPositionChangeRequested(token: i64)`:
  https://microsoft.github.io/windows-docs-rs/doc/windows/Media/struct.SystemMediaTransportControls.html
- `TypedEventHandler::new<F>(invoke: F) -> Self where F: Fn(Ref<'_, TSender>, Ref<'_, TResult>) -> Result<()> + Send + 'static`
  — note the `Ref<'_, _>` parameters (this is the 0.62 spelling; older versions used `&T`):
  https://microsoft.github.io/windows-docs-rs/doc/windows/Foundation/struct.TypedEventHandler.html
- `SystemMediaTransportControlsButtonPressedEventArgs::Button() -> Result<SystemMediaTransportControlsButton>`;
  the button type is a newtype struct with consts `Play, Pause, Stop, Record, FastForward, Rewind, Next, Previous, ChannelUp, ChannelDown`:
  https://microsoft.github.io/windows-docs-rs/doc/windows/Media/struct.SystemMediaTransportControlsButtonPressedEventArgs.html
  https://microsoft.github.io/windows-docs-rs/doc/windows/Media/struct.SystemMediaTransportControlsButton.html
- `PlaybackPositionChangeRequestedEventArgs::RequestedPlaybackPosition() -> Result<TimeSpan>`:
  https://microsoft.github.io/windows-docs-rs/doc/windows/Media/struct.PlaybackPositionChangeRequestedEventArgs.html

Lifetime/token semantics:

- The COM event source holds the handler alive after registration; dropping the Rust
  `TypedEventHandler` value does **not** unregister it. You must keep the `i64` token and
  call `RemoveX(token)` — mirroring C# `-=` (which the C# code never does, but Rust shutdown
  ordering needs it: remove handlers, stop loop, drop/Close player).
- The handler closure must be `Send + 'static`: capture a clonable sender
  (`tokio::sync::mpsc::Sender`, or `std::sync::mpsc::Sender` on the dedicated thread), never
  borrowed/`!Send` state. The `TypedEventHandler` wrapper itself is `!Send`/`!Sync`
  (auto-trait section of its docs page above) — construct and pass it on the registering
  thread; only the i64 token is freely movable.
- What thread do callbacks arrive on? Microsoft Learn's class page only says the events
  "occur when a button is pressed" / "when the user modifies the playback position" — no
  thread guarantee is documented:
  https://learn.microsoft.com/en-us/uwp/api/windows.media.systemmediatransportcontrols
  Combined with the Agile/MTA metadata in section 4, treat callbacks as arriving on an arbitrary
  thread-pool (MTA) thread: the closure must be `Send`, synchronous, non-blocking, and must
  never `.await`. Forward an owned event enum over a channel (the Rust equivalent of C#'s
  fire-and-forget `_ = HandleSeekAsync(args)`); do ADB work in the tokio task that owns the
  receiver. Never block a callback on `join()`/lock-held ADB calls.

## 4. Threading / agility — the decision that shapes the port

### 4.1 What the WinRT metadata says (primary)

Microsoft Learn class pages print the WinRT attributes verbatim:

- `MediaPlayer`: `[MarshalingBehavior(MarshalingType.Agile)] [Threading(ThreadingModel.Both)]`
  https://learn.microsoft.com/en-us/uwp/api/windows.media.playback.mediaplayer
- `SystemMediaTransportControls`: `[MarshalingBehavior(MarshalingType.Agile)] [Threading(ThreadingModel.MTA)]`
  https://learn.microsoft.com/en-us/uwp/api/windows.media.systemmediatransportcontrols
- `SystemMediaTransportControlsDisplayUpdater`: Agile + Both:
  https://learn.microsoft.com/en-us/uwp/api/windows.media.systemmediatransportcontrolsdisplayupdater
- `SystemMediaTransportControlsTimelineProperties`: Agile + Both:
  https://learn.microsoft.com/en-us/uwp/api/windows.media.systemmediatransportcontrolstimelineproperties
- `MediaSource` (Windows.Media.Core): Agile + Both:
  https://learn.microsoft.com/en-us/uwp/api/windows.media.core.mediasource

Agile = the object can be used from any apartment without marshaling to its creator thread;
Both/MTA = it is happy on MTA (thread-pool) threads. This is exactly why the C# version works
from .NET thread-pool threads with no STA, and why the Rust types are `Send`+`Sync`:
the 0.62 docs list `impl Send`/`impl Sync` for `MediaPlayer`, `SystemMediaTransportControls`,
`SystemMediaTransportControlsDisplayUpdater`, and `MusicDisplayProperties`
(e.g. https://microsoft.github.io/windows-docs-rs/doc/windows/Media/Playback/struct.MediaPlayer.html ),
though some of those impls are feature-gated (e.g. `MediaSource`: "impl Send for MediaSource —
Available on crate feature Media_Playback only":
https://microsoft.github.io/windows-docs-rs/doc/windows/Media/Core/struct.MediaSource.html ).

### 4.2 What still bites in Rust: COM apartment initialization is per-thread

`Send`/`Sync` only makes the types *movable*; it does not initialize COM on the receiving
thread. `RoInitialize(RO_INIT_TYPE)` is `unsafe` and "must be called before using any other
Windows Runtime APIs on the thread"
(https://microsoft.github.io/windows-docs-rs/doc/windows/Win32/System/WinRT/fn.RoInitialize.html ,
via Context7). The windows-future README makes the same point for thread-pool workers:
"`spawn` does not initialize COM. To deliver apartment-bound native completion callbacks from
its workers, establish an MTA (for example, with `windows_core::init_mta()`) and keep the
handler's apartment initialized and dispatching calls"
(https://raw.githubusercontent.com/microsoft/windows-rs/master/crates/libs/future/readme.md ;
`init_mta()` is the newer windows-core wrapper — on 0.62 use `RoInitialize`/`CoInitializeEx`
with `COINIT_MULTITHREADED`:
https://microsoft.github.io/windows-docs-rs/doc/windows/Win32/System/Com/fn.CoInitializeEx.html ).

Tokio multi-thread workers are **not** COM-initialized, and a task can migrate between
workers at every await point. Calling WinRT APIs directly from arbitrary tokio tasks is
therefore the #1 porting risk (expect activation / changed-mode failures), even though the
C# original "just works" (the CLR initializes its thread pool as MTA).

### 4.3 Recommended shape: one dedicated MTA thread + channels

    tokio runtime --(std::sync::mpsc cmds)--> thread "smtc"        thread "smtc" --(tokio mpsc events)--> tokio ADB task
                  RoInitialize(MTA) once; owns MediaPlayer/SMTC/handlers for its whole life;
                  loops on Command::{SetTrack{...}, SetArt{path}, Clear, PlayState, Timeline, Shutdown}
    tokio side: SMTC callbacks send SmtcEvent directly into a tokio::sync::mpsc::UnboundedSender
                (clone is Send) — no extra forwarding thread needed.
    thumbnail load on the smtc thread: StorageFile::GetFileFromPathAsync(&p)?.join()?  (blocking is fine here)
    shutdown: send Shutdown -> thread removes event tokens -> player.Close() -> RoUninitialize -> join thread.
              (Mirrors C# StopAsync: cancel+await polling loop BEFORE disposing the player.)

- The dedicated thread does every `Result`-returning WinRT call, so COM init, token removal,
  and `Close()` ordering are all on one thread — no locking needed around the COM objects.
- Callbacks only extract `Button()` / `RequestedPlaybackPosition()` into owned values and
  channel-send them; all ADB/network work stays in tokio.
- Alternative (works, but fragile): single-threaded tokio runtime + `RoInitialize` on that
  thread before creating objects. Still couples executor lifetime to COM init and tempts
  `.join()` on the executor thread. Not recommended.

## 5. Crate version, features, MSRV, build notes

For windows 0.62.2 (crates.io metadata: `rust_version = "1.82"`, edition 2021;
dependency `windows-future ^0.3.2`):
https://crates.io/api/v1/crates/windows/0.62.2 and
https://crates.io/api/v1/crates/windows/0.62.2/dependencies

    # pin EXACTLY — generated projections change signatures between minor versions (see 7.11)
    windows = { version = "=0.62.2", features = [
        "Media",            # SystemMediaTransportControls, DisplayUpdater, MusicDisplayProperties, TimelineProperties
        "Media_Playback",   # MediaPlayer, MediaPlaybackCommandManager (also gates MediaSource Send/Sync)
        "Media_Core",       # MediaSource
        "Storage",          # StorageFile
        "Storage_Streams",  # RandomAccessStreamReference
        "Foundation",       # Uri, TypedEventHandler, TimeSpan, HSTRING (pulled in transitively by Media, listed for clarity)
    ] }
    windows-future = "=0.3.2"   # direct dep if you use .await/.join() on IAsyncOperation

Feature names and their implication chain (`Media = ["Foundation"]`, `Media_Playback = ["Media"]`,
`Storage_Streams = ["Storage"]`, ...) are listed on the docs.rs feature page for 0.62.2
(https://docs.rs/crate/windows/0.62.2/features) and in the crate manifest
(https://raw.githubusercontent.com/microsoft/windows-rs/master/crates/libs/windows/Cargo.toml ;
note master is already at 0.101.0 / rust-version 1.85 / edition 2024 —
https://crates.io/api/v1/crates/windows/0.101.0 — which is why pinning matters).

Build notes for a single-file exe:

- Target `x86_64-pc-windows-msvc` (the docs.rs platform for this crate); narrow feature set
  keeps compile time and binary size sane.
- WinRT itself needs no redistributable files at runtime (in-box Windows APIs) — the only
  external file remains `silence.wav`, exactly as in C# `ResolveSilencePath`. Port option:
  `include_bytes!` embed + write-once to the data dir to preserve the C# semantics.
- Commit `Cargo.lock`; a `cargo update` across a windows minor can silently break every
  signature in this file (getters/setters/`Ref`/`Param` spellings all churn).

## 6. Fallback feasibility: minimal C++/WinRT shim (only if windows-rs fails)

Feasible, and the shape is small — but it trades a pure-Rust build for an MSVC/C++ build
step. C++/WinRT is "an entirely standard C++ language projection ... header-file-based library"
usable with "any standards-compliant C++17 compiler", distributed via NuGet, with the
`cppwinrt.exe` projection generator producing the `winrt::Windows::Media::...` headers:
https://raw.githubusercontent.com/microsoft/cppwinrt/master/README.md
(docs hub: https://aka.ms/cppwinrt)

Shape:

    rust-smtc/
      build.rs        runs cppwinrt.exe -name Windows.Media.Playback -name Windows.Media.Core
                      -name Windows.Storage.Streams ... (fetches/caches generated headers),
                      then compiles cpp/shim.cpp with the `cc` crate (MSVC) -> static lib
      cpp/shim.cpp    window-shim implementation (internal winrt::MediaPlayer etc.)
      cpp/shim.h      flat extern "C" ABI below
      src/main.rs     extern "C" declarations; dedicated thread calls them; callbacks -> channel

Flat C ABI exposed by the shim (all strings as UTF-16 (const char16_t*, len) or
null-terminated; all times as int64_t milliseconds — no HSTRING/COM types cross the boundary):

    typedef void (*smtc_event_cb)(void* ctx, int kind /*0=button,1=seek*/, int button, int64_t pos_ms);
    void* smtc_create(smtc_event_cb cb, void* ctx);              // init_apartment(MTA) on owning thread; wires ButtonPressed/PlaybackPositionChangeRequested
    void  smtc_set_source_file(void* h, const char16_t* path);   // MediaPlayer + MediaSource from file URI
    void  smtc_set_track(void* h, const char16_t* title, ..., const char16_t* art_path_or_null);
    void  smtc_set_timeline(void* h, int64_t dur_ms, int64_t pos_ms);
    void  smtc_set_playing(void* h, int playing);
    void  smtc_destroy(void* h);                                  // revoke tokens -> Close() player -> drop

Rust side: the dedicated thread from 4.3 calls these; callbacks are `extern "C" fn` shims
that only build an owned `SmtcEvent` and channel-send (must be panic-free across the FFI
boundary).

Costs/risks of the fallback: requires Visual Studio Build Tools (MSVC) + Windows SDK +
`cppwinrt.exe` generation step in `build.rs` (no longer a pure `cargo build`); generated
projection headers are huge and slow to compile; manual UTF-16/duration/token bookkeeping
and apartment init/teardown ordering move from the crate into hand-written C++. Given the
section 4 metadata (Agile + Both/MTA, `Send`/`Sync` impls) the windows-rs route is expected
to work — keep this as insurance only, triggered if activation or event registration
misbehaves on the target.

## 7. Semantic traps for the port (checklist)

1. **Getter/setter split.** C# `obj.Prop = x` becomes `obj.SetProp(x)?`; reads are `obj.Prop()?`.
   Every call is `Result<...>` — no exceptions, propagate or log-and-continue like the C# loop.
2. **Async completion style is one-shot.** `.await` (IntoFuture), `.join()`, `when()`, or the
   Completed handler — pick one per operation; WinRT allows setting the completion handler
   only once (windows-future README, 2.1). `GetResults()` before completion is a trap.
3. **Interface casting via `Param<T>`.** Setters take `Param<IMediaPlaybackSource>` /
   `Param<IStorageFile>` / `Param<RandomAccessStreamReference>`, not the concrete types —
   pass `&source` / `&file` / `&thumb` and let `CanInto` sort it out (signatures in 1-2).
4. **Null handling.** Interface null = `None::<&T>` through `Option<&T>: Param<T>`
   (windows-core param.rs, 2.2). HSTRING settings take `&HSTRING` — use empty `HSTRING`,
   not null. Don't probe the `Thumbnail()` getter to detect "no art"; keep last-path state.
5. **Event tokens are not RAII.** Registration returns `i64`; dropping the handler wrapper
   does not unregister. Store tokens, `RemoveX(token)` on shutdown, remove before closing
   the player. The wrapper type is `!Send`/`!Sync`; the closure must be `Send + 'static`.
6. **Callbacks are synchronous and thread-agnostic.** Closure returns `Result<()>`; no
   `.await`, no blocking ADB. Extract owned values, channel-send, continue (Learn documents
   no callback thread — section 3).
7. **"Enums" are const-carrying newtypes** (`i32` structs) in 0.62 — `MediaPlaybackStatus::Playing`,
   `SystemMediaTransportControlsButton::Next`, `MediaPlaybackType::Music`. Matches need `_`.
8. **TimeSpan is raw 100 ns ticks** (`i64 Duration` field, `From<Duration>`/`Into<Duration>`);
   no `from_millis`. Clamp in ms first, convert with checked casts (2.3).
9. **`&HSTRING` parameters.** `SetTitle(&HSTRING::from(s))` — temporaries are fine within the
   call, but keep owned `HSTRING`s when storing strings for later polls.
10. **COM init is per-thread, not per-object.** `RoInitialize(MTA)` (or newer `init_mta()`)
    must run on the thread that first touches WinRT and stay initialized for that thread's
    life; tokio workers don't have it (4.2). `spawn` in windows-future does not init COM either.
11. **Version churn.** windows is pre-1.0 with generated APIs: TypedEventHandler closures take
    `Ref<'_, T>` in 0.62 (not `&T`), setter/getter shapes and feature gating move between
    minors. Pin `=0.62.2` (+ `windows-future =0.3.2`), commit Cargo.lock, re-verify sections
    1-3 signatures if you bump.
12. **Features gate more than types.** Missing `Media_Playback` etc. means missing types *and*
    missing `Send`/`Sync` impls (e.g. `MediaSource`) — failures surface at the thread/channel
    boundary, far from the cause. List features explicitly (section 5).
13. **File URIs for the audio source.** `MediaSource::CreateFromUri` needs a properly escaped
    `file:///` URI for `silence.wav`; the thumbnail path via `StorageFile` takes a plain path —
    don't mix the two conventions up.
14. **Dispose ordering.** Mirror C#: stop and join the loop/thread first, remove event
    handlers, then `player.Close()` (the Rust spelling of the C# `Dispose()` path —
    `Close()` is exposed on `MediaPlayer`: section 1 docs link). Dropping while callbacks are
    in flight is the race the C# `StopAsync` comment warns about.
15. **`DisplayUpdater.MusicProperties()` is a live properties object**, not a snapshot struct:
    fetch it, set the four strings, `Update()` — every poll, exactly like C#. `ClearAll()`
    exists but clears *everything*, so prefer field-clearing + `SetThumbnail(None)` to match
    the disconnect behavior one-for-one.
16. **Volume/looping are plain setters with plain values** — `SetVolume(0.0)` (`f64`),
    `SetIsLoopingEnabled(true)` — no surprises, but note .NET `Volume = 0.0` is
    `SetVolume(0.0)?` (range is the WinRT `double` volume, unchanged).