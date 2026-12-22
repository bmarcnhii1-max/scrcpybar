use scrcpybar_discord::activity::{build_activity, build_envelope, truncate};
use scrcpybar_discord::ipc::{encode_frame, reply_matches_nonce};
use scrcpybar_discord::{resolve_client_id, resolve_enabled};
use scrcpybar_parsers::PresenceTrack;

fn track(playing: bool, pos: i64, dur: i64) -> PresenceTrack {
    PresenceTrack {
        connected: true,
        has_track: true,
        title: "Song".to_string(),
        artist: "Artist".to_string(),
        album: "Album".to_string(),
        is_playing: playing,
        app_name: "YouTube Music".to_string(),
        duration_ms: dur,
        position_ms: pos,
        cover_url: String::new(),
    }
}

#[test]
fn activity_playing_shape() {
    let a = build_activity(&track(true, 61_000, 200_000)).expect("activity");
    assert_eq!(a["name"], "ScrcpyBar");
    assert_eq!(a["type"], 2);
    assert_eq!(a["details"], "Song");
    assert_eq!(a["state"], "▶ Artist");
    let ts = &a["timestamps"];
    let start = ts["start"].as_i64().unwrap();
    let end = ts["end"].as_i64().unwrap();
    assert_eq!(end - start, 200);
    assert_eq!(a["assets"]["large_image"], "logo");
    assert_eq!(a["assets"]["small_image"], "play");
    assert_eq!(a["instance"], false);
}

#[test]
fn activity_paused_has_no_timestamps() {
    let a = build_activity(&track(false, 5_000, 61_000)).expect("activity");
    assert!(a.get("timestamps").is_none(), "paused must omit timestamps entirely");
    assert_eq!(a["state"], "❚❚ 0:05 / 1:01 · Artist");
    assert_eq!(a["assets"]["small_image"], "pause");
}

#[test]
fn activity_has_track_link_and_button() {
    // Like Spotify's presence in Discord: the track is clickable.
    // Companion exposes no media URI, so the bridge builds a service
    // search URL from artist + title. Discord links details/state via
    // details_url/state_url fields (a top-level "url" is ignored).
    let a = build_activity(&track(true, 61_000, 200_000)).expect("activity");
    assert_eq!(a["details_url"], "https://music.youtube.com/search?q=Artist%20Song");
    assert_eq!(a["state_url"], "https://music.youtube.com/search?q=Artist%20Song");
    assert_eq!(a["buttons"][0]["label"], "Слушать в YouTube Music");
    assert_eq!(a["buttons"][0]["url"], "https://music.youtube.com/search?q=Artist%20Song");
}

#[test]
fn activity_track_link_uses_app_search_and_percent_encodes() {
    let mut t = track(true, 0, 100_000);
    t.app_name = "Spotify".to_string();
    t.title = "Песня".to_string();
    t.artist = "Артист".to_string();
    let a = build_activity(&t).expect("activity");
    assert_eq!(
        a["details_url"],
        "https://open.spotify.com/search/%D0%90%D1%80%D1%82%D0%B8%D1%81%D1%82%20%D0%9F%D0%B5%D1%81%D0%BD%D1%8F"
    );
    assert_eq!(a["state_url"], a["details_url"]);
    assert_eq!(a["buttons"][0]["label"], "Слушать в Spotify");
}

#[test]
fn activity_paused_keeps_track_link() {
    let a = build_activity(&track(false, 5_000, 61_000)).expect("activity");
    assert_eq!(a["details_url"], "https://music.youtube.com/search?q=Artist%20Song");
    assert_eq!(a["state_url"], a["details_url"]);
    assert_eq!(a["buttons"][0]["url"], a["details_url"]);
}

