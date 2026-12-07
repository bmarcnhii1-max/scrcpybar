use std::collections::{BTreeSet, HashSet};
use regex::Regex;
use serde::Serialize;
use sha2::{Digest, Sha256};

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LyricLine {
    pub time_ms: i64,
    pub text: String,
    pub words: Vec<LyricWord>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LyricWord {
    pub time_ms: i64,
    pub end_ms: i64,
    pub text: String,
}

fn collapse_ws(text: &str) -> String {
    // C#: Regex.Replace(text, @"\s+", " ")
    static RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"\s+").unwrap());
    re.replace_all(text, " ").into_owned()
}

fn fraction_millis(fraction: &str) -> i64 {
    // C# ParseFraction (TTML) and the inline if-chain in ParseLrc share this shape.
    match fraction.len() {
        1 => fraction.parse::<i64>().unwrap_or(0) * 100,
        2 => fraction.parse::<i64>().unwrap_or(0) * 10,
        3 => fraction.parse::<i64>().unwrap_or(0),
        _ => 0,
    }
}

pub fn parse_inline_word_stamps(text: &str) -> Vec<LyricWord> {
    static RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"<(\d{1,3}):(\d{1,2})(?:[.,](\d{1,3}))?>").unwrap());

    let mut stamps: Vec<(i64, usize, usize)> = Vec::new();
    for cap in re.captures_iter(text) {
        let m = cap.get(0).unwrap();
        let minutes: i64 = cap[1].parse().unwrap_or(0);
        let seconds: i64 = cap[2].parse().unwrap_or(0);
        let fraction = cap.get(3).map(|g| g.as_str()).unwrap_or("");
        let millis = fraction_millis(fraction);
        stamps.push(((minutes * 60 + seconds) * 1000 + millis, m.start(), m.end()));
    }
    if stamps.is_empty() {
        return Vec::new();
    }

    let mut words = Vec::new();
    for i in 0..stamps.len() {
        let text_start = stamps[i].2;
        let text_end = if i + 1 < stamps.len() { stamps[i + 1].1 } else { text.len() };
        if text_start > text_end || text_end > text.len() {
            continue;
        }
        let word = collapse_ws(&text[text_start..text_end]).trim().to_string();
        if word.is_empty() {
            continue;
        }
        let end = if i + 1 < stamps.len() { stamps[i + 1].0 } else { 0 };
        words.push(LyricWord { time_ms: stamps[i].0, end_ms: end, text: word });
    }
    words
}

pub fn parse_lrc(lrc: &str) -> Vec<LyricLine> {
    let mut result = Vec::new();
    if lrc.trim().is_empty() {
        return result;
    }

    static STAMP: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let stamp = STAMP.get_or_init(|| Regex::new(r"\[(\d{1,3}):(\d{1,2})(?:[.:](\d{1,3}))?\]").unwrap());
    static WORD_STAMP: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let word_stamp = WORD_STAMP.get_or_init(|| Regex::new(r"<\d{1,3}:\d{1,2}(?:[.,]\d{1,3})?>").unwrap());
    static TAG: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let tag = TAG.get_or_init(|| Regex::new(r"<[a-zA-Z/][^<>]*>").unwrap());

    for raw_line in lrc.split('\n') {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        let matches: Vec<(i64, i64, String, usize)> = stamp
            .captures_iter(line)
            .map(|cap| {
                let m = cap.get(0).unwrap();
                let minutes: i64 = cap[1].parse().unwrap_or(0);
                let seconds: i64 = cap[2].parse().unwrap_or(0);
                let fraction = cap.get(3).map(|g| g.as_str()).unwrap_or("").to_string();
                (minutes, seconds, fraction, m.end())
            })
            .collect();
        if matches.is_empty() {
            continue;
        }

        let last_end = matches.last().unwrap().3;
        let mut text = line[last_end..].trim().to_string();
        let words = parse_inline_word_stamps(&text);
        text = word_stamp.replace_all(&text, " ").into_owned();
        text = tag.replace_all(&text, " ").into_owned();
        let text = collapse_ws(&text).trim().to_string();
        if text.is_empty() {
            continue;
        }

        for (minutes, seconds, fraction, _) in &matches {
            let millis = fraction_millis(fraction);
            result.push(LyricLine {
                time_ms: (minutes * 60 + seconds) * 1000 + millis,
                text: text.clone(),
                words: words.clone(),
            });
        }
    }

    result.sort_by_key(|l| l.time_ms);
    result
}

