use std::path::PathBuf;
use scrcpybar_parsers::*;

fn fixture(rel: &str) -> String {
    let base = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("fixtures");
    std::fs::read_to_string(base.join(rel)).expect("fixture readable")
}

fn expected(rel: &str) -> serde_json::Value {
    serde_json::from_str(&fixture(rel)).expect("expected json parses")
}

fn assert_matches<T: serde::Serialize>(actual: T, expected_file: &str) {
    let actual_v = serde_json::to_value(&actual).unwrap();
    let expected_v = expected(expected_file);
    assert_eq!(actual_v, expected_v, "mismatch vs {expected_file}");
}

#[test]
fn lrc_lrcred_parity() {
    let raw = fixture("raw/lrcred-hoj-konem.lrc");
    assert_matches(parse_lrc(&raw), "expected/lrcred.lrc.json");
}

#[test]
fn ttml_lrcred_parity() {
    let raw = fixture("raw/lrcred-hoj-konem.ttml");
    assert_matches(parse_ttml(&raw), "expected/lrcred.ttml.json");
}

#[test]
fn lrc_lrclib_synced_parity() {
    let raw = fixture("raw/lrclib-synced.lrc");
    assert_matches(parse_lrc(&raw), "expected/lrclib-synced.json");
}

#[test]
fn session_dump_parity() {
    let raw = fixture("raw/dumpsys-media-session.txt");
    let mut actual = serde_json::to_value(parse_media_session(&raw)).unwrap();
    let mut exp = expected("expected/session.json");
    // C# writes speed 1 as "1", serde as 1.0: compare numerically, rest exactly.
    let (a_speed, e_speed) = (
        actual.get("speed").and_then(|v| v.as_f64()),
        exp.get("speed").and_then(|v| v.as_f64()),
    );
    match (a_speed, e_speed) {
        (Some(a), Some(b)) => assert!((a - b).abs() < 1e-9, "speed {a} vs {b}"),
        _ => panic!("speed missing"),
    }
    actual.as_object_mut().unwrap().remove("speed");
    exp.as_object_mut().unwrap().remove("speed");
    assert_eq!(actual, exp);
}

#[test]
fn duration_and_bounds_parity() {
    let xml = fixture("raw/ui-window.xml");
    let exp_dur: serde_json::Value = serde_json::from_str(&fixture("expected/duration.json")).unwrap();
    assert_eq!(serde_json::to_value(parse_duration_from_seekbar(&xml)).unwrap(), exp_dur);
    let exp_bounds: serde_json::Value = serde_json::from_str(&fixture("expected/bounds.json")).unwrap();
    assert_eq!(
        serde_json::to_value(parse_album_art_bounds(&xml)).unwrap(),
        exp_bounds
    );
}

