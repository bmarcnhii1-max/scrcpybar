use regex::Regex;
use serde::Serialize;

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TrackFacts {
    pub connected: bool,
    pub has_track: bool,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub is_playing: bool,
    pub package_name: String,
    pub app_name: String,
    pub position_ms: i64,
    pub updated_ms: i64,
    pub speed: f64,
}

pub fn friendly_app_name(pkg: Option<&str>) -> String {
    match pkg {
        Some("com.google.android.apps.youtube.music") => "YouTube Music".to_string(),
        Some("com.spotify.music") => "Spotify".to_string(),
        Some("ru.yandex.music") => "Яндекс Музыка".to_string(),
        Some("com.vkontakte.android") => "VK".to_string(),
        Some("com.vkmusic") => "VK Музыка".to_string(),
        Some("com.soundcloud.android") => "SoundCloud".to_string(),
        Some("com.apple.android.music") => "Apple Music".to_string(),
        Some("deezer.android.app") => "Deezer".to_string(),
        Some(p) if !p.is_empty() => p.to_string(),
        _ => "Медиаплеер".to_string(),
    }
}

fn no_track_facts(package: Option<String>) -> TrackFacts {
    TrackFacts {
        connected: true,
        has_track: false,
        title: "Нет активного трека".to_string(),
        artist: "Включи музыку на телефоне".to_string(),
        album: String::new(),
        is_playing: false,
        app_name: friendly_app_name(package.as_deref()),
        package_name: package.unwrap_or_default(),
        position_ms: 0,
        updated_ms: 0,
        speed: 1.0,
    }
}

