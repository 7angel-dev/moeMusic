use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use reqwest::header::{ACCEPT, ACCEPT_LANGUAGE, CONTENT_TYPE, HeaderMap, RETRY_AFTER, USER_AGENT};
use serde::{Deserialize, Serialize};

use crate::config::project_dirs;
use crate::error::{CoreError, Result};
use crate::http::HttpClient;
use crate::logging::LogCategory;
use crate::models::LyricsData;

const MAX_POST_CHUNK_CHARS: usize = 4000;
const MAX_MOBILE_CHUNK_CHARS: usize = 1400;
const DEFAULT_COOLDOWN_SECS: u64 = 120;
const MOBILE_CHUNK_PAUSE_MS: u64 = 200;

const BROWSER_USER_AGENT: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/134.0.0.0 Safari/537.36";

/// Supported zero-API-key translation endpoints tried in fallback order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TranslateEndpoint {
    GoogleGtx,
    GoogleClients5,
    GoogleMobileWeb,
}

impl TranslateEndpoint {
    pub const fn all() -> [Self; 3] {
        [Self::GoogleGtx, Self::GoogleClients5, Self::GoogleMobileWeb]
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::GoogleGtx => "google-gtx",
            Self::GoogleClients5 => "google-clients5",
            Self::GoogleMobileWeb => "google-mobile",
        }
    }

    const fn max_chunk_chars(self) -> usize {
        match self {
            Self::GoogleGtx | Self::GoogleClients5 => MAX_POST_CHUNK_CHARS,
            Self::GoogleMobileWeb => MAX_MOBILE_CHUNK_CHARS,
        }
    }
}

static ENDPOINT_COOLDOWNS: OnceLock<Mutex<HashMap<TranslateEndpoint, Instant>>> = OnceLock::new();

fn cooldown_map() -> &'static Mutex<HashMap<TranslateEndpoint, Instant>> {
    ENDPOINT_COOLDOWNS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn is_endpoint_on_cooldown_in(
    map: &HashMap<TranslateEndpoint, Instant>,
    ep: TranslateEndpoint,
    now: Instant,
) -> bool {
    map.get(&ep).is_some_and(|&until| now < until)
}

fn mark_endpoint_cooldown_in(
    map: &mut HashMap<TranslateEndpoint, Instant>,
    ep: TranslateEndpoint,
    duration: Duration,
    now: Instant,
) {
    map.insert(ep, now + duration);
}

fn is_endpoint_on_cooldown(ep: TranslateEndpoint) -> bool {
    let now = Instant::now();
    cooldown_map()
        .lock()
        .map(|g| is_endpoint_on_cooldown_in(&g, ep, now))
        .unwrap_or(false)
}

fn mark_endpoint_cooldown(ep: TranslateEndpoint, duration: Duration) {
    let now = Instant::now();
    if let Ok(mut g) = cooldown_map().lock() {
        mark_endpoint_cooldown_in(&mut g, ep, duration, now);
    }
}

fn parse_retry_after_secs(headers: &HeaderMap) -> Option<u64> {
    headers
        .get(RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<u64>().ok())
        .map(|secs| secs.clamp(15, 600))
}

/// Cached translated lyrics aligned 1-to-1 with `LyricsData::synced` (and optional `plain`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TranslatedLyrics {
    pub target_lang: String,
    pub synced_lines: Vec<String>,
    pub plain: Option<String>,
}

fn normalize_target_lang(target_lang: &str) -> String {
    let tl = target_lang.trim().to_ascii_lowercase();
    if tl.is_empty() { "en".to_owned() } else { tl }
}

fn cache_path(cache_key: &str, target_lang: &str) -> PathBuf {
    let base = project_dirs()
        .map(|d| d.cache_dir().join("lyrics_tr"))
        .unwrap_or_else(|| std::env::temp_dir().join("moemusic-lyrics-tr"));
    let hash = crate::cover_art::hash_bytes_fnv1a(cache_key.as_bytes());
    let lang_clean: String = target_lang
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .take(12)
        .collect();
    let lang_part = if lang_clean.is_empty() {
        "en".to_owned()
    } else {
        lang_clean.to_ascii_lowercase()
    };
    base.join(format!("{hash:016x}_{lang_part}.json"))
}

