use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use scrcpybar_adb::AdbService;
use sha2::{Digest, Sha256};
use crate::payloads;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SetupMode {
    Interactive,
    WidgetOnly,
    CompanionOnly,
    StatusOnly,
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(bytes);
    h.finalize().iter().map(|b| format!("{b:02X}")).collect()
}

fn base64_encode(data: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity((data.len() + 2) / 3 * 4);
    for chunk in data.chunks(3) {
        let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        let n = ((b[0] as u32) << 16) | ((b[1] as u32) << 8) | b[2] as u32;
        out.push(ALPHABET[((n >> 18) & 63) as usize] as char);
        out.push(ALPHABET[((n >> 12) & 63) as usize] as char);
        out.push(if chunk.len() > 1 { ALPHABET[((n >> 6) & 63) as usize] as char } else { '=' });
        out.push(if chunk.len() > 2 { ALPHABET[(n & 63) as usize] as char } else { '=' });
    }
    out
}

pub fn widget_installed() -> bool {
    // C#: on any doubt assume installed (don't nag with the setup window).
    use std::os::windows::process::CommandExt;
    let out = std::process::Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-Command",
            "if (Get-AppxPackage -Name ScrcpyBar.Widget -ErrorAction SilentlyContinue) { 'yes' } else { 'no' }",
        ])
        .creation_flags(0x0800_0000)
        .output();
    match out {
        Ok(o) => String::from_utf8_lossy(&o.stdout).contains("yes"),
        Err(_) => true,
    }
}

fn confirm(prompt: &str) -> bool {
    print!("{prompt} [Y/n] ");
    let _ = std::io::stdout().flush();
    let mut line = String::new();
    if std::io::stdin().read_line(&mut line).is_err() {
        return false;
    }
    matches!(line.trim().to_lowercase().as_str(), "" | "y" | "yes" | "д" | "да")
}

fn mark_setup_done(data_dir: &Path) {
    let setup_dir = data_dir.join("setup");
    let _ = std::fs::create_dir_all(&setup_dir);
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let _ = std::fs::write(setup_dir.join("setup.done"), format!("{stamp}"));
}

fn extract_payloads(data_dir: &Path) -> Option<(PathBuf, PathBuf)> {
    let msix = payloads::widget_msix()?;
    let cer = payloads::widget_cer()?;
    let dir = data_dir.join("setup");
    let _ = std::fs::create_dir_all(&dir);
    let msix_path = dir.join("widget.msix");
    let cer_path = dir.join("widget.cer");
    let write_atomic = |path: &Path, bytes: &[u8]| -> bool {
        let tmp = path.with_extension("tmp");
        if std::fs::write(&tmp, bytes).is_err() {
            return false;
        }
        std::fs::rename(&tmp, path).is_ok()
    };
    if !write_atomic(&msix_path, msix) || !write_atomic(&cer_path, cer) {
        return None;
    }
    Some((msix_path, cer_path))
}

fn ps_quote(path: &Path) -> String {
    format!("'{}'", path.display().to_string().replace('\'', "''"))
}