pub fn parse_media_session(dump: &str) -> TrackFacts {
    if dump.trim().is_empty() {
        return TrackFacts {
            connected: true,
            has_track: false,
            title: String::new(),
            artist: String::new(),
            album: String::new(),
            is_playing: false,
            package_name: String::new(),
            app_name: friendly_app_name(None),
            position_ms: 0,
            updated_ms: 0,
            speed: 1.0,
        };
    }

    static SESSIONS_RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let sessions_re = SESSIONS_RE.get_or_init(|| Regex::new(r"(?s)Sessions Stack - have \d+ sessions:(.*?)Audio playback").unwrap());
    let search_block: &str = match sessions_re.captures(dump) {
        Some(cap) => {
            // Leak-free slice of the original dump via match range.
            let m = cap.get(1).unwrap();
            &dump[m.start()..m.end()]
        }
        None => dump,
    };

    // C# splits with a lookahead pattern; replicate by finding inner-pattern
    // match starts (regex crate has no lookaround).
    static SPLIT_RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let split_re = SPLIT_RE.get_or_init(|| {
        Regex::new(r"\s+([A-Za-z0-9_]+(\s+[A-Za-z0-9_]+)*)\s+[a-zA-Z0-9_\.]+\/[a-zA-Z0-9_\.]+.*\(userId=\d+\)").unwrap()
    });
    let mut boundaries: Vec<usize> = split_re.find_iter(search_block).map(|m| m.start()).collect();
    boundaries.push(search_block.len());
    let mut blocks: Vec<&str> = Vec::new();
    let mut prev = 0usize;
    for &b in &boundaries {
        blocks.push(&search_block[prev..b]);
        prev = b;
    }

    static PKG_RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let pkg_re = PKG_RE.get_or_init(|| Regex::new(r"package=([a-zA-Z0-9_\.]+)").unwrap());
    static STATE_RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let state_re = STATE_RE.get_or_init(|| Regex::new(r"state=PlaybackState\s*\{\s*state=([A-Za-z]+)\((\d+)\)").unwrap());
    static DESC_RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let desc_re = DESC_RE.get_or_init(|| Regex::new(r"(?:description|metadata:.*?description)=([^\r\n]+)").unwrap());

    let mut best_package: Option<String> = None;
    let mut best_description: Option<String> = None;
    let mut best_block: Option<&str> = None;
    let mut is_playing = false;

    for block in &blocks {
        if block.trim().is_empty() {
            continue;
        }
        let pkg = match pkg_re.captures(block) {
            Some(cap) => cap[1].to_string(),
            None => continue,
        };
        let mut block_playing = false;
        if let Some(cap) = state_re.captures(block) {
            block_playing = cap[1].eq_ignore_ascii_case("PLAYING");
        }
        if let Some(cap) = desc_re.captures(block) {
            let desc = cap[1].to_string();
            if !desc.is_empty() && desc != "null" {
                best_package = Some(pkg);
                best_description = Some(desc);
                best_block = Some(block);
                is_playing = block_playing;
                if is_playing {
                    break;
                }
            }
        }
    }

    if best_description.as_deref().map(|d| d.trim().is_empty()).unwrap_or(true) {
        static DESC2_RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
        let desc2_re = DESC2_RE.get_or_init(|| Regex::new(r"metadata:.*?description=([^\r\n]+)").unwrap());
        if let Some(cap) = desc2_re.captures(search_block) {
            best_description = Some(cap[1].to_string());
        }
        if let Some(cap) = pkg_re.captures(search_block) {
            best_package = Some(cap[1].to_string());
        }
        static STATE2_RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
        let state2_re = STATE2_RE.get_or_init(|| Regex::new(r"state=PlaybackState\s*\{\s*state=([A-Za-z]+)").unwrap());
        if let Some(cap) = state2_re.captures(search_block) {
            is_playing = cap[1].eq_ignore_ascii_case("PLAYING");
        }
        best_block = Some(search_block);
    }

    let description = match &best_description {
        Some(d) if !d.trim().is_empty() && d != "null" => d.clone(),
        _ => return no_track_facts(best_package),
    };

    let parts: Vec<&str> = description.split(',').map(|p| p.trim()).collect();
    let title = parts.first().copied().unwrap_or("").to_string();
    let artist = parts.get(1).copied().unwrap_or("").to_string();
    let album = parts.get(2).copied().unwrap_or("").to_string();

    let state_block = best_block.unwrap_or(search_block);
    static POS_RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let pos_re = POS_RE.get_or_init(|| Regex::new(r"position=(\d+)").unwrap());
    static UPD_RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let upd_re = UPD_RE.get_or_init(|| Regex::new(r"updated=(\d+)").unwrap());
    static SPEED_RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let speed_re = SPEED_RE.get_or_init(|| Regex::new(r"speed=([\d\.]+)").unwrap());

    let position_ms: i64 = pos_re.captures(state_block).map(|c| c[1].parse().unwrap_or(0)).unwrap_or(0);
    let updated_ms: i64 = upd_re.captures(state_block).map(|c| c[1].parse().unwrap_or(0)).unwrap_or(0);
    let speed: f64 = speed_re
        .captures(state_block)
        .and_then(|c| c[1].parse::<f64>().ok())
        .unwrap_or(1.0);

    TrackFacts {
        connected: true,
        has_track: true,
        title,
        artist,
        album,
        is_playing,
        app_name: friendly_app_name(best_package.as_deref()),
        package_name: best_package.unwrap_or_default(),
        position_ms,
        updated_ms,
        speed,
    }
}