/// Checks the on-disk translation cache immediately (0 ms delay, zero network calls).
pub async fn load_cached_translation(
    lyrics: &LyricsData,
    target_lang: &str,
    cache_key: &str,
) -> Option<TranslatedLyrics> {
    let tl = normalize_target_lang(target_lang);
    let path = cache_path(cache_key, &tl);
    let raw = tokio::fs::read_to_string(&path).await.ok()?;
    let cached = serde_json::from_str::<TranslatedLyrics>(&raw).ok()?;
    let matches_shape = if !lyrics.synced.is_empty() {
        cached.synced_lines.len() == lyrics.synced.len()
    } else {
        lyrics.plain.is_none() || cached.plain.is_some()
    };
    if cached.target_lang == tl && matches_shape {
        Some(cached)
    } else {
        None
    }
}

/// Collects unique trimmed non-empty lines in first-seen order along with a reconstruction map.
/// Deduplicating choruses cuts translation payload size by ~40-60%.
pub fn deduplicate_lines<'a>(lines: &[&'a str]) -> (Vec<&'a str>, Vec<Option<usize>>) {
    let mut unique: Vec<&'a str> = Vec::new();
    let mut seen: HashMap<&'a str, usize> = HashMap::new();
    let mut index_map: Vec<Option<usize>> = Vec::with_capacity(lines.len());

    for &raw in lines {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            index_map.push(None);
            continue;
        }
        if let Some(&u_idx) = seen.get(trimmed) {
            index_map.push(Some(u_idx));
        } else {
            let u_idx = unique.len();
            unique.push(trimmed);
            seen.insert(trimmed, u_idx);
            index_map.push(Some(u_idx));
        }
    }

    (unique, index_map)
}

/// Maps deduplicated translated lines back onto all original line indices (keeping blanks blank).
pub fn reconstruct_lines(unique_translated: &[String], index_map: &[Option<usize>]) -> Vec<String> {
    index_map
        .iter()
        .map(|slot| match *slot {
            Some(u_idx) => unique_translated.get(u_idx).cloned().unwrap_or_default(),
            None => String::new(),
        })
        .collect()
}

/// Translates synced or plain lyrics into `target_lang` (`"ru"`, `"en"`, etc.) using
/// deduplicated batched requests, multi-endpoint fallback with `429` cooldowns, and atomic caching.
pub async fn translate_lyrics(
    http: &HttpClient,
    lyrics: &LyricsData,
    target_lang: &str,
    cache_key: &str,
) -> Result<TranslatedLyrics> {
    let tl = normalize_target_lang(target_lang);
    let path = cache_path(cache_key, &tl);

    if let Some(cached) = load_cached_translation(lyrics, &tl, cache_key).await {
        crate::log_info!(
            LogCategory::Lyrics,
            "TRANSLATE",
            "cache hit ({tl}) for {cache_key}"
        );
        return Ok(cached);
    }

    let started = Instant::now();
    let (result, total_lines, unique_count, used_endpoint) = if !lyrics.synced.is_empty() {
        let originals: Vec<&str> = lyrics.synced.iter().map(|l| l.text.as_str()).collect();
        let (translated, uniq, ep) = translate_line_list(http, &originals, &tl).await?;
        (
            TranslatedLyrics {
                target_lang: tl.clone(),
                synced_lines: translated,
                plain: None,
            },
            originals.len(),
            uniq,
            ep,
        )
    } else if let Some(ref plain) = lyrics.plain {
        let originals: Vec<&str> = plain.lines().collect();
        let (translated, uniq, ep) = translate_line_list(http, &originals, &tl).await?;
        (
            TranslatedLyrics {
                target_lang: tl.clone(),
                synced_lines: Vec::new(),
                plain: Some(translated.join("\n")),
            },
            originals.len(),
            uniq,
            ep,
        )
    } else {
        (
            TranslatedLyrics {
                target_lang: tl.clone(),
                synced_lines: Vec::new(),
                plain: None,
            },
            0,
            0,
            None,
        )
    };

    if let Some(parent) = path.parent() {
        let _ = tokio::fs::create_dir_all(parent).await;
    }
    if let Ok(json) = serde_json::to_string(&result) {
        let tmp = path.with_extension("json.tmp");
        if tokio::fs::write(&tmp, json).await.is_ok() {
            let _ = tokio::fs::rename(&tmp, &path).await;
        }
    }

    crate::log_info!(
        LogCategory::Lyrics,
        "TRANSLATE",
        "translated {unique_count} unique / {total_lines} total line(s) -> {tl} via {} in {}ms",
        used_endpoint.map_or("none", TranslateEndpoint::label),
        started.elapsed().as_millis()
    );
    Ok(result)
}

