# Windows named pipe CLIENT in Rust — research for the DiscordRpcService port

Date of source checks: 2026-12-07. C# reference read first:
`D:\scrcpybar-public\ScrcpyBar.Bridge\DiscordRpcService.cs`.
Primary sources only (Microsoft Learn, docs.rs, crate repos); a URL is cited
per load-bearing claim. Local project facts: stack candidate in
`rust/DECISIONS.md` ADR-005 (tokio + windows crate), target Windows 10
19041+ in ADR-006.

## 0. What the C# code actually requires (port surface)

From `DiscordRpcService.cs`:

- Client to `\\.\\pipe\\discord-ipc-{0..9}`, tried in order, 1000 ms per
  suffix (`ConnectAsync`), all-suffixes-failed -> 10 s backoff and rescan.
- Pipe must stay open for the whole session; disconnect = Discord clears
  presence (`LoopAsync` comment).
- Frame = 8-byte LE header (opcode i32, length i32) + JSON body; length
  sanity-checked to 0..=1 MiB (`ReadFrameAsync`).
- Handshake: write opcode 0 `{v, client_id}`, then an **absolute 3 s**
  deadline (`CancellationTokenSource.CancelAfter(3s)` linked token reused
  for every frame read): opcode 3 = PING -> reply opcode 4 PONG with the
  identical body; first opcode 1 = READY, success.
- `SET_ACTIVITY` (opcode 1, nonce): write frame, then read frames under an
  **absolute 2 s** deadline until a reply whose `nonce` matches (fallback:
  body contains `SET_ACTIVITY` when no nonce echoed); PINGs interleaved are
  PONGed and the wait continues; `evt == "ERROR"` is logged, not fatal.
- **Desync rule (load-bearing):** a timeout in `SendActivityAsync` may have
  consumed a partial frame, so the stream is no longer frame-aligned ->
  throw, tear the pipe down, reconnect. Never reuse the stream after a
  mid-frame timeout.
- Strictly sequential: one loop sends, then awaits the reply; there is no
  background reader task, so PINGs are only answered while awaiting a reply.
- Reconnect loop at the top level with 10 s delay after connect/handshake/
  serve failure; 5 s poll while disabled.

So the transport must provide: (1) fast-fail on absent pipe, bounded wait on
busy pipe, per suffix; (2) byte-stream reads/writes; (3) a read that can be
abandoned at an absolute deadline and the connection dropped, with the
pending I/O safely discarded.

## 1. Option A — `windows` crate, synchronous CreateFileW + ReadFile/WriteFile

Exact shapes in `windows` 0.101.0 (tag `101` in microsoft/windows-rs):

```rust
pub unsafe fn CreateFileW<P0>(lpfilename: P0, dwdesiredaccess: u32,
    dwsharemode: FILE_SHARE_MODE,
    lpsecurityattributes: Option<*const SECURITY_ATTRIBUTES>,
    dwcreationdisposition: FILE_CREATION_DISPOSITION,
    dwflagsandattributes: FILE_FLAGS_AND_ATTRIBUTES,
    htemplatefile: Option<HANDLE>) -> windows_core::Result<HANDLE>
    where P0: Param<PCWSTR>
pub unsafe fn ReadFile(hfile: HANDLE, lpbuffer: Option<&mut [u8]>,
    lpnumberofbytesread: Option<*mut u32>,
    lpoverlapped: Option<*mut OVERLAPPED>) -> windows_core::Result<()>
pub unsafe fn WriteFile(hfile: HANDLE, lpbuffer: Option<&[u8]>,
    lpnumberofbyteswritten: Option<*mut u32>,
    lpoverlapped: Option<*mut OVERLAPPED>) -> windows_core::Result<()>
```