pub fn parse_duration_from_seekbar(xml: &str) -> i64 {
    if xml.trim().is_empty() {
        return 0;
    }
    static SEEK_RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let seek_re = SEEK_RE.get_or_init(|| {
        Regex::new(r#"class="android\.widget\.SeekBar"[^>]*content-desc="([^"]*)""#).unwrap()
    });
    let content_raw = match seek_re.captures(xml) {
        Some(cap) => cap[1].to_string(),
        None => return 0,
    };
    // uiautomator uses non-breaking spaces between a number and its unit.
    let content: String = content_raw
        .chars()
        .map(|c| if c == '\u{a0}' { ' ' } else { c })
        .collect();

    // The content-desc is "<position> of <duration>" (YTM, all locales), NOT
    // the duration alone: "0 хвилин 10 секунд з 2 хвилини 16 секунд".
    // Reading the last 3 numbers as H:MM:SS turned the position seconds
    // into hours (probed at 10s -> "10:02:16" = 602:16 in the widget).
    // So: take only the part after the last separator, then parse that.
    static SEP_RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let sep_re = SEP_RE.get_or_init(|| {
        Regex::new(r"(?i)\s+(?:of|from|von|sur|із|из|з)\s+").unwrap()
    });
    let tail_start = sep_re
        .find_iter(&content)
        .last()
        .map(|m| m.end())
        .unwrap_or(0);
    let tail = &content[tail_start..];

    // Word form: "2 minutes, 16 seconds" / "1 година 2 хвилини 3 секунди".
    // Classify by unit stem (EN/RU/UA declensions share prefixes).
    static UNIT_RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let unit_re = UNIT_RE.get_or_init(|| {
        Regex::new(r"(\d+)\s*([A-Za-zА-Яа-яЁёІіЇїЄє]+)").unwrap()
    });
    let (mut hours, mut minutes, mut seconds) = (0i64, 0i64, 0i64);
    let (mut pairs, mut unclassified) = (0usize, false);
    for cap in unit_re.captures_iter(tail) {
        let Ok(value) = cap[1].parse::<i64>() else { continue };
        let word = cap[2].to_lowercase();
        if word.starts_with("hour") || word.starts_with("годин") || word.starts_with("час") || word == "h" {
            hours += value;
            pairs += 1;
        } else if word.starts_with("min") || word.starts_with("хвил") || word.starts_with("мин") {
            minutes += value;
            pairs += 1;
        } else if word.starts_with("sec") || word.starts_with("сек") {
            seconds += value;
            pairs += 1;
        } else {
            unclassified = true;
        }
    }
    if pairs > 0 && !unclassified {
        return ((hours * 3600) + (minutes * 60) + seconds).max(0) * 1000;
    }

    // Colon / plain form on the duration tail only: "2:16" or "1:02:03".
    static NUM_RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let num_re = NUM_RE.get_or_init(|| Regex::new(r"\d+").unwrap());
    let numbers: Vec<&str> = num_re.find_iter(tail).map(|m| m.as_str()).collect();
    if numbers.len() < 2 {
        return 0;
    }
    let parse = |s: &str| -> Option<i64> { s.parse().ok() };
    if numbers.len() >= 3 {
        let (h, m, s) = (
            parse(numbers[numbers.len() - 3]),
            parse(numbers[numbers.len() - 2]),
            parse(numbers[numbers.len() - 1]),
        );
        return match (h, m, s) {
            (Some(h), Some(m), Some(s)) => ((h * 3600) + (m * 60) + s).max(0) * 1000,
            _ => 0,
        };
    }
    match (parse(numbers[numbers.len() - 2]), parse(numbers[numbers.len() - 1])) {
        (Some(mins), Some(secs)) => (mins * 60 + secs).max(0) * 1000,
        _ => 0,
    }
}

fn parse_bounds(cap: &regex::Captures) -> Option<(i32, i32, i32, i32)> {
    Some((
        cap[1].parse().ok()?,
        cap[2].parse().ok()?,
        cap[3].parse().ok()?,
        cap[4].parse().ok()?,
    ))
}

fn best_bounds<'a>(matches: impl Iterator<Item = regex::Captures<'a>>, min_area: i64) -> Option<(i32, i32, i32, i32)> {
    let mut best: Option<(i64, (i32, i32, i32, i32))> = None;
    for cap in matches {
        let Some(b) = parse_bounds(&cap) else { continue };
        let area = (b.2 as i64 - b.0 as i64) * (b.3 as i64 - b.1 as i64);
        if area <= min_area {
            continue;
        }
        match best {
            Some((best_area, _)) if area <= best_area => {}
            _ => best = Some((area, b)),
        }
    }
    best.map(|(_, b)| b)
}

pub fn parse_album_art_bounds(xml: &str) -> Option<(i32, i32, i32, i32)> {
    if xml.trim().is_empty() {
        return None;
    }
    static PREF_RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let pref_re = PREF_RE.get_or_init(|| {
        Regex::new(r#"<node[^>]*resource-id="[^"]*(?:player_thumbnail|album_art|cover|thumbnail)[^"]*"[^>]*bounds="\[(\d+),(\d+)\]\[(\d+),(\d+)\]"[^>]*>"#).unwrap()
    });
    if let Some(b) = best_bounds(pref_re.captures_iter(xml), 10_000) {
        return Some(b);
    }
    static IMG_RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let img_re = IMG_RE.get_or_init(|| {
        Regex::new(r#"<node[^>]*class="android\.widget\.ImageView"[^>]*bounds="\[(\d+),(\d+)\]\[(\d+),(\d+)\]"[^>]*>"#).unwrap()
    });
    best_bounds(img_re.captures_iter(xml), 40_000)
}