async fn translate_line_list(
    http: &HttpClient,
    lines: &[&str],
    target_lang: &str,
) -> Result<(Vec<String>, usize, Option<TranslateEndpoint>)> {
    let (unique_lines, index_map) = deduplicate_lines(lines);
    if unique_lines.is_empty() {
        return Ok((vec![String::new(); lines.len()], 0, None));
    }

    let mut any_rate_limited = false;
    let mut last_err: Option<CoreError> = None;

    for endpoint in TranslateEndpoint::all() {
        if is_endpoint_on_cooldown(endpoint) {
            any_rate_limited = true;
            crate::log_info!(
                LogCategory::Lyrics,
                "TRANSLATE",
                "skipping {} (on 429 cooldown)",
                endpoint.label()
            );
            continue;
        }

        match translate_unique_via_endpoint(http, endpoint, &unique_lines, target_lang).await {
            Ok(unique_translated) => {
                let full = reconstruct_lines(&unique_translated, &index_map);
                return Ok((full, unique_lines.len(), Some(endpoint)));
            }
            Err(EndpointError::RateLimited(retry_secs)) => {
                any_rate_limited = true;
                let secs = retry_secs.unwrap_or(DEFAULT_COOLDOWN_SECS);
                mark_endpoint_cooldown(endpoint, Duration::from_secs(secs));
                crate::log_warn!(
                    LogCategory::Lyrics,
                    "TRANSLATE",
                    "{} returned HTTP 429 — cooling down for {secs}s and falling back",
                    endpoint.label()
                );
            }
            Err(EndpointError::Other(err)) => {
                crate::log_warn!(
                    LogCategory::Lyrics,
                    "TRANSLATE",
                    "{} failed ({err}) — trying next fallback endpoint",
                    endpoint.label()
                );
                last_err = Some(err);
            }
        }
    }

    if any_rate_limited {
        Err(CoreError::Network(
            "Translation rate-limited (429) — try again in a minute or switch network/VPN"
                .to_owned(),
        ))
    } else {
        Err(last_err
            .unwrap_or_else(|| CoreError::Network("all translation endpoints failed".to_owned())))
    }
}

enum EndpointError {
    RateLimited(Option<u64>),
    Other(CoreError),
}

async fn translate_unique_via_endpoint(
    http: &HttpClient,
    endpoint: TranslateEndpoint,
    unique_lines: &[&str],
    target_lang: &str,
) -> std::result::Result<Vec<String>, EndpointError> {
    let max_chars = endpoint.max_chunk_chars();
    let mut out = vec![String::new(); unique_lines.len()];
    let mut batch_indices: Vec<usize> = Vec::new();
    let mut batch_text = String::new();
    let mut batch_num = 0usize;

    for (idx, &line) in unique_lines.iter().enumerate() {
        let add_len = line.len() + 1;
        if !batch_indices.is_empty() && batch_text.len() + add_len > max_chars {
            if batch_num > 0 && endpoint == TranslateEndpoint::GoogleMobileWeb {
                tokio::time::sleep(Duration::from_millis(MOBILE_CHUNK_PAUSE_MS)).await;
            }
            flush_batch_endpoint(
                http,
                endpoint,
                target_lang,
                unique_lines,
                &batch_indices,
                &batch_text,
                &mut out,
            )
            .await?;
            batch_num += 1;
            batch_indices.clear();
            batch_text.clear();
        }
        if !batch_text.is_empty() {
            batch_text.push('\n');
        }
        batch_text.push_str(line);
        batch_indices.push(idx);
    }

    if !batch_indices.is_empty() {
        if batch_num > 0 && endpoint == TranslateEndpoint::GoogleMobileWeb {
            tokio::time::sleep(Duration::from_millis(MOBILE_CHUNK_PAUSE_MS)).await;
        }
        flush_batch_endpoint(
            http,
            endpoint,
            target_lang,
            unique_lines,
            &batch_indices,
            &batch_text,
            &mut out,
        )
        .await?;
    }

    Ok(out)
}

