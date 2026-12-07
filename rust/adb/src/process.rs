use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncReadExt};

/// Runs a process capturing stdout with a hard size cap, draining stderr.
/// On timeout the child is killed and the read futures are dropped (observed).
/// Returns stdout bytes, or None on timeout/failure (mirrors the C# runners).
pub async fn capture(
    mut child: tokio::process::Child,
    timeout: Duration,
    max_bytes: usize,
) -> Option<Vec<u8>> {
    let mut stdout = child.stdout.take()?;
    let mut stderr = child.stderr.take()?;
    let read_all = async {
        let mut out: Vec<u8> = Vec::new();
        let mut buf = [0u8; 64 * 1024];
        loop {
            let n = stdout.read(&mut buf).await?;
            if n == 0 {
                break;
            }
            if out.len() + n > max_bytes {
                return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "adb output exceeds size limit"));
            }
            out.extend_from_slice(&buf[..n]);
        }
        // Drain stderr concurrently-ish after stdout EOF: adb writes little there;
        // a bounded sink keeps a chatty stderr from deadlocking the pipe.
        let mut sink = [0u8; 8192];
        let mut drained = 0usize;
        loop {
            let n = stderr.read(&mut sink).await?;
            if n == 0 || drained > 1024 * 1024 {
                break;
            }
            drained += n;
        }
        Ok::<Vec<u8>, std::io::Error>(out)
    };

    match tokio::time::timeout(timeout, read_all).await {
        Ok(Ok(out)) => {
            let _ = child.wait().await;
            Some(out)
        }
        Ok(Err(e)) => {
            tracing::warn!("adb capture failed: {e}");
            let _ = child.kill().await;
            let _ = child.wait().await;
            None
        }
        Err(_) => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            None
        }
    }
}

pub async fn run_text(adb_path: &str, args: &[&str], timeout_ms: u64) -> Option<String> {
    // CREATE_NO_WINDOW: adb.exe (and cmd helpers) must never flash a console
    // window from this GUI-subsystem tray process (C# used CreateNoWindow=true).
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let child = match tokio::process::Command::new(adb_path)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW)
        .kill_on_drop(true)
        .spawn()
    {
        Ok(c) => c,
        Err(e) => {
            tracing::warn!("adb spawn failed: {e}");
            return None;
        }
    };
    let bytes = capture(child, Duration::from_millis(timeout_ms), 8 * 1024 * 1024).await?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// String-form overload equivalent: whitespace-split arguments (no quoted paths
/// exist in string-form call sites, same constraint as the C# Arguments string).
pub async fn run_text_str(adb_path: &str, arguments: &str, timeout_ms: u64) -> Option<String> {
    let args: Vec<&str> = arguments.split_whitespace().collect();
    run_text(adb_path, &args, timeout_ms).await
}

pub async fn run_binary(adb_path: &str, args: &[&str], timeout_ms: u64) -> Option<Vec<u8>> {
    let child = tokio::process::Command::new(adb_path)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .creation_flags(0x0800_0000)
        .kill_on_drop(true)
        .spawn()
        .ok()?;
    capture(child, Duration::from_millis(timeout_ms), 32 * 1024 * 1024).await
}

pub fn resolve_adb_path(exe_dir: &std::path::Path) -> String {
    for dir in [r"D:\scrcpy-win64-v4.0", r"C:\scrcpy-win64-v4.0", r"D:\scrcpy", r"C:\scrcpy"] {
        let p = std::path::Path::new(dir).join("adb.exe");
        if p.exists() {
            return p.display().to_string();
        }
    }
    let mut current = Some(exe_dir.to_path_buf());
    while let Some(dir) = current {
        let p = dir.join("adb.exe");
        if p.exists() {
            return p.display().to_string();
        }
        current = dir.parent().map(|p| p.to_path_buf());
    }
    "adb".to_string()
}

pub fn is_valid_serial(serial: &str) -> bool {
    !serial.trim().is_empty()
        && serial.chars().count() <= 64
        && serial.chars().all(|c| c.is_alphanumeric() && c.is_ascii() || matches!(c, '.' | '_' | '-' | ':'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serial_allowlist() {
        assert!(is_valid_serial("5d313e7d"));
        assert!(is_valid_serial("emulator-5554"));
        assert!(is_valid_serial("192.168.1.5:5555"));
        assert!(!is_valid_serial(""));
        assert!(!is_valid_serial("bad serial!"));
        assert!(!is_valid_serial("a;rm -rf"));
        assert!(!is_valid_serial(&"x".repeat(65)));
    }

    #[tokio::test]
    async fn capture_times_out_and_kills() {
        // cmd ping loop would run 10s; 200ms timeout must return None fast.
        let child = tokio::process::Command::new("cmd")
            .args(["/c", "ping -n 10 127.0.0.1 >NUL"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let start = std::time::Instant::now();
        let out = capture(child, Duration::from_millis(200), 1024).await;
        assert!(out.is_none());
        assert!(start.elapsed() < Duration::from_secs(3));
    }
}