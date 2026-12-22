use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

const UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/130.0 Safari/537.36";

/// Discord fetches external large_image URLs itself, so only public https URLs
/// are usable (no localhost, no content://, no whitespace).
pub fn is_public_https_image_url(value: &str) -> bool {
    let v = value.trim();
    if !v.starts_with("https://")
        || v.len() > 512
        || v.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return false;
    }
    let rest = &v["https://".len()..];
    let host = rest
        .split(['/', '?', '#'])
        .next()
        .unwrap_or("")
        .rsplit_once(':')
        .map(|(h, _)| h)
        .unwrap_or_else(|| rest.split(['/', '?', '#']).next().unwrap_or(""));
    let host = host.trim_matches(['[', ']']).to_lowercase();
    if host.is_empty() || host == "localhost" || host.ends_with(".localhost") {
        return false;
    }
    if host == "::1" || host == "0.0.0.0" {
        return false;
    }
    if let Ok(ip) = host.parse::<std::net::Ipv4Addr>() {
        return !(ip.is_loopback() || ip.is_private() || ip.is_link_local() || ip.is_unspecified());
    }
    true
}

fn percent_encode_query(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

pub fn youtube_search_url(query: &str) -> String {
    format!(
        "https://www.youtube.com/results?search_query={}&hl=en",
        percent_encode_query(query.trim())
    )
}

/// YouTube search HTML embeds "videoId":"<11 chars>" for each result.
pub fn first_video_id(html: &str) -> Option<String> {
    const NEEDLE: &str = "\"videoId\":\"";
    let mut start = 0;
    while let Some(pos) = html[start..].find(NEEDLE) {
        let id_start = start + pos + NEEDLE.len();
        let rest = &html[id_start..];
        let Some(end) = rest.find('"') else { break };
        let id = &rest[..end];
        if id.len() == 11
            && id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        {
            return Some(id.to_string());
        }
        start = id_start + end.max(1);
    }
    None
}

pub fn thumbnail_url(video_id: &str, maxres: bool) -> String {
    if maxres {
        format!("https://i.ytimg.com/vi/{video_id}/maxresdefault.jpg")
    } else {
        format!("https://i.ytimg.com/vi/{video_id}/hqdefault.jpg")
    }
}

struct CoverResolver {
    client: reqwest::Client,
    cache: Mutex<HashMap<String, Option<String>>>,
}

fn resolver() -> &'static CoverResolver {
    static RESOLVER: OnceLock<CoverResolver> = OnceLock::new();
    RESOLVER.get_or_init(|| {
        let client = reqwest::Client::builder()
            .user_agent(UA)
            .timeout(Duration::from_secs(5))
            .connect_timeout(Duration::from_secs(3))
            .redirect(reqwest::redirect::Policy::limited(5))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        CoverResolver {
            client,
            cache: Mutex::new(HashMap::new()),
        }
    })
}

/// Resolve a public cover URL for the current track:
/// 1) the player's own artwork URI when it is already public https;
/// 2) otherwise the top YouTube search result thumbnail for "artist title".
pub async fn resolve_cover(title: &str, artist: &str, artwork_uri: &str) -> Option<String> {
    if is_public_https_image_url(artwork_uri) {
        return Some(artwork_uri.trim().to_string());
    }
    let title = title.trim();
    if title.is_empty() {
        return None;
    }
    let key = format!("{}|{}", artist.trim().to_lowercase(), title.to_lowercase());
    {
        let cache = resolver().cache.lock().unwrap();
        if let Some(hit) = cache.get(&key) {
            return hit.clone();
        }
    }
    let cover = fetch_youtube_cover(artist, title).await;
    {
        let mut cache = resolver().cache.lock().unwrap();
        if cache.len() > 256 {
            cache.clear();
        }
        cache.insert(key, cover.clone());
    }
    cover
}

async fn fetch_youtube_cover(artist: &str, title: &str) -> Option<String> {
    let query = if artist.trim().is_empty() {
        title.to_string()
    } else {
        format!("{} {}", artist.trim(), title)
    };
    let r = resolver();
    let resp = r
        .client
        .get(youtube_search_url(&query))
        .header("accept-language", "en-US,en;q=0.9")
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        tracing::debug!("cover: youtube search status {}", resp.status());
        return None;
    }
    let html = resp.text().await.ok()?;
    let id = first_video_id(&html)?;
    let maxres = thumbnail_url(&id, true);
    let ok = match r.client.head(&maxres).send().await {
        Ok(resp) => resp.status().is_success(),
        Err(_) => false,
    };
    Some(if ok {
        maxres
    } else {
        thumbnail_url(&id, false)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_only_public_https_image_urls() {
        assert!(is_public_https_image_url("https://i.scdn.co/image/abc"));
        assert!(is_public_https_image_url(" https://lh3.googleusercontent.com/x "));
        assert!(!is_public_https_image_url("http://i.ytimg.com/vi/x/hqdefault.jpg"));
        assert!(!is_public_https_image_url("https://127.0.0.1/cover.png"));
        assert!(!is_public_https_image_url("https://i.ytimg.com/vi/x/hq default.jpg"));
        assert!(!is_public_https_image_url(""));
    }

    #[test]
    fn extracts_first_video_id_from_search_html() {
        let html = r#"{"x":1,"videoId":"aVXqY9b1m9I","y":2},{"videoId":"Zcok65GixF4"}"#;
        assert_eq!(first_video_id(html).as_deref(), Some("aVXqY9b1m9I"));
        assert_eq!(first_video_id("no ids here"), None);
        assert_eq!(first_video_id(r#""videoId":"short""#), None);
    }

    #[test]
    fn builds_search_and_thumbnail_urls() {
        assert_eq!(
            youtube_search_url("Robbie Doherty Call It What You Like"),
            "https://www.youtube.com/results?search_query=Robbie%20Doherty%20Call%20It%20What%20You%20Like&hl=en"
        );
        assert_eq!(
            thumbnail_url("aVXqY9b1m9I", true),
            "https://i.ytimg.com/vi/aVXqY9b1m9I/maxresdefault.jpg"
        );
        assert_eq!(
            thumbnail_url("aVXqY9b1m9I", false),
            "https://i.ytimg.com/vi/aVXqY9b1m9I/hqdefault.jpg"
        );
    }
}