Enable via features `Win32_Foundation`, `Win32_Storage_FileSystem`
(CreateFileW/ReadFile/WriteFile live in `Win32::Storage::FileSystem`, gated
in source on `Win32_Foundation` +`Win32_System_IO` for ReadFile),
`Win32_Security` (SECURITY_ATTRIBUTES in the signature), `Win32_System_Pipes`,
`Win32_System_IO` (OVERLAPPED). Feature graph:
https://raw.githubusercontent.com/microsoft/windows-rs/101/crates/libs/windows/Cargo.toml
and signatures:
https://raw.githubusercontent.com/microsoft/windows-rs/101/crates/libs/windows/src/Windows/Win32/Storage/FileSystem/mod.rs ,
https://raw.githubusercontent.com/microsoft/windows-rs/101/crates/libs/windows/src/Windows/Win32/System/IO/mod.rs

Microsoft's canonical client opens with `CreateFile` (GENERIC_READ|GENERIC_WRITE,
OPEN_EXISTING), defaults to byte-read/blocking mode, and only gets
ERROR_PIPE_BUSY when the pipe exists but all instances are busy:
https://learn.microsoft.com/en-us/windows/win32/ipc/named-pipe-client

**Timeout verdict: plain synchronous calls do NOT meet the requirement.**
A blocking `ReadFile` on a non-overlapped handle cannot be timed out from
the owning thread, and `tokio::time::timeout` around `spawn_blocking` does
not help: tokio documents that spawn_blocking tasks **cannot be aborted**
once running — aborting/timeout only drops the await, the blocking read
keeps the thread (and the handle, if the task owns it) parked indefinitely:
https://docs.rs/tokio/latest/tokio/task/fn.spawn_blocking.html

Workarounds all add machinery: PIPE_NOWAIT polling, a watchdog thread that
cancels/closes a dup'd handle, or synchronous-cancel APIs. That is option C
in disguise. Sync-only is only acceptable on a dedicated thread per
connection if you also add overlapped waits (option C thread variant).

## 2. Option B — `interprocess` crate (recommended; see §5)

Crate facts: `interprocess` 2.4.11, `rust-version = "1.75"`, features
`tokio = ["dep:tokio", "async"]` (no default features), Windows deps are
`windows-sys` 0.61 + tokio >= 1.36:
https://docs.rs/crate/interprocess/latest/features and
https://raw.githubusercontent.com/kotauskas/interprocess/2.4.11/Cargo.toml

### 2a. Windows-specific Tokio API (use this one)

```rust
use interprocess::{
    ConnectWaitMode,
    os::windows::named_pipe::{pipe_mode, tokio::DuplexPipeStream},
};
use std::time::Duration;

let conn = DuplexPipeStream::<pipe_mode::Bytes>::connect_by_path_with_wait_mode(
    r"\\.\pipe\discord-ipc-0",
    ConnectWaitMode::Timeout(Duration::from_secs(1)),
).await?;
```

API/example source (2.4.11):
https://raw.githubusercontent.com/kotauskas/interprocess/2.4.11/src/os/windows/named_pipe/tokio/stream/impl/ctor.rs and
https://github.com/kotauskas/interprocess/blob/2.4.11/examples/named_pipe/tokio/stream/bytes.rs

How it works underneath (verified in the 2.4.11 source):

- First attempt is immediate: `CreateFileW` with
  GENERIC_READ|GENERIC_WRITE, share FILE_SHARE_READ|FILE_SHARE_WRITE
  (`NP_SHARE_MODE`), OPEN_EXISTING, **FILE_FLAG_OVERLAPPED**; only
  `ERROR_PIPE_BUSY` is treated as "try again after waiting", every other
  error (incl. ERROR_FILE_NOT_FOUND for an absent suffix) returns at once:
  https://raw.githubusercontent.com/kotauskas/interprocess/2.4.11/src/os/windows/named_pipe/c_wrappers.rs
- On PIPE_BUSY with a finite `ConnectWaitMode::Timeout`, the wait runs in
  `spawn_blocking`: `WaitNamedPipeW(path, remaining)` then retry
  (`connect_spin_loop`). Timeout expiry yields
  `io::ErrorKind::TimedOut`:
  https://raw.githubusercontent.com/kotauskas/interprocess/2.4.11/src/os/windows/named_pipe/tokio/stream/impl/ctor.rs ,
  https://raw.githubusercontent.com/kotauskas/interprocess/2.4.11/src/misc.rs ,
  https://raw.githubusercontent.com/kotauskas/interprocess/2.4.11/src/lib.rs (ConnectWaitMode)