#[test]
fn activity_uses_https_cover_and_falls_back_to_logo() {
    let mut t = track(true, 61_000, 200_000);
    t.cover_url = "https://i.ytimg.com/vi/aVXqY9b1m9I/maxresdefault.jpg".to_string();
    let a = build_activity(&t).expect("activity");
    assert_eq!(a["assets"]["large_image"], t.cover_url);
    // Local/insecure URLs are not usable by Discord's media proxy.
    t.cover_url = "http://127.0.0.1:39281/cover.png".to_string();
    let a = build_activity(&t).expect("activity");
    assert_eq!(a["assets"]["large_image"], "logo");
    t.cover_url = String::new();
    let a = build_activity(&t).expect("activity");
    assert_eq!(a["assets"]["large_image"], "logo");
}

#[test]
fn presence_key_changes_when_cover_resolves_but_not_when_empty() {
    let mut t = track(true, 61_000, 200_000);
    let without = scrcpybar_parsers::presence_key(&t);
    t.cover_url = "https://i.ytimg.com/vi/aVXqY9b1m9I/maxresdefault.jpg".to_string();
    let with = scrcpybar_parsers::presence_key(&t);
    assert_ne!(without, with);
    t.cover_url = String::new();
    assert_eq!(without, scrcpybar_parsers::presence_key(&t));
}

#[test]
fn activity_idle_is_none_and_envelope_null() {
    let mut t = track(true, 0, 1000);
    t.connected = false;
    assert!(build_activity(&t).is_none());
    let env = build_envelope(None, "abc123");
    assert!(env["args"]["activity"].is_null());
    assert_eq!(env["cmd"], "SET_ACTIVITY");
    assert_eq!(env["nonce"], "abc123");
}

#[test]
fn truncate_rules() {
    assert_eq!(truncate("short", 128), "short");
    let long = "x".repeat(200);
    let out = truncate(&long, 128);
    assert_eq!(out.chars().count(), 128);
    assert!(out.ends_with('…'));
}

#[test]
fn frame_codec_exact_bytes() {
    let bytes = encode_frame(1, "{}");
    assert_eq!(bytes, vec![1, 0, 0, 0, 2, 0, 0, 0, b'{', b'}']);
}

#[test]
fn nonce_matching() {
    assert!(reply_matches_nonce("{\"nonce\":\"abc\",\"evt\":null}", "abc"));
    assert!(!reply_matches_nonce("{\"nonce\":\"xyz\"}", "abc"));
    assert!(reply_matches_nonce("{\"cmd\":\"SET_ACTIVITY\",\"evt\":\"ERROR\"}", "abc"));
    assert!(!reply_matches_nonce("not json", "abc"));
}

#[test]
fn resolve_precedence() {
    let dir = std::env::temp_dir().join(format!("scrcpybar-discord-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::env::remove_var("SCRCPYBAR_DISCORD_CLIENT_ID");
    std::env::remove_var("SCRCPYBAR_DISCORD_ENABLED");

    // Built-in default when nothing configured.
    assert_eq!(resolve_client_id(None, &dir), "1578780835404841000");
    // Config beats default.
    assert_eq!(resolve_client_id(Some("111"), &dir), "111");
    // discord.json beats default but loses to config.
    std::fs::write(dir.join("discord.json"), "{\"clientId\":\"222\",\"enabled\":false}").unwrap();
    assert_eq!(resolve_client_id(None, &dir), "222");
    assert_eq!(resolve_client_id(Some("111"), &dir), "111");
    // Env beats everything.
    std::env::set_var("SCRCPYBAR_DISCORD_CLIENT_ID", "333");
    assert_eq!(resolve_client_id(Some("111"), &dir), "333");
    std::env::remove_var("SCRCPYBAR_DISCORD_CLIENT_ID");

    // Enabled: file false.
    assert!(!resolve_enabled(None, &dir));
    // Config false also disables; env 0 disables regardless.
    assert!(!resolve_enabled(Some(false), &dir));
    std::fs::write(dir.join("discord.json"), "{\"clientId\":\"222\",\"enabled\":true}").unwrap();
    assert!(resolve_enabled(None, &dir));
    std::env::set_var("SCRCPYBAR_DISCORD_ENABLED", "0");
    assert!(!resolve_enabled(None, &dir));
    std::env::remove_var("SCRCPYBAR_DISCORD_ENABLED");

    let _ = std::fs::remove_dir_all(&dir);
}