#[test]
fn seekbar_duration_is_after_position_separator() {
    // Real YTM SeekBar content-desc includes BOTH position and duration,
    // e.g. UA: "0 minutes 10 seconds of 2 minutes 16 seconds".
    // The bug read the last 3 numbers as H:MM:SS, turning position seconds
    // into hours (10s position -> 10:02:16 = 602:16 shown in the widget).
    let xml = |cd: &str| {
        format!(r#"<node class="android.widget.SeekBar" content-desc="{cd}" />"#)
    };
    // UK words (the reported case), incl. non-breaking spaces as dumped.
    assert_eq!(
        parse_duration_from_seekbar(&xml("0\u{a0}хвилин 10\u{a0}секунд з 2\u{a0}хвилини 16\u{a0}секунд")),
        136_000
    );
    // EN words.
    assert_eq!(
        parse_duration_from_seekbar(&xml("0 minutes, 10 seconds of 2 minutes, 16 seconds")),
        136_000
    );
    // RU words.
    assert_eq!(
        parse_duration_from_seekbar(&xml("0 минут 10 секунд из 2 минуты 16 секунд")),
        136_000
    );
    // Colon forms.
    assert_eq!(parse_duration_from_seekbar(&xml("0:10 of 2:16")), 136_000);
    assert_eq!(parse_duration_from_seekbar(&xml("0:10:05 of 1:02:03")), 3_723_000);
    // Duration-only legacy forms (C# assumption) must keep working.
    assert_eq!(parse_duration_from_seekbar(&xml("2:16")), 136_000);
    assert_eq!(parse_duration_from_seekbar(&xml("1:02:03")), 3_723_000);
    // Hours in word form.
    assert_eq!(
        parse_duration_from_seekbar(&xml("0 хвилин 10 секунд з 1 година 2 хвилини 3 секунди")),
        3_723_000
    );
}

#[test]
fn vectors_parity() {
    let v = expected("expected/vectors.json");
    let get = |k: &str| v.get(k).unwrap().clone();

    let clean_names_cases: Vec<(Option<&str>, Option<&str>)> = vec![
        (Some("Ход конем"), Some("Ход конём")),
        (Some(" Song "), Some(" Artist ")),
        (Some(""), Some("")),
        (Some("A"), Some("A")),
        (Some("Song"), Some("Singer")),
    ];
    let got: Vec<(String, String)> = clean_names_cases.iter().map(|(a, b)| clean_names(*a, *b)).collect();
    assert_eq!(serde_json::to_value(&got).unwrap(), get("cleanNames"));

    let clean_in = ["Song (feat. X) [Remastered]", "A (B) C [D] E {F}", "No brackets", "  spaced   out  "];
    let got: Vec<String> = clean_in.iter().map(|s| clean(s)).collect();
    assert_eq!(serde_json::to_value(&got).unwrap(), get("clean"));

    let norm_in = ["Мама, я люблю (Clean)", "Ёлка ЁЖ", "", "Hello,  WORLD! 42"];
    let got: Vec<String> = norm_in.iter().map(|s| normalize(s)).collect();
    assert_eq!(serde_json::to_value(&got).unwrap(), get("normalize"));

    let sim_in = [
        ("Anacondaz", "AnacondaZ"),
        ("Мама я люблю", "мама люблю"),
        ("a b", "a"),
        ("", "x"),
        ("the quick brown fox", "quick fox"),
    ];
    let got: Vec<i32> = sim_in.iter().map(|(a, b)| name_similarity_raw(a, b)).collect();
    assert_eq!(serde_json::to_value(&got).unwrap(), get("similarity"));

    let marker_in = ["Мама, я люблю (Clean)", "Song (Clean Version) [Remix]", "Plain Title", ""];
    let got: Vec<Vec<String>> = marker_in
        .iter()
        .map(|s| extract_markers(s).into_iter().collect())
        .collect();
    assert_eq!(serde_json::to_value(&got).unwrap(), get("markers"));

    let pen_in = ["clean version", "remix", "speed up", "karaoke", "live"];
    let got: Vec<(i32, i32)> = pen_in
        .iter()
        .map(|m| (candidate_marker_penalty(m), query_marker_penalty(m)))
        .collect();
    assert_eq!(serde_json::to_value(&got).unwrap(), get("penalties"));

    let mk = |connected: bool, has_track: bool, title: &str, artist: &str, album: &str, playing: bool, dur: i64, pos: i64| PresenceTrack {
        connected,
        has_track,
        title: title.to_string(),
        artist: artist.to_string(),
        album: album.to_string(),
        is_playing: playing,
        app_name: String::new(),
        duration_ms: dur,
        position_ms: pos,
        cover_url: String::new(),
    };
    let presence_in = [
        mk(true, true, "Song", "Artist", "Album", true, 200000, 61000),
        mk(true, true, "Song", "Artist", "Album", false, 61000, 5000),
        mk(true, false, "", "", "", false, 0, 0),
        mk(false, false, "", "", "", false, 0, 0),
    ];
    let got: Vec<String> = presence_in.iter().map(presence_key).collect();
    assert_eq!(serde_json::to_value(&got).unwrap(), get("presence"));

    let got: Vec<String> = [0i64, 59, 61, 600, 3599, 3600, 3661, -5].iter().map(|s| format_min_sec(*s)).collect();
    assert_eq!(serde_json::to_value(&got).unwrap(), get("formatMinSec"));
}

#[test]
fn build_key_matches_known_shape() {
    // Shape only: 16 uppercase hex chars (first 8 bytes of SHA-256).
    let k = build_key("Artist", "Title", 200_000);
    assert_eq!(k.len(), 16);
    assert!(k.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_lowercase() || c.is_ascii_digit()));
    assert_eq!(build_key("Artist", "Title", 200_000), k);
    assert_ne!(build_key("Artist", "Title", 201_000), k);
}