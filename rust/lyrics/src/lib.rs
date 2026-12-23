pub mod cache;
pub mod providers;
pub mod translate;

pub use translate::{chunk_lines, count_syllables, is_mostly_ascii, looks_like_target, pick_best_translation};

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};
use scrcpybar_parsers::{build_key, clean, clean_names, normalize, parse_lrc, parse_ttml, LyricLine};
use serde::Serialize;
use tokio_util::sync::CancellationToken;

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LyricsResult {
    pub found: bool,
    pub instrumental: bool,
    pub plain: String,
    pub lines: Vec<LyricLine>,
    pub source: String,
    pub version: String,
}

#[derive(Debug)]
pub struct Cancelled;

pub(crate) struct ProviderBackoff {
    pub paused_until: Instant,
    pub strikes: u32,
    pub success_streak: u32,
}

pub(crate) struct CachedLyrics {
    pub result: LyricsResult,
    pub cached_at: Instant,
}

pub(crate) struct PinsState {
    pub table: HashMap<String, String>,
    pub read_at: SystemTime,
}

pub(crate) struct Inner {
    pub memory: Mutex<HashMap<String, CachedLyrics>>,
    pub last_attempt: Mutex<HashMap<String, Instant>>,
    pub translation_attempts: Mutex<HashMap<String, Instant>>,
    pub backoff: Mutex<HashMap<String, ProviderBackoff>>,
    pub pins: Mutex<Option<PinsState>>,
}

pub struct LyricsService {
    pub(crate) http: reqwest::Client,
    pub(crate) inner: Arc<Inner>,
    pub(crate) data_dir: PathBuf,
    pub(crate) bundled: HashMap<String, String>,
}

const NEGATIVE_TTL: Duration = Duration::from_secs(600);
const FAILED_RETRY: Duration = Duration::from_secs(120);

