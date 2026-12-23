use std::time::{Duration, Instant};
use scrcpybar_parsers::build_key;
use tokio_util::sync::CancellationToken;
use super::{cache, Cancelled, CachedLyrics, LyricsResult, LyricsService};

impl LyricsService {
    pub(crate) async fn get_translated(
        &self,
        raw_title: &str,
        raw_artist: &str,
        duration_ms: i64,
        force_refresh: bool,
        lang: &str,
        ct: &CancellationToken,
    ) -> Result<LyricsResult, Cancelled> {
        let base = Box::pin(self.get(raw_title, raw_artist, duration_ms, force_refresh, None, ct)).await?;
        if !base.found || base.lines.is_empty() || looks_like_target(&base.lines, lang) {
            return Ok(base);
        }

        let tkey = format!("{}|{}", lang, build_key(raw_artist, raw_title, duration_ms));
        if !force_refresh {
            if let Some(c) = self.inner.memory.lock().unwrap().get(&tkey) {
                if c.result.found {
                    return Ok(c.result.clone());
                }
            }
        }

        let tpath = self.cache_path(&tkey);
        if !force_refresh && tpath.exists() {
            let read = tokio::select! {
                biased;
                _ = ct.cancelled() => return Err(Cancelled),
                r = tokio::fs::read_to_string(&tpath) => r,
            };
            if let Ok(raw) = read {
                let disk = cache::parse_cached(&raw);
                if disk.found {
                    self.inner.memory.lock().unwrap().insert(
                        tkey.clone(),
                        CachedLyrics { result: disk.clone(), cached_at: Instant::now() },
                    );
                    return Ok(disk);
                }
            }
        }

        if !force_refresh {
            let recent = self
                .inner
                .translation_attempts
                .lock()
                .unwrap()
                .get(&tkey)
                .map(|t| t.elapsed() < Duration::from_secs(120))
                .unwrap_or(false);
            if recent {
                return Ok(base);
            }
        }
        self.inner.translation_attempts.lock().unwrap().insert(tkey.clone(), Instant::now());

        let texts: Vec<String> = base.lines.iter().map(|l| l.text.clone()).collect();
        let translated = match self.translate_lines(&texts, lang, ct).await? {
            Some(t) => t,
            None => return Ok(base),
        };
        self.inner.translation_attempts.lock().unwrap().remove(&tkey);

        let mut result = base.clone();
        result.plain = translated.join("\n");
        result.lines = base
            .lines
            .iter()
            .enumerate()
            .map(|(i, line)| {
                let mut l = line.clone();
                l.text = translated[i].clone();
                l.words = Vec::new();
                l
            })
            .collect();

        self.inner.memory.lock().unwrap().insert(
            tkey.clone(),
            CachedLyrics { result: result.clone(), cached_at: Instant::now() },
        );
        if let Err(e) = self.write_text_atomic(&tpath, &cache::serialize(&result), ct).await {
            if ct.is_cancelled() {
                return Err(e);
            }
            tracing::warn!("Lyrics translation cache write failed");
        }
        Ok(result)
    }

    async fn translate_lines(&self, texts: &[String], lang: &str, ct: &CancellationToken) -> Result<Option<Vec<String>>, Cancelled> {
        let google = self.translate_google(texts, lang, ct).await?;
        // MyMemory is wired for en->ru only (source detection there is weak).
        // For ru, translate with both providers and keep, per line, the
        // variant whose syllable count is closer to the original (rhythm fit).
        if lang == "ru" {
            let mymemory = self.translate_mymemory(texts, lang, ct).await?;
            return Ok(match (google, mymemory) {
                (Some(g), Some(m)) => Some(pick_best_translation(texts, &g, &m)),
                (Some(g), None) => Some(g),
                (None, Some(m)) => Some(m),
                (None, None) => None,
            });
        }
        Ok(google)
    }

