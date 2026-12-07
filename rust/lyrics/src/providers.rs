use std::time::{Duration, Instant};
use serde_json::Value;
use tokio_util::sync::CancellationToken;
use scrcpybar_parsers::{
    candidate_marker_penalty, clean, extract_markers, name_similarity_raw, normalize,
    parse_lrc, parse_ttml, query_marker_penalty, LyricLine, LyricWord,
};
use super::{Cancelled, LyricsResult, LyricsService};

pub fn escape_data_string(s: &str) -> String {
    // .NET Uri.EscapeDataString: keep RFC3986 unreserved only.
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

fn round_ties_even(x: f64) -> i64 {
    x.round_ties_even() as i64
}

fn json_int64(element: &Value, name: &str) -> i64 {
    element
        .get(name)
        .and_then(|v| v.as_f64())
        .map(round_ties_even)
        .unwrap_or(0)
}

fn str_field<'a>(element: &'a Value, name: &str) -> &'a str {
    element.get(name).and_then(|v| v.as_str()).unwrap_or("")
}

pub fn extract_version_label(track_raw: &str, album_raw: &str) -> String {
    static RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let re = RE.get_or_init(|| regex::Regex::new(r"[\(\[](?<m>[^\)\]]+)[\)\]]").unwrap());
    const KEYWORDS: [&str; 13] = [
        "clean", "paus", "speed", "slow", "nightcore", "remix", "cover", "live", "acoustic",
        "karaoke", "explicit", "edit", "version",
    ];
    // Note: C# list also has "remaster"; handled by contains check below via full list.
    for raw in [track_raw, album_raw] {
        if raw.is_empty() {
            continue;
        }
        let Some(cap) = re.captures(raw) else { continue };
        let inner = cap["m"].trim();
        let lowered = inner.to_lowercase();
        if KEYWORDS.iter().any(|k| lowered.contains(k)) || lowered.contains("remaster") {
            return format!("({inner})");
        }
    }
    String::new()
}

fn extract_version_label_json(element: &Value) -> String {
    extract_version_label(str_field(element, "trackName"), str_field(element, "albumName"))
}

pub fn from_json(element: &Value, source: &str) -> LyricsResult {
    let instrumental = element.get("instrumental").and_then(|v| v.as_bool()).unwrap_or(false);
    let synced = str_field(element, "syncedLyrics");
    let plain = str_field(element, "plainLyrics").to_string();
    let lines = parse_lrc(synced);
    let found = !lines.is_empty() || !plain.trim().is_empty();
    LyricsResult {
        found,
        instrumental,
        plain,
        lines,
        source: source.to_string(),
        version: extract_version_label_json(element),
    }
}

pub fn is_valid_isrc(isrc: &str) -> bool {
    isrc.chars().count() == 12 && isrc.chars().all(|c| c.is_alphanumeric())
}

fn retry_after_of(headers: &reqwest::header::HeaderMap) -> Option<Duration> {
    let value = headers.get("retry-after")?.to_str().ok()?;
    let value = value.trim();
    if let Ok(secs) = value.parse::<u64>() {
        return Some(Duration::from_secs(secs));
    }
    // IMF-fixdate: "Wed, 21 Oct 2015 07:28:00 GMT" (only the date-time part is parsed).
    parse_http_date(value)
}

fn parse_http_date(value: &str) -> Option<Duration> {
    // Minimal RFC7231 IMF-fixdate parser: "21 Oct 2015 07:28:00" substring search.
    let months = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let parts: Vec<&str> = value.split_whitespace().collect();
    // forms: [Weekday,,] DD Mon YYYY HH:MM:SS GMT
    let (day_s, mon_s, year_s, time_s) = if parts.len() >= 5 {
        (parts[1], parts[2], parts[3], parts[4])
    } else if parts.len() == 4 {
        (parts[0], parts[1], parts[2], parts[3])
    } else {
        return None;
    };
    let month = months.iter().position(|m| *m == mon_s)? as u32 + 1;
    let day: u32 = day_s.parse().ok()?;
    let year: i64 = year_s.parse().ok()?;
    let mut it = time_s.split(':');
    let hh: u32 = it.next()?.parse().ok()?;
    let mm: u32 = it.next()?.parse().ok()?;
    let ss: u32 = it.next()?.parse().ok()?;
    let unix = days_from_civil(year, month, day) * 86400 + hh as i64 * 3600 + mm as i64 * 60 + ss as i64;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_secs() as i64;
    let delta = unix - now;
    if delta > 0 {
        Some(Duration::from_secs(delta as u64))
    } else {
        None
    }
}

fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = ((m + 9) % 12) as i64;
    let doy = (153 * mp + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

impl LyricsService {
    pub(crate) fn is_paused(&self, provider: &str) -> bool {
        let backoff = self.inner.backoff.lock().unwrap();
        backoff.get(provider).map(|s| Instant::now() < s.paused_until).unwrap_or(false)
    }

    pub(crate) fn note_strike(&self, provider: &str, retry_after: Option<Duration>) {
        let (strikes, pause) = {
            let mut backoff = self.inner.backoff.lock().unwrap();
            let Some(state) = backoff.get_mut(provider) else { return };
            state.strikes += 1;
            state.success_streak = 0;
            let exp = (state.strikes - 1).min(4);
            let mut pause_secs = 120.0 * 2f64.powi(exp as i32);
            if pause_secs > 1800.0 {
                pause_secs = 1800.0;
            }
            let mut pause = Duration::from_secs_f64(pause_secs);
            if let Some(delta) = retry_after {
                if delta > pause {
                    pause = delta;
                }
            }
            state.paused_until = Instant::now() + pause;
            (state.strikes, pause)
        };
        tracing::warn!(
            "{provider} is unavailable, pausing lookups for {} minutes (strike {strikes})",
            pause.as_secs_f64() / 60.0
        );
    }

    pub(crate) fn note_success(&self, provider: &str) {
        let mut backoff = self.inner.backoff.lock().unwrap();
        if let Some(state) = backoff.get_mut(provider) {
            state.success_streak += 1;
            if state.success_streak >= 5 {
                state.strikes = 0;
            }
        }
    }

    async fn get_json(&self, provider: &str, url: &str, ct: &CancellationToken) -> Result<Option<Value>, Cancelled> {
        if self.is_paused(provider) {
            return Ok(None);
        }
        let send = async { self.http.get(url).send().await };
        let resp = tokio::select! {
            biased;
            _ = ct.cancelled() => return Err(Cancelled),
            r = tokio::time::timeout(Duration::from_secs(12), send) => match r {
                Err(_) => {
                    tracing::warn!("{provider} request timed out");
                    return Ok(None);
                }
                Ok(Err(e)) => {
                    tracing::warn!("{provider} request failed: {e}");
                    return Ok(None);
                }
                Ok(Ok(resp)) => resp,
            },
        };
        let status = resp.status();
        if status == reqwest::StatusCode::NOT_FOUND {
            self.note_success(provider);
            return Ok(None);
        }
        if status == reqwest::StatusCode::SERVICE_UNAVAILABLE || status == reqwest::StatusCode::TOO_MANY_REQUESTS {
            let ra = retry_after_of(resp.headers());
            self.note_strike(provider, ra);
            return Ok(None);
        }
        if !status.is_success() {
            tracing::warn!("{provider} returned {status}");
            return Ok(None);
        }
        let text = tokio::select! {
            biased;
            _ = ct.cancelled() => return Err(Cancelled),
            t = resp.text() => t,
        };
        match text {
            Ok(body) => {
                self.note_success(provider);
                match serde_json::from_str::<Value>(&body) {
                    Ok(v) => Ok(Some(v)),
                    Err(e) => {
                        tracing::warn!("{provider} bad json: {e}");
                        Ok(None)
                    }
                }
            }
            Err(e) => {
                tracing::warn!("{provider} body read failed: {e}");
                Ok(None)
            }
        }
    }

    async fn get_text(&self, provider: &str, url: &str, ct: &CancellationToken) -> Result<(bool, String), Cancelled> {
        if self.is_paused(provider) {
            return Ok((false, String::new()));
        }
        let resp = tokio::select! {
            biased;
            _ = ct.cancelled() => return Err(Cancelled),
            r = self.http.get(url).send() => match r {
                Ok(r) => r,
                Err(e) => {
                    tracing::warn!("{provider} request failed: {e}");
                    return Ok((false, String::new()));
                }
            },
        };
        let status = resp.status();
        if status == reqwest::StatusCode::NOT_FOUND || status == reqwest::StatusCode::UNAUTHORIZED {
            self.note_success(provider);
            return Ok((false, String::new()));
        }
        if status == reqwest::StatusCode::SERVICE_UNAVAILABLE || status == reqwest::StatusCode::TOO_MANY_REQUESTS {
            let ra = retry_after_of(resp.headers());
            self.note_strike(provider, ra);
            return Ok((false, String::new()));
        }
        if !status.is_success() {
            tracing::warn!("{provider} returned {status}");
            return Ok((false, String::new()));
        }
        self.note_success(provider);
        let text = tokio::select! {
            biased;
            _ = ct.cancelled() => return Err(Cancelled),
            t = resp.text() => t,
        };
        match text {
            Ok(body) => Ok((true, body)),
            Err(e) => {
                tracing::warn!("{provider} body read failed: {e}");
                Ok((false, String::new()))
            }
        }
    }

    async fn get_better_lyrics(&self, path: &str, ct: &CancellationToken) -> Result<BetterLyricsResponse, Cancelled> {
        const PROVIDER: &str = "better-lyrics";
        if self.is_paused(PROVIDER) {
            return Ok(BetterLyricsResponse { ok: false, unavailable: true, body: String::new() });
        }
        let url = format!("https://api.betterlyrics.org{path}");
        let resp = tokio::select! {
            biased;
            _ = ct.cancelled() => return Err(Cancelled),
            r = self.http.get(&url).send() => match r {
                Ok(r) => r,
                Err(e) => {
                    tracing::warn!("{PROVIDER} request failed for {path}: {e}");
                    return Ok(BetterLyricsResponse { ok: false, unavailable: false, body: String::new() });
                }
            },
        };
        let status = resp.status();
        if status == reqwest::StatusCode::NOT_FOUND || status == reqwest::StatusCode::UNAUTHORIZED {
            self.note_success(PROVIDER);
            return Ok(BetterLyricsResponse { ok: false, unavailable: false, body: String::new() });
        }
        if status == reqwest::StatusCode::SERVICE_UNAVAILABLE || status == reqwest::StatusCode::TOO_MANY_REQUESTS {
            let ra = retry_after_of(resp.headers());
            self.note_strike(PROVIDER, ra);
            return Ok(BetterLyricsResponse { ok: false, unavailable: true, body: String::new() });
        }
        if !status.is_success() {
            tracing::warn!("{PROVIDER} returned {status} for {path}");
            return Ok(BetterLyricsResponse { ok: false, unavailable: false, body: String::new() });
        }
        let text = tokio::select! {
            biased;
            _ = ct.cancelled() => return Err(Cancelled),
            t = resp.text() => t,
        };
        match text {
            Ok(body) => {
                self.note_success(PROVIDER);
                Ok(BetterLyricsResponse { ok: true, unavailable: false, body })
            }
            Err(e) => {
                tracing::warn!("{PROVIDER} body read failed for {path}: {e}");
                Ok(BetterLyricsResponse { ok: false, unavailable: false, body: String::new() })
            }
        }
    }

    pub(crate) fn fetch_bundled(&self, raw_title: &str) -> Option<LyricsResult> {
        let body = self.bundled.get(&normalize(raw_title))?;
        if body.trim().is_empty() {
            return None;
        }
        let lines = if body.to_lowercase().contains("<tt") {
            parse_ttml(body)
        } else {
            parse_lrc(body)
        };
        if lines.is_empty() {
            return None;
        }
        Some(LyricsResult {
            found: true,
            instrumental: false,
            plain: String::new(),
            lines,
            source: "файл".to_string(),
            version: String::new(),
        })
    }

    fn pins_table(&self) -> std::collections::HashMap<String, String> {
        let path = self.data_dir.join("pins.json");
        let written = std::fs::metadata(&path)
            .and_then(|m| m.modified())
            .unwrap_or(std::time::SystemTime::UNIX_EPOCH);
        {
            let pins = self.inner.pins.lock().unwrap();
            if let Some(state) = &*pins {
                if written <= state.read_at {
                    return state.table.clone();
                }
            }
        }
        let mut table: std::collections::HashMap<String, String> = [("ход конем".to_string(), "FR2X42525863".to_string())].into_iter().collect();
        if let Ok(text) = std::fs::read_to_string(&path) {
            match serde_json::from_str::<Value>(&text) {
                Ok(Value::Object(map)) => {
                    for (name, v) in &map {
                        if let Some(isrc) = v.as_str() {
                            let isrc = isrc.trim();
                            if is_valid_isrc(isrc) {
                                table.insert(normalize(name), isrc.to_string());
                            }
                        }
                    }
                }
                _ => tracing::warn!("Pins load failed: bad pins.json"),
            }
        }
        let mut pins = self.inner.pins.lock().unwrap();
        *pins = Some(super::PinsState { table: table.clone(), read_at: std::time::SystemTime::now() });
        table
    }

    pub(crate) async fn fetch_pinned(&self, raw_title: &str, ct: &CancellationToken) -> Result<Option<LyricsResult>, Cancelled> {
        const PROVIDER: &str = "lrc.red";
        let isrc = match self.pins_table().get(&normalize(raw_title)) {
            Some(v) => v.clone(),
            None => return Ok(None),
        };
        if isrc.is_empty() || !is_valid_isrc(&isrc) {
            return Ok(None);
        }
        if ct.is_cancelled() {
            return Err(Cancelled);
        }
        let base = format!("https://lrc.red/s/{}", escape_data_string(&isrc));
        let (ttml_ok, ttml) = self.get_text(PROVIDER, &format!("{base}.ttml"), ct).await?;
        if ttml_ok {
            let lines = parse_ttml(&ttml);
            if !lines.is_empty() {
                return Ok(Some(unavailable_free(lines, "lrc.red")));
            }
        }
        let (lrc_ok, lrc) = self.get_text(PROVIDER, &format!("{base}.lrc"), ct).await?;
        if lrc_ok {
            let lines = parse_lrc(&lrc);
            if !lines.is_empty() {
                return Ok(Some(unavailable_free(lines, "lrc.red")));
            }
        }
        Ok(None)
    }

    pub(crate) async fn fetch_better_lyrics(&self, raw_title: &str, raw_artist: &str, duration_seconds: i32, ct: &CancellationToken) -> Result<Option<LyricsResult>, Cancelled> {
        const PROVIDER: &str = "better-lyrics";
        if raw_title.trim().is_empty() || self.is_paused(PROVIDER) {
            return Ok(if self.is_paused(PROVIDER) { Some(unavailable_result()) } else { None });
        }
        let s = escape_data_string(&clean(raw_title));
        let a = escape_data_string(&clean(raw_artist));
        let d = if duration_seconds > 0 { duration_seconds.to_string() } else { String::new() };

        let main = self.get_better_lyrics(&format!("/getLyrics?s={s}&a={a}&al=&d={d}"), ct).await?;
        if main.unavailable {
            return Ok(Some(unavailable_result()));
        }
        if main.ok {
            let lines = parse_ttml(&main.body);
            if !lines.is_empty() {
                self.note_success(PROVIDER);
                return Ok(Some(unavailable_free(lines, "better-lyrics")));
            }
        }
        let kugou = self.get_better_lyrics(&format!("/kugou/getLyrics?s={s}&a={a}&al=&d={d}"), ct).await?;
        if kugou.unavailable {
            return Ok(Some(unavailable_result()));
        }
        if kugou.ok {
            let lines = parse_lrc(&kugou.body);
            if !lines.is_empty() {
                self.note_success(PROVIDER);
                return Ok(Some(unavailable_free(lines, "better-lyrics")));
            }
        }
        Ok(None)
    }

    pub(crate) async fn fetch_lrcred(&self, raw_title: &str, raw_artist: &str, duration_seconds: i32, ct: &CancellationToken) -> Result<Option<LyricsResult>, Cancelled> {
        const PROVIDER: &str = "lrc.red";
        if raw_title.trim().is_empty() || self.is_paused(PROVIDER) {
            return Ok(if self.is_paused(PROVIDER) { Some(unavailable_result()) } else { None });
        }
        let q = escape_data_string(&format!("{} {}", clean(raw_title), clean(raw_artist)));
        let search = self.get_json(PROVIDER, &format!("https://lrc.red/search.json?q={q}"), ct).await?;
        let search = match search {
            Some(v) if v.is_object() => v,
            _ => return Ok(None),
        };
        let hits = match search.get("hits").and_then(|h| h.as_array()) {
            Some(h) => h.clone(),
            None => return Ok(None),
        };

        let query_markers = extract_markers(raw_title);
        let mut best: Option<Value> = None;
        let mut best_score = i32::MIN;
        let mut best_delta = i32::MAX;
        for hit in &hits {
            if !hit.is_object() {
                continue;
            }
            let hit_title = str_field(hit, "title");
            let hit_artist = str_field(hit, "artist");
            if hit_title.is_empty() {
                continue;
            }
            let mut score = name_similarity_raw(hit_artist, raw_artist) * 2 + name_similarity_raw(hit_title, raw_title);
            if normalize(hit_title) == normalize(raw_title) {
                score += 200;
            }
            let mut delta = i32::MAX;
            if duration_seconds > 0 {
                if let Some(dur) = hit.get("duration").and_then(|v| v.as_f64()) {
                    delta = (round_ties_even(dur).abs_diff(duration_seconds as i64)) as i32;
                    score += delta_score(delta);
                }
            }
            let hit_markers = extract_markers(hit_title);
            apply_marker_penalties(&mut score, &query_markers, &hit_markers);
            if score > best_score || (score == best_score && delta < best_delta) {
                best_score = score;
                best_delta = delta;
                best = Some(hit.clone());
            }
        }
        let Some(best) = best else { return Ok(None) };
        let isrc = str_field(&best, "isrc").to_string();
        if isrc.is_empty() || !is_valid_isrc(&isrc) {
            return Ok(None);
        }
        let version = extract_version_label(str_field(&best, "title"), str_field(&best, "album"));
        let mut result = self.fetch_lrcred_by_isrc(&isrc, PROVIDER, ct).await?;
        if let Some(r) = &mut result {
            r.version = version;
        }
        Ok(result)
    }

    async fn fetch_lrcred_by_isrc(&self, isrc: &str, provider: &str, ct: &CancellationToken) -> Result<Option<LyricsResult>, Cancelled> {
        let base = format!("https://lrc.red/s/{}", escape_data_string(isrc));
        let (ttml_ok, ttml) = self.get_text(provider, &format!("{base}.ttml"), ct).await?;
        if ttml_ok {
            let lines = parse_ttml(&ttml);
            if !lines.is_empty() {
                return Ok(Some(unavailable_free(lines, "lrc.red")));
            }
        } else if self.is_paused(provider) {
            return Ok(Some(unavailable_result()));
        }
        let (lrc_ok, lrc) = self.get_text(provider, &format!("{base}.lrc"), ct).await?;
        if lrc_ok {
            let lines = parse_lrc(&lrc);
            if !lines.is_empty() {
                return Ok(Some(unavailable_free(lines, "lrc.red")));
            }
        } else if self.is_paused(provider) {
            return Ok(Some(unavailable_result()));
        }
        Ok(None)
    }

    pub(crate) async fn fetch_lrcmux(&self, raw_title: &str, raw_artist: &str, duration_seconds: i32, ct: &CancellationToken) -> Result<Option<LyricsResult>, Cancelled> {
        const PROVIDER: &str = "lrcmux";
        if raw_title.trim().is_empty() || self.is_paused(PROVIDER) {
            return Ok(if self.is_paused(PROVIDER) { Some(unavailable_result()) } else { None });
        }
        let mut url = format!(
            "https://lrcmux-api.fly.dev/get?artist={}&title={}",
            escape_data_string(&clean(raw_artist)),
            escape_data_string(&clean(raw_title))
        );
        if duration_seconds > 0 {
            url.push_str(&format!("&duration={duration_seconds}"));
        }
        url.push_str("&level=word&format=json");
        let element = match self.get_json(PROVIDER, &url, ct).await? {
            Some(v) if v.is_object() => v,
            _ => return Ok(if self.is_paused(PROVIDER) { Some(unavailable_result()) } else { None }),
        };
        let track_title = element
            .get("track")
            .and_then(|t| t.get("title"))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let version = extract_version_label(track_title, "");
        let lines_arr = match element.get("lines").and_then(|v| v.as_array()) {
            Some(a) => a.clone(),
            None => return Ok(None),
        };
        let mut result: Vec<LyricLine> = Vec::new();
        for item in &lines_arr {
            if !item.is_object() {
                continue;
            }
            let text = str_field(item, "text").trim().to_string();
            if text.is_empty() {
                continue;
            }
            let mut words = Vec::new();
            if let Some(ws) = item.get("words").and_then(|v| v.as_array()) {
                for w in ws {
                    if !w.is_object() {
                        continue;
                    }
                    let wtext = str_field(w, "text").trim().to_string();
                    if wtext.is_empty() {
                        continue;
                    }
                    words.push(LyricWord {
                        time_ms: json_int64(w, "start"),
                        end_ms: json_int64(w, "end"),
                        text: wtext,
                    });
                }
            }
            result.push(LyricLine { time_ms: json_int64(item, "start"), text, words });
        }
        result.sort_by_key(|l| l.time_ms);
        if !result.is_empty() {
            return Ok(Some(LyricsResult {
                found: true,
                instrumental: false,
                plain: String::new(),
                lines: result,
                source: "lrcmux".to_string(),
                version,
            }));
        }
        Ok(None)
    }

    pub(crate) async fn fetch_synclrc(&self, raw_title: &str, raw_artist: &str, duration_seconds: i32, ct: &CancellationToken) -> Result<Option<LyricsResult>, Cancelled> {
        const PROVIDER: &str = "synclrc";
        if raw_title.trim().is_empty() || self.is_paused(PROVIDER) {
            return Ok(if self.is_paused(PROVIDER) { Some(unavailable_result()) } else { None });
        }
        let mut url = format!(
            "https://api.synclrc.dev/lyrics?track={}&artist={}&type=karaoke&format=lrc",
            escape_data_string(&clean(raw_title)),
            escape_data_string(&clean(raw_artist))
        );
        if duration_seconds > 0 {
            url.push_str(&format!("&duration={duration_seconds}"));
        }
        let element = match self.get_json(PROVIDER, &url, ct).await? {
            Some(v) if v.is_object() => v,
            _ => return Ok(if self.is_paused(PROVIDER) { Some(unavailable_result()) } else { None }),
        };
        for key in ["synced", "lyrics"] {
            let text = str_field(&element, key);
            let lines = parse_lrc(text);
            if !lines.is_empty() {
                return Ok(Some(LyricsResult {
                    found: true,
                    instrumental: false,
                    plain: String::new(),
                    lines,
                    source: "synclrc".to_string(),
                    version: extract_version_label(str_field(&element, "track"), str_field(&element, "album")),
                }));
            }
        }
        Ok(None)
    }

    pub(crate) async fn fetch_lrclib(&self, raw_title: &str, raw_artist: &str, title: &str, artist: &str, duration_seconds: i32, ct: &CancellationToken) -> Result<Option<LyricsResult>, Cancelled> {
        const PROVIDER: &str = "lrclib";
        let mut plain_fallback: Option<LyricsResult> = None;

        async fn get_exact(
            svc: &LyricsService,
            artist: &str,
            title: &str,
            duration_seconds: i32,
            with_duration: bool,
            ct: &CancellationToken,
            plain_fallback: &mut Option<LyricsResult>,
        ) -> Result<Option<LyricsResult>, Cancelled> {
            let mut path = format!(
                "/get?artist_name={}&track_name={}",
                escape_data_string(artist),
                escape_data_string(title)
            );
            if with_duration && duration_seconds > 0 {
                path.push_str(&format!("&duration={duration_seconds}"));
            }
            if !with_duration && duration_seconds <= 0 {
                return Ok(None);
            }
            let url = format!("https://lrclib.net/api{path}");
            let Some(result) = svc.get_json(PROVIDER, &url, ct).await? else {
                return Ok(None);
            };
            let parsed = from_json(&result, "lrclib");
            if !parsed.lines.is_empty() {
                return Ok(Some(parsed));
            }
            if plain_fallback.is_none() {
                *plain_fallback = Some(parsed);
            }
            Ok(None)
        }

        if duration_seconds > 0 {
            if let Some(r) = get_exact(self, artist, title, duration_seconds, true, ct, &mut plain_fallback).await? {
                return Ok(Some(r));
            }
            if self.is_paused(PROVIDER) {
                return Ok(Some(unavailable_result()));
            }
        }
        if let Some(r) = get_exact(self, artist, title, duration_seconds, false, ct, &mut plain_fallback).await? {
            return Ok(Some(r));
        }
        if self.is_paused(PROVIDER) {
            return Ok(Some(unavailable_result()));
        }

        let track_query = escape_data_string(title);
        let artist_query = escape_data_string(artist);
        let mut search = self
            .get_json(PROVIDER, &format!("https://lrclib.net/api/search?track_name={track_query}&artist_name={artist_query}"), ct)
            .await?;
        let mut search_ok = matches!(&search, Some(v) if v.is_array() && !v.as_array().unwrap().is_empty());
        if !search_ok && !self.is_paused(PROVIDER) {
            search = self.get_json(PROVIDER, &format!("https://lrclib.net/api/search?q={track_query}"), ct).await?;
            search_ok = matches!(&search, Some(v) if v.is_array());
        }

        let best = match &search {
            Some(v) if search_ok => self.pick_best_search_result(v, duration_seconds, raw_title, raw_artist),
            _ => None,
        };
        if let Some(best) = best {
            if !best.lines.is_empty() {
                return Ok(Some(best));
            }
            if plain_fallback.is_none() {
                plain_fallback = Some(best);
            }
        }
        Ok(plain_fallback)
    }

    fn pick_best_search_result(&self, search_result: &Value, duration_seconds: i32, raw_title: &str, raw_artist: &str) -> Option<LyricsResult> {
        const PROVIDER: &str = "lrclib";
        if !search_result.is_array() || self.is_paused(PROVIDER) {
            return None;
        }
        let items = search_result.as_array().unwrap();
        let query_markers = extract_markers(raw_title);
        let mut best: Option<Value> = None;
        let mut best_score = i32::MIN;
        let mut best_delta = i32::MAX;
        let mut best_marker_count = usize::MAX;
        for item in items {
            if !item.is_object() {
                continue;
            }
            let has_synced = item.get("syncedLyrics").and_then(|v| v.as_str()).map(|s| !s.trim().is_empty()).unwrap_or(false);
            let has_plain = item.get("plainLyrics").and_then(|v| v.as_str()).map(|s| !s.trim().is_empty()).unwrap_or(false);
            if !has_synced && !has_plain {
                continue;
            }
            let mut score: i32 = if has_synced { 1000 } else { 0 };
            let mut delta = i32::MAX;
            if duration_seconds > 0 {
                if let Some(dur) = item.get("duration").and_then(|v| v.as_f64()) {
                    let candidate = round_ties_even(dur);
                    delta = candidate.abs_diff(duration_seconds as i64) as i32;
                    score += delta_score(delta);
                }
            }
            score += name_similarity_raw(str_field(item, "artistName"), raw_artist) * 2;
            score += name_similarity_raw(str_field(item, "trackName"), raw_title);
            let candidate_raw = str_field(item, "trackName");
            if normalize(candidate_raw) == normalize(raw_title) {
                score += 200;
            }
            let candidate_markers = extract_markers(candidate_raw);
            if candidate_markers == query_markers {
                score += 150;
            } else {
                apply_marker_penalties(&mut score, &query_markers, &candidate_markers);
            }
            let marker_count = candidate_markers.len();
            if score > best_score
                || (score == best_score
                    && (delta < best_delta || (delta == best_delta && marker_count < best_marker_count)))
            {
                best_score = score;
                best_delta = delta;
                best_marker_count = marker_count;
                best = Some(item.clone());
            }
        }
        best.map(|b| from_json(&b, "lrclib:search"))
    }
}

pub struct BetterLyricsResponse {
    ok: bool,
    unavailable: bool,
    body: String,
}

pub fn unavailable_result() -> LyricsResult {
    LyricsResult {
        found: false,
        instrumental: false,
        plain: String::new(),
        lines: Vec::new(),
        source: "unavailable".to_string(),
        version: String::new(),
    }
}

fn unavailable_free(lines: Vec<LyricLine>, source: &str) -> LyricsResult {
    LyricsResult {
        found: true,
        instrumental: false,
        plain: String::new(),
        lines,
        source: source.to_string(),
        version: String::new(),
    }
}

fn delta_score(delta: i32) -> i32 {
    if delta <= 2 {
        300
    } else if delta <= 3 {
        270
    } else if delta <= 5 {
        220
    } else if delta <= 8 {
        150
    } else if delta <= 15 {
        60
    } else if delta <= 30 {
        0
    } else {
        -300
    }
}

fn apply_marker_penalties(score: &mut i32, query: &std::collections::BTreeSet<String>, candidate: &std::collections::BTreeSet<String>) {
    for marker in candidate {
        if !query.contains(marker) {
            *score -= candidate_marker_penalty(marker);
        }
    }
    for marker in query {
        if !candidate.contains(marker) {
            *score -= query_marker_penalty(marker);
        }
    }
}