fn run_elevated_install(msix_path: &Path, cer_path: &Path) -> Result<(), String> {
    use windows::Win32::System::Threading::{GetExitCodeProcess, TerminateProcess, WaitForSingleObject};
    use windows::Win32::UI::Shell::{ShellExecuteExW, SHELLEXECUTEINFOW, SEE_MASK_NOCLOSEPROCESS};
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOW;

    let msix_hash = sha256_hex(&std::fs::read(msix_path).map_err(|e| e.to_string())?);
    let cer_hash = sha256_hex(&std::fs::read(cer_path).map_err(|e| e.to_string())?);
    let script = concat!(
        "$ErrorActionPreference = 'Stop'\n",
    )
    .to_string()
        + &format!("if ((Get-FileHash -Algorithm SHA256 {}).Hash -ne '{cer_hash}') {{ exit 2 }}\n", ps_quote(cer_path))
        + &format!("certutil.exe -addstore -f TrustedPeople {}\n", ps_quote(cer_path))
        + "if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }\n"
        + &format!("if ((Get-FileHash -Algorithm SHA256 {}).Hash -ne '{msix_hash}') {{ exit 3 }}\n", ps_quote(msix_path))
        + &format!("Add-AppxPackage -Path {}\n", ps_quote(msix_path))
        + "if (-not (Get-AppxPackage -Name ScrcpyBar.Widget -ErrorAction SilentlyContinue)) { exit 1 }\n"
        + "CheckNetIsolation.exe LoopbackExempt -a \"-n=ScrcpyBar.Widget_hbtnae4dbeyjp\"\n"
        + "if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }\n"
        + "exit 0\n";

    let mut utf16: Vec<u16> = script.encode_utf16().collect();
    utf16.push(0);
    let encoded = base64_encode(unsafe { std::slice::from_raw_parts(utf16.as_ptr() as *const u8, utf16.len() * 2) });
    let params = format!("-NoProfile -ExecutionPolicy Bypass -EncodedCommand {encoded}");
    let wide = |s: &str| -> Vec<u16> { s.encode_utf16().chain(std::iter::once(0)).collect() };
    let verb_w = wide("runas");
    let file_w = wide("powershell.exe");
    let params_w = wide(&params);

    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS,
        lpVerb: windows::core::PCWSTR(verb_w.as_ptr()),
        lpFile: windows::core::PCWSTR(file_w.as_ptr()),
        lpParameters: windows::core::PCWSTR(params_w.as_ptr()),
        nShow: SW_SHOW.0 as i32,
        ..Default::default()
    };
    unsafe {
        ShellExecuteExW(&mut info).map_err(|e| format!("не удалось запустить установщик: {e}"))?;
        let handle = info.hProcess;
        if handle.is_invalid() {
            return Err("установщик не дал handle процесса".to_string());
        }
        // 5 minutes, mirroring the C# timeout.
        let wait = WaitForSingleObject(handle, 300_000);
        if wait.0 == 0x102 {
            // WAIT_TIMEOUT
            let _ = TerminateProcess(handle, 1);
            let _ = windows::Win32::Foundation::CloseHandle(handle);
            return Err("установщик не завершился за 5 минут и был остановлен".to_string());
        }
        let mut code: u32 = 0;
        let _ = GetExitCodeProcess(handle, &mut code);
        let _ = windows::Win32::Foundation::CloseHandle(handle);
        if code != 0 {
            return Err(format!("установщик вышел с кодом {code}"));
        }
    }
    Ok(())
}

pub async fn run_setup(mode: SetupMode, data_dir: PathBuf, adb: Arc<AdbService>) -> i32 {
    eprintln!("Первоначальная настройка ScrcpyBar");
    eprintln!("==================================");
    let has_widget_payload = payloads::widget_msix().is_some() && payloads::widget_cer().is_some();
    let installed = widget_installed();
    eprintln!(
        "Виджет: пакет {} / установлен {}",
        if has_widget_payload { "встроен" } else { "ОТСУТСТВУЕТ в exe" },
        if installed { "да" } else { "нет" }
    );
    eprintln!(
        "Companion APK: {}",
        if payloads::companion_apk().is_some() { "встроен" } else { "не встроен (нужен собранный APK рядом)" }
    );
    if mode == SetupMode::StatusOnly {
        return 0;
    }

    let mut ok = true;

    if mode != SetupMode::CompanionOnly {
        if !has_widget_payload {
            eprintln!("В этом exe нет встроенного пакета виджета — собери виджет (rebuild_and_deploy.ps1).");
            ok = false;
        } else {
            let proceed = mode != SetupMode::Interactive
                || confirm("Установить виджет в Game Bar? (потребуется запрос UAC)");
            if proceed {
                eprintln!("Установка виджета… подтверди запрос UAC.");
                match extract_payloads(&data_dir) {
                    Some((msix, cer)) => match run_elevated_install(&msix, &cer) {
                        Ok(()) if widget_installed() => {
                            mark_setup_done(&data_dir);
                            eprintln!("Виджет установлен — открой Win+G и закрепи его в Game Bar.");
                        }
                        Ok(()) => {
                            eprintln!("Установка не удалась: пакет не появился в системе");
                            ok = false;
                        }
                        Err(e) => {
                            eprintln!("Установка не удалась: {e}");
                            ok = false;
                        }
                    },
                    None => {
                        eprintln!("Не удалось распаковать встроенные файлы виджета.");
                        ok = false;
                    }
                }
            }
        }
    }

    if mode != SetupMode::WidgetOnly {
        let proceed = mode != SetupMode::Interactive
            || confirm("Установить companion на телефон? (USB-отладка должна быть включена)");
        if proceed {
            eprintln!("Установка companion на телефон… не отключай кабель.");
            let result = adb.setup_companion_now().await;
            if result == "OK" {
                mark_setup_done(&data_dir);
                eprintln!("Companion установлен — запусти музыку на телефоне.");
            } else {
                eprintln!("Не получилось: {result}");
                ok = false;
            }
        }
    }

    if ok { 0 } else { 1 }
}