    async fn translate_google(&self, texts: &[String], lang: &str, ct: &CancellationToken) -> Result<Option<Vec<String>>, Cancelled> {
        let mut translated: Vec<String> = Vec::new();
        for chunk_raw in chunk_lines(texts, 3500) {
            let chunk = chunk_raw.replace("\r\n", "\n").replace('\r', "\n");
            let expected = chunk.split('\n').count();
            let url = format!(
                "https://translate.googleapis.com/translate_a/single?client=gtx&sl=auto&tl={}&dt=t&q={}",
                lang,
                super::providers::escape_data_string(&chunk)
            );
            let blob = self
                .translate_fetch(&url, ct, |body| {
                    let doc: serde_json::Value = serde_json::from_str(body).ok()?;
                    let first = doc.get(0)?.as_array()?;
                    let mut sb = String::new();
                    for seg in first {
                        if let Some(arr) = seg.as_array() {
                            if arr.is_empty() {
                                continue;
                            }
                            if let Some(s) = arr[0].as_str() {
                                sb.push_str(s);
                            }
                        }
                    }
                    Some(sb)
                })
                .await?;
            let blob = match blob {
                Some(b) => b,
                None => return Ok(None),
            };
            let parts: Vec<String> = blob
                .replace("\r\n", "\n")
                .replace('\r', "\n")
                .split('\n')
                .map(|p| p.trim().to_string())
                .collect();
            if parts.len() != expected {
                return Ok(None);
            }
            translated.extend(parts);
        }
        Ok(if translated.len() == texts.len() { Some(translated) } else { None })
    }

    async fn translate_mymemory(&self, texts: &[String], lang: &str, ct: &CancellationToken) -> Result<Option<Vec<String>>, Cancelled> {
        if texts.iter().any(|t| !is_mostly_ascii(t)) {
            return Ok(None);
        }
        let mut translated: Vec<String> = Vec::new();
        for chunk_raw in chunk_lines(texts, 450) {
            let chunk = chunk_raw.replace("\r\n", "\n").replace('\r', "\n");
            let expected = chunk.split('\n').count();
            let url = format!(
                "https://api.mymemory.translated.net/get?q={}&langpair=en|{}",
                super::providers::escape_data_string(&chunk),
                lang
            );
            let blob = self
                .translate_fetch(&url, ct, |body| {
                    let doc: serde_json::Value = serde_json::from_str(body).ok()?;
                    doc.get("responseData")?
                        .get("translatedText")?
                        .as_str()
                        .map(|s| s.to_string())
                })
                .await?;
            let blob = match blob {
                Some(b) => b,
                None => return Ok(None),
            };
            if blob.trim().is_empty() || blob.contains("QUERY LENGTH LIMIT") {
                return Ok(None);
            }
            let decoded = html_escape::decode_html_entities(&blob).into_owned();
            let parts: Vec<String> = decoded
                .replace("\r\n", "\n")
                .replace('\r', "\n")
                .split('\n')
                .map(|p| p.trim().to_string())
                .collect();
            if parts.len() != expected {
                return Ok(None);
            }
            translated.extend(parts);
        }
        Ok(if translated.len() == texts.len() { Some(translated) } else { None })
    }

    async fn translate_fetch<F: Fn(&str) -> Option<String>>(
        &self,
        url: &str,
        ct: &CancellationToken,
        parse: F,
    ) -> Result<Option<String>, Cancelled> {
        let resp = tokio::select! {
            biased;
            _ = ct.cancelled() => return Err(Cancelled),
            r = self.http.get(url).send() => r,
        };
        let resp = match resp {
            Ok(r) if r.status().is_success() => r,
            _ => return Ok(None),
        };
        let body = tokio::select! {
            biased;
            _ = ct.cancelled() => return Err(Cancelled),
            t = resp.text() => t,
        };
        match body {
            Ok(body) => Ok(parse(&body)),
            Err(_) => Ok(None),
        }
    }
}

fn is_cyrillic_vowel(c: char) -> bool {
    matches!(c, 'а' | 'е' | 'ё' | 'и' | 'о' | 'у' | 'ы' | 'э' | 'ю' | 'я' | 'і' | 'ї' | 'є' | 'А' | 'Е' | 'Ё' | 'И' | 'О' | 'У' | 'Ы' | 'Э' | 'Ю' | 'Я' | 'І' | 'Ї' | 'Є')
}

