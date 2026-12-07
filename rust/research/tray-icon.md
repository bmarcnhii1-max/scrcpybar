# Tray icon / single-instance / autorun / console — Rust port research

Scope: port of `ScrcpyBar.Bridge\TrayApp.cs` (WinForms `NotifyIcon` + `ContextMenuStrip`,
WinForms timer pinging `http://127.0.0.1:39281/api/track` every 4 s, balloon tips, first-run
`SetupForm`, Discord check synced on `DropDownOpening`, HKCU Run autostart) and the
`Program.cs` parts: named mutex `ScrcpyBar.Bridge.SingleInstance`, `--console` →
`AttachConsole(-1)` ([STAThread] Main, WinExe), windowless mode = WinForms message loop on
the main thread + ASP.NET host on a thread-pool task.

Method: Context7 first (`/tauri-apps/tray-icon`, Microsoft `windows` docs index — both
resolved and queried), then docs.rs / crate GitHub repos as primary sources. Every load-bearing
claim below cites a URL. Versions seen on docs.rs at research time (2026-12-07): `tray-icon 0.28.0`,
`muda 0.22.2`, `winit 0.30.13`, `windows 0.101.0` — pin whatever you choose in `Cargo.lock` and
re-check the few `dev`-branch behaviours flagged below against the pinned release. Note: Context7
has **no** index for `muda` (its resolver maps "muda" → NVIDIA CUDA), so all muda claims are from
docs.rs/GitHub directly. One name collision to know: the port has nothing to do with NVIDIA CUDA.

## Recommended approach (TL;DR)

1. **Crates:** `tray-icon` (which re-exports `muda` as `tray_icon::menu` — depend on `tray_icon::menu::*`
   **only**, never add your own `muda` dep; see §1.5) + `winit` for the event loop + `windows` for
   mutex/registry/console. Decode the embedded PNG to RGBA once (`image` crate, or pre-decode offline
   and embed raw RGBA) → `Icon::from_rgba`.
