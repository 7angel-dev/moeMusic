use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::config::project_dirs;
use crate::error::{CoreError, Result};
use crate::http::HttpClient;
use crate::logging::LogCategory;
use crate::models::LyricsData;

const MAX_CHUNK_CHARS: usize = 3200;

/// Cached translated lyrics aligned 1-to-1 with `LyricsData::synced` (and optional `plain`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TranslatedLyrics {
    pub target_lang: String,
    pub synced_lines: Vec<String>,
    pub plain: Option<String>,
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

/// Translates synced or plain lyrics into `target_lang` (`"ru"`, `"en"`, etc.) using
/// batched zero-API-key Google Translate requests with atomic disk caching.
pub async fn translate_lyrics(
    http: &HttpClient,
    lyrics: &LyricsData,
    target_lang: &str,
    cache_key: &str,
) -> Result<TranslatedLyrics> {
    let tl = target_lang.trim().to_ascii_lowercase();
    let tl = if tl.is_empty() { "en".to_owned() } else { tl };
    let path = cache_path(cache_key, &tl);

    if let Ok(raw) = tokio::fs::read_to_string(&path).await
        && let Ok(cached) = serde_json::from_str::<TranslatedLyrics>(&raw)
        && cached.target_lang == tl
        && if !lyrics.synced.is_empty() {
            cached.synced_lines.len() == lyrics.synced.len()
        } else {
            lyrics.plain.is_none() || cached.plain.is_some()
        }
    {
        crate::log_info!(
            LogCategory::Lyrics,
            "TRANSLATE",
            "cache hit ({tl}) for {cache_key}"
        );
        return Ok(cached);
    }

    let started = std::time::Instant::now();
    let result = if !lyrics.synced.is_empty() {
        let originals: Vec<&str> = lyrics.synced.iter().map(|l| l.text.as_str()).collect();
        let translated = translate_line_list(http, &originals, &tl).await?;
        TranslatedLyrics {
            target_lang: tl.clone(),
            synced_lines: translated,
            plain: None,
        }
    } else if let Some(ref plain) = lyrics.plain {
        let originals: Vec<&str> = plain.lines().collect();
        let translated = translate_line_list(http, &originals, &tl).await?;
        TranslatedLyrics {
            target_lang: tl.clone(),
            synced_lines: Vec::new(),
            plain: Some(translated.join("\n")),
        }
    } else {
        TranslatedLyrics {
            target_lang: tl.clone(),
            synced_lines: Vec::new(),
            plain: None,
        }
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

    let translated_count = if !result.synced_lines.is_empty() {
        result.synced_lines.len()
    } else {
        result.plain.as_deref().map_or(0, |p| p.lines().count())
    };
    crate::log_info!(
        LogCategory::Lyrics,
        "TRANSLATE",
        "translated {} line(s) -> {tl} in {}ms",
        translated_count,
        started.elapsed().as_millis()
    );
    Ok(result)
}

async fn translate_line_list(
    http: &HttpClient,
    lines: &[&str],
    target_lang: &str,
) -> Result<Vec<String>> {
    let mut out = vec![String::new(); lines.len()];
    let mut batch_indices: Vec<usize> = Vec::new();
    let mut batch_text = String::new();

    for (idx, &raw) in lines.iter().enumerate() {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let add_len = trimmed.len() + 1;
        if !batch_indices.is_empty() && batch_text.len() + add_len > MAX_CHUNK_CHARS {
            flush_batch(
                http,
                target_lang,
                lines,
                &batch_indices,
                &batch_text,
                &mut out,
            )
            .await?;
            batch_indices.clear();
            batch_text.clear();
        }
        if !batch_text.is_empty() {
            batch_text.push('\n');
        }
        batch_text.push_str(trimmed);
        batch_indices.push(idx);
    }

    if !batch_indices.is_empty() {
        flush_batch(
            http,
            target_lang,
            lines,
            &batch_indices,
            &batch_text,
            &mut out,
        )
        .await?;
    }

    Ok(out)
}

async fn flush_batch(
    http: &HttpClient,
    target_lang: &str,
    originals: &[&str],
    indices: &[usize],
    chunk: &str,
    out: &mut [String],
) -> Result<()> {
    let resp = http
        .get("https://translate.googleapis.com/translate_a/single")
        .query(&[
            ("client", "gtx"),
            ("sl", "auto"),
            ("tl", target_lang),
            ("dt", "t"),
            ("q", chunk),
        ])
        .send()
        .await
        .map_err(|err| CoreError::Network(format!("translation request failed: {err}")))?;

    if !resp.status().is_success() {
        return Err(CoreError::Network(format!(
            "translation HTTP {}",
            resp.status().as_u16()
        )));
    }

    let bytes = resp
        .bytes()
        .await
        .map_err(|err| CoreError::Network(format!("translation read failed: {err}")))?;
    let full_translated = parse_google_translate_json(&bytes)?;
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
}