impl LyricsService {
    /// `bundled` pairs are (file stem, body) for embedded pinned lyrics;
    /// keys are normalized here exactly like the C# Bundled getter.
    pub fn new(data_dir: PathBuf, bundled: Vec<(String, String)>) -> Self {
        // Lrclib-App-Id is a registered client-side application ID (public, ~180 req/min).
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(
            "Lrclib-App-Id",
            reqwest::header::HeaderValue::from_static("OQ87dX1cjpMAwrw4qnYjVDJ0lOhsjTXhbohNQVmH_Jk"),
        );
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(12))
            .default_headers(headers)
            .user_agent("ScrcpyBar/1.0 (Windows Game Bar music widget)")
            .build()
            .expect("http client");
        let mut backoff = HashMap::new();
        for name in ["lrclib", "better-lyrics", "lrc.red", "lrcmux", "synclrc"] {
            backoff.insert(
                name.to_string(),
                ProviderBackoff { paused_until: Instant::now(), strikes: 0, success_streak: 0 },
            );
        }
        let bundled = bundled
            .into_iter()
            .map(|(stem, body)| (normalize(&stem), body))
            .collect();
        LyricsService {
            http,
            inner: Arc::new(Inner {
                memory: Mutex::new(HashMap::new()),
                last_attempt: Mutex::new(HashMap::new()),
                translation_attempts: Mutex::new(HashMap::new()),
                backoff: Mutex::new(backoff),
                pins: Mutex::new(None),
            }),
            data_dir,
            bundled,
        }
    }

    fn cache_path(&self, key: &str) -> PathBuf {
        self.data_dir.join("lyrics-cache").join(format!("{key}.lyrics"))
    }

    fn is_stale_plain(result: &LyricsResult) -> bool {
        result.found && result.lines.is_empty() && !result.plain.trim().is_empty()
    }

    fn trim_attempt_journal(&self) {
        let mut map = self.inner.last_attempt.lock().unwrap();
        if map.len() <= 1000 {
            return;
        }
        let keep_after = Instant::now() - FAILED_RETRY;
        map.retain(|_, t| *t >= keep_after);
    }

    fn trim_disk_cache(&self) {
        let dir = self.data_dir.join("lyrics-cache");
        let Ok(entries) = std::fs::read_dir(&dir) else { return };
        let mut files: Vec<(std::time::SystemTime, u64, PathBuf)> = Vec::new();
        for e in entries.flatten() {
            let path = e.path();
            if path.extension().map(|x| x == "lyrics").unwrap_or(false) {
                if let Ok(md) = e.metadata() {
                    files.push((md.modified().unwrap_or(std::time::SystemTime::UNIX_EPOCH), md.len(), path));
                }
            }
        }
        files.sort_by_key(|(t, _, _)| *t);
        let mut total: u64 = files.iter().map(|f| f.1).sum();
        let remove_by_count = files.len().saturating_sub(500);
        for (i, (_, len, path)) in files.iter().enumerate() {
            if i >= remove_by_count && total <= 50 * 1024 * 1024 {
                break;
            }
            if std::fs::remove_file(path).is_ok() {
                total = total.saturating_sub(*len);
            }
        }
    }

    async fn write_text_atomic(&self, path: &std::path::Path, content: &str, ct: &CancellationToken) -> Result<(), Cancelled> {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let tmp = path.with_extension(format!("tmp-{}", std::process::id()));
        tokio::select! {
            biased;
            _ = ct.cancelled() => return Err(Cancelled),
            r = tokio::fs::write(&tmp, content) => { r.map_err(|e| { tracing::warn!("cache write failed: {e}"); Cancelled })?; }
        }
        std::fs::rename(&tmp, path).map_err(|e| {
            tracing::warn!("cache rename failed: {e}");
            Cancelled
        })?;
        Ok(())
    }

    pub async fn get(
        &self,
        title: &str,
        artist: &str,
        duration_ms: i64,
        force_refresh: bool,
        lang: Option<&str>,
        ct: &CancellationToken,
    ) -> Result<LyricsResult, Cancelled> {
        let (raw_title, raw_artist) = clean_names(Some(title), Some(artist));

        if let Some(l) = lang {
            let l = l.trim().to_lowercase();
            if l == "ru" || l == "en" || l == "uk" {
                return self.get_translated(&raw_title, &raw_artist, duration_ms, force_refresh, &l, ct).await;
            }
        }

        let clean_title = clean(&raw_title);
        let clean_artist = clean(&raw_artist);

        if clean_title.trim().is_empty() {
            return Ok(LyricsResult {
                found: false,
                instrumental: false,
                plain: String::new(),
                lines: Vec::new(),
                source: "none".to_string(),
                version: String::new(),
            });
        }

        // Bundled exact files win over everything, including the cache.
        if let Some(bundled) = self.fetch_bundled(&raw_title) {
            let duration_seconds = if duration_ms > 0 { (duration_ms / 1000) as i32 } else { 0 };
            let timed = with_estimated_timing(bundled, duration_seconds);
            let key = build_key(&raw_artist, &raw_title, duration_ms);
            self.inner.memory.lock().unwrap().insert(key, CachedLyrics { result: timed.clone(), cached_at: Instant::now() });
            return Ok(timed);
        }

        let key = build_key(&raw_artist, &raw_title, duration_ms);

        if !force_refresh {
            let recent_fail = self
                .inner
                .last_attempt
                .lock()
                .unwrap()
                .get(&key)
                .map(|t| t.elapsed() < FAILED_RETRY)
                .unwrap_or(false);
            if recent_fail {
                if let Some(prior) = self.inner.memory.lock().unwrap().get(&key) {
                    if prior.result.found || prior.cached_at.elapsed() < NEGATIVE_TTL {
                        return Ok(prior.result.clone());
                    }
                }
                return Ok(not_found("unavailable"));
            }
        }
        self.inner.last_attempt.lock().unwrap().insert(key.clone(), Instant::now());
        self.trim_attempt_journal();

        if !force_refresh {
            let mut memory = self.inner.memory.lock().unwrap();
            if let Some(cached) = memory.get(&key) {
                if !Self::is_stale_plain(&cached.result)
                    && (cached.result.found || cached.cached_at.elapsed() < NEGATIVE_TTL)
                {
                    return Ok(cached.result.clone());
                }
                memory.remove(&key);
            }
        }

        let cache_path = self.cache_path(&key);
        if !force_refresh && cache_path.exists() {
            match tokio::select! {
                biased;
                _ = ct.cancelled() => return Err(Cancelled),
                r = tokio::fs::read_to_string(&cache_path) => r,
            } {
                Ok(raw) => {
                    let result = cache::parse_cached(&raw);
                    if !Self::is_stale_plain(&result) && result.found {
                        self.inner.memory.lock().unwrap().insert(
                            key.clone(),
                            CachedLyrics { result: result.clone(), cached_at: Instant::now() },
                        );
                        return Ok(result);
                    }
                }
                Err(e) => tracing::warn!("Lyrics cache read failed: {e}"),
            }
        }

        if !force_refresh {
            let hit = {
            let memory = self.inner.memory.lock().unwrap();
            memory
                .get(&key)
                .filter(|c| {
                    !Self::is_stale_plain(&c.result)
                        && (c.result.found || c.cached_at.elapsed() < NEGATIVE_TTL)
                })
                .map(|c| c.result.clone())
        };
        if let Some(after_wait) = hit {
            return Ok(after_wait);
        }
        self.inner.memory.lock().unwrap().remove(&key);
        }

        let fetched = self
            .fetch_async(&raw_title, &raw_artist, &clean_title, &clean_artist, duration_ms, ct)
            .await?;

        if fetched.source != "unavailable" {
            let mut memory = self.inner.memory.lock().unwrap();
            if memory.len() > 200 {
                let stale: Vec<String> = memory
                    .iter()
                    .filter(|(_, v)| !v.result.found)
                    .map(|(k, _)| k.clone())
                    .collect();
                for k in stale {
                    memory.remove(&k);
                }
                if memory.len() > 200 {
                    memory.clear();
                }
            }
            memory.insert(key.clone(), CachedLyrics { result: fetched.clone(), cached_at: Instant::now() });
        }

        if fetched.found {
            match self.write_text_atomic(&cache_path, &cache::serialize(&fetched), ct).await {
                Ok(()) => self.trim_disk_cache(),
                Err(e) => return Err(e),
            }
        }

        Ok(fetched)
    }

    async fn fetch_async(
        &self,
        raw_title: &str,
        raw_artist: &str,
        title: &str,
        artist: &str,
        duration_ms: i64,
        ct: &CancellationToken,
    ) -> Result<LyricsResult, Cancelled> {
        let duration_seconds = if duration_ms > 0 { (duration_ms / 1000) as i32 } else { 0 };

        if let Some(bundled) = self.fetch_bundled(raw_title) {
            return Ok(with_estimated_timing(bundled, duration_seconds));
        }
        if let Some(pinned) = self.fetch_pinned(raw_title, ct).await? {
            return Ok(with_estimated_timing(pinned, duration_seconds));
        }

        let core = self.fetch_core(raw_title, raw_artist, title, artist, duration_seconds, ct).await?;

        if core.lines.is_empty() {
            if let Some((split_title, split_artist)) = try_split_artist_title(raw_title, raw_artist) {
                let retry = self
                    .fetch_core(&split_title, &split_artist, &clean(&split_title), &clean(&split_artist), duration_seconds, ct)
                    .await?;
                if retry.found && !retry.lines.is_empty() {
                    return Ok(with_estimated_timing(retry, duration_seconds));
                }
            }
        }

        Ok(with_estimated_timing(core, duration_seconds))
    }

    async fn fetch_core(
        &self,
        raw_title: &str,
        raw_artist: &str,
        title: &str,
        artist: &str,
        duration_seconds: i32,
        ct: &CancellationToken,
    ) -> Result<LyricsResult, Cancelled> {
        #[derive(Clone, Copy)]
        enum Kind {
            Lrcred,
            BetterLyrics,
            Lrcmux,
            SyncLrc,
            Lrclib,
        }
        let mut kinds = [Kind::Lrcred, Kind::BetterLyrics, Kind::Lrcmux, Kind::SyncLrc, Kind::Lrclib];
        // Fisher-Yates with a time-seeded xorshift (load spreading only).
        let mut seed = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0x9E3779B97F4A7C15)
            | 1;
        let mut next_rand = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for i in (1..kinds.len()).rev() {
            let j = (next_rand() % ((i + 1) as u64)) as usize;
            kinds.swap(i, j);
        }

        let mut plain_fallback: Option<LyricsResult> = None;
        let mut saw_unavailable = false;
        for kind in kinds {
            let result = match kind {
                Kind::Lrcred => self.fetch_lrcred(raw_title, raw_artist, duration_seconds, ct).await?,
                Kind::BetterLyrics => self.fetch_better_lyrics(raw_title, raw_artist, duration_seconds, ct).await?,
                Kind::Lrcmux => self.fetch_lrcmux(raw_title, raw_artist, duration_seconds, ct).await?,
                Kind::SyncLrc => self.fetch_synclrc(raw_title, raw_artist, duration_seconds, ct).await?,
                Kind::Lrclib => self.fetch_lrclib(raw_title, raw_artist, title, artist, duration_seconds, ct).await?,
            };
            let Some(result) = result else { continue };
            if result.source == "unavailable" {
                saw_unavailable = true;
                continue;
            }
            if result.found && !result.lines.is_empty() {
                return Ok(with_estimated_words(result, duration_seconds));
            }
            if result.found && plain_fallback.is_none() {
                plain_fallback = Some(result);
            }
        }

        Ok(plain_fallback.unwrap_or_else(|| {
            not_found(if saw_unavailable { "unavailable" } else { "not-found" })
        }))
    }
}