fn parse_fraction_ttml(fraction: &str) -> i64 {
    if fraction.is_empty() {
        return 0;
    }
    let f = if fraction.len() > 3 { &fraction[..3] } else { fraction };
    let parsed: i64 = f.parse().unwrap_or(0);
    match f.len() {
        1 => parsed * 100,
        2 => parsed * 10,
        _ => parsed,
    }
}

pub fn try_parse_ttml_time(value: &str) -> Option<i64> {
    let v = value.trim().replace(',', ".");
    static CLOCK: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let clock = CLOCK.get_or_init(|| Regex::new(r"^(?:(\d+):)?([0-5]?\d):([0-5]?\d)(?:[.](\d{1,3}))?$").unwrap());
    if let Some(cap) = clock.captures(&v) {
        let hours: i64 = cap.get(1).map(|g| g.as_str().parse().unwrap_or(0)).unwrap_or(0);
        let minutes: i64 = cap[2].parse().unwrap_or(0);
        let seconds: i64 = cap[3].parse().unwrap_or(0);
        let frac = cap.get(4).map(|g| g.as_str()).unwrap_or("");
        return Some(((hours * 60 + minutes) * 60 + seconds) * 1000 + parse_fraction_ttml(frac));
    }
    static BARE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let bare = BARE.get_or_init(|| Regex::new(r"^(\d+)(?:[.](\d+))?$").unwrap());
    if let Some(cap) = bare.captures(&v) {
        let secs: i64 = cap[1].parse().ok()?;
        let frac = cap.get(2).map(|g| g.as_str()).unwrap_or("");
        return Some(secs * 1000 + parse_fraction_ttml(frac));
    }
    None
}