- The handle is handed to tokio's `NamedPipeClient::from_raw_handle`
  (overlapped + mio registration), so reads truly pend on the runtime
  instead of a blocked thread. interprocess `AsyncRead` loops
  `try_read_buf` + `poll_read_ready` over that client:
  https://raw.githubusercontent.com/kotauskas/interprocess/2.4.11/src/os/windows/named_pipe/tokio/stream/impl/recv_bytes.rs ,
  https://raw.githubusercontent.com/tokio-rs/tokio/master/tokio/src/net/windows/named_pipe.rs
- `AsyncWrite` is implemented for both `PipeStream<Bytes, _>` and
  `&PipeStream<Bytes, _>`; `poll_flush` forwards to an inherent
  `flush()` that must be awaited after writes (example calls
  `shutdown()` only because it is one-shot — Discord needs `flush()`, not
  shutdown):
  https://raw.githubusercontent.com/kotauskas/interprocess/2.4.11/src/os/windows/named_pipe/tokio/stream/impl/send.rs
- `pipe_mode::Bytes` = byte pipe, the default read mode — exactly the C#
  `NamedPipeClientStream` behaviour the manual framing assumes. Do not use
  `pipe_mode::Messages`: message boundaries are meaningless here, and
  interprocess' Tokio ctor even has message-read mode disabled with a FIXME:
  https://raw.githubusercontent.com/kotauskas/interprocess/2.4.11/src/os/windows/named_pipe/tokio/stream/impl/ctor.rs