pub fn not_found(source: &str) -> LyricsResult {
    LyricsResult {
        found: false,
        instrumental: false,
        plain: String::new(),
        lines: Vec::new(),
        source: source.to_string(),
        version: String::new(),
    }
}

pub fn try_split_artist_title(raw_title: &str, raw_artist: &str) -> Option<(String, String)> {
    if raw_artist.contains(' ') || raw_artist.contains('-') {
        return None;
    }
    let dash = raw_title.find(" - ")?;
    let left = raw_title[..dash].trim();
    let right = raw_title[dash + 3..].trim();
    if left.chars().count() < 2 || right.chars().count() < 2 {
        return None;
    }
    Some((right.to_string(), left.to_string()))
}

pub fn with_estimated_timing(mut result: LyricsResult, duration_seconds: i32) -> LyricsResult {
    if result.lines.len() > 1 {
        result.lines.sort_by_key(|l| l.time_ms);
    }
    if !result.lines.is_empty() {
        return with_estimated_words(result, duration_seconds);
    }
    if result.plain.trim().is_empty() {
        return result;
    }
    let texts: Vec<String> = result
        .plain
        .split('\n')
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty())
        .collect();
    if texts.is_empty() {
        return result;
    }
    let total: i64 = if duration_seconds > 0 {
        duration_seconds as i64 * 1000
    } else {
        texts.len() as i64 * 4000
    };
    let per_line = (total / texts.len() as i64).max(1500);
    result.lines = texts
        .into_iter()
        .enumerate()
        .map(|(i, text)| LyricLine { time_ms: i as i64 * per_line, text, words: Vec::new() })
        .collect();
    with_estimated_words(result, duration_seconds)
}

