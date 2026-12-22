use std::collections::HashMap;
use scrcpybar_parsers::{parse_lrc, LyricWord};
use super::LyricsResult;

/// C# ParseCached: plain section, optional --synced-- LRC, optional --words--
/// grouped timings, trailing --source-- section (default "lrclib").
pub fn parse_cached(raw: &str) -> LyricsResult {
    let mut source = "lrclib".to_string();
    // Normalize CRLF: Windows checkouts and older cache files may use \r\n,
    // which would otherwise hide the --synced--/--words--/--source-- markers.
    let mut text = raw.replace("\r\n", "\n");
    if let Some(at) = text.rfind("\n--source--\n") {
        let s = text[at + "\n--source--\n".len()..].trim().to_string();
        if !s.is_empty() {
            source = s;
        }
        text.truncate(at);
    }

    let Some(sep) = text.find("\n--synced--\n") else {
        let plain = text.trim().to_string();
        let found = !plain.is_empty();
        return LyricsResult {
            found,
            instrumental: false,
            plain,
            lines: Vec::new(),
            source,
            version: String::new(),
        };
    };

    let plain_part = text[..sep].trim().to_string();
    let mut synced_part = &text[sep + "\n--synced--\n".len()..];
    let mut words_raw = "";
    if let Some(at) = synced_part.find("\n--words--\n") {
        words_raw = &synced_part[at + "\n--words--\n".len()..];
        synced_part = &synced_part[..at];
    }

    let mut lines = parse_lrc(synced_part);
    if !words_raw.is_empty() {
        static WORD_RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
        let re = WORD_RE.get_or_init(|| regex::Regex::new(r"^L(\d+) W(\d+)>(\d+) (.*)$").unwrap());
        let mut by_line: HashMap<i64, Vec<LyricWord>> = HashMap::new();
        for word_line in words_raw.split('\n') {
            let trimmed = word_line.trim();
            let Some(cap) = re.captures(trimmed) else { continue };
            let line_ms: i64 = cap[1].parse().unwrap_or(0);
            let word_text = cap[4].trim().to_string();
            if word_text.is_empty() {
                continue;
            }
            by_line.entry(line_ms).or_default().push(LyricWord {
                time_ms: cap[2].parse().unwrap_or(0),
                end_ms: cap[3].parse().unwrap_or(0),
                text: word_text,
            });
        }
        if !by_line.is_empty() {
            for line in &mut lines {
                if let Some(words) = by_line.remove(&line.time_ms) {
                    line.words = words;
                }
            }
        }
    }

    LyricsResult {
        found: true,
        instrumental: false,
        plain: plain_part,
        lines,
        source,
        version: String::new(),
    }
}

/// C# Serialize: plain + optional synced LRC + optional words + source trailer.
pub fn serialize(result: &LyricsResult) -> String {
    let mut builder = String::new();
    if result.lines.is_empty() {
        builder.push_str(&result.plain);
    } else {
        builder.push_str(&result.plain);
        builder.push_str("\n--synced--\n");
        for line in &result.lines {
            builder.push_str(&format!(
                "[{:02}:{:02}.{:03}]{}",
                line.time_ms / 60000,
                (line.time_ms % 60000) / 1000,
                line.time_ms % 1000,
                line.text
            ));
            builder.push('\n');
        }
        if result.lines.iter().any(|l| !l.words.is_empty()) {
            builder.push_str("\n--words--\n");
            for line in &result.lines {
                for word in &line.words {
                    let clean_word = word.text.replace('\n', " ").replace('\r', " ").trim().to_string();
                    if clean_word.is_empty() {
                        continue;
                    }
                    builder.push_str(&format!("L{} W{}>{} {}\n", line.time_ms, word.time_ms, word.end_ms, clean_word));
                }
            }
        }
    }
    builder.push_str("\n--source--\n");
    builder.push_str(if result.source.trim().is_empty() { "lrclib" } else { result.source.trim() });
    builder.push('\n');
    builder
}