**Cancellation verdict: yes.** Reads are ordinary poll-based futures.
`tokio::time::timeout(deadline, read_loop).await` abandoning the future at
the deadline is safe (no caller-managed unsafe buffers), and dropping the
stream closes the handle, discarding any in-flight completion. The bytes
themselves are **not** guaranteed unconsumed — tokio documents
`read_exact` as explicitly **not cancel safe** ("some data may already
have been read into buf"), which is precisely why the C# desync rule
(drop the connection on any mid-frame timeout) must be kept:
https://docs.rs/tokio/latest/tokio/io/trait.AsyncReadExt.html

Note the connect-timeout caveat: if the *connect* future is dropped, the
inner `spawn_blocking` WaitNamedPipeW loop keeps running until its own
1 s budget expires (bounded, result discarded, handle closed on drop in
that thread). With `Timeout(1s)` per suffix this is harmless; it is why
the unbounded `connect_by_path` must never be used for scanning (§4).

### 2b. Generic `local_socket::tokio` API (avoid for this use case)

The generic API (`Stream::connect(name)`, `ConnectOptions`) is what most
docs show, with `GenericNamespaced` prepending `\\.\\pipe\\` to a bare
name such as `discord-ipc-0` on Windows:
https://raw.githubusercontent.com/kotauskas/interprocess/2.4.11/src/os/windows/local_socket/name_type.rs

Trap: on Windows the generic `ConnectOptions.wait_mode(Timeout(...))` is
**ignored**. The crate's own options documentation states the timeout "has
no effect" on Windows named pipes, and the 2.4.11 Tokio implementation
discards the options and calls the unbounded
`DuplexPipeStream::connect_by_path`:
https://raw.githubusercontent.com/kotauskas/interprocess/2.4.11/src/local_socket/stream/options.rs and
https://raw.githubusercontent.com/kotauskas/interprocess/2.4.11/src/os/windows/named_pipe/local_socket/tokio/stream.rs

Consequence: a busy suffix waits forever inside a spawn_blocking thread;
wrapping it in `tokio::time::timeout` abandons the future but not the
blocking wait. Fine if you wrap with an outer deadline *and* use a single
suffix known present — not fine for a 0..9 scan. The Windows-specific API in
§2a has the real bounded-connect semantics, takes the literal
`r"\\.\\pipe\\discord-ipc-N"` path (no prefix is added — check ctor
docs), and needs no name-encoding surprises.

## 3. Option C — `windows` crate, hand-rolled overlapped I/O

Exact shapes in `windows` 0.101.0 (features `Win32_System_IO`,
`Win32_System_Pipes`, `Win32_Foundation`):

```rust
pub unsafe fn WaitNamedPipeW<P0>(lpnamedpipename: P0, ntimeout: u32)
    -> windows_core::BOOL   // note: BOOL, not Result
    where P0: Param<PCWSTR>
pub unsafe fn GetOverlappedResultEx(hfile: HANDLE,
    lpoverlapped: *const OVERLAPPED, lpnumberofbytestransferred: *mut u32,
    dwmilliseconds: u32, balertable: bool) -> windows_core::Result<()>
pub unsafe fn CancelIoEx(hfile: HANDLE,
    lpoverlapped: Option<*const OVERLAPPED>) -> windows_core::Result<()>
pub struct OVERLAPPED { pub Internal: usize, pub InternalHigh: usize,
    pub Anonymous: OVERLAPPED_0, pub hEvent: HANDLE }
```

https://raw.githubusercontent.com/microsoft/windows-rs/101/crates/libs/windows/src/Windows/Win32/System/Pipes/mod.rs and
https://raw.githubusercontent.com/microsoft/windows-rs/101/crates/libs/windows/src/Windows/Win32/System/IO/mod.rs

Correct timed-read protocol (the part that is easy to get wrong):

1. Open with `FILE_FLAG_OVERLAPPED` (Microsoft's client page: overlapped
   mode is enabled via `FILE_FLAG_OVERLAPPED` at CreateFile time):
   https://learn.microsoft.com/en-us/windows/win32/ipc/named-pipe-client
2. Issue `ReadFile(h, Some(buf), Some(&mut n), Some(&mut overlapped))`.
   ERROR_IO_PENDING (997) means "in flight"; the buffer and the OVERLAPPED
   struct must stay pinned/stable until completion is reaped.
3. Wait bounded: `GetOverlappedResultEx(h, &overlapped, &mut n, timeout_ms,
   false)`. On timeout: `CancelIoEx(h, Some(&overlapped))`, then reap with
   `GetOverlappedResultEx(..., INFINITE, ...)` **before** freeing/reusing
   the buffer or closing the handle — otherwise the kernel can write into
   freed memory. Only then close/drop -> connection dead (desync rule).
4. Error-code checks: inspect the Win32 code (low 16 bits of the HRESULT
   from `windows_core::Error::code()`); `ERROR_PIPE_BUSY = WIN32_ERROR(231)`,
   `ERROR_FILE_NOT_FOUND = 2`:
   https://raw.githubusercontent.com/microsoft/windows-rs/101/crates/libs/windows/src/Windows/Win32/Foundation/mod.rs

Integration choices: (i) easiest correct form — run the whole connection
loop on a dedicated `std::thread` (overlapped waits give native timeouts;
talk to tokio via channels). Do **not** spawn_blocking per operation.
(ii) A hand-written `AsyncRead` future holding pinned
buffer+OVERLAPPED and registering the OVERLAPPED event/waker — significant
unsafe surface for zero benefit here, because interprocess/tokio already
wrap exactly this (tokio NamedPipeClient) battle-tested.

MSRV cost: `windows` 0.101.0 requires rustc **1.85** (edition 2024):
https://raw.githubusercontent.com/microsoft/windows-rs/101/crates/libs/windows/Cargo.toml
— acceptable only if the toolchain is already >= 1.85 (likely needed for
SMTC via ADR-005 anyway), but it is a strictly higher floor than
interprocess' 1.75.

## 4. Connecting to a possibly-absent pipe (all options)

Microsoft's canonical semantics: pipe exists + all instances busy ->
CreateFile fails, `GetLastError() == ERROR_PIPE_BUSY`, client calls
`WaitNamedPipe` and retries CreateFile; any other error (incl. absent
name, ERROR_FILE_NOT_FOUND) is terminal *for that name*:
https://learn.microsoft.com/en-us/windows/win32/ipc/named-pipe-client

`WaitNamedPipeW(name, nTimeOut_ms)` waits until an instance is available
(server has a pending ConnectNamedPipe) or the timeout elapses;
0 = server default, 0xFFFFFFFF = wait forever:
https://learn.microsoft.com/en-us/windows/win32/api/namedpipeapi/nf-namedpipeapi-waitnamedpipew

Port pattern (mirrors `ConnectAsync`):

```rust
for i in 0..10 {
    let path = format!(r"\\.\pipe\discord-ipc-{i}");
    match DuplexPipeStream::<pipe_mode::Bytes>::connect_by_path_with_wait_mode(
        &path, ConnectWaitMode::Timeout(Duration::from_secs(1))).await {
        Ok(s) => break s,                 // proceed to handshake
        Err(e) => { log::debug!("{path}: {e:?}"); } // NotFound = fast, TimedOut = busy budget spent
    }
}
// all failed -> sleep 10 s, rescan from 0 (Discord may pick another suffix)
```

- Absent suffix: returns immediately (no WaitNamedPipeW spin) — the scan is
  fast in the common "Discord not running" case.
- Busy suffix: waits up to the 1 s budget inside interprocess, then
  `TimedOut` -> next suffix. Worst case 10 s when all ten are busy
  (matches C# parity; in practice only the live suffix exists).
- Never use `connect_by_path` (Unbounded) or `ConnectWaitMode::Deferred`
  (unsupported on Tokio named pipes -> `Unsupported` error) for scanning:
  https://raw.githubusercontent.com/kotauskas/interprocess/2.4.11/src/os/windows/named_pipe/tokio/stream/impl/ctor.rs
- If connect succeeds but handshake fails, drop and rescan from suffix 0.

## 5. Frame I/O pattern (recommended shape)

One task owns the stream for the session (strictly sequential, as in C#).
Borrow `&conn` for reads/writes (both `AsyncRead`/`AsyncWrite` are
implemented for `&PipeStream<Bytes, _>`); no split halves needed (the
split/reunite API is deprecated since 2.4.7 in favour of exactly this).

```rust
use tokio::io::{AsyncReadExt, AsyncWriteExt};

async fn read_frame(conn: &DuplexPipeStream<pipe_mode::Bytes>)
    -> io::Result<(i32, Vec<u8>)> {
    let mut r = conn;
    let mut hdr = [0u8; 8];
    r.read_exact(&mut hdr).await?;
    let opcode = i32::from_le_bytes(hdr[0..4].try_into().unwrap());
    let len = i32::from_le_bytes(hdr[4..8].try_into().unwrap());
    if !(0..=1_048_576).contains(&len) { return Err(/* too large */); }
    let mut body = vec![0u8; len as usize];
    r.read_exact(&mut body).await?;
    Ok((opcode, body))
}

async fn write_frame(conn: &DuplexPipeStream<pipe_mode::Bytes>,
                     opcode: i32, body: &[u8]) -> io::Result<()> {
    let mut buf = Vec::with_capacity(8 + body.len());
    buf.extend_from_slice(&opcode.to_le_bytes());
    buf.extend_from_slice(&(body.len() as i32).to_le_bytes());
    buf.extend_from_slice(body);
    let mut w = conn;
    w.write_all(&buf).await?;
    w.flush().await?;   // NOT shutdown(): write side must stay open all session
    Ok(())
}
```

Deadline discipline — the subtle part. C# uses one linked token with
`CancelAfter` for the *whole* handshake/reply wait, so multiple interleaved
PING frames share a single absolute deadline. Reproduce that by wrapping
the entire read loop in one `tokio::time::timeout`, **not** by re-arming a
fresh timeout per `read_exact` chunk (which would let a slow-drip peer or
a PING stream evade the deadline forever):

```rust
// SET_ACTIVITY reply wait (2 s) / handshake READY wait (3 s)
let reply = tokio::time::timeout(Duration::from_secs(2), async {
    loop {
        let (op, body) = read_frame(&conn).await?;
        match op {
            3 => write_frame(&conn, 4, &body).await?,   // PING -> PONG, identical body
            1 if nonce_matches(&body, &nonce) => break Ok(body),
            _ => continue,
        }
    }
}).await;
match reply {
    Ok(Ok(body)) => { if body.contains("\"evt\":\"ERROR\"") { log body } }
    Ok(Err(_)) | Err(_) => { /* EOF */ drop(conn); reconnect after 10 s }
    // Elapsed (timeout) lands here too: some bytes may already be consumed
    // (read_exact is not cancel safe) -> stream is desynced -> MUST drop.
}
```

Notes:

- Build header+body into one buffer and `write_all` once: avoids a
  half-written frame if the write future is the one cancelled; any
  write/flush error or timeout inside the deadline -> drop + reconnect.
- On the fatal path the stream has just been flushed per-frame, so a plain
  drop closes promptly. If a write itself timed out mid-flush, consider
  `conn.evade_limbo()` before dropping so an unflushed send buffer is not
  kept alive in interprocess' "limbo" instead of closing the handle:
  https://raw.githubusercontent.com/kotauskas/interprocess/2.4.11/src/os/windows/named_pipe/tokio/stream/impl/send.rs
- Keep the C# fidelity choices that look odd but are deliberate: no
  background reader (PINGs answered only inside handshake/reply waits),
  nonce fallback for older replies, literal `activity: null` clearing.
- Reconnect/backoff: 10 s after any connect/handshake/serve failure;
  reset presence state (`_lastKey`) like C# does when disabled/dropped.

## 6. Recommendation

**Use `interprocess` 2.4.11, features = ["tokio"], Windows-specific API**
`interprocess::os::windows::named_pipe::tokio::DuplexPipeStream<pipe_mode::Bytes>`
with `connect_by_path_with_wait_mode(path, ConnectWaitMode::Timeout(1s))`
for the suffix scan, `AsyncReadExt::read_exact` / `AsyncWriteExt` on
`&conn`, and one absolute `tokio::time::timeout` per handshake (3 s) /
reply wait (2 s), dropping the stream on any timeout or I/O error.

Why: it is the only option that satisfies all three hard requirements
without hand-rolled unsafe — bounded busy-vs-absent connect semantics
(§4), genuinely cancellable poll-based reads whose abandonment is safe
because we drop the whole stream (§2a), and byte-mode framing identical to
the C# stream. Internally it already is "option C done right": overlapped
CreateFileW + tokio's NamedPipeClient registration. MSRV 1.75 is below the
`windows` 0.101 floor (1.85) that ADR-005 may impose anyway; the extra
`windows-sys` 0.61 in the tree costs compile time/size, which ADR-006
explicitly deprioritises. Fallback if the extra dep is rejected: option C
as a dedicated-thread loop (never per-op spawn_blocking), accepting the
unsafe reap-after-cancel protocol in §3.

Explicitly avoid: generic `local_socket::tokio` + ConnectOptions timeout
on Windows (ignored — §2b), unbounded `connect_by_path` for scanning,
sync `windows` ReadFile in spawn_blocking (§1), `pipe_mode::Messages`,
and `shutdown()` after writes.

## 7. Top 3 risks

1. **API trap — the documented generic timeout does not exist on Windows.**
   `local_socket` examples show `ConnectWaitMode::Timeout` returning an
   error, but the Windows Tokio `from_options` ignores wait_mode and waits
   unboundedly in a spawn_blocking thread (§2b). An implementer following
   the generic docs gets a hang on the first busy suffix and a leaked
   blocking thread per scan. Mitigation: use the §2a API, pin
   interprocess 2.4.11, and add a live test with a busy pipe.
2. **Desync on timeout is load-bearing, not cosmetic.** `read_exact` is
   documented not cancel-safe; a cancelled poll may have consumed part of
   a frame into the buffer. Any code path that times out (or errors) and
   then *reuses* the stream, or re-arms a fresh timeout per chunk instead
   of one absolute deadline, silently misaligns all following frames and
   loses PING/READY handling. Mitigation: single `timeout` around the
   whole handshake/reply loop (§5); every Err/Elapsed -> drop stream,
   10 s backoff, rescan from suffix 0.
3. **Mode/name/connect-semantics mismatches.** Three easy wrong choices:
   `Messages` instead of `Bytes` (message-read is unsupported on the
   Tokio path), passing a bare name to the Windows API (it does *not*
   prepend `\\.\\pipe\\` — only GenericNamespaced does), and conflating
   ERROR_PIPE_BUSY with ERROR_FILE_NOT_FOUND (busy = wait-then-retry
   bounded; absent = next suffix immediately — collapsing them either
   hangs the scan or skips a Discord that is merely starting).

## Sources

- Microsoft Learn, Named Pipe Client:
  https://learn.microsoft.com/en-us/windows/win32/ipc/named-pipe-client
- Microsoft Learn, WaitNamedPipeW:
  https://learn.microsoft.com/en-us/windows/win32/api/namedpipeapi/nf-namedpipeapi-waitnamedpipew
- interprocess 2.4.11 (docs.rs features; repo tag 2.4.11):
  https://docs.rs/crate/interprocess/latest/features ,
  https://raw.githubusercontent.com/kotauskas/interprocess/2.4.11/Cargo.toml ,
  https://raw.githubusercontent.com/kotauskas/interprocess/2.4.11/src/os/windows/named_pipe/c_wrappers.rs ,
  https://raw.githubusercontent.com/kotauskas/interprocess/2.4.11/src/os/windows/named_pipe/wait_timeout.rs ,
  https://raw.githubusercontent.com/kotauskas/interprocess/2.4.11/src/os/windows/named_pipe/tokio/stream/impl/ctor.rs ,
  https://raw.githubusercontent.com/kotauskas/interprocess/2.4.11/src/os/windows/named_pipe/tokio/stream/impl/recv_bytes.rs ,
  https://raw.githubusercontent.com/kotauskas/interprocess/2.4.11/src/os/windows/named_pipe/tokio/stream/impl/send.rs ,
  https://raw.githubusercontent.com/kotauskas/interprocess/2.4.11/src/os/windows/named_pipe/local_socket/tokio/stream.rs ,
  https://raw.githubusercontent.com/kotauskas/interprocess/2.4.11/src/os/windows/local_socket/name_type.rs ,
  https://raw.githubusercontent.com/kotauskas/interprocess/2.4.11/src/local_socket/stream/options.rs ,
  https://raw.githubusercontent.com/kotauskas/interprocess/2.4.11/src/misc.rs ,
  https://github.com/kotauskas/interprocess/blob/2.4.11/examples/named_pipe/tokio/stream/bytes.rs
- windows crate 0.101.0 (repo tag 101):
  https://raw.githubusercontent.com/microsoft/windows-rs/101/crates/libs/windows/Cargo.toml ,
  https://raw.githubusercontent.com/microsoft/windows-rs/101/crates/libs/windows/src/Windows/Win32/Storage/FileSystem/mod.rs ,
  https://raw.githubusercontent.com/microsoft/windows-rs/101/crates/libs/windows/src/Windows/Win32/System/Pipes/mod.rs ,
  https://raw.githubusercontent.com/microsoft/windows-rs/101/crates/libs/windows/src/Windows/Win32/System/IO/mod.rs ,
  https://raw.githubusercontent.com/microsoft/windows-rs/101/crates/libs/windows/src/Windows/Win32/Foundation/mod.rs ,
  https://docs.rs/crate/windows/latest/features
- tokio (docs.rs / repo):
  https://docs.rs/tokio/latest/tokio/task/fn.spawn_blocking.html ,
  https://docs.rs/tokio/latest/tokio/io/trait.AsyncReadExt.html ,
  https://raw.githubusercontent.com/tokio-rs/tokio/master/tokio/src/net/windows/named_pipe.rs
- Context7 was consulted first for `interprocess` (/kotauskas/interprocess)
  and `windows` (/websites/microsoft_github_io_windows-docs-rs_doc_windows);
  every claim above was then verified against the primary URLs listed here.
