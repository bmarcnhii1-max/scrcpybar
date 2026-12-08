use std::time::{Duration, Instant};
use interprocess::os::windows::named_pipe::tokio::DuplexPipeStream;
use interprocess::os::windows::named_pipe::pipe_mode;
use interprocess::ConnectWaitMode;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_util::sync::CancellationToken;

pub type Conn = DuplexPipeStream<pipe_mode::Bytes>;

#[derive(Debug)]
pub enum IpcError {
    Cancelled,
    Timeout,
    TooLarge,
    Io(std::io::Error),
}

impl From<std::io::Error> for IpcError {
    fn from(e: std::io::Error) -> Self {
        IpcError::Io(e)
    }
}

pub async fn connect() -> Option<Conn> {
    for i in 0..10 {
        let path = format!(r"\\.\pipe\discord-ipc-{i}");
        let attempt = DuplexPipeStream::<pipe_mode::Bytes>::connect_by_path_with_wait_mode(
            path.as_str(),
            ConnectWaitMode::Timeout(Duration::from_secs(1)),
        )
        .await;
        if let Ok(conn) = attempt {
            return Some(conn);
        }
    }
    None
}

pub fn encode_frame(opcode: i32, body: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(8 + body.len());
    out.extend_from_slice(&opcode.to_le_bytes());
    out.extend_from_slice(&(body.len() as i32).to_le_bytes());
    out.extend_from_slice(body.as_bytes());
    out
}

pub async fn write_frame(conn: &mut Conn, opcode: i32, body: &str, ct: &CancellationToken) -> Result<(), IpcError> {
    let bytes = encode_frame(opcode, body);
    tokio::select! {
        biased;
        _ = ct.cancelled() => Err(IpcError::Cancelled),
        r = conn.write_all(&bytes) => { r?; Ok(()) }
    }?;
    tokio::select! {
        biased;
        _ = ct.cancelled() => Err(IpcError::Cancelled),
        r = conn.flush() => { r?; Ok(()) }
    }
}

/// One absolute deadline for the whole frame read. Any timeout/error leaves the
/// stream frame-misaligned: the caller must drop the connection (reconnect).
pub async fn read_frame(conn: &mut Conn, timeout: Duration, ct: &CancellationToken) -> Result<(i32, String), IpcError> {
    let read = async {
        let mut header = [0u8; 8];
        conn.read_exact(&mut header).await?;
        let opcode = i32::from_le_bytes(header[0..4].try_into().unwrap());
        let length = i32::from_le_bytes(header[4..8].try_into().unwrap());
        if length < 0 || length > 1024 * 1024 {
            return Err(IpcError::TooLarge);
        }
        let mut body = vec![0u8; length as usize];
        if length > 0 {
            conn.read_exact(&mut body).await?;
        }
        Ok::<(i32, String), IpcError>((opcode, String::from_utf8_lossy(&body).into_owned()))
    };
    tokio::select! {
        biased;
        _ = ct.cancelled() => Err(IpcError::Cancelled),
        r = tokio::time::timeout(timeout, read) => match r {
            Err(_) => Err(IpcError::Timeout),
            Ok(inner) => inner,
        },
    }
}

pub async fn handshake(conn: &mut Conn, client_id: &str, ct: &CancellationToken) -> Result<bool, IpcError> {
    let payload = serde_json::json!({ "v": 1, "client_id": client_id }).to_string();
    write_frame(conn, 0, &payload, ct).await?;
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            tracing::warn!("Discord handshake timed out waiting for READY");
            return Ok(false);
        }
        let (opcode, body) = match read_frame(conn, remaining, ct).await {
            Ok(v) => v,
            Err(IpcError::Timeout) => {
                tracing::warn!("Discord handshake timed out waiting for READY");
                return Ok(false);
            }
            Err(e) => return Err(e),
        };
        if opcode == 3 {
            write_frame(conn, 4, &body, ct).await?;
            continue;
        }
        return Ok(opcode == 1);
    }
}

pub fn reply_matches_nonce(body: &str, nonce: &str) -> bool {
    match serde_json::from_str::<serde_json::Value>(body) {
        Ok(v) => match v.get("nonce") {
            Some(n) => n.as_str() == Some(nonce),
            None => body.contains("SET_ACTIVITY"),
        },
        Err(_) => false,
    }
}

pub async fn send_activity(
    conn: &mut Conn,
    activity: Option<serde_json::Value>,
    ct: &CancellationToken,
) -> Result<(), IpcError> {
    let nonce = crate::activity::new_nonce();
    let payload = crate::activity::build_envelope(activity, &nonce).to_string();
    if std::env::var_os("SCRCPYBAR_DISCORD_LOG_PAYLOAD").is_some() {
        tracing::info!("SET_ACTIVITY payload: {payload}");
    }
    write_frame(conn, 1, &payload, ct).await?;

    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(IpcError::Timeout);
        }
        let (opcode, body) = read_frame(conn, remaining, ct).await?;
        if opcode == 3 {
            write_frame(conn, 4, &body, ct).await?;
            continue;
        }
        if opcode != 1 || !reply_matches_nonce(&body, &nonce) {
            continue;
        }
        if body.contains("\"evt\":\"ERROR\"") {
            tracing::warn!("Discord rejected SET_ACTIVITY: {}", truncate_for_log(&body, 500));
        }
        return Ok(());
    }
}

fn truncate_for_log(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}