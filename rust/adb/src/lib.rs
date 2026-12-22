pub mod companion;
pub mod process;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};
use scrcpybar_parsers::{parse_duration_from_seekbar, parse_media_session};
use serde::Serialize;
use sha2::{Digest, Sha256};

#[derive(Debug, Clone, PartialEq)]
pub struct TrackInfo {
    pub connected: bool,
    pub has_track: bool,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub is_playing: bool,
    pub package_name: String,
    pub app_name: String,
    pub volume_current: i64,
    pub volume_max: i64,
    pub message: String,
    pub position_ms: i64,
    pub duration_ms: i64,
    pub updated_ms: i64,
    pub speed: f64,
    pub album_art_path: String,
    pub is_liked: Option<bool>,
    /// Public https cover URL reported by the player, if any (empty otherwise).
    pub artwork_uri: String,
}

impl TrackInfo {
    pub fn disconnected() -> Self {
        TrackInfo {
            connected: false,
            has_track: false,
            title: String::new(),
            artist: String::new(),
            album: String::new(),
            is_playing: false,
            package_name: String::new(),
            app_name: String::new(),
            volume_current: 0,
            volume_max: 15,
            message: "Телефон не подключен или выключена отладка по USB".to_string(),
            position_ms: 0,
            duration_ms: 0,
            updated_ms: 0,
            speed: 1.0,
            album_art_path: String::new(),
            is_liked: None,
            artwork_uri: String::new(),
        }
    }
}

impl From<scrcpybar_parsers::TrackFacts> for TrackInfo {
    fn from(f: scrcpybar_parsers::TrackFacts) -> Self {
        TrackInfo {
            connected: f.connected,
            has_track: f.has_track,
            title: f.title,
            artist: f.artist,
            album: f.album,
            is_playing: f.is_playing,
            package_name: f.package_name,
            app_name: f.app_name,
            volume_current: 0,
            volume_max: 15,
            message: String::new(),
            position_ms: f.position_ms,
            duration_ms: 0,
            updated_ms: f.updated_ms,
            speed: f.speed,
            album_art_path: String::new(),
            is_liked: None,
            artwork_uri: String::new(),
        }
    }
}

fn serialize_speed<S>(v: &f64, ser: S) -> Result<S::Ok, S::Error>
where
    S: serde::Serializer,
{
    // System.Text.Json writes whole doubles without a decimal point (1.0 -> 1).
    if v.fract() == 0.0 && v.abs() < 9.0e15 {
        ser.serialize_i64(*v as i64)
    } else {
        ser.serialize_f64(*v)
    }
}

impl Serialize for TrackInfo {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        use serde::ser::SerializeMap;
        let mut m = serializer.serialize_map(Some(17))?;
        m.serialize_entry("connected", &self.connected)?;
        m.serialize_entry("hasTrack", &self.has_track)?;
        m.serialize_entry("title", &self.title)?;
        m.serialize_entry("artist", &self.artist)?;
        m.serialize_entry("album", &self.album)?;
        m.serialize_entry("isPlaying", &self.is_playing)?;
        m.serialize_entry("packageName", &self.package_name)?;
        m.serialize_entry("appName", &self.app_name)?;
        m.serialize_entry("volumeCurrent", &self.volume_current)?;
        m.serialize_entry("volumeMax", &self.volume_max)?;
        m.serialize_entry("message", &self.message)?;
        m.serialize_entry("positionMs", &self.position_ms)?;
        m.serialize_entry("durationMs", &self.duration_ms)?;
        m.serialize_entry("updatedMs", &self.updated_ms)?;
        m.serialize_entry("speed", &SerializeSpeed(&self.speed))?;
        m.serialize_entry("albumArtPath", &self.album_art_path)?;
        match &self.is_liked {
            Some(v) => m.serialize_entry("isLiked", v)?,
            None => m.serialize_entry("isLiked", &Option::<bool>::None)?,
        }
        m.end()
    }
}

struct SerializeSpeed<'a>(&'a f64);
impl Serialize for SerializeSpeed<'_> {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serialize_speed(self.0, serializer)
    }
}