fn encode_form_q(chunk: &str) -> String {
    let mut ser = url::form_urlencoded::Serializer::new(String::new());
    ser.append_pair("q", chunk);
    ser.finish()
}

async fn flush_batch_endpoint(
    http: &HttpClient,
    endpoint: TranslateEndpoint,
    target_lang: &str,
    originals: &[&str],
    indices: &[usize],
    chunk: &str,
    out: &mut [String],
) -> std::result::Result<(), EndpointError> {
    let req = match endpoint {
        TranslateEndpoint::GoogleGtx => http
            .post("https://translate.googleapis.com/translate_a/single")
            .query(&[
                ("client", "gtx"),
                ("sl", "auto"),
                ("tl", target_lang),
                ("dt", "t"),
            ])
            .header(USER_AGENT, BROWSER_USER_AGENT)
            .header(ACCEPT, "application/json, text/plain, */*")
            .header(ACCEPT_LANGUAGE, "en-US,en;q=0.9")
            .header(
                CONTENT_TYPE,
                "application/x-www-form-urlencoded;charset=UTF-8",
            )
            .body(encode_form_q(chunk)),
        TranslateEndpoint::GoogleClients5 => http
            .post("https://clients5.google.com/translate_a/t")
            .query(&[
                ("client", "dict-chrome-ex"),
                ("sl", "auto"),
                ("tl", target_lang),
            ])
            .header(USER_AGENT, BROWSER_USER_AGENT)
            .header(ACCEPT, "application/json, text/plain, */*")
            .header(ACCEPT_LANGUAGE, "en-US,en;q=0.9")
            .header(
                CONTENT_TYPE,
                "application/x-www-form-urlencoded;charset=UTF-8",
            )
            .body(encode_form_q(chunk)),
        TranslateEndpoint::GoogleMobileWeb => http
            .get("https://translate.google.com/m")
            .query(&[("sl", "auto"), ("tl", target_lang), ("q", chunk)])
            .header(USER_AGENT, BROWSER_USER_AGENT)
            .header(ACCEPT, "text/html,application/xhtml+xml,*/*;q=0.8")
            .header(ACCEPT_LANGUAGE, "en-US,en;q=0.9"),
    };

    let resp = req.send().await.map_err(|err| {
        EndpointError::Other(CoreError::Network(format!("request failed: {err}")))
    })?;

    let status = resp.status();
    if status.as_u16() == 429 {
        return Err(EndpointError::RateLimited(parse_retry_after_secs(
            resp.headers(),
        )));
    }
    if !status.is_success() {
        return Err(EndpointError::Other(CoreError::Network(format!(
            "HTTP {}",
            status.as_u16()
        ))));
    }

    let bytes = resp
        .bytes()
        .await
        .map_err(|err| EndpointError::Other(CoreError::Network(format!("read failed: {err}"))))?;

    let full_translated = match endpoint {
        TranslateEndpoint::GoogleGtx => parse_google_translate_json(&bytes),
        TranslateEndpoint::GoogleClients5 => parse_clients5_json(&bytes),
        TranslateEndpoint::GoogleMobileWeb => {
            let html = String::from_utf8_lossy(&bytes);
            parse_google_mobile_html(&html)
        }
    }
    .map_err(EndpointError::Other)?;

    align_translated_batch(originals, indices, &full_translated, out);
    Ok(())
}

