use std::collections::HashMap;
use scrcpybar_lyrics::*;
use scrcpybar_parsers::{build_key, LyricLine, LyricWord};
use tokio_util::sync::CancellationToken;

fn sample_result() -> LyricsResult {
    LyricsResult {
        found: true,
        instrumental: false,
        plain: "Plain text".to_string(),
        lines: vec![
            LyricLine {
                time_ms: 61000,
                text: "Line one".to_string(),
                words: vec![
                    LyricWord { time_ms: 61000, end_ms: 61400, text: "Line".to_string() },
                    LyricWord { time_ms: 61400, end_ms: 62000, text: "one".to_string() },
                ],
            },
            LyricLine { time_ms: 125000, text: "Line two".to_string(), words: Vec::new() },
        ],
        source: "lrclib".to_string(),
        version: String::new(),
    }
}

#[test]
fn serialize_format_exact() {
    let expected = "Plain text\n--synced--\n[01:01.000]Line one\n[02:05.000]Line two\n\n--words--\nL61000 W61000>61400 Line\nL61000 W61400>62000 one\n\n--source--\nlrclib\n";
    assert_eq!(scrcpybar_lyrics::cache::serialize(&sample_result()), expected);
}

#[test]
fn cache_roundtrip() {
    let result = sample_result();
    let parsed = scrcpybar_lyrics::cache::parse_cached(&scrcpybar_lyrics::cache::serialize(&result));
    assert_eq!(parsed, result);
}

#[test]
fn syllable_counts_and_rhythm_pick() {
    assert_eq!(count_syllables("I'm crazy"), 3);
    assert_eq!(count_syllables("hello world"), 3);
    assert_eq!(count_syllables("Я сошла с ума"), 5);
    assert_eq!(count_syllables(""), 0);
    // Source "hello world" (3): a="hi" (1, delta 2) loses to b="hello" (2, delta 1).
    let src = vec!["hello world".to_string()];
    let a = vec!["hi".to_string()];
    let b = vec!["hello".to_string()];
    assert_eq!(pick_best_translation(&src, &a, &b), b);
    // Tie keeps the first candidate (Google).
    let a2 = vec!["hello".to_string()];
    assert_eq!(pick_best_translation(&src, &a2, &b), a2);
}

#[test]
fn cache_with_crlf_markers_parses() {
    let lf = scrcpybar_lyrics::cache::serialize(&sample_result());
    let crlf = lf.replace('\n', "\r\n");
    assert_eq!(scrcpybar_lyrics::cache::parse_cached(&crlf), sample_result());
}

#[test]
fn parse_real_cache_file() {
    let raw = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/fixtures/cache-sample.lyrics")).unwrap();
    let parsed = scrcpybar_lyrics::cache::parse_cached(&raw);
    assert!(parsed.found, "real cache file must parse as found");
    assert!(!parsed.lines.is_empty(), "real cache file must have timed lines");
    assert!(!parsed.source.is_empty());
    assert!(parsed.lines.windows(2).all(|w| w[0].time_ms <= w[1].time_ms));
}

#[test]
fn looks_like_target_cases() {
    let ru = vec![LyricLine { time_ms: 0, text: "Мы познакомились с тобой на дискотеке".into(), words: vec![] }];
    assert!(looks_like_target(&ru, "ru"));
    assert!(!looks_like_target(&ru, "en"));
    assert!(!looks_like_target(&ru, "uk"));

    let uk = vec![LyricLine { time_ms: 0, text: "Ми познайомилися з тобою на дискотеці".into(), words: vec![] }];
    assert!(looks_like_target(&uk, "uk"), "ukrainian text must look ukrainian");
    assert!(!looks_like_target(&uk, "en"));

    let en = vec![LyricLine { time_ms: 0, text: "We met you at a disco like".into(), words: vec![] }];
    assert!(looks_like_target(&en, "en"));
    assert!(!looks_like_target(&en, "ru"));
}

#[test]
fn chunk_lines_cases() {
    let texts = vec!["aaaaaaaaaa".to_string(), "bbbbbbbbbb".to_string()];
    let chunks = chunk_lines(&texts, 15);
    assert_eq!(chunks, vec!["aaaaaaaaaa".to_string(), "bbbbbbbbbb".to_string()]);
    let one = chunk_lines(&["short".to_string()], 450);
    assert_eq!(one, vec!["short".to_string()]);
}

#[test]
fn mostly_ascii_cases() {
    assert!(is_mostly_ascii("hello world"));
    assert!(!is_mostly_ascii("привет мир"));
    assert!(is_mostly_ascii(""));
}

fn temp_data_dir(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("scrcpybar-lyrics-test-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("lyrics-cache")).unwrap();
    dir
}

#[tokio::test]
async fn get_disk_cache_hit_without_network() {
    let dir = temp_data_dir("hit");
    let svc = LyricsService::new(dir.clone(), Vec::new());
    let result = sample_result();
    let key = build_key("Artist", "Title", 200_000);
    let path = dir.join("lyrics-cache").join(format!("{key}.lyrics"));
    std::fs::write(&path, scrcpybar_lyrics::cache::serialize(&result)).unwrap();

    let got = svc
        .get("Title", "Artist", 200_000, false, None, &CancellationToken::new())
        .await
        .expect("get ok");
    assert_eq!(got, result);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn get_unknown_title_empty_is_none_source() {
    let dir = temp_data_dir("none");
    let svc = LyricsService::new(dir.clone(), Vec::new());
    let got = svc
        .get("", "Artist", 0, false, None, &CancellationToken::new())
        .await
        .expect("get ok");
    assert!(!got.found);
    assert_eq!(got.source, "none");
    let _ = std::fs::remove_dir_all(&dir);
    let _ = HashMap::<String, String>::new();
}