pub(crate) struct InnerState {
    pub cached_info: Option<TrackInfo>,
    pub last_cache_at: Instant,
    pub duration_cache: HashMap<String, i64>,
    pub last_duration_probe: Instant,
    pub last_duration_key: String,
    pub last_known_duration_ms: i64,
    pub last_ui_xml: String,
    pub last_ui_xml_at: Instant,
    pub last_art_probe: Instant,
    pub device_serial: String,
    pub forwarded_serial: String,
    pub companion_forwarded: bool,
    pub companion_retry_after: Instant,
    pub companion_setup_done_for: String,
    pub companion_started_for: String,
    pub companion_setup_retry_after: Instant,
    pub companion_setup_retry_for: String,
    pub preferred_device: Option<Option<String>>,
    pub device_checked_at: Instant,
}

pub struct AdbService {
    pub(crate) adb_path: String,
    pub(crate) exe_dir: PathBuf,
    pub(crate) data_dir: PathBuf,
    pub(crate) state: Arc<State>,
}

pub(crate) struct State {
    pub inner: std::sync::Mutex<InnerState>,
    pub poll_lock: tokio::sync::Mutex<()>,
    pub companion_gate: tokio::sync::Mutex<()>,
    pub http: std::sync::Mutex<reqwest::Client>,
    pub companion_token: std::sync::Mutex<String>,
}

const DEVICE_RESELECT: Duration = Duration::from_secs(5);

impl AdbService {
    pub fn new(data_dir: PathBuf, exe_dir: PathBuf) -> Self {
        let adb_path = process::resolve_adb_path(&exe_dir);
        tracing::info!("Using ADB Path: {adb_path}");
        let now = Instant::now();
        AdbService {
            adb_path,
            exe_dir,
            data_dir,
            state: Arc::new(State {
                inner: std::sync::Mutex::new(InnerState {
                    cached_info: None,
                    last_cache_at: now.checked_sub(Duration::from_secs(3600)).unwrap_or(now),
                    duration_cache: HashMap::new(),
                    last_duration_probe: now.checked_sub(Duration::from_secs(3600)).unwrap_or(now),
                    last_duration_key: String::new(),
                    last_known_duration_ms: 0,
                    last_ui_xml: String::new(),
                    last_ui_xml_at: now.checked_sub(Duration::from_secs(3600)).unwrap_or(now),
                    last_art_probe: now.checked_sub(Duration::from_secs(3600)).unwrap_or(now),
                    device_serial: String::new(),
                    forwarded_serial: String::new(),
                    companion_forwarded: false,
                    companion_retry_after: now,
                    companion_setup_done_for: String::new(),
                    companion_started_for: String::new(),
                    companion_setup_retry_after: now,
                    companion_setup_retry_for: String::new(),
                    preferred_device: None,
                    device_checked_at: now.checked_sub(Duration::from_secs(3600)).unwrap_or(now),
                }),
                poll_lock: tokio::sync::Mutex::new(()),
                companion_gate: tokio::sync::Mutex::new(()),
                http: std::sync::Mutex::new(companion::create_companion_http("")),
                companion_token: std::sync::Mutex::new(String::new()),
            }),
        }
    }

    pub(crate) fn serial(&self) -> String {
        self.state.inner.lock().unwrap().device_serial.clone()
    }

    /// Prefixes an adb command with the selected device (validated snapshot).
    pub(crate) fn adb_args(&self, arguments: &str) -> Vec<String> {
        let serial = self.serial();
        let mut args: Vec<String> = Vec::new();
        if !serial.is_empty() {
            if process::is_valid_serial(&serial) {
                args.push("-s".to_string());
                args.push(serial);
            } else {
                tracing::warn!("Ignoring invalid device serial: {serial}");
            }
        }
        args.extend(arguments.split_whitespace().map(|s| s.to_string()));
        args
    }

    pub(crate) async fn run_adb_str(&self, arguments: &str, timeout_ms: u64) -> String {
        let args = self.adb_args(arguments);
        let arg_refs: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
        match process::run_text(&self.adb_path, &arg_refs, timeout_ms).await {
            Some(s) => s,
            None => {
                tracing::warn!("ADB command failed/timed out: {arguments}");
                String::new()
            }
        }
    }