/// Parses `translate.googleapis.com/translate_a/single` JSON (`[[["translated","orig",...],...]]`).
pub fn parse_google_translate_json(bytes: &[u8]) -> Result<String> {
    let value: serde_json::Value = serde_json::from_slice(bytes)
        .map_err(|err| CoreError::Network(format!("invalid translation JSON: {err}")))?;
    let Some(segments) = value.get(0).and_then(|v| v.as_array()) else {
        return Err(CoreError::Network(
            "unexpected translation JSON structure".to_owned(),
        ));
    };

    let mut combined = String::new();
    for seg in segments {
        if let Some(piece) = seg.get(0).and_then(|v| v.as_str()) {
            combined.push_str(piece);
        }
    }
    Ok(combined)
}

/// Parses `clients5.google.com/translate_a/t` JSON responses across all known shapes:
/// - `[["translated text", "detected_lang"]]`
/// - `["translated text"]`
/// - `{"sentences": [{"trans": "..."}]}`
pub fn parse_clients5_json(bytes: &[u8]) -> Result<String> {
    let value: serde_json::Value = serde_json::from_slice(bytes)
        .map_err(|err| CoreError::Network(format!("invalid clients5 JSON: {err}")))?;

    if let Some(arr) = value.as_array() {
        let mut parts: Vec<&str> = Vec::new();
        for item in arr {
            if let Some(s) = item.as_str() {
                parts.push(s);
            } else if let Some(inner) = item.as_array()
                && let Some(first) = inner.first().and_then(|v| v.as_str())
            {
                parts.push(first);
            }
        }
        if !parts.is_empty() {
            return Ok(parts.join("\n"));
        }
    }

    if let Some(sentences) = value.get("sentences").and_then(|v| v.as_array()) {
        let mut combined = String::new();
        for item in sentences {
            if let Some(trans) = item.get("trans").and_then(|v| v.as_str()) {
                combined.push_str(trans);
            }
        }
        if !combined.is_empty() {
            return Ok(combined);
        }
    }

    Err(CoreError::Network(
        "unexpected clients5 translation JSON structure".to_owned(),
    ))
}

/// Extracts translated text from `<div class="result-container">...</div>` in
/// `translate.google.com/m` HTML and decodes standard/numeric HTML entities.
pub fn parse_google_mobile_html(html: &str) -> Result<String> {
    let marker = "class=\"result-container\"";
    let Some(marker_pos) = html.find(marker) else {
        return Err(CoreError::Network(
            "result-container not found in mobile translate HTML".to_owned(),
        ));
    };
    let after_marker = &html[marker_pos + marker.len()..];
    let Some(open_end) = after_marker.find('>') else {
        return Err(CoreError::Network(
            "malformed result-container tag in mobile translate HTML".to_owned(),
        ));
    };
    let content_start = &after_marker[open_end + 1..];
    let Some(close_pos) = content_start.find("</div>") else {
        return Err(CoreError::Network(
            "unclosed result-container in mobile translate HTML".to_owned(),
        ));
    };
    let raw_inner = &content_start[..close_pos];
    let normalized_br = raw_inner
        .replace("<br>", "\n")
        .replace("<br/>", "\n")
        .replace("<br />", "\n");
    Ok(decode_html_entities(&normalized_br))
}

fn decode_html_entities(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after_amp = &rest[amp + 1..];
        if let Some(semi) = after_amp.find(';')
            && semi <= 10
        {
            let entity = &after_amp[..semi];
            let decoded = match entity {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                "nbsp" => Some(' '),
                s if s.starts_with("#x") || s.starts_with("#X") => u32::from_str_radix(&s[2..], 16)
                    .ok()
                    .and_then(char::from_u32),
                s if s.starts_with('#') => s[1..].parse::<u32>().ok().and_then(char::from_u32),
                _ => None,
            };
            if let Some(ch) = decoded {
                out.push(ch);
                rest = &after_amp[semi + 1..];
                continue;
            }
        }
        out.push('&');
        rest = after_amp;
    }
    out.push_str(rest);
    out
}

