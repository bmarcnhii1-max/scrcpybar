use std::time::{Duration, Instant};
use scrcpybar_parsers::parse_album_art_bounds;
use super::{process, stable_hash, trim_cover_cache, AdbService, TrackInfo};

pub(crate) fn create_companion_http(token: &str) -> reqwest::Client {
    let mut builder = reqwest::Client::builder().timeout(Duration::from_secs(8));
    if !token.is_empty() {
        let mut value = reqwest::header::HeaderValue::from_str(&format!("Bearer {token}")).unwrap_or_else(|_| reqwest::header::HeaderValue::from_static("Bearer"));
        value.set_sensitive(true);
        builder = builder.default_headers({
            let mut h = reqwest::header::HeaderMap::new();
            h.insert(reqwest::header::AUTHORIZATION, value);
            h
        });
    }
    builder.build().unwrap_or_else(|_| reqwest::Client::new())
}

const COMPANION_BASE: &str = "http://127.0.0.1:39282";

impl AdbService {
    pub(crate) fn companion_http(&self) -> reqwest::Client {
        self.state.http.lock().unwrap().clone()
    }

    fn replace_companion_http(&self) {
        let token = self.state.companion_token.lock().unwrap().clone();
        let (old, new) = {
            let mut guard = self.state.http.lock().unwrap();
            let old = std::mem::replace(&mut *guard, create_companion_http(&token));
            (old, guard.clone())
        };
        let _ = new;
        // In-flight requests may hold the old client for up to its 8s timeout:
        // dispose after a grace period instead of at swap time (C# parity fix).
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(15)).await;
            drop(old);
        });
    }

    fn set_companion_token(&self, token: String) {
        let changed = {
            let mut cur = self.state.companion_token.lock().unwrap();
            if *cur == token {
                false
            } else {
                *cur = token;
                true
            }
        };
        if changed {
            self.replace_companion_http();
        }
    }

    pub(crate) fn invalidate_companion(&self, reason: &str) {
        let mut inner = self.state.inner.lock().unwrap();
        if inner.companion_forwarded {
            tracing::warn!("Companion marked unreachable: {reason}");
        }
        inner.companion_forwarded = false;
        inner.companion_retry_after = Instant::now() + Duration::from_secs(5);
    }

    async fn refresh_companion_token(&self) {
        if let Ok(env) = std::env::var("SCRCPYBAR_COMPANION_TOKEN") {
            let env = env.trim().to_string();
            if !env.is_empty() {
                self.set_companion_token(env);
                return;
            }
        }
        let xml = self
            .run_adb_str("shell run-as com.scrcpybar.companion cat shared_prefs/scrcpybar_companion.xml", 3000)
            .await;
        if xml.trim().is_empty() {
            return;
        }
        static RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
        let re = RE.get_or_init(|| regex::Regex::new("name=\"http_token\"[^>]*>([^<]+)<").unwrap());
        if let Some(cap) = re.captures(&xml) {
            let token = cap[1].trim().to_string();
            if !token.is_empty() {
                self.set_companion_token(token);
            }
        }
    }

    async fn probe_health(&self) -> bool {
        let client = self.companion_http();
        let fut = client.get(format!("{COMPANION_BASE}/health")).send();
        match tokio::time::timeout(Duration::from_secs(2), fut).await {
            Ok(Ok(resp)) => resp.status().is_success(),
            _ => false,
        }
    }

    pub(crate) async fn ensure_companion(&self) -> bool {
        let _guard = self.state.companion_gate.lock().await;
        self.ensure_companion_core().await
    }

    async fn ensure_companion_core(&self) -> bool {
        {
            let inner = self.state.inner.lock().unwrap();
            if inner.companion_forwarded {
                return true;
            }
            if Instant::now() < inner.companion_retry_after {
                return false;
            }
        }
        let serial = self.serial();

        let forwarded_serial = self.state.inner.lock().unwrap().forwarded_serial.clone();
        if !forwarded_serial.is_empty() && forwarded_serial != serial {
            self.run_adb_argv(
                &["-s".into(), forwarded_serial, "forward".into(), "--remove".into(), "tcp:39282".into()],
                2000,
            )
            .await;
        }
        self.run_adb_str("forward --remove tcp:39282", 2000).await;
        self.run_adb_str("forward tcp:39282 tcp:38080", 2000).await;
        self.state.inner.lock().unwrap().forwarded_serial = serial.clone();

        self.replace_companion_http();
        self.refresh_companion_token().await;

        if self.probe_health().await {
            let mut inner = self.state.inner.lock().unwrap();
            inner.companion_forwarded = true;
            inner.companion_retry_after = Instant::now() - Duration::from_secs(1);
            return true;
        }

        self.start_companion_app(&serial).await;
        for _ in 0..5 {
            tokio::time::sleep(Duration::from_millis(300)).await;
            self.refresh_companion_token().await;
            if self.probe_health().await {
                let mut inner = self.state.inner.lock().unwrap();
                inner.companion_forwarded = true;
                inner.companion_retry_after = Instant::now() - Duration::from_secs(1);
                return true;
            }
        }

        self.state.inner.lock().unwrap().companion_retry_after = Instant::now() + Duration::from_secs(5);
        false
    }

    async fn start_companion_app(&self, serial: &str) {
        {
            let mut inner = self.state.inner.lock().unwrap();
            if inner.companion_started_for == serial {
                return;
            }
            inner.companion_started_for = serial.to_string();
        }
        self.run_adb_argv(
            &[
                "-s".into(),
                serial.to_string(),
                "shell".into(),
                "monkey".into(),
                "-p".into(),
                "com.scrcpybar.companion".into(),
                "-c".into(),
                "android.intent.category.LAUNCHER".into(),
                "1".into(),
            ],
            6000,
        )
        .await;
    }

    fn find_companion_apk(&self) -> Option<std::path::PathBuf> {
        let candidates = [
            self.exe_dir
                .join("../../..")
                .join("ScrcpyBar.Android/app/build/outputs/apk/debug/app-debug.apk"),
            self.exe_dir.join("companion.apk"),
            self.data_dir.join("companion.apk"),
        ];
        for c in candidates {
            if let Ok(abs) = std::path::absolute(&c) {
                if abs.exists() {
                    return Some(abs);
                }
            }
        }
        None
    }

    pub(crate) async fn ensure_companion_installed(&self, serial: &str) {
        const PACKAGE: &str = "com.scrcpybar.companion";
        const LISTENER: &str = "com.scrcpybar.companion/com.scrcpybar.companion.media.ScrcpyMediaListenerService";
        {
            let inner = self.state.inner.lock().unwrap();
            if inner.companion_setup_done_for == serial {
                return;
            }
            if Instant::now() < inner.companion_setup_retry_after && inner.companion_setup_retry_for == serial {
                return;
            }
        }

        let packages = self
            .run_adb_argv(
                &["-s".into(), serial.to_string(), "shell".into(), "pm".into(), "list".into(), "packages".into(), PACKAGE.into()],
                4000,
            )
            .await;
        if packages.contains(PACKAGE) {
            self.run_adb_argv(
                &["-s".into(), serial.to_string(), "shell".into(), "cmd".into(), "notification".into(), "allow_listener".into(), LISTENER.into()],
                4000,
            )
            .await;
            self.state.inner.lock().unwrap().companion_setup_done_for = serial.to_string();
            return;
        }

        let Some(apk) = self.find_companion_apk() else {
            tracing::warn!("Companion APK not found, cannot install it on {serial}");
            let mut inner = self.state.inner.lock().unwrap();
            inner.companion_setup_retry_for = serial.to_string();
            inner.companion_setup_retry_after = Instant::now() + Duration::from_secs(60);
            return;
        };

        if !process::is_valid_serial(serial) {
            tracing::warn!("Refusing to install on invalid serial: {serial}");
            return;
        }

        tracing::info!("Installing the companion app on {serial}");
        let apk_str = apk.display().to_string();
        let install = self
            .run_adb_argv(&["-s".into(), serial.to_string(), "install".into(), "-r".into(), apk_str], 90000)
            .await;
        if !install.contains("Success") {
            tracing::warn!(
                "Could not install the companion on {serial}: {}. Install the APK by hand or allow adb installs in the developer options.",
                install.trim()
            );
            let mut inner = self.state.inner.lock().unwrap();
            inner.companion_setup_retry_for = serial.to_string();
            inner.companion_setup_retry_after = Instant::now() + Duration::from_secs(60);
            return;
        }

        self.run_adb_argv(
            &["-s".into(), serial.to_string(), "shell".into(), "cmd".into(), "notification".into(), "allow_listener".into(), LISTENER.into()],
            4000,
        )
        .await;
        self.state.inner.lock().unwrap().companion_setup_done_for = serial.to_string();
    }

    /// Manual companion install from the first-run setup flow (C# SetupCompanionNowAsync).
    pub async fn setup_companion_now(&self) -> String {
        let _guard = self.state.poll_lock.lock().await;
        if !self.resolve_device(true).await {
            return "Телефон не найден — проверь кабель и включи «Отладку по USB»".to_string();
        }
        let serial = self.serial();
        self.ensure_companion_installed(&serial).await;
        self.state.inner.lock().unwrap().companion_started_for.clear();
        self.start_companion_app(&serial).await;
        if self.ensure_companion().await {
            "OK".to_string()
        } else {
            "Companion не отвечает — открой приложение на телефоне и выдай «Доступ к уведомлениям»".to_string()
        }
    }

    pub(crate) async fn try_get_companion_track(&self) -> Option<TrackInfo> {
        if !self.ensure_companion().await {
            return None;
        }
        let client = self.companion_http();
        let resp = match client.get(format!("{COMPANION_BASE}/state")).send().await {
            Ok(r) => r,
            Err(e) => {
                tracing::warn!("Companion /state failed: {e}");
                self.invalidate_companion(&e.to_string());
                return None;
            }
        };
        if !resp.status().is_success() {
            return None;
        }
        let value: serde_json::Value = match resp.json().await {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!("Companion /state parse failed: {e}");
                self.invalidate_companion(&e.to_string());
                return None;
            }
        };
        let session = value.get("session")?;
        if !session.is_object() {
            return None;
        }
        let js = |name: &str| session.get(name).and_then(|v| v.as_str()).unwrap_or("").to_string();
        let ji = |name: &str| session.get(name).and_then(|v| v.as_i64()).unwrap_or(0);
        let title = js("title");
        let package_name = js("packageName");
        let app_name_raw = js("appName");
        let is_liked = session.get("isLiked").and_then(|v| v.as_bool());
        Some(TrackInfo {
            connected: true,
            has_track: !title.trim().is_empty(),
            title,
            artist: js("artist"),
            album: js("album"),
            is_playing: session.get("isPlaying").and_then(|v| v.as_bool()).unwrap_or(false),
            app_name: if app_name_raw.is_empty() || app_name_raw == package_name {
                scrcpybar_parsers::friendly_app_name(Some(&package_name))
            } else {
                app_name_raw
            },
            package_name,
            volume_current: 0,
            volume_max: 15,
            message: String::new(),
            position_ms: ji("positionMs"),
            duration_ms: ji("durationMs"),
            updated_ms: 0,
            speed: session.get("playbackSpeed").and_then(|v| v.as_f64()).unwrap_or(1.0),
            album_art_path: String::new(),
            is_liked,
            artwork_uri: js("artworkUri"),
        })
    }

    pub(crate) async fn try_companion_control(&self, action: &str, position_ms: Option<i64>) -> bool {
        if !self.ensure_companion().await {
            return false;
        }
        let body = match position_ms {
            Some(p) => format!("{{\"action\":\"{action}\",\"positionMs\":{p}}}"),
            None => format!("{{\"action\":\"{action}\"}}"),
        };
        let client = self.companion_http();
        match client
            .post(format!("{COMPANION_BASE}/control"))
            .header("content-type", "application/json")
            .body(body)
            .send()
            .await
        {
            Ok(resp) => resp.status().is_success(),
            Err(e) => {
                tracing::warn!("Companion /control {action} failed: {e}");
                self.invalidate_companion(&e.to_string());
                false
            }
        }
    }

    pub(crate) async fn get_companion_artwork_path(&self, track: &TrackInfo) -> String {
        if !track.has_track || track.package_name.trim().is_empty() {
            return String::new();
        }
        if !self.ensure_companion().await {
            return String::new();
        }
        let key = format!("{}|{}|{}", track.package_name, track.title, track.artist);
        let dir = self.data_dir.join("cover-cache");
        let cover_path = dir.join(format!("{}.jpg", stable_hash(&key)));
        if let Ok(md) = std::fs::metadata(&cover_path) {
            if md.len() > 0 {
                return cover_path.display().to_string();
            }
        }
        let client = self.companion_http();
        let url = format!(
            "{COMPANION_BASE}/artwork?packageName={}",
            companion_url_query_escape(&track.package_name)
        );
        let resp = match client.get(&url).send().await {
            Ok(r) => r,
            Err(e) => {
                tracing::warn!("Companion artwork failed: {e}");
                self.invalidate_companion(&e.to_string());
                return String::new();
            }
        };
        if !resp.status().is_success() {
            return String::new();
        }
        let bytes = match resp.bytes().await {
            Ok(b) => b,
            Err(_) => return String::new(),
        };
        if bytes.is_empty() || bytes.len() > 10 * 1024 * 1024 {
            return String::new();
        }
        let _ = std::fs::create_dir_all(&dir);
        trim_cover_cache(&dir, 200, 100 * 1024 * 1024);
        let tmp = dir.join(format!("{}.tmp-{}", stable_hash(&key), std::process::id()));
        if std::fs::write(&tmp, &bytes).is_ok() {
            let _ = std::fs::rename(&tmp, &cover_path);
            return cover_path.display().to_string();
        }
        String::new()
    }

    pub(crate) async fn get_album_art_path(&self, track: &TrackInfo) -> String {
        if !track.has_track || track.title.trim().is_empty() {
            return String::new();
        }
        let key = format!("{}|{}|{}", track.package_name, track.title, track.artist);
        let dir = self.data_dir.join("cover-cache");
        let cover_path = dir.join(format!("{}.png", stable_hash(&key)));
        if let Ok(md) = std::fs::metadata(&cover_path) {
            if md.len() > 0 {
                return cover_path.display().to_string();
            }
        }
        {
            let mut inner = self.state.inner.lock().unwrap();
            if inner.last_art_probe.elapsed() < Duration::from_secs(15) {
                return String::new();
            }
            inner.last_art_probe = Instant::now();
        }
        let xml = self.get_ui_snapshot().await;
        let Some((left, top, right, bottom)) = parse_album_art_bounds(&xml) else {
            return String::new();
        };
        let Some(screenshot) = self.run_adb_binary_str("exec-out screencap -p", 7000).await else {
            return String::new();
        };
        if screenshot.is_empty() {
            return String::new();
        }
        let img = match image::load_from_memory(&screenshot) {
            Ok(i) => i,
            Err(e) => {
                tracing::warn!("Album art decode failed: {e}");
                return String::new();
            }
        };
        let (w, h) = (img.width() as i64, img.height() as i64);
        let x = (left as i64).clamp(0, (w - 1).max(0));
        let y = (top as i64).clamp(0, (h - 1).max(0));
        let cw = ((right as i64 - x).clamp(1, (w - x).max(1))) as u32;
        let ch = ((bottom as i64 - y).clamp(1, (h - y).max(1))) as u32;
        let cropped = img.crop_imm(x as u32, y as u32, cw, ch);
        let _ = std::fs::create_dir_all(&dir);
        trim_cover_cache(&dir, 200, 100 * 1024 * 1024);
        let tmp = dir.join(format!("{}.tmp-{}.png", stable_hash(&key), std::process::id()));
        if cropped.save(&tmp).is_ok() {
            let _ = std::fs::rename(&tmp, &cover_path);
            return cover_path.display().to_string();
        }
        String::new()
    }

}

pub(crate) fn companion_url_query_escape(s: &str) -> String {
    // Uri.EscapeDataString equivalent for query values.
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}