    pub(crate) async fn run_adb_argv(&self, args: &[String], timeout_ms: u64) -> String {
        let arg_refs: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
        match process::run_text(&self.adb_path, &arg_refs, timeout_ms).await {
            Some(s) => s,
            None => {
                tracing::warn!("ADB command failed/timed out: {}", args.join(" "));
                String::new()
            }
        }
    }

    pub(crate) async fn run_adb_binary_str(&self, arguments: &str, timeout_ms: u64) -> Option<Vec<u8>> {
        let args = self.adb_args(arguments);
        let arg_refs: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
        process::run_binary(&self.adb_path, &arg_refs, timeout_ms).await
    }

    fn set_cached(&self, value: TrackInfo) -> TrackInfo {
        let mut inner = self.state.inner.lock().unwrap();
        inner.cached_info = Some(value.clone());
        inner.last_cache_at = Instant::now();
        value
    }

    pub(crate) fn invalidate_cache(&self) {
        self.state.inner.lock().unwrap().cached_info = None;
    }

    fn cache_fresh(&self, cached: &TrackInfo) -> bool {
        let inner = self.state.inner.lock().unwrap();
        let ttl = if cached.has_track && !cached.is_playing { Duration::from_millis(4000) } else { Duration::from_millis(800) };
        inner.last_cache_at.elapsed() < ttl
    }

    pub async fn get_now_playing(&self, force_refresh: bool) -> TrackInfo {
        if !force_refresh {
            let cached = self.state.inner.lock().unwrap().cached_info.clone();
            if let Some(c) = cached {
                if self.cache_fresh(&c) {
                    return c;
                }
            }
        }

        let acquired = tokio::time::timeout(Duration::from_secs(3), self.state.poll_lock.lock()).await;
        let _guard = match acquired {
            Ok(g) => g,
            Err(_) => {
                // Poller is inside a long device/companion sequence: stale beats hanging.
                if let Some(stale) = self.state.inner.lock().unwrap().cached_info.clone() {
                    return stale;
                }
                self.state.poll_lock.lock().await
            }
        };

        if !force_refresh {
            let cached = self.state.inner.lock().unwrap().cached_info.clone();
            if let Some(c) = cached {
                if self.cache_fresh(&c) {
                    return c;
                }
            }
        }

        if !self.resolve_device(false).await {
            return self.set_cached(TrackInfo::disconnected());
        }

        if let Some(companion_track) = self.try_get_companion_track().await {
            let (vol, vol_max) = self.get_volume().await;
            let art = self
                .reuse_cached_artwork(&companion_track)
                .unwrap_or_else(|| String::new());
            let art = if art.is_empty() {
                self.get_companion_artwork_path(&companion_track).await
            } else {
                art
            };
            let mut published = companion_track;
            published.volume_current = vol;
            published.volume_max = vol_max;
            published.album_art_path = art;
            return self.set_cached(published);
        }

        let dump_output = self.run_adb_str("shell dumpsys media_session", 3000).await;
        let mut track: TrackInfo = parse_media_session(&dump_output).into();
        let duration_ms = self.get_track_duration(&track).await;
        let position_ms = self.get_estimated_position(&track).await;
        let album_art_path = self.get_album_art_path(&track).await;
        let (vol_cur, vol_max) = self.get_volume().await;
        track.connected = true;
        track.volume_current = vol_cur;
        track.volume_max = vol_max;
        track.duration_ms = duration_ms;
        track.position_ms = position_ms;
        track.album_art_path = album_art_path;
        self.set_cached(track)
    }