/// Aligns newline-delimited translated batch output back to the exact original line indices,
/// skipping redundant lines that are identical to the original.
pub fn align_translated_batch(
    originals: &[&str],
    indices: &[usize],
    translated_chunk: &str,
    out: &mut [String],
) {
    let translated_lines: Vec<&str> = translated_chunk.lines().collect();
    for (pos, &orig_idx) in indices.iter().enumerate() {
        let Some(&tr_raw) = translated_lines.get(pos) else {
            continue;
        };
        let tr = tr_raw.trim();
        let orig = originals.get(orig_idx).copied().unwrap_or("").trim();
        if !tr.is_empty()
            && !tr.eq_ignore_ascii_case(orig)
            && tr.to_lowercase() != orig.to_lowercase()
        {
            out[orig_idx] = tr.to_owned();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_google_translate_json_and_aligns_lines_preserving_blanks() {
        let sample = br#"[[["Hello world\n","Hola mundo\n",null,null,1],["Good night","Buenas noches",null,null,1]],null,"es"]"#;
        let parsed = parse_google_translate_json(sample).unwrap();
        assert_eq!(parsed, "Hello world\nGood night");

        let originals = ["Hola mundo", "", "Buenas noches", "OK"];
        let indices = [0usize, 2usize];
        let mut out = vec![String::new(); originals.len()];
        align_translated_batch(&originals, &indices, &parsed, &mut out);

        assert_eq!(out[0], "Hello world");
        assert_eq!(out[1], "");
        assert_eq!(out[2], "Good night");
        assert_eq!(out[3], "");
    }

    #[test]
    fn deduplicates_repeated_chorus_lines_and_reconstructs_with_blanks() {
        let lines = [
            "Verse one",
            "",
            "Chorus line",
            "Chorus line",
            "   ",
            "Verse two",
            "Chorus line",
        ];
        let (unique, map) = deduplicate_lines(&lines);
        assert_eq!(unique, vec!["Verse one", "Chorus line", "Verse two"]);

        let translated_unique = vec![
            "Kupplet 1".to_owned(),
            "Pripev".to_owned(),
            "Kupplet 2".to_owned(),
        ];
        let reconstructed = reconstruct_lines(&translated_unique, &map);
        assert_eq!(
            reconstructed,
            vec![
                "Kupplet 1",
                "",
                "Pripev",
                "Pripev",
                "",
                "Kupplet 2",
                "Pripev"
            ]
        );
    }

    #[test]
    fn parses_all_clients5_json_response_shapes() {
        let shape1 = br#"[["Hello\nWorld", "es"]]"#;
        assert_eq!(parse_clients5_json(shape1).unwrap(), "Hello\nWorld");

        let shape2 = br#"["Line one\nLine two"]"#;
        assert_eq!(parse_clients5_json(shape2).unwrap(), "Line one\nLine two");

        let shape3 = br#"{"sentences":[{"trans":"First\n"},{"trans":"Second"}]}"#;
        assert_eq!(parse_clients5_json(shape3).unwrap(), "First\nSecond");
    }

    #[test]
    fn extracts_and_decodes_google_mobile_html_entities() {
        let html = r#"<html><body><div class="result-container">Rock &amp; Roll&#39;s &quot;Best&quot; &lt;3&#x21;<br/>Line &#65;</div></body></html>"#;
        let parsed = parse_google_mobile_html(html).unwrap();
        assert_eq!(parsed, "Rock & Roll's \"Best\" <3!\nLine A");
    }

    #[test]
    fn skips_endpoints_during_429_cooldown_and_resumes_after_expiry() {
        let mut map: HashMap<TranslateEndpoint, Instant> = HashMap::new();
        let t0 = Instant::now();
        assert!(!is_endpoint_on_cooldown_in(
            &map,
            TranslateEndpoint::GoogleGtx,
            t0
        ));

        mark_endpoint_cooldown_in(
            &mut map,
            TranslateEndpoint::GoogleGtx,
            Duration::from_secs(120),
            t0,
        );
        assert!(is_endpoint_on_cooldown_in(
            &map,
            TranslateEndpoint::GoogleGtx,
            t0 + Duration::from_secs(60)
        ));
        assert!(!is_endpoint_on_cooldown_in(
            &map,
            TranslateEndpoint::GoogleClients5,
            t0 + Duration::from_secs(60)
        ));
        assert!(!is_endpoint_on_cooldown_in(
            &map,
            TranslateEndpoint::GoogleGtx,
            t0 + Duration::from_secs(121)
        ));
    }
}