pub fn with_estimated_words(mut result: LyricsResult, duration_seconds: i32) -> LyricsResult {
    if !result.found || result.lines.is_empty() {
        return result;
    }
    if result.lines.iter().all(|l| !l.words.is_empty()) {
        return result;
    }
    for i in 0..result.lines.len() {
        if !result.lines[i].words.is_empty() {
            continue;
        }
        let line_time = result.lines[i].time_ms;
        let mut span_end = if i + 1 < result.lines.len() {
            result.lines[i + 1].time_ms
        } else if duration_seconds > 0 {
            duration_seconds as i64 * 1000
        } else {
            line_time + 8000
        };
        if span_end <= line_time {
            span_end = line_time + 4000;
        }
        let text = result.lines[i].text.clone();
        result.lines[i].words = distribute_words(&text, line_time, span_end);
    }
    result
}

pub fn distribute_words(text: &str, start_ms: i64, end_ms: i64) -> Vec<scrcpybar_parsers::LyricWord> {
    let tokens: Vec<&str> = text.split(' ').filter(|t| !t.is_empty()).collect();
    if tokens.is_empty() {
        return Vec::new();
    }
    let total: i64 = tokens.iter().map(|t| t.chars().count() as i64).sum();
    let span = (end_ms - start_ms).max(500);
    let mut cursor = start_ms;
    let mut words = Vec::with_capacity(tokens.len());
    for (i, token) in tokens.iter().enumerate() {
        let last = i + 1 == tokens.len();
        let share = if total == 0 {
            span / tokens.len() as i64
        } else {
            span * token.chars().count() as i64 / total
        };
        let word_text = if last { token.to_string() } else { format!("{token} ") };
        words.push(scrcpybar_parsers::LyricWord {
            time_ms: cursor,
            end_ms: if last { end_ms } else { cursor + share },
            text: word_text,
        });
        cursor += share;
    }
    words
}

// Referenced for parity with C# FetchBundled's TTML/LRC branch selection.
#[allow(dead_code)]
fn _bundled_parse_kinds(body: &str) -> Vec<LyricLine> {
    if body.to_lowercase().contains("<tt") {
        parse_ttml(body)
    } else {
        parse_lrc(body)
    }
}