    async fn list_device_serials(&self) -> Vec<String> {
        let mut serials = Vec::new();
        let output = match process::run_text(&self.adb_path, &["devices"], 2500).await {
            Some(s) => s,
            None => return serials,
        };
        for raw in output.lines() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with("List of devices") || line.starts_with('*') {
                continue;
            }
            let parts: Vec<&str> = line.split(|c: char| c == ' ' || c == '\t').filter(|p| !p.is_empty()).collect();
            if parts.len() >= 2 && parts[1] == "device" && process::is_valid_serial(parts[0]) {
                serials.push(parts[0].to_string());
            }
        }
        serials
    }

    fn get_preferred_device(&self) -> String {
        {
            let inner = self.state.inner.lock().unwrap();
            if let Some(cached) = &inner.preferred_device {
                return cached.clone().unwrap_or_default();
            }
        }
        let mut value = String::new();
        let file = self.exe_dir.join("device.txt");
        if let Ok(text) = std::fs::read_to_string(&file) {
            for line in text.lines() {
                let trimmed = line.trim();
                if trimmed.is_empty() || trimmed.starts_with('#') {
                    continue;
                }
                value = trimmed.to_string();
                break;
            }
        }
        if value.is_empty() {
            value = std::env::var("SCRCPYBAR_DEVICE").unwrap_or_default().trim().to_string();
        }
        self.state.inner.lock().unwrap().preferred_device = Some(Some(value.clone()));
        value
    }

    pub(crate) async fn resolve_device(&self, force: bool) -> bool {
        {
            let inner = self.state.inner.lock().unwrap();
            if !force && inner.device_checked_at.elapsed() < DEVICE_RESELECT {
                return !inner.device_serial.is_empty();
            }
        }
        self.state.inner.lock().unwrap().device_checked_at = Instant::now();
        let serials = self.list_device_serials().await;

        if serials.is_empty() {
            let mut inner = self.state.inner.lock().unwrap();
            if !inner.device_serial.is_empty() {
                tracing::info!("Phone disconnected");
                inner.device_serial.clear();
                inner.forwarded_serial.clear();
                inner.companion_forwarded = false;
                inner.cached_info = None;
            }
            return false;
        }

        let chosen: String = if serials.len() == 1 {
            serials[0].clone()
        } else {
            let preference = self.get_preferred_device();
            let preferred = serials.iter().find(|s| {
                s.eq_ignore_ascii_case(&preference)
                    || (!preference.is_empty() && s.to_lowercase().starts_with(&preference.to_lowercase()))
            });
            match preferred {
                Some(p) => {
                    tracing::info!("Using preferred phone {p}");
                    p.clone()
                }
                None => {
                    tracing::warn!(
                        "Preferred phone '{preference}' is not connected, falling back to {}",
                        serials[0]
                    );
                    serials[0].clone()
                }
            }
        };

        {
            let mut inner = self.state.inner.lock().unwrap();
            if chosen != inner.device_serial {
                tracing::info!("Selected phone: {chosen}");
                inner.device_serial = chosen.clone();
                inner.companion_forwarded = false;
                inner.cached_info = None;
            }
        }

        self.ensure_companion_installed(&chosen).await;
        true
    }

    async fn get_ui_snapshot(&self) -> String {
        {
            let inner = self.state.inner.lock().unwrap();
            if !inner.last_ui_xml.is_empty() && inner.last_ui_xml_at.elapsed() < Duration::from_secs(2) {
                return inner.last_ui_xml.clone();
            }
        }
        self.run_adb_str("shell uiautomator dump /sdcard/scrcpybar_window.xml", 4000).await;
        let xml = self.run_adb_str("shell cat /sdcard/scrcpybar_window.xml", 4000).await;
        let mut inner = self.state.inner.lock().unwrap();
        inner.last_ui_xml = xml.clone();
        inner.last_ui_xml_at = Instant::now();
        xml
    }

    async fn get_track_duration(&self, track: &TrackInfo) -> i64 {
        if !track.has_track || track.title.trim().is_empty() {
            return 0;
        }
        let key = format!("{}|{}|{}", track.package_name, track.title, track.artist);
        {
            let inner = self.state.inner.lock().unwrap();
            if let Some(cached) = inner.duration_cache.get(&key) {
                return *cached;
            }
            if inner.last_duration_probe.elapsed() < Duration::from_secs(5) {
                return if inner.last_duration_key == key { inner.last_known_duration_ms } else { 0 };
            }
        }
        self.state.inner.lock().unwrap().last_duration_probe = Instant::now();
        let xml = self.get_ui_snapshot().await;
        let duration = parse_duration_from_seekbar(&xml);
        if duration > 0 {
            let mut inner = self.state.inner.lock().unwrap();
            if inner.duration_cache.len() > 500 {
                inner.duration_cache.clear();
            }
            inner.duration_cache.insert(key.clone(), duration);
            inner.last_known_duration_ms = duration;
            inner.last_duration_key = key;
        }
        duration
    }

    async fn get_estimated_position(&self, track: &TrackInfo) -> i64 {
        if !track.is_playing || track.updated_ms <= 0 {
            return track.position_ms.max(0);
        }
        let output = self.run_adb_str("shell cat /proc/uptime", 1500).await;
        let first = output.split_whitespace().next().unwrap_or("0");
        let Ok(uptime_seconds) = first.parse::<f64>() else {
            return track.position_ms.max(0);
        };
        let uptime_ms = (uptime_seconds * 1000.0) as i64;
        let elapsed = (uptime_ms - track.updated_ms).max(0);
        track.position_ms + (elapsed as f64 * track.speed.max(0.0)) as i64
    }

    pub(crate) async fn get_volume(&self) -> (i64, i64) {
        let audio = self.run_adb_str("shell cmd audio get-stream-volume 3", 2000).await;
        static RE1: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
        let re1 = RE1.get_or_init(|| regex::Regex::new(r"getStreamVolume\(3\)\s*->\s*(\d+)").unwrap());
        if let Some(cap) = re1.captures(&audio) {
            if let Ok(cur) = cap[1].parse::<i64>() {
                return (cur.clamp(0, 15), 15);
            }
        }
        let output = self.run_adb_str("shell cmd media_session volume --stream 3 --get", 2000).await;
        static RE2: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
        let re2 = RE2.get_or_init(|| regex::Regex::new(r"volume is (\d+) in range \[(\d+)\.\.(\d+)\]").unwrap());
        if let Some(cap) = re2.captures(&output) {
            let cur: i64 = cap[1].parse().unwrap_or(0);
            let max: i64 = cap[3].parse().unwrap_or(15);
            let eff_max = if max <= 0 { 15 } else { max };
            return (cur.clamp(0, eff_max), eff_max);
        }
        (0, 15)
    }

    fn reuse_cached_artwork(&self, fresh: &TrackInfo) -> Option<String> {
        let inner = self.state.inner.lock().unwrap();
        let cached = inner.cached_info.as_ref()?;
        if cached.has_track != fresh.has_track || fresh.is_playing {
            return None;
        }
        if cached.title != fresh.title || cached.artist != fresh.artist {
            return None;
        }
        if cached.album_art_path.is_empty() || !std::path::Path::new(&cached.album_art_path).exists() {
            return None;
        }
        Some(cached.album_art_path.clone())
    }

    // ---- controls (mirror C#; companion first, adb dispatch fallback) ----

    pub async fn play_pause(&self) {
        if !self.try_companion_control("playPause", None).await {
            self.run_adb_str("shell cmd media_session dispatch play-pause", 2000).await;
        }
        self.invalidate_cache();
    }

    pub async fn next_track(&self) {
        if !self.try_companion_control("next", None).await {
            self.run_adb_str("shell cmd media_session dispatch next", 2000).await;
        }
        self.invalidate_cache();
    }

    pub async fn previous_track(&self) {
        if !self.try_companion_control("previous", None).await {
            self.run_adb_str("shell cmd media_session dispatch previous", 2000).await;
        }
        self.invalidate_cache();
    }

    pub async fn like(&self, liked: bool) -> bool {
        let action = if liked { "like" } else { "unlike" };
        if !self.try_companion_control(action, None).await {
            return false;
        }
        self.invalidate_cache();
        true
    }

    pub async fn seek_relative(&self, seconds: i64) {
        if seconds == 0 {
            return;
        }
        let current = self.get_now_playing(true).await;
        if current.duration_ms > 0 {
            let target = (current.position_ms + seconds * 1000).clamp(0, current.duration_ms);
            if self.try_companion_control("seek", Some(target)).await {
                self.invalidate_cache();
                return;
            }
        }
        let action = if seconds > 0 { "fast-forward" } else { "rewind" };
        self.run_adb_str(&format!("shell cmd media_session dispatch {action}"), 2000).await;
        self.invalidate_cache();
    }

    pub async fn seek_to_position(&self, position_ms: i64, duration_ms: i64) -> bool {
        if duration_ms <= 0 {
            return false;
        }
        if self
            .try_companion_control("seek", Some(position_ms.clamp(0, duration_ms)))
            .await
        {
            self.invalidate_cache();
            return true;
        }
        let fraction = (position_ms as f64 / duration_ms as f64).clamp(0.0, 1.0);
        self.run_adb_str("shell uiautomator dump /sdcard/scrcpybar_window.xml", 4000).await;
        let xml = self.run_adb_str("shell cat /sdcard/scrcpybar_window.xml", 4000).await;
        let Some((left, top, right, bottom)) = parse_seekbar_bounds(&xml) else {
            return false;
        };
        let x = left + ((right - left) as f64 * fraction).round() as i64;
        let y = top + (bottom - top) / 2;
        self.run_adb_str(&format!("shell input tap {x} {y}"), 2000).await;
        self.invalidate_cache();
        true
    }

    pub async fn volume_up(&self) {
        let output = self.run_adb_str("shell cmd audio adj-volume 3 RAISE", 2500).await;
        if !output.trim().is_empty() && !output.contains("adjustStreamVolume") {
            self.run_adb_str("shell input keyevent 24", 2500).await;
        }
        self.invalidate_cache();
    }

    pub async fn volume_down(&self) {
        let output = self.run_adb_str("shell cmd audio adj-volume 3 LOWER", 2500).await;
        if !output.trim().is_empty() && !output.contains("adjustStreamVolume") {
            self.run_adb_str("shell input keyevent 25", 2500).await;
        }
        self.invalidate_cache();
    }

    pub async fn set_volume(&self, volume: i64) {
        let volume = volume.clamp(0, 15);
        let output = self.run_adb_str(&format!("shell cmd audio set-volume 3 {volume}"), 2500).await;
        if !output.trim().is_empty() && !output.contains("setStreamVolume") {
            self.run_adb_str(&format!("shell cmd media_session volume --stream 3 --set {volume}"), 2500).await;
        }
        self.invalidate_cache();
    }
}

pub(crate) fn parse_seekbar_bounds(xml: &str) -> Option<(i64, i64, i64, i64)> {
    static RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let re = RE.get_or_init(|| {
        regex::Regex::new(r#"class="android\.widget\.SeekBar"[^>]*bounds="\[(\d+),(\d+)\]\[(\d+),(\d+)\]""#).unwrap()
    });
    let cap = re.captures(xml)?;
    Some((
        cap[1].parse().ok()?,
        cap[2].parse().ok()?,
        cap[3].parse().ok()?,
        cap[4].parse().ok()?,
    ))
}

pub fn stable_hash(value: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(value.as_bytes());
    let hash = hasher.finalize();
    hash[..8].iter().map(|b| format!("{b:02X}")).collect()
}

pub fn trim_cover_cache(directory: &std::path::Path, max_files: usize, max_bytes: u64) {
    let Ok(entries) = std::fs::read_dir(directory) else { return };
    let mut files: Vec<(std::time::SystemTime, u64, PathBuf)> = Vec::new();
    for e in entries.flatten() {
        if let Ok(md) = e.metadata() {
            files.push((md.modified().unwrap_or(std::time::SystemTime::UNIX_EPOCH), md.len(), e.path()));
        }
    }
    files.sort_by_key(|(t, _, _)| *t);
    let mut total: u64 = files.iter().map(|f| f.1).sum();
    let remove_by_count = files.len().saturating_sub(max_files);
    for (i, (_, len, path)) in files.iter().enumerate() {
        if i >= remove_by_count && total <= max_bytes {
            break;
        }
        if std::fs::remove_file(path).is_ok() {
            total = total.saturating_sub(*len);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stable_hash_known_vector() {
        // SHA-256("test") = 9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08
        assert_eq!(stable_hash("test"), "9F86D081884C7D65");
    }

    #[test]
    fn seekbar_bounds_parse() {
        let xml = r#"<node class="android.widget.SeekBar" content-desc="1:02 / 3:35" bounds="[10,20][310,42]" />"#;
        assert_eq!(parse_seekbar_bounds(xml), Some((10, 20, 310, 42)));
        assert_eq!(parse_seekbar_bounds("<node/>"), None);
    }
}