pub fn parse_ttml(ttml: &str) -> Vec<LyricLine> {
    let mut result = Vec::new();
    if ttml.trim().is_empty() {
        return result;
    }

    static P_RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let p_re = P_RE.get_or_init(|| {
        Regex::new(r#"(?is)<p\b[^>]*?\bbegin\s*=\s*"([^"]+)"[^>]*>(.*?)</p\s*>"#).unwrap()
    });
    static SPAN_RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let span_re = SPAN_RE.get_or_init(|| {
        Regex::new(r#"(?is)<span\b[^>]*?\bbegin\s*=\s*"([^"]+)"[^>]*>(.*?)</span\s*>"#).unwrap()
    });
    static END_RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let end_re = END_RE.get_or_init(|| Regex::new(r#"(?i)\bend\s*=\s*"([^"]+)""#).unwrap());
    static STRIP_TAG: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let strip_tag = STRIP_TAG.get_or_init(|| Regex::new(r"<[^>]+>").unwrap());

    let html_decode = |s: &str| html_escape::decode_html_entities(s).into_owned();

    for cap in p_re.captures_iter(ttml) {
        let inner = cap.get(2).map(|g| g.as_str()).unwrap_or("");
        let mut words = Vec::new();
        for span in span_re.captures_iter(inner) {
            let whole = span.get(0).unwrap().as_str();
            let span_inner = span.get(2).map(|g| g.as_str()).unwrap_or("");
            let stripped = strip_tag.replace_all(span_inner, "");
            let word_text = collapse_ws(&html_decode(stripped.trim()));
            if word_text.is_empty() {
                continue;
            }
            let begin = span.get(1).map(|g| g.as_str()).unwrap_or("");
            let word_ms = match try_parse_ttml_time(begin) {
                Some(v) => v,
                None => continue,
            };
            let mut word_end = 0i64;
            if let Some(end_cap) = end_re.captures(whole) {
                if let Some(v) = try_parse_ttml_time(&end_cap[1]) {
                    word_end = v;
                }
            }
            words.push(LyricWord { time_ms: word_ms, end_ms: word_end, text: word_text });
        }
        words.sort_by_key(|w| w.time_ms);

        let stripped = strip_tag.replace_all(inner, " ");
        let text = collapse_ws(&html_decode(stripped.trim())).trim().to_string();
        if text.is_empty() {
            continue;
        }
        let begin = cap.get(1).map(|g| g.as_str()).unwrap_or("");
        let time_ms = match try_parse_ttml_time(begin) {
            Some(v) => v,
            None => continue,
        };
        result.push(LyricLine { time_ms, text, words });
    }

    result.sort_by_key(|l| l.time_ms);
    result
}

pub fn clean(value: &str) -> String {
    if value.trim().is_empty() {
        return String::new();
    }
    static RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"[\(\[\{][^\)\]\}]*[\)\]\}]").unwrap());
    let text = re.replace_all(value.trim(), " ");
    collapse_ws(&text).trim().to_string()
}

pub fn normalize(value: &str) -> String {
    if value.is_empty() {
        return String::new();
    }
    let text = value.to_lowercase().replace('ё', "е");
    let mut builder = String::with_capacity(text.len());
    for c in text.chars() {
        if c.is_alphanumeric() {
            builder.push(c);
        } else if !builder.is_empty() && !builder.ends_with(' ') {
            builder.push(' ');
        }
    }
    builder.trim().to_string()
}

pub fn clean_names(title: Option<&str>, artist: Option<&str>) -> (String, String) {
    let raw_title = title.unwrap_or("").trim().to_string();
    let mut raw_artist = artist.unwrap_or("").trim().to_string();
    if !raw_artist.is_empty() && normalize(&raw_artist) == normalize(&raw_title) {
        raw_artist = String::new();
    }
    (raw_title, raw_artist)
}

pub fn name_similarity_raw(a_raw: &str, b_raw: &str) -> i32 {
    let a = normalize(a_raw);
    let b = normalize(b_raw);
    if a.is_empty() || b.is_empty() {
        return 0;
    }
    let left: HashSet<&str> = a.split(' ').filter(|t| t.chars().count() > 1).collect();
    let right: Vec<&str> = b.split(' ').filter(|t| t.chars().count() > 1).collect();
    if left.is_empty() || right.is_empty() {
        return if a == b { 100 } else { 0 };
    }
    let shared = right.iter().filter(|t| left.contains(*t)).count();
    (100.0 * shared as f64 / left.len().max(right.len()) as f64) as i32
}

pub fn extract_markers(raw_title: &str) -> BTreeSet<String> {
    let mut markers = BTreeSet::new();
    if raw_title.is_empty() {
        return markers;
    }
    static RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"[\(\[](?<m>[^\)\]]+)[\)\]]").unwrap());
    for cap in re.captures_iter(raw_title) {
        let inner = normalize(&cap["m"]);
        if inner.is_empty() {
            continue;
        }
        if let Some(space) = inner.find(' ') {
            if space > 0 {
                markers.insert(inner[..space].to_string());
            }
        }
        markers.insert(inner);
    }
    markers
}

fn is_content_marker(marker: &str) -> bool {
    ["clean", "paus", "censor", "explicit", "karaoke", "instrumental"]
        .iter()
        .any(|m| marker.contains(m))
}

fn is_remix_marker(marker: &str) -> bool {
    ["remix", "rmx", "flip", "bootleg", "mashup", "cover", "rework", "vip", "edit"]
        .iter()
        .any(|m| marker.contains(m))
}

pub fn candidate_marker_penalty(marker: &str) -> i32 {
    if is_content_marker(marker) || is_remix_marker(marker) { 600 } else { 250 }
}

pub fn query_marker_penalty(marker: &str) -> i32 {
    if is_remix_marker(marker) { 400 } else { 150 }
}

pub fn build_key(artist: &str, title: &str, duration_ms: i64) -> String {
    let seconds = if duration_ms > 0 { duration_ms / 1000 } else { 0 };
    let raw = format!("v4|{}|{}|{}", artist.to_lowercase(), title.to_lowercase(), seconds);
    let mut hasher = Sha256::new();
    hasher.update(raw.as_bytes());
    let hash = hasher.finalize();
    // Convert.ToHexString(hash, 0, 8): first 8 bytes, UPPERCASE hex.
    hash[..8].iter().map(|b| format!("{b:02X}")).collect()
}