fn is_latin_vowel(c: char) -> bool {
    matches!(c, 'a' | 'e' | 'i' | 'o' | 'u' | 'y' | 'A' | 'E' | 'I' | 'O' | 'U' | 'Y' | 'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'è' | 'é' | 'ê' | 'ë' | 'ì' | 'í' | 'î' | 'ï' | 'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ù' | 'ú' | 'û' | 'ü' | 'ý' | 'ÿ')
}

/// Heuristic syllable count for rhythm matching: Cyrillic counts every vowel,
/// Latin counts vowel groups (diphthongs count once).
pub fn count_syllables(text: &str) -> u64 {
    let mut syllables: u64 = 0;
    let mut prev_latin_vowel = false;
    for c in text.chars() {
        if is_cyrillic_vowel(c) {
            syllables += 1;
            prev_latin_vowel = false;
        } else if is_latin_vowel(c) {
            if !prev_latin_vowel {
                syllables += 1;
            }
            prev_latin_vowel = true;
        } else {
            prev_latin_vowel = false;
        }
    }
    syllables
}

/// Per line, pick the candidate whose syllable count is closer to the
/// source line; ties keep the first candidate (Google). Lengths must match source.
pub fn pick_best_translation(source: &[String], a: &[String], b: &[String]) -> Vec<String> {
    source
        .iter()
        .enumerate()
        .map(|(i, src)| {
            let target = count_syllables(src);
            let da = count_syllables(&a[i]).abs_diff(target);
            let db = count_syllables(&b[i]).abs_diff(target);
            if db < da {
                b[i].clone()
            } else {
                a[i].clone()
            }
        })
        .collect()
}
pub fn chunk_lines(texts: &[String], max_chars: usize) -> Vec<String> {
    let mut chunks = Vec::new();
    let mut current = String::new();
    for text in texts {
        if current.chars().count() + text.chars().count() + 1 > max_chars {
            chunks.push(current.clone());
            current.clear();
        }
        if !current.is_empty() {
            current.push('\n');
        }
        current.push_str(text);
    }
    if !current.is_empty() {
        chunks.push(current);
    }
    // C#: also pushes the trailing buffer only when non-empty-content; an all-empty
    // input yields no chunks (loop above pushes "" when a single long line arrives
    // first — mirrored by pushing current even when empty in that case).
    chunks
}

pub fn is_mostly_ascii(text: &str) -> bool {
    let (mut ascii, mut letters) = (0u32, 0u32);
    for c in text.chars() {
        if c.is_alphabetic() {
            letters += 1;
            if (c as u32) < 128 {
                ascii += 1;
            }
        }
    }
    letters == 0 || ascii * 10 >= letters * 7
}

pub fn looks_like_target(lines: &[scrcpybar_parsers::LyricLine], lang: &str) -> bool {
    let (mut cyrillic, mut letters, mut ukrainian, mut russian_only) = (0i64, 0i64, 0i64, 0i64);
    for line in lines {
        for c in line.text.chars() {
            if !c.is_alphabetic() {
                continue;
            }
            letters += 1;
            let is_cyr = ('\u{0400}'..='\u{04FF}').contains(&c) || c == 'Ё' || c == 'ё';
            if is_cyr {
                cyrillic += 1;
                if matches!(c, 'і' | 'ї' | 'є' | 'ґ' | 'І' | 'Ї' | 'Є' | 'Ґ') {
                    ukrainian += 1;
                }
                if matches!(c, 'ы' | 'э' | 'ъ' | 'ё' | 'Ы' | 'Э' | 'Ъ' | 'Ё') {
                    russian_only += 1;
                }
            }
        }
    }
    if letters == 0 {
        return false;
    }
    match lang {
        "ru" => cyrillic * 4 >= letters,
        "uk" => ukrainian > 0 && russian_only == 0 && cyrillic * 2 >= letters,
        "en" => (letters - cyrillic) * 10 >= letters * 9,
        _ => false,
    }
}