2. **Threads (mirror the C# shape):** main thread = winit `EventLoop` (no window ever created),
   tray icon + menu created on that thread after the loop starts. Tokio multi-thread runtime on
   other threads runs axum. **Nothing tray/muda-related may be touched from Tokio threads** —
   both `TrayIcon` and muda items are `Rc<RefCell<…>>` (not `Send`). Tokio → tray traffic goes
   through `EventLoopProxy::send_event(Command::…)`; tray/menu events reach the loop either via
   `TrayIconEvent::set_event_handler` / `MenuEvent::set_event_handler` forwarding to the proxy
   (documented pattern) **or** the global crossbeam receivers — pick exactly one mechanism per
   crate, because setting a handler starves the receiver.
3. **Menu-open sync:** there is **no menu-open / DropDownOpening event** in muda/tray-icon.
   Replicate C#'s `discordItem.DropDownOpening` sync by disabling the built-in menu display
   (`with_menu_on_right_click(false)`, also left=false), handling `TrayIconEvent::Click{Right,Up}`
   yourself: sync checkmarks/text/enabled from shared service state, then call `tray.show_menu()`.
4. **Checkboxes:** muda `CheckMenuItem` **auto-toggles itself before** emitting `MenuEvent`
   (verified in muda source, §1.4). On the click event, take the intended value from
   `item.is_checked()`, apply it to the authoritative service/registry, then force
   `item.set_checked(service_state)` to re-sync — exactly the C# "toggle from service state"
   fix, preserved.
5. **Mutex:** `CreateMutexW(None, true, w!("ScrcpyBar.Bridge.SingleInstance"))` (no `Global\`
   prefix = session-local, same as the C# `new Mutex(true, name)`), keep the handle alive for the
   process lifetime, detect the duplicate by `ERROR_ALREADY_EXISTS` from `GetLastError`
   immediately after the call.
6. **Console:** `#![windows_subsystem = "windows"]` (C# WinExe equivalent) + in `--console`
   mode call `AttachConsole(u32::MAX)` as the *very first thing* in `main`, then defensively
   reopen `CONOUT$`/`CONERR$` with `SetStdHandle` before initialising any logger. Fallback if
   stdout/ctrl-c misbehave: drop the attribute and `FreeConsole()` in tray mode (§4).
7. **Autorun:** `RegOpenKeyExW(HKEY_CURRENT_USER, Run, …KEY_SET_VALUE|KEY_QUERY_VALUE)` →
   `RegSetValueExW(…, REG_SZ, wide_bytes_with_nul)` / `RegDeleteValueW` / `RegCloseKey`.
   Read-back for the checkmark via `RegGetValueW` (§5).

---

## 1. tray-icon + muda API surface

### 1.1 Icon from embedded PNG: decode to RGBA first — tray-icon does not decode PNG

`tray-icon`'s `Icon::from_rgba(rgba: Vec<u8>, width: u32, height: u32) -> Result<Icon, BadIcon>`
requires raw 32 bpp RGBA with `width*height == rgba.len()/4`; it calls Windows `CreateIcon`
underneath. Sources: https://docs.rs/tray-icon/latest/tray_icon/struct.Icon.html ·
https://github.com/tauri-apps/tray-icon/blob/dev/src/icon.rs ·
Windows impl: https://github.com/tauri-apps/tray-icon/blob/dev/src/platform_impl/windows/icon.rs

So the embedded PNG must be decoded by something else. The crate's own examples do exactly that
with the `image` crate (`image::open(path)?.into_rgba8()`, then `dimensions()`/`into_raw()`):
https://github.com/tauri-apps/tray-icon/blob/dev/examples/winit.rs ·
https://github.com/tauri-apps/tray-icon/blob/dev/examples/egui.rs

For an embedded asset: `image::load_from_memory(include_bytes!("icon.png"))?.into_rgba8()`.
Alternatives worth considering to keep the prod binary lean: pre-decode the PNG offline (build
script or checked-in asset) to raw RGBA bytes and `include_bytes!` those — `Icon::from_rgba`
then needs no `image` dependency at runtime. Prefer a 32×32 (or larger, e.g. 64/128 and let
Windows scale — tray slot is 16–32 px depending on DPI; C# builds a 32×32 icon) source.

Windows-only alternatives exist but are usually worse here:
`Icon::from_resource(ordinal: u16, size)` / `Icon::from_resource_name(name, size)` load an
`IMAGE_ICON` resource via `LoadImageW` from the exe module
(https://docs.rs/tray-icon/latest/tray_icon/struct.Icon.html,
https://github.com/tauri-apps/tray-icon/blob/dev/src/platform_impl/windows/icon.rs).
That expects a real `.ico` resource — i.e. a build-time resource step (winres/embed-resource)
and an `.ico` asset, not a bare PNG. `Icon::from_path` (Windows-only) uses
`LoadImageW(..., LR_LOADFROMFILE)` — again an `.ico` file, not PNG. Recommendation: PNG →
RGBA → `from_rgba`, and (separately, optional) embed an `.ico` as the *exe* icon resource for
Explorer/Task Manager; tray icon does not need it.

### 1.2 Building the tray icon; tooltip updates

Builder pattern (`with_menu(Box<dyn ContextMenu>)`, `with_icon`, `with_tooltip`):
https://docs.rs/tray-icon/latest/tray_icon/struct.TrayIconBuilder.html ·
https://github.com/tauri-apps/tray-icon/blob/dev/README.md

Runtime updates (all on the owning thread, §2): `TrayIcon::set_tooltip(Option<S>)`,
`set_icon(Option<Icon>)`, `set_menu(Option<Box<dyn ContextMenu>>)`, `set_visible(bool)`,
`set_show_menu_on_left/right_click(bool)`, `show_menu()`:
https://docs.rs/tray-icon/latest/tray_icon/struct.TrayIcon.html ·
https://github.com/tauri-apps/tray-icon/blob/dev/src/lib.rs

Windows tooltip caveat: `szTip` in `NOTIFYICONDATAW` caps at ~127 UTF-16 chars; tray-icon
truncates (its Windows impl copies at most 128 wide units) —
https://github.com/tauri-apps/tray-icon/blob/dev/src/platform_impl/windows/mod.rs ·
Win32 struct: https://learn.microsoft.com/en-us/windows/win32/api/shellapi/ns-shellapi-notifyicondataw
("ScrcpyBar — работает" is far below the limit; don't paste URLs with tokens into it).

Stable identity (optional but cheap): `.with_guid(u128)` sets `NIF_GUID` so Windows keeps the
icon's pinned/hidden state across binary moves/updates; without it identity is exe-path +
counter. Docs spell out the signing caveat:
https://docs.rs/tray-icon/latest/tray_icon/struct.TrayIconBuilder.html#method.with_guid ·
https://github.com/tauri-apps/tray-icon/blob/dev/src/lib.rs (TrayIconAttributes::guid).

**Gap vs C#:** tray-icon has **no balloon-tip / notification API** (`ShowBalloonTip` in
TrayApp.cs has no equivalent — grep of the crate surface shows `set_visible`, no notify method).
Startup-error / "bridge running" balloons need a substitute: `MessageBoxW` (windows crate),
opening the dashboard, a log file, or a WinRT toast (heavy; probably not worth it). Decide
explicitly; don't assume parity.

### 1.3 Events: tray click/double-click, menu clicks

`TrayIconEvent` (`#[non_exhaustive]`, needs a wildcard arm): `Click{ id, position, rect, button,
button_state }`, `DoubleClick{…}` (**Windows only**), `Enter`, `Move`, `Leave`:
https://docs.rs/tray-icon/latest/tray_icon/enum.TrayIconEvent.html ·
https://github.com/tauri-apps/tray-icon/blob/dev/src/lib.rs

Two mutually exclusive delivery mechanisms (both are process-global):
- Receiver: `TrayIconEvent::receiver()` → crossbeam `TrayIconEventReceiver`
  (`recv`/`try_recv`/`recv_timeout`).
- Handler: `TrayIconEvent::set_event_handler(Some(...))` — "will not receive any events if
  set_event_handler has been called with a Some value" (and vice versa for muda). Same for
  `muda::MenuEvent::receiver()` / `MenuEvent::set_event_handler`:
  https://docs.rs/muda/latest/muda/struct.MenuEvent.html ·
  https://github.com/tauri-apps/muda/blob/dev/src/menu_event.rs ·
  https://github.com/tauri-apps/tray-icon/blob/dev/README.md ("Processing tray events")

`MenuEvent` is just `{ id: MenuId }` — match on `event.id == item.id()`:
https://docs.rs/muda/latest/muda/struct.MenuEvent.html

Mapping to C#: `NotifyIcon.DoubleClick → OpenDashboard` becomes
`TrayIconEvent::DoubleClick`. Note Windows double-click is preceded by two `Click` events, so
don't also treat single left-click as "open" unless you want menu-less behaviour change; C#
opens the menu on right-click only, hence `with_menu_on_left_click(false)` (builder defaults
are `true`/`true` on Windows) —
https://docs.rs/tray-icon/latest/tray_icon/struct.TrayIconBuilder.html

### 1.4 Checkboxes: `CheckMenuItem`, and the auto-toggle trap

`CheckMenuItem::new(text, enabled, checked, accelerator)` / `with_id(...)`, then
`set_checked(bool)`, `is_checked()`, `set_text(...)`, `set_enabled(bool)`:
https://docs.rs/muda/latest/muda/struct.CheckMenuItem.html ·
https://github.com/tauri-apps/muda/blob/dev/src/items/check.rs

**Critical behaviour (verify against your pinned muda version):** in current muda source,
clicking a `CheckMenuItem` flips its state and the native `HMENU` checkmark *before*
`MenuEvent::send` is called (`MenuItemAction::Toggle` →
`state.checked = !state.checked; item.set_checked(checked); MenuEvent::send(...)`):
https://github.com/tauri-apps/muda/blob/dev/src/platform_impl/windows/mod.rs ·
https://github.com/tauri-apps/muda/blob/dev/src/items/mod.rs (MenuItemAction::Toggle)

Consequences for the port:
- Do **not** implement the toggle as `set_checked(!item.is_checked())` in the MenuEvent handler
  — `is_checked()` is already the new value.
- Correct pattern (mirrors the C# fix for the stale-checkmark bug): read intended =
  `item.is_checked()`; apply to the authority (`discord.set_enabled(intended)` /
  `set_auto_run(intended)`); then force `item.set_checked(authority_now)` so a rejected change
  (e.g. Discord not configured → item disabled) snaps the checkmark back. Keep the item
  `set_enabled(configured)` synced the same way.

Normal items: `MenuItem::new(text, enabled, accelerator)`, `set_text`/`set_enabled` for the
status line (a disabled `MenuItem` is the C# `statusItem { Enabled=false }`). Separators:
`PredefinedMenuItem::separator()`. Menu assembly: `menu.append(&item)` / `append_items(&[…])`.
Sources: https://docs.rs/muda/latest/muda/struct.MenuItem.html ·
https://docs.rs/muda/latest/muda/struct.Menu.html ·
https://github.com/tauri-apps/muda/blob/dev/README.md

### 1.5 Menu-open synchronisation: no such event — use `show_menu()` under your control

There is **no** menu-opening/about-to-show event anywhere in muda or tray-icon: `MenuEvent`
carries only an item id on activation
(https://github.com/tauri-apps/muda/blob/dev/src/menu_event.rs), and `TrayIconEvent` has no
menu-open variant (https://docs.rs/tray-icon/latest/tray_icon/enum.TrayIconEvent.html).
C#'s `discordItem.DropDownOpening` therefore has no direct equivalent. Options, in order:

**(a) Recommended — own the display:** build with `.with_menu_on_left_click(false)
.with_menu_on_right_click(false)`, and in the `TrayIconEvent::Click{ button: Right,
button_state: Up }` arm: sync everything (status text, Discord checked/enabled from service
state, autostart checked re-read from registry, First-run item visibility), then call
`tray.show_menu()`. `show_menu()` exists precisely for this: "This is useful when you want to
control when the menu is displayed, for example after updating menu items dynamically"
(https://docs.rs/tray-icon/latest/tray_icon/struct.TrayIcon.html#method.show_menu ·
https://github.com/tauri-apps/tray-icon/blob/dev/src/lib.rs).

Why the naive "sync in the click handler" fails with the defaults on: in tray-icon's Windows
wndproc, `TrayIconEvent::send(event)` runs first and *then*, if `menu_on_right_click` is set,
`show_tray_menu(...)` → `TrackPopupMenu` blocks in a nested modal loop — all synchronously
inside message dispatch
(https://github.com/tauri-apps/tray-icon/blob/dev/src/platform_impl/windows/mod.rs, wndproc
`WM_USER_TRAYICON` arm). If your handler merely forwards the event to a winit proxy, the
sync code queued behind it runs only after the menu has already been shown (and the main
thread is stuck in `TrackPopupMenu` until it closes). With the defaults off + manual
`show_menu()`, the sync in your own event arm runs *before* `TrackPopupMenu` — true
DropDownOpening semantics.

Side effects of (a) to accept: `show_menu()` blocks the tray thread in `TrackPopupMenu`'s
nested loop until the menu closes (same as WinForms modal menu pumping); menu-item
`MenuEvent`s generated while it's open are forwarded/queued and processed after close —
fine for Open/Exit/toggles. Position comes from the tray rect (`Shell_NotifyIconGetRect`),
not the cursor — acceptable and arguably more correct.

**(b) Synchronous handler:** if you keep default menu-on-click, sync inside the
`set_event_handler` closure itself (it runs inline in the wndproc, before the menu shows),
using shared atomics + muda's `snapshot` feature handles (thread-safe snapshots are the
feature's purpose: https://docs.rs/muda/latest/muda/ — "snapshot: Enables thread-safe menu
snapshot types"). More moving parts; only if (a) proves awkward on the pinned versions.

**(c) Periodic push (do anyway as a backstop):** the C# 4 s ping timer already refreshes
status text/tooltip; piggyback checkmark/enabled sync on the same cadence via proxy commands.
This bounds staleness even if a menu is opened through a path you didn't intercept, but alone
it can still show a stale Discord checkmark on first open after an API-driven toggle — the
exact C# bug. Use (a)+(c).

### 1.6 Thread-confinement of tray-icon/muda objects

`TrayIcon` is `#[derive(Clone)] pub struct TrayIcon { tray: Rc<RefCell<platform_impl::TrayIcon>> }`
— explicitly `!Send`/`!Sync`
(https://github.com/tauri-apps/tray-icon/blob/dev/src/lib.rs). muda `CheckMenuItem` likewise
holds `Rc<RefCell<PlatformMenuItem>>` plus a thread-bound `StateCell`
(https://github.com/tauri-apps/muda/blob/dev/src/items/check.rs), and muda's items module
documents values that "must be recovered with unwrap and dropped on its originating thread"
(https://github.com/tauri-apps/muda/blob/dev/src/items/mod.rs). The egui example wraps the
icon in `Rc<RefCell<Option<TrayIcon>>>` for exactly this reason
(https://github.com/tauri-apps/tray-icon/blob/dev/examples/egui.rs).

Consequence: `TrayIcon`, `Menu`, and every menu item must be created, mutated, and dropped on
one single thread — the thread that runs the Win32 message loop. Tokio workers may only send
plain-data commands/events (ids, strings, bools) across channels. (Caveat: current muda `dev`
adds a thread-safe *snapshot* projection behind the `snapshot` feature; don't design around it
unless you verify it on your pinned version.)

Also: use `tray_icon::menu::*` exclusively. "Each SemVer-incompatible version of muda has its
own handler and receiver, and a menu only sends its events to those of the version that
created it… Run `cargo tree --duplicates`" (https://github.com/tauri-apps/muda/blob/dev/README.md).
A stray second `muda` version = silently dead menu events.

---

## 2. Event loop integration with Tokio/axum

### 2.1 The constraint

tray-icon docs, verbatim platform table: Windows — backend `Shell_NotifyIconW`, "Event loop
must run on the creating thread"; macOS — must be main thread (irrelevant here except as a
warning not to copy macOS arrangements). On Windows the crate creates its own hidden
`WS_EX_NOACTIVATE|WS_EX_TRANSPARENT|WS_EX_LAYERED` window and installs a subclass proc, but
it does **not** run `GetMessage` itself — something on the creating thread must pump messages
for clicks, `TaskbarCreated` re-registration, and menu commands to arrive:
https://github.com/tauri-apps/tray-icon/blob/dev/README.md ·
https://github.com/tauri-apps/tray-icon/blob/dev/src/lib.rs (platform notes) ·
https://github.com/tauri-apps/tray-icon/blob/dev/src/platform_impl/windows/mod.rs

So a "message loop on the tray thread" (C#'s `Application.Run`) is mandatory; the only
question is who provides it. Three real-world patterns:

**Pattern A — winit/tao event loop on the main thread (documented, recommended).**
`EventLoop::<UserEvent>::with_user_event()`, forward tray+menu events into it via
`set_event_handler` + `EventLoopProxy`, create the tray at `StartCause::Init` ("We create the
icon once the event loop is actually running to prevent issues…#90"), `ControlFlow::Wait`,
no `Window` ever built:
https://github.com/tauri-apps/tray-icon/blob/dev/examples/winit.rs ·
https://github.com/tauri-apps/tray-icon/blob/dev/examples/tao.rs ·
https://github.com/tauri-apps/tray-icon/blob/dev/README.md ("Note for winit or tao users")

This mirrors C# exactly: `[STAThread] Main` owns the UI loop, the server runs elsewhere.
Tokio (`#[tokio::main(flavor = "multi_thread")]` or a manually built runtime) spawns axum on
worker threads; the blocking winit loop on main doesn't starve it. Tokio tasks that need to
touch the tray send `UserEvent::Command(…)` through a cloned `EventLoopProxy` (proxy is
`Send`/`Clone` — that's its purpose). Known costs: winit version churn (the example above is
the 0.30 `ApplicationHandler` API — `resumed/new_events/user_event` — pin it), and winit-on-Windows
being a large-ish dependency for a windowless app (its hidden message window is harmless).

**Pattern B — dedicated tray thread + hand-written Win32 pump (no winit).**
Spawn a named OS thread; create tray+menu there; loop:
`while PeekMessageW(...) { TranslateMessage; DispatchMessage }` interleaved with
`TrayIconEvent::receiver().try_recv()` / `MenuEvent::receiver().try_recv()` and a
`recv_timeout(~50 ms)` wait on your command channel — or `MsgWaitForMultipleObjects` with a
wakeup event. This is what the egui example does on Linux/GTK (spawn thread, `gtk::main()`)
and what windowless tray apps that avoid winit do on Windows. Costs: the pump/wakeup logic is
yours (a bare blocking `GetMessageW` will never wake for channel commands like a tooltip
update — you need the timeout-peek structure or a `PostMessageW` to a private window), and
`TranslateMessage` handling for menu accelerators is on you (muda notes accelerators need
`TranslateAcceleratorW` in the loop for window menus:
https://github.com/tauri-apps/muda/blob/dev/README.md).

**Pattern C — anti-pattern to avoid:** creating the tray on a Tokio worker thread and polling
`receiver().try_recv()` from a Tokio interval task. The icon's window lives on that worker,
but nobody pumps its messages (the worker is busy running tasks), so clicks/menus die
silently. Polling *receivers* from Tokio is fine only if the tray was created on a thread
that separately pumps (Patterns A/B) — and even then prefer the proxy/handler so the loop
thread itself applies mutations.

### 2.2 Recommended wiring (Pattern A sketch)

```rust
enum UserEvent {
    Tray(TrayIconEvent),
    Menu(MenuEvent),
    Cmd(TrayCmd), // SetTooltip(String), SyncFromService, Exit, …
}

enum TrayCmd { SetStatus(String), SetTooltip(String), SyncChecks, Shutdown }

// main (tray mode):
// 1) build tokio runtime, spawn axum + services; services report state via Arc<SharedState>
//    (atomics/mutex) and send TrayCmd through a cloned EventLoopProxy.
// 2) let event_loop = EventLoop::<UserEvent>::with_user_event().build()?;
//    TrayIconEvent::set_event_handler(Some(move |e| { let _ = proxy.send_event(UserEvent::Tray(e)); }));
//    MenuEvent::set_event_handler(Some(Arc::new(move |e| { let _ = proxy2.send_event(UserEvent::Menu(e)); })));
//    event_loop.run_app(&mut App { … })?;   // blocks main thread, like Application.Run
```

In `App::new_events(Init)` create tray+menu (Pattern A examples do this on all platforms;
on Windows creating before the loop runs also works, but matching the example removes a
class of start-up races). In `user_event`, apply mutations on this thread only.

Exit ordering (mirror C#'s `ExitThreadCore` comment — "Do not block the WinForms UI thread
waiting for the host: that deadlocks shutdown"): on `MenuEvent(Exit)` or `Cmd::Shutdown`:
(1) drop the `TrayIcon` (removes the icon via `Shell_NotifyIconW(NIM_DELETE)` + destroys the
hidden window — `Drop` impl:
https://github.com/tauri-apps/tray-icon/blob/dev/src/platform_impl/windows/mod.rs),
(2) signal Tokio shutdown (CancellationToken / `Handle::shutdown_timeout` from a *different*
thread or after the loop returns, with a ~5 s grace like C#), (3) exit the event loop.
Never `block_on` the axum graceful-shutdown future on the tray/main thread while the menu
nested loop or winit loop is still relying on it.

Dropping the tray on program exit also covers the "ghost icon" case; if the process is killed,
explorer cleans up on `TaskbarCreated` broadcast handling built into tray-icon (it registers
for that message itself — same source as above).

---

## 3. Single-instance mutex

API (windows crate): `CreateMutexW(lpmutexattributes: Option<*const SECURITY_ATTRIBUTES>,
binitialowner: bool, lpname: P2: Param<PCWSTR>) -> Result<HANDLE>`:
https://microsoft.github.io/windows-docs-rs/doc/windows/Win32/System/Threading/fn.CreateMutexW.html

Canonical detection: `CreateMutexW` **succeeds** even when the object already exists (it
opens it); the tell is `GetLastError() == ERROR_ALREADY_EXISTS (183)` right after the call:
https://learn.microsoft.com/en-us/windows/win32/api/synchapi/nf-synchapi-createmutexw
("If the mutex is a named mutex and the object existed before this function call…the return
value is a handle to the existing object and GetLastError returns ERROR_ALREADY_EXISTS").
In the `windows` crate the wrapper returns `Ok(handle)` in both cases, so capture the error
immediately — before any logging/allocation that might issue another Win32 call:

```rust
use windows::{core::{w, Error}, Win32::Foundation::{ERROR_ALREADY_EXISTS, CloseHandle},
              Win32::System::Threading::CreateMutexW};

let mutex = unsafe { CreateMutexW(None, true, w!("ScrcpyBar.Bridge.SingleInstance")) };
// Capture NOW, before anything else can reset last-error:
match mutex {
    Ok(handle) if Error::from_win32() == ERROR_ALREADY_EXISTS => {
        // already running: CloseHandle(handle); print/MessageBox like Program.cs; return
    }
    Ok(handle) => { /* keep `handle` alive in a static for process lifetime */ }
    Err(e) => { /* log; decide fail-open like C# (C# would throw — it doesn't catch) */ }
}
```

(`Error::from_win32()` reads `GetLastError` at call time:
https://microsoft.github.io/windows-docs-rs/doc/windows/Win32/Foundation/fn.GetLastError.html ·
`ERROR_ALREADY_EXISTS` constant page via the same index.) If your pinned `windows` version's
`Result` wrapper interferes, `windows_sys::Win32::System::Threading::CreateMutexW` returns the
raw `HANDLE` (null on failure) and you read `GetLastError()` yourself — same dance.

Ownership/lifetime rules that matter:
- `bInitialOwner=true` makes the *calling thread* the owner. A mutex is released by closing
  the last handle or process exit; you do **not** need `ReleaseMutex` from a (different)
  thread — attempting it from a non-owner thread errors. Keep the handle in a
  `static OnceLock<usize>` (store as `usize` to cross threads), close it once during orderly
  shutdown in `main` after the loops end. This matches C#'s best-effort `ReleaseMutex` +
  `Dispose` in `finally` (Program.cs) without the cross-thread hazard, since C# creates the
  mutex on the main thread and releases it there too.
- Abandoned mutex (previous owner crashed): the object is destroyed when its last handle is
  closed by the OS, so the next starter gets a fresh mutex — `WAIT_ABANDONED` semantics only
  bite code that *waits* on the mutex; we never wait, we only test existence. Nothing special
  to handle, but don't add a `WaitForSingleObject` "acquire" step.

`Global\` vs local namespace: a name with no prefix lives in the **session-local** namespace
(per logon session); `Global\Name` is machine-wide but creation requires the
`SeCreateGlobalPrivilege` (typically service/admin contexts) and can fail with
`ERROR_ACCESS_DENIED` for a standard user:
https://learn.microsoft.com/en-us/windows/win32/sysinfo/kernel-object-namespaces ·
mutex objects overview: https://learn.microsoft.com/en-us/windows/win32/sync/mutex-objects

Recommendation: **no prefix** — identical semantics to the current C# `new Mutex(true,
"ScrcpyBar.Bridge.SingleInstance", …)` (which is session-local), sufficient for the real
threat model (autostart + manual double-launch in the same session; a second session of the
same user is stopped by the 39281 port bind). Use `Global\` only if cross-session prevention
becomes a requirement, and then handle the privilege failure as "unknown state", not "free".

---

## 4. `--console` mode and the subsystem question

C# today: WinExe + `AttachConsole(-1)` (ATTACH_PARENT_PROCESS) from `start_bridge.bat` /
already-running message path (Program.cs `AttachParentConsole`).

Rust equivalents — the subsystem is a link-time PE header bit, so pick one deliberately:

**Option A (recommended, preserves C# semantics):** `#![windows_subsystem = "windows"]` on
`main.rs`. Doc: the attribute sets the PE subsystem; "windows" = no console allocated at
launch (https://doc.rust-lang.org/reference/attributes/codegen.html#windows_subsystem).
The tray-icon egui example uses the `cfg_attr(not(debug_assertions), windows_subsystem =
"windows")` variant (§4.1) (https://github.com/tauri-apps/tray-icon/blob/dev/examples/egui.rs).
In `--console` mode, first thing in `main`, before any `println!`/logger init:

```rust
use windows::Win32::System::Console::AttachConsole;
// (-1 as u32) == ATTACH_PARENT_PROCESS == u32::MAX
let _ = unsafe { AttachConsole(u32::MAX) }; // Result<()>; ignore failure like C# (no parent console / already attached)
```
Signature: https://microsoft.github.io/windows-docs-rs/doc/windows/Win32/System/Console/fn.AttachConsole.html

Then the part C# gets for free and Rust does not: after `AttachConsole`, the process's
standard handles may still be the null/invalid ones created for a GUI-subsystem process.
Defensively reopen the console streams and `SetStdHandle` them **before** initialising
tracing/`env_logger` (e.g. `CreateFileW(w!("CONOUT$"), GENERIC_WRITE, FILE_SHARE_WRITE, None,
OPEN_EXISTING, …)` → `SetStdHandle(STD_OUTPUT_HANDLE, h)`, likewise `CONERR$` →
`STD_ERROR_HANDLE`, `CONIN$` → `STD_INPUT_HANDLE`):
https://microsoft.github.io/windows-docs-rs/doc/windows/Win32/System/Console/fn.SetStdHandle.html ·
console I/O semantics: https://learn.microsoft.com/en-us/windows/win32/console/console-input-and-output-handles
This is a must-test item, not a formality: whether `println!` works immediately after
`AttachConsole` depends on when std caches the handle; reopening handles first removes the
race. Panic messages before attachment are lost either way — hence the C# file-logger
backstop carries over: log to file in GUI mode regardless.

Also verify: Ctrl-C/Ctrl-Break in attached mode (Tokio `signal::ctrl_c` / axum graceful
shutdown), and closing the parent console window (CTRL_CLOSE_EVENT) — a GUI-subsystem process
attached late may not receive signals the same way a console process does. Test with the real
`start_bridge.bat` flow; if signals misbehave, treat as a point for Option C.

**Option B — cfg_attr debug hybrid:**
`#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]` (the egui example's
line). Debug builds always get a console (stdout just works, `--console` attach is a no-op
error to ignore); release is Option A. Cheap and ergonomic; just remember debug and release
are different subsystem binaries — test the already-running message in release specifically.

**Option C — console subsystem + `FreeConsole()` in tray mode:** no attribute; in tray mode
call `FreeConsole()` early (https://microsoft.github.io/windows-docs-rs/doc/windows/Win32/System/Console/fn.FreeConsole.html),
in `--console` mode do nothing. Stdout/logic is trivially correct in both modes, and a
terminal launch keeps the parent's console (FreeConsole detaches only this process). Costs:
Explorer/autostart launch flashes a console window (and taskbar button) until `FreeConsole`
runs at startup — visible at every logon; file logger must be the sink in tray mode anyway.

`editbin /subsystem:windows` post-build is exactly Option A achieved by mutating the PE after
link — strictly worse than the attribute (extra build step, breaks signing workflows). Don't.

Whichever option: the already-running branch needs the same split as C# — `--console` →
attach + `eprintln!`/println "already running"; GUI → `MessageBoxW` (windows crate
`MessageBoxW`, https://microsoft.github.io/windows-docs-rs/doc/windows/Win32/UI/WindowsAndMessaging/fn.MessageBoxW.html)
or just return silently (tray icon of the running instance is discoverable; C# shows the box,
keep parity if cheap).

---

## 5. Autorun registry toggle (windows crate)

Current C#: HKCU `Software\Microsoft\Windows\CurrentVersion\Run`, value `ScrcpyBar` =
`"\"<exePath>\""`, presence = checked. Rust with the `windows` crate (signatures from
Context7/windows docs index):
RegOpenKeyExW → https://microsoft.github.io/windows-docs-rs/doc/windows/Win32/System/Registry/fn.RegOpenKeyExW.html ·
RegSetValueExW → https://microsoft.github.io/windows-docs-rs/doc/windows/Win32/System/Registry/fn.RegSetValueExW.html ·
RegDeleteValueW → https://microsoft.github.io/windows-docs-rs/doc/windows/Win32/System/Registry/fn.RegDeleteValueW.html ·
RegCloseKey → https://microsoft.github.io/windows-docs-rs/doc/windows/Win32/System/Registry/fn.RegCloseKey.html

```rust
use windows::{core::{w, PCWSTR}, Win32::System::Registry::*};

const RUN_KEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");

fn set_auto_run(on: bool) -> windows::core::Result<()> {
    let mut hkey = HKEY::default();
    unsafe {
        // WIN32_ERROR return: 0 == ERROR_SUCCESS. Key exists on any sane Windows; RegOpenKeyExW suffices.
        RegOpenKeyExW(HKEY_CURRENT_USER, RUN_KEY, 0,
                      KEY_SET_VALUE | KEY_QUERY_VALUE, &mut hkey).ok()?;
        let r = if on {
            let exe = std::env::current_exe()?;               // OsString path
            let wide: Vec<u16> = format!("\"{}\"", exe.display())
                .encode_utf16().chain(std::iter::once(0)).collect(); // NUL-terminated!
            let bytes = unsafe { std::slice::from_raw_parts(wide.as_ptr() as *const u8, wide.len() * 2) };
            RegSetValueExW(hkey, w!("ScrcpyBar"), None, REG_SZ, Some(bytes))
        } else {
            RegDeleteValueW(hkey, w!("ScrcpyBar"))            // ignore ERROR_FILE_NOT_FOUND (2) when absent
        };
        let _ = RegCloseKey(hkey);
        r.ok()?; Ok(())
    }
}
```

Traps: (1) `RegSetValueExW`'s `lpdata: Option<&[u8]>` for `REG_SZ` must be the **byte slice
of the NUL-terminated UTF-16** string (2 bytes per char incl. terminator) — passing a Rust
`String`'s UTF-8 bytes or an unterminated wide buffer produces a silently corrupt value.
(2) Check the `WIN32_ERROR` (`.ok()?` pattern) — the functions return error codes, not
`Result`, in most `windows` crate versions; one failing call aborts the toggle. (3) The C#
toggle is best-effort (try/catch swallow); keep that policy but re-read state after writing
and reflect reality in the checkmark. Read-back (`is_auto_run_on`) is easiest with
`RegGetValueW` (opens the key internally, presence/type query):
https://microsoft.github.io/windows-docs-rs/doc/windows/Win32/System/Registry/fn.RegGetValueW.html —
returns `ERROR_FILE_NOT_FOUND` when the value is absent ⇒ unchecked. Match C#'s exact
presence semantics (any value type counts as "on" in C# `GetValue != null`; `RegGetValueW`
with `RRF_RT_REG_SZ` would differ if someone hand-edits the value type — either accept that
or query without a type restriction).

Value content parity: `"\"<current_exe>\""` with no arguments (autostart launches GUI mode,
exactly like C# `Application.ExecutablePath`). If the port later adds `--lan` autostart, that's
a deliberate behaviour change — append args inside the quotes explicitly.

---

## 6. Mapping table: C# → Rust

| C# (TrayApp.cs / Program.cs) | Rust |
|---|---|
| `NotifyIcon{ Icon, Text, Visible }` | `TrayIconBuilder::with_icon/with_tooltip/with_menu(…)`; `Text` → tooltip (≤127 chars) |
| `BuildIcon()` GDI+ 32×32 "♪" | Embedded PNG → RGBA → `Icon::from_rgba` (or pre-decoded raw RGBA asset) |
| `ContextMenuStrip` + items/separators | `muda Menu` + `MenuItem`/`CheckMenuItem`/`PredefinedMenuItem::separator()`, `menu.append` |
| `statusItem.Text = …` (4 s ping) | Proxy `Cmd::SetStatus` → `status_item.set_text(...)` on loop thread; tooltip via `tray.set_tooltip` |
| `openItem.Click → Process.Start(url, UseShellExecute)` | `MenuEvent` id match → open URL (ShellExecuteW / `rundll32 url.dll,…` / `open` crate) — do it on loop thread or forward to Tokio |
| `_tray.DoubleClick → OpenDashboard` | `TrayIconEvent::DoubleClick` (Windows-only variant), `with_menu_on_left_click(false)` |
| `setupItem.Click → ShowSetup()` (dedupe open forms) | MenuEvent → open setup URL / future window; dedupe with an `AtomicBool` if it ever becomes a real window — never create windows off the loop thread |
| `autoRunItem.Checked = IsAutoRunOn()`; click → `SetAutoRun(!Checked)` | `CheckMenuItem` + §5 helpers; on event: intended=`is_checked()`, write registry, `set_checked(is_auto_run_on())` |
| `discordItem.DropDownOpening →` re-sync from service | No equivalent event ⇒ §1.5(a): right-click arm syncs, then `tray.show_menu()`; plus periodic sync piggybacked on ping |
| `discordItem.Click` stale-checkmark bugfix (toggle from service) | §1.4: intended from `is_checked()` (already auto-toggled), apply to service, force `set_checked(service)` |
| `exitItem.Click → Visible=false; Application.Exit()` | MenuEvent(Exit) → drop tray, signal Tokio shutdown (≤5 s grace, off-loop-thread join), exit loop |
| `_tray.ShowBalloonTip(...)` | **No tray-icon equivalent** — MessageBoxW / open dashboard / file log (decide) |
| `Application.Run(new TrayApp(...))` on [STAThread] Main; host on thread-pool | winit `EventLoop::run_app` on main (Pattern A) or dedicated tray thread pump (Pattern B); Tokio runtime on worker threads |
| `new Mutex(true, "ScrcpyBar.Bridge.SingleInstance", out granted)` | `CreateMutexW` + `ERROR_ALREADY_EXISTS` check, handle kept in `OnceLock` (§3) |
| `--console` → `AttachConsole(-1)` | `AttachConsole(u32::MAX)` first in `main` + CONOUT$ reopen (§4) |
| `Timer 4000ms` ping `/api/track` | Tokio interval task → `Cmd::SetStatus/SetTooltip` via proxy (must never touch Rc types from Tokio) |

## 7. Top risks / verify-first list

1. **Menu-open sync has no event** (§1.5): the whole Discord-check correctness story hinges on
   `menu_on_right_click(false)` + sync + `show_menu()`. Verify on the pinned tray-icon/muda
   versions with: dashboard API toggles Discord → right-click tray → checkmark must already be
   right *before* the menu paints. Also verify the auto-toggle semantics of `CheckMenuItem`
   on the pinned release (§1.4 — confirmed on `dev` source; releases can lag).
2. **Thread confinement violations compile fine and fail at runtime**: `TrayIcon`/muda items
   are `Rc` types; the compiler stops you moving them to Tokio threads, but `EventLoopProxy`
   forwarding + "create at StartCause::Init" + drop-on-loop-thread must all be respected or
   you get silent dead icons / panics on drop. Keep a hard rule: only `UserEvent`/`TrayCmd`
   plain data crosses threads. Also keep exactly one muda version in the tree
   (`cargo tree --duplicates`) or menu events vanish silently (§1.6).
3. **`--console` stdout/signals under `windows_subsystem`** (§4): `AttachConsole` alone may
   not resurrect Rust stdio (handle caching). Mitigation is cheap (attach first + `CONOUT$`
   reopen) but must be empirically verified under `start_bridge.bat`, including the
   already-running message and Ctrl-C. If it fights back, fall back to Option C
   (`FreeConsole`) and accept the autostart console flash.

Secondary notes: balloon tips have no tray-icon equivalent (§1.2); tooltip is capped at ~127
UTF-16 units; winit 0.30 API churn if Pattern A is chosen (pin `winit = "=0.30.x"`-style);
first-run `SetupForm` is WinForms — in Rust this research only covers the tray *item* that
invokes setup, not the setup window itself.