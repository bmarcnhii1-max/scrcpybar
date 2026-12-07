pub mod activity;
pub mod ipc;

pub use scrcpybar_parsers::PresenceTrack;

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use scrcpybar_parsers::presence_key;
use tokio_util::sync::CancellationToken;

const DEFAULT_CLIENT_ID: &str = "1578780835404841000";

fn read_discord_json(data_dir: &std::path::Path) -> Option<serde_json::Value> {
    let path = data_dir.join("discord.json");
    let text = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&text).ok()
}

/// Precedence: env SCRCPYBAR_DISCORD_CLIENT_ID > config > discord.json > built-in.
pub fn resolve_client_id(config_client_id: Option<&str>, data_dir: &std::path::Path) -> String {
    if let Ok(env) = std::env::var("SCRCPYBAR_DISCORD_CLIENT_ID") {
        if !env.trim().is_empty() {
            return env.trim().to_string();
        }
    }
    if let Some(cfg) = config_client_id {
        if !cfg.trim().is_empty() {
            return cfg.trim().to_string();
        }
    }
    if let Some(v) = read_discord_json(data_dir) {
        if let Some(id) = v.get("clientId").and_then(|x| x.as_str()) {
            if !id.trim().is_empty() {
                return id.trim().to_string();
            }
        }
    }
    DEFAULT_CLIENT_ID.to_string()
}

/// Env 0/false/off disables; then config false; then discord.json; default true.
pub fn resolve_enabled(config_enabled: Option<bool>, data_dir: &std::path::Path) -> bool {
    if let Ok(env) = std::env::var("SCRCPYBAR_DISCORD_ENABLED") {
        let e = env.trim().to_lowercase();
        if e == "0" || e == "false" || e == "off" {
            return false;
        }
    }
    if config_enabled == Some(false) {
        return false;
    }
    if let Some(v) = read_discord_json(data_dir) {
        if let Some(enabled) = v.get("enabled").and_then(|x| x.as_bool()) {
            return enabled;
        }
    }
    true
}

pub struct DiscordService {
    client_id: String,
    data_dir: PathBuf,
    enabled: AtomicBool,
    connected: AtomicBool,
}

impl DiscordService {
    pub fn new(client_id: String, enabled: bool, data_dir: PathBuf) -> Self {
        let configured = !client_id.is_empty();
        DiscordService {
            client_id,
            data_dir,
            enabled: AtomicBool::new(enabled && configured),
            connected: AtomicBool::new(false),
        }
    }

    pub fn configured(&self) -> bool {
        !self.client_id.is_empty()
    }

    pub fn client_id(&self) -> &str {
        &self.client_id
    }

    pub fn enabled(&self) -> bool {
        self.enabled.load(Ordering::SeqCst)
    }

    pub fn connected(&self) -> bool {
        self.connected.load(Ordering::SeqCst)
    }

    pub fn set_enabled(&self, on: bool) {
        self.enabled.store(on && self.configured(), Ordering::SeqCst);
        self.persist_enabled(on);
    }

    fn persist_enabled(&self, enabled: bool) {
        let path = self.data_dir.join("discord.json");
        let mut existing_id = String::new();
        if let Some(v) = read_discord_json(&self.data_dir) {
            if let Some(id) = v.get("clientId").and_then(|x| x.as_str()) {
                existing_id = id.to_string();
            }
        }
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let body = serde_json::json!({ "enabled": enabled, "clientId": existing_id }).to_string();
        if let Err(e) = std::fs::write(&path, body) {
            tracing::warn!("Discord settings persist failed: {e}");
        }
    }

    pub async fn run(self: Arc<Self>, track_rx: tokio::sync::watch::Receiver<Option<PresenceTrack>>, ct: CancellationToken) {
        if !self.configured() {
            tracing::info!("Discord Rich Presence is off: no client ID configured.");
            return;
        }
        tracing::info!(
            "Discord Rich Presence {} (client {}).",
            if self.enabled() { "enabled" } else { "paused" },
            self.client_id
        );
        let mut last_key = String::new();
        while !ct.is_cancelled() {
            if !self.enabled() {
                self.connected.store(false, Ordering::SeqCst);
                last_key.clear();
                if sleep_or_cancel(Duration::from_secs(5), &ct).await {
                    return;
                }
                continue;
            }

            let mut conn = match ipc::connect().await {
                Some(c) => c,
                None => {
                    self.connected.store(false, Ordering::SeqCst);
                    if sleep_or_cancel(Duration::from_secs(10), &ct).await {
                        return;
                    }
                    continue;
                }
            };

            match ipc::handshake(&mut conn, &self.client_id, &ct).await {
                Ok(true) => {}
                Ok(false) => {
                    self.connected.store(false, Ordering::SeqCst);
                    if sleep_or_cancel(Duration::from_secs(10), &ct).await {
                        return;
                    }
                    continue;
                }
                Err(ipc::IpcError::Cancelled) => return,
                Err(e) => {
                    tracing::warn!("Discord handshake failed: {e:?}");
                    self.connected.store(false, Ordering::SeqCst);
                    if sleep_or_cancel(Duration::from_secs(10), &ct).await {
                        return;
                    }
                    continue;
                }
            }

            self.connected.store(true, Ordering::SeqCst);
            let outcome = self.serve(&mut conn, &track_rx, &mut last_key, &ct).await;
            self.connected.store(false, Ordering::SeqCst);
            match outcome {
                ServeOutcome::Cancelled => return,
                ServeOutcome::Disabled | ServeOutcome::Disconnected => {
                    if sleep_or_cancel(Duration::from_secs(10), &ct).await {
                        return;
                    }
                }
            }
        }
    }

    async fn serve(
        &self,
        conn: &mut ipc::Conn,
        track_rx: &tokio::sync::watch::Receiver<Option<PresenceTrack>>,
        last_key: &mut String,
        ct: &CancellationToken,
    ) -> ServeOutcome {
        let mut last_sent = String::new();
        let mut last_send_at: Option<Instant> = None;
        loop {
            if ct.is_cancelled() {
                return ServeOutcome::Cancelled;
            }
            if !self.enabled() {
                let _ = ipc::send_activity(conn, None, ct).await;
                last_key.clear();
                return ServeOutcome::Disabled;
            }

            let track = track_rx.borrow().clone().unwrap_or_default();
            let key = presence_key(&track);
            let resend_after = if track.is_playing { 5 } else { 15 };
            let due = match last_send_at {
                None => true,
                Some(t) => t.elapsed() >= Duration::from_secs(resend_after),
            };
            if key != last_sent || due {
                match ipc::send_activity(conn, activity::build_activity(&track), ct).await {
                    Ok(()) => {
                        last_sent = key.clone();
                        *last_key = key;
                        last_send_at = Some(Instant::now());
                        self.connected.store(true, Ordering::SeqCst);
                    }
                    Err(ipc::IpcError::Cancelled) => return ServeOutcome::Cancelled,
                    Err(e) => {
                        tracing::warn!("Discord SET_ACTIVITY failed: {e:?}");
                        return ServeOutcome::Disconnected;
                    }
                }
            }

            if sleep_or_cancel(Duration::from_secs(2), ct).await {
                return ServeOutcome::Cancelled;
            }
        }
    }
}

enum ServeOutcome {
    Cancelled,
    Disabled,
    Disconnected,
}

async fn sleep_or_cancel(dur: Duration, ct: &CancellationToken) -> bool {
    tokio::select! {
        biased;
        _ = ct.cancelled() => true,
        _ = tokio::time::sleep(dur) => false,
    }
}