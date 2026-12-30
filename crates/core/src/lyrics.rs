use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use lofty::file::TaggedFileExt;
use lofty::probe::Probe;
use lofty::tag::ItemKey;
use serde::{Deserialize, Serialize};

use crate::config::project_dirs;
use crate::error::{CoreError, Result};
use crate::logging::LogCategory;
use crate::models::{LyricsData, SyncedLine, TrackMeta};
use crate::organizer::sanitize_path_component;
use crate::tags::{clean_promo_text, parse_featured_artists};

const LRCLIB_GET_URL: &str = "https://lrclib.net/api/get";
const LRCLIB_SEARCH_URL: &str = "https://lrclib.net/api/search";
static CACHE_TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Origin of a resolved lyrics payload.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LyricsSource {
    Sidecar,
    Embedded,
    Cache,
    LrcLibSync,
    LrcLibPlain,
    Instrumental,
    #[default]
    NotFound,
}

impl LyricsSource {
    pub const fn badge(self) -> &'static str {
        match self {
            Self::Sidecar => "[SIDECAR .LRC]",
            Self::Embedded => "[EMBEDDED]",
            Self::Cache => "[CACHED]",
            Self::LrcLibSync => "[LRCLIB SYNC]",
            Self::LrcLibPlain => "[LRCLIB PLAIN]",
            Self::Instrumental => "[INSTRUMENTAL]",
            Self::NotFound => "[NOT FOUND]",
        }
    }
}

/// Resolved lyrics payload with source metadata.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LyricsResult {
    pub data: LyricsData,
    pub source: LyricsSource,
    pub is_instrumental: bool,
}

impl LyricsResult {
    pub fn has_content(&self) -> bool {
        !self.data.synced.is_empty()
            || self
                .data
                .plain
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty())
    }
}

/// Raw JSON record returned by `lrclib.net/api/get` and `lrclib.net/api/search`.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LrcLibRecord {
    pub track_name: Option<String>,
    pub artist_name: Option<String>,
    pub album_name: Option<String>,
    pub duration: Option<f64>,
    #[serde(default)]
    pub instrumental: bool,
    pub plain_lyrics: Option<String>,
    pub synced_lyrics: Option<String>,
}

/// Parses standard LRC text into `LyricsData`.
///
/// Supports `[mm:ss.xx]` and `[mm:ss.xxx]` timestamps, multiple timestamps on a single line,
/// `[offset:+/-ms]` adjustment, and plain unsynced lyrics fallback.
pub fn parse_lrc(raw: &str) -> LyricsData {
    let normalized = raw.replace("\r\n", "\n");
    let mut offset_ms: i64 = 0;
    let mut synced: Vec<SyncedLine> = Vec::new();
    let mut plain_lines: Vec<String> = Vec::new();

    for raw_line in normalized.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }

        if let Some(parsed_offset) = parse_offset_tag(line) {
            offset_ms = parsed_offset;
            continue;
        }

        if is_metadata_header_tag(line) {
            continue;
        }

        let (timestamps, text) = extract_line_timestamps(line);
        if !timestamps.is_empty() {
            let clean_text = text.trim().to_owned();
            for ts in timestamps {
                synced.push(SyncedLine {
                    time_secs: ts,
                    text: clean_text.clone(),
                });
            }
        } else {
            plain_lines.push(line.to_owned());
        }
    }

    if !synced.is_empty() {
        let offset_secs = offset_ms as f64 / 1000.0;
        if offset_ms != 0 {
            for entry in &mut synced {
                entry.time_secs = (entry.time_secs - offset_secs).max(0.0);
            }
        }
        synced.sort_by(|a, b| a.time_secs.total_cmp(&b.time_secs));
        let plain = synced
            .iter()
            .map(|l| l.text.as_str())
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("\n");
        return LyricsData {
            synced,
            plain: (!plain.is_empty()).then_some(plain),
        };
    }

    let plain = plain_lines.join("\n");
    LyricsData {
        synced: Vec::new(),
        plain: (!plain.trim().is_empty()).then_some(plain),
    }
}

/// Formats `LyricsData` back into standard `.lrc` format (or plain text if unsynced).
pub fn format_lrc(data: &LyricsData) -> String {
    if !data.synced.is_empty() {
        let mut out = String::new();
        for (idx, line) in data.synced.iter().enumerate() {
            if idx > 0 {
                out.push('\n');
            }
            let total_cs = (line.time_secs.max(0.0) * 100.0).round() as u64;
            let mins = total_cs / 6000;
            let secs = (total_cs % 6000) / 100;
            let cs = total_cs % 100;
            out.push_str(&format!("[{mins:02}:{secs:02}.{cs:02}]{}", line.text));
        }
        return out;
    }
    data.plain.clone().unwrap_or_default()
}

/// Returns the index of the currently active synced lyric line using binary search.
pub fn active_line_index(
    synced: &[SyncedLine],
    position_secs: f64,
    offset_secs: f64,
) -> Option<usize> {
    if synced.is_empty() || !position_secs.is_finite() {
        return None;
    }
    let effective = position_secs + offset_secs;
    let next_idx = synced.partition_point(|line| line.time_secs <= effective);
    next_idx.checked_sub(1)
}

/// Saves `lyrics` as a sidecar `<track_stem>.lrc` file next to `track_path`.
pub fn save_sidecar_lrc(track_path: &Path, lyrics: &LyricsData) -> Result<PathBuf> {
    let lrc_path = track_path.with_extension("lrc");
    let content = format_lrc(lyrics);
    if content.trim().is_empty() {
        return Err(CoreError::InvalidPath(
            "cannot save empty lyrics to sidecar .lrc".to_owned(),
        ));
    }
    std::fs::write(&lrc_path, content.as_bytes()).map_err(CoreError::Io)?;
    crate::log_info!(
        LogCategory::Lyrics,
        "LRC",
        "saved sidecar lyrics to {}",
        lrc_path.display()
    );
    Ok(lrc_path)
}

/// Multi-stage lyrics resolver (Sidecar `.lrc` -> Embedded tag -> Disk cache -> LRCLIB API).
pub struct LyricsResolver {
    client: reqwest::Client,
    cache_dir: PathBuf,
}

impl LyricsResolver {
    pub fn new(client: reqwest::Client) -> Self {
        let cache_dir = project_dirs()
            .map(|d| d.cache_dir().join("lyrics"))
            .unwrap_or_else(|| std::env::temp_dir().join("moemusic-lyrics-cache"));
        Self { client, cache_dir }
    }

    /// Resolves lyrics for a track across all configured sources.
    pub async fn resolve_for_track(&self, track: &TrackMeta, allow_network: bool) -> LyricsResult {
        self.resolve_for_track_with_options(track, allow_network, false)
            .await
    }

    /// Resolves lyrics with strict synced-first priority and plain fallback:
    /// 1. Sidecar `.lrc` (synced)
    /// 2. Embedded tag (synced)
    /// 3. Disk cache (synced, unless `bypass_cache`)
    /// 4. Online LRCLIB (synced)
    /// 5. Local sidecar `.lrc`/`.txt` or embedded tag (plain)
    /// 6. Online LRCLIB (plain) or cached plain/instrumental fallback
    pub async fn resolve_for_track_with_options(
        &self,
        track: &TrackMeta,
        allow_network: bool,
        bypass_cache: bool,
    ) -> LyricsResult {
        let path = Path::new(&track.path_or_uri);
        let mut local_plain_fallback: Option<LyricsResult> = None;

        // 1. Sidecar `.lrc` (and `.txt` plain fallback) next to local audio file.
        if path.is_file() {
            let sidecar = path.with_extension("lrc");
            if let Ok(raw) = tokio::fs::read_to_string(&sidecar).await {
                let parsed = parse_lrc(&raw);
                if !parsed.synced.is_empty() {
                    crate::log_info!(
                        LogCategory::Lyrics,
                        "LRC",
                        "loaded synced sidecar lyrics: {}",
                        sidecar.display()
                    );
                    return LyricsResult {
                        data: parsed,
                        source: LyricsSource::Sidecar,
                        is_instrumental: false,
                    };
                } else if parsed.plain.is_some() {
                    local_plain_fallback = Some(LyricsResult {
                        data: parsed,
                        source: LyricsSource::Sidecar,
                        is_instrumental: false,
                    });
                }
            }

            if local_plain_fallback.is_none() {
                let sidecar_txt = path.with_extension("txt");
                if let Ok(raw) = tokio::fs::read_to_string(&sidecar_txt).await {
                    let parsed = parse_lrc(&raw);
                    if !parsed.synced.is_empty() {
                        return LyricsResult {
                            data: parsed,
                            source: LyricsSource::Sidecar,
                            is_instrumental: false,
                        };
                    } else if parsed.plain.is_some() {
                        local_plain_fallback = Some(LyricsResult {
                            data: parsed,
                            source: LyricsSource::Sidecar,
                            is_instrumental: false,
                        });
                    }
                }
            }

            // 2. Embedded lyrics tag via `lofty`.
            let owned_path = path.to_path_buf();
            let embedded = tokio::task::spawn_blocking(move || read_embedded_lyrics(&owned_path))
                .await
                .ok()
                .flatten();
            if let Some(raw) = embedded {
                let parsed = parse_lrc(&raw);
                if !parsed.synced.is_empty() {
                    crate::log_info!(
                        LogCategory::Lyrics,
                        "LRC",
                        "loaded embedded synced lyrics from {}",
                        path.display()
                    );
                    return LyricsResult {
                        data: parsed,
                        source: LyricsSource::Embedded,
                        is_instrumental: false,
                    };
                } else if parsed.plain.is_some() && local_plain_fallback.is_none() {
                    local_plain_fallback = Some(LyricsResult {
                        data: parsed,
                        source: LyricsSource::Embedded,
                        is_instrumental: false,
                    });
                }
            }
        }

        // 3. Disk cache lookup (synced hits return immediately; plain hits kept as fallback).
        let cache_key = lyrics_cache_key(&track.artist, &track.title);
        let existing_cache = self.load_cache(&cache_key).await;
        let existing_cache_has_synced = existing_cache
            .as_ref()
            .is_some_and(|c| !c.data.synced.is_empty());

        let mut cache_plain_fallback: Option<LyricsResult> = None;
        if !bypass_cache && let Some(cached) = existing_cache.clone() {
            if !cached.data.synced.is_empty() || cached.is_instrumental {
                crate::log_info!(
                    LogCategory::Lyrics,
                    "CACHE",
                    "synced/instrumental cache hit for '{} - {}'",
                    track.artist,
                    track.title
                );
                return cached;
            }
            if cached.data.plain.is_some() {
                cache_plain_fallback = Some(cached);
            }
        }

        // 4. Online LRCLIB lookup (synced always wins; plain saved as online fallback).
        let mut online_plain_fallback: Option<LyricsResult> = None;
        if allow_network {
            let fetched = self.fetch_from_lrclib(track).await;
            if !fetched.data.synced.is_empty() {
                let _ = self.save_cache(&cache_key, &fetched).await;
                return fetched;
            }
            if fetched.has_content() || fetched.is_instrumental {
                if !existing_cache_has_synced {
                    let _ = self.save_cache(&cache_key, &fetched).await;
                }
                online_plain_fallback = Some(fetched);
            }
        }

        // 5. Local plain lyrics fallback (sidecar .lrc/.txt or embedded plain tag).
        if let Some(local_plain) = local_plain_fallback {
            crate::log_info!(
                LogCategory::Lyrics,
                "LRC",
                "using local plain lyrics fallback ({})",
                local_plain.source.badge()
            );
            return local_plain;
        }

        // 6. Online LRCLIB plain / instrumental fallback, then cached plain fallback.
        if let Some(online_plain) = online_plain_fallback {
            return online_plain;
        }
        if let Some(cached_plain) = cache_plain_fallback {
            return cached_plain;
        }
        // Never lose previously cached synced lyrics if a forced online lookup failed.
        if let Some(prev_cached) = existing_cache
            && prev_cached.has_content()
        {
            return prev_cached;
        }

        LyricsResult::default()
    }

    /// Queries LRCLIB directly for a title + optional artist (used by CLI `lyrics <query>`).
    pub async fn search_online(&self, title: &str, artist: Option<&str>) -> LyricsResult {
        let dummy = TrackMeta {
            id: crate::models::TrackId::new("query"),
            title: title.trim().to_owned(),
            artist: artist.unwrap_or("").trim().to_owned(),
            album_artist: None,
            album: None,
            track_number: None,
            disc_number: None,
            year: None,
            duration_secs: None,
            format: crate::models::AudioFormat::Unknown,
            bitrate_kbps: None,
            sample_rate_hz: None,
            path_or_uri: String::new(),
            source: crate::models::SourceKind::Online,
            has_cover: false,
            has_lyrics: false,
        };
        self.fetch_from_lrclib(&dummy).await
    }

    async fn fetch_from_lrclib(&self, track: &TrackMeta) -> LyricsResult {
        let clean_title = clean_promo_text(&track.title);
        let parsed_artists = parse_featured_artists(&track.artist, &clean_title);
        let primary_artist = parsed_artists.primary_artist;
        let full_artist = track.artist.trim();
        let duration_int = track
            .duration_secs
            .filter(|&d| d > 1.0)
            .map(|d| d.round() as u64);

        // Step A: Primary exact `/api/get` lookup (full artist, then primary artist).
        let mut artist_candidates = Vec::new();
        if !full_artist.is_empty() && !full_artist.eq_ignore_ascii_case("Unknown Artist") {
            artist_candidates.push(full_artist);
        }
        if !primary_artist.is_empty()
            && !primary_artist.eq_ignore_ascii_case("Unknown Artist")
            && !artist_candidates
                .iter()
                .any(|a| a.eq_ignore_ascii_case(&primary_artist))
        {
            artist_candidates.push(primary_artist.as_str());
        }

        let mut plain_or_inst_fallback: Option<LyricsResult> = None;

        for artist_name in &artist_candidates {
            if let Some(rec) = self
                .lrclib_get(
                    artist_name,
                    &clean_title,
                    track.album.as_deref(),
                    duration_int,
                )
                .await
            {
                let res = record_to_result(&rec);
                if !res.data.synced.is_empty() {
                    crate::log_info!(
                        LogCategory::Lyrics,
                        "LRCLIB",
                        "exact synced match for '{artist_name} - {clean_title}' ({})",
                        res.source.badge()
                    );
                    return res;
                }
                if (res.has_content() || res.is_instrumental) && plain_or_inst_fallback.is_none() {
                    plain_or_inst_fallback = Some(res);
                }
            }
        }

        // Step B: Fallback `/api/search` with track_name + artist_name (always prefers synced).
        if let Some(artist_name) = artist_candidates.first()
            && let Some(records) = self
                .lrclib_search_structured(&clean_title, Some(artist_name))
                .await
            && let Some(best) = select_best_lrclib_candidate(&records, track.duration_secs)
        {
            let res = record_to_result(best);
            if !res.data.synced.is_empty() {
                crate::log_info!(
                    LogCategory::Lyrics,
                    "LRCLIB",
                    "search synced match for '{artist_name} - {clean_title}' ({})",
                    res.source.badge()
                );
                return res;
            }
            if res.has_content()
                && plain_or_inst_fallback
                    .as_ref()
                    .is_none_or(|p| !p.has_content())
            {
                plain_or_inst_fallback = Some(res);
            }
        }

        // Step C: Secondary fallback `/api/search?q=<primary_artist> <clean_title>`.
        let q = if let Some(artist_name) = artist_candidates.last() {
            format!("{artist_name} {clean_title}")
        } else {
            clean_title.clone()
        };
        if let Some(records) = self.lrclib_search_q(&q).await
            && let Some(best) = select_best_lrclib_candidate(&records, track.duration_secs)
        {
            let res = record_to_result(best);
            if !res.data.synced.is_empty() {
                crate::log_info!(
                    LogCategory::Lyrics,
                    "LRCLIB",
                    "fallback q synced match for '{q}' ({})",
                    res.source.badge()
                );
                return res;
            }
            if res.has_content()
                && plain_or_inst_fallback
                    .as_ref()
                    .is_none_or(|p| !p.has_content())
            {
                plain_or_inst_fallback = Some(res);
            }
        }

        if let Some(fallback) = plain_or_inst_fallback {
            crate::log_info!(
                LogCategory::Lyrics,
                "LRCLIB",
                "plain/instrumental fallback for '{} - {}' ({})",
                track.artist,
                track.title,
                fallback.source.badge()
            );
            return fallback;
        }

        crate::log_info!(
            LogCategory::Lyrics,
            "LRCLIB",
            "no lyrics found for '{} - {}'",
            track.artist,
            track.title
        );
        LyricsResult::default()
    }

    async fn lrclib_get(
        &self,
        artist_name: &str,
        track_name: &str,
        album_name: Option<&str>,
        duration: Option<u64>,
    ) -> Option<LrcLibRecord> {
        let mut params: Vec<(&str, String)> = vec![
            ("artist_name", artist_name.to_owned()),
            ("track_name", track_name.to_owned()),
        ];
        if let Some(al) = album_name.map(str::trim).filter(|s| !s.is_empty()) {
            params.push(("album_name", al.to_owned()));
        }
        if let Some(dur) = duration {
            params.push(("duration", dur.to_string()));
        }

        let resp = match self.client.get(LRCLIB_GET_URL).query(&params).send().await {
            Ok(r) => r,
            Err(err) => {
                crate::log_warn!(LogCategory::Net, "LRCLIB", "GET /api/get failed: {err}");
                return None;
            }
        };

        if !resp.status().is_success() {
            return None;
        }
        let bytes = resp.bytes().await.ok()?;
        serde_json::from_slice::<LrcLibRecord>(&bytes).ok()
    }

    async fn lrclib_search_structured(
        &self,
        track_name: &str,
        artist_name: Option<&str>,
    ) -> Option<Vec<LrcLibRecord>> {
        let mut params: Vec<(&str, &str)> = vec![("track_name", track_name)];
        if let Some(a) = artist_name.filter(|s| !s.is_empty()) {
            params.push(("artist_name", a));
        }
        let resp = match self
            .client
            .get(LRCLIB_SEARCH_URL)
            .query(&params)
            .send()
            .await
        {
            Ok(r) => r,
            Err(err) => {
                crate::log_warn!(LogCategory::Net, "LRCLIB", "GET /api/search failed: {err}");
                return None;
            }
        };
        if !resp.status().is_success() {
            return None;
        }
        let bytes = resp.bytes().await.ok()?;
        serde_json::from_slice::<Vec<LrcLibRecord>>(&bytes).ok()
    }

    async fn lrclib_search_q(&self, q: &str) -> Option<Vec<LrcLibRecord>> {
        let resp = match self
            .client
            .get(LRCLIB_SEARCH_URL)
            .query(&[("q", q)])
            .send()
            .await
        {
            Ok(r) => r,
            Err(err) => {
                crate::log_warn!(
                    LogCategory::Net,
                    "LRCLIB",
                    "GET /api/search?q failed: {err}"
                );
                return None;
            }
        };
        if !resp.status().is_success() {
            return None;
        }
        let bytes = resp.bytes().await.ok()?;
        serde_json::from_slice::<Vec<LrcLibRecord>>(&bytes).ok()
    }

    async fn load_cache(&self, key: &str) -> Option<LyricsResult> {
        let path = self.cache_dir.join(format!("{key}.json"));
        let content = tokio::fs::read_to_string(&path).await.ok()?;
        let mut parsed = serde_json::from_str::<LyricsResult>(&content).ok()?;
        if parsed.source != LyricsSource::Instrumental && parsed.has_content() {
            parsed.source = LyricsSource::Cache;
        }
        Some(parsed)
    }

    async fn save_cache(&self, key: &str, result: &LyricsResult) -> Result<()> {
        tokio::fs::create_dir_all(&self.cache_dir)
            .await
            .map_err(CoreError::Io)?;
        let path = self.cache_dir.join(format!("{key}.json"));
        let body = serde_json::to_string_pretty(result)
            .map_err(|e| CoreError::ConfigToml(format!("lyrics cache json: {e}")))?;

        let seq = CACHE_TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let tmp = self
            .cache_dir
            .join(format!(".lyrics.{}.{seq}.tmp", std::process::id()));
        tokio::fs::write(&tmp, body.as_bytes())
            .await
            .map_err(CoreError::Io)?;
        tokio::fs::rename(&tmp, &path)
            .await
            .map_err(CoreError::Io)?;
        Ok(())
    }
}

/// Scores LRCLIB search candidates by synced availability and duration proximity.
pub fn select_best_lrclib_candidate(
    candidates: &[LrcLibRecord],
    expected_duration: Option<f64>,
) -> Option<&LrcLibRecord> {
    candidates.iter().max_by_key(|rec| {
        let has_synced = rec
            .synced_lyrics
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty());
        let has_plain = rec
            .plain_lyrics
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty());

        let mut score: i64 = if has_synced {
            10_000
        } else if has_plain {
            3_000
        } else if rec.instrumental {
            1_000
        } else {
            -10_000
        };

        if let (Some(exp), Some(got)) = (expected_duration, rec.duration) {
            let diff = (exp - got).abs();
            if diff <= 3.0 {
                score += 2_000 - (diff * 200.0) as i64;
            } else {
                score -= (diff * 50.0) as i64;
            }
        }
        score
    })
}

fn record_to_result(rec: &LrcLibRecord) -> LyricsResult {
    if rec.instrumental {
        return LyricsResult {
            data: LyricsData::default(),
            source: LyricsSource::Instrumental,
            is_instrumental: true,
        };
    }

    if let Some(ref synced_raw) = rec.synced_lyrics
        && !synced_raw.trim().is_empty()
    {
        let mut parsed = parse_lrc(synced_raw);
        if parsed.plain.is_none() {
            parsed.plain = rec.plain_lyrics.clone();
        }
        return LyricsResult {
            data: parsed,
            source: LyricsSource::LrcLibSync,
            is_instrumental: false,
        };
    }

    if let Some(ref plain_raw) = rec.plain_lyrics
        && !plain_raw.trim().is_empty()
    {
        return LyricsResult {
            data: LyricsData {
                synced: Vec::new(),
                plain: Some(plain_raw.trim().to_owned()),
            },
            source: LyricsSource::LrcLibPlain,
            is_instrumental: false,
        };
    }

    LyricsResult::default()
}

fn read_embedded_lyrics(path: &Path) -> Option<String> {
    let tagged = Probe::open(path)
        .ok()?
        .guess_file_type()
        .ok()?
        .read()
        .ok()?;
    let tag = tagged.primary_tag().or_else(|| tagged.first_tag())?;
    let raw = tag.get_string(&ItemKey::Lyrics)?;
    let trimmed = raw.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

fn lyrics_cache_key(artist: &str, title: &str) -> String {
    let raw = format!(
        "{}__{}",
        artist.trim().to_ascii_lowercase(),
        title.trim().to_ascii_lowercase()
    );
    sanitize_path_component(&raw, "unknown_track")
}

fn parse_offset_tag(line: &str) -> Option<i64> {
    let inner = line.strip_prefix('[')?.strip_suffix(']')?.trim();
    let lower = inner.to_ascii_lowercase();
    let val = lower.strip_prefix("offset:")?.trim();
    val.parse::<i64>().ok()
}

fn is_metadata_header_tag(line: &str) -> bool {
    let Some(inner) = line.strip_prefix('[').and_then(|s| s.strip_suffix(']')) else {
        return false;
    };
    let lower = inner.trim().to_ascii_lowercase();
    for prefix in ["ti:", "ar:", "al:", "au:", "by:", "re:", "ve:", "length:"] {
        if lower.starts_with(prefix) {
            return true;
        }
    }
    false
}

fn extract_line_timestamps(mut line: &str) -> (Vec<f64>, &str) {
    let mut times = Vec::new();
    while let Some(rest) = line.strip_prefix('[') {
        let Some(end) = rest.find(']') else {
            break;
        };
        let tag = &rest[..end];
        let Some(secs) = parse_timestamp(tag) else {
            break;
        };
        times.push(secs);
        line = &rest[end + 1..];
    }
    (times, line)
}

fn parse_timestamp(tag: &str) -> Option<f64> {
    let trimmed = tag.trim();
    let (min_str, sec_part) = trimmed.split_once(':')?;
    let mins: u64 = min_str.parse().ok()?;

    let (sec_str, frac_secs) = if let Some((s, frac)) = sec_part.split_once('.') {
        (s, parse_subseconds(frac)?)
    } else if let Some((s, frac)) = sec_part.split_once(':') {
        (s, parse_subseconds(frac)?)
    } else {
        (sec_part, 0.0)
    };

    let secs: u64 = sec_str.parse().ok()?;
    Some((mins * 60 + secs) as f64 + frac_secs)
}

fn parse_subseconds(frac: &str) -> Option<f64> {
    if frac.is_empty() || !frac.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let val: f64 = frac.parse().ok()?;
    let denom = 10_f64.powi(frac.len().min(6) as i32);
    Some(val / denom)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_lrc_with_multi_timestamps_offset_and_milliseconds() {
        let raw = r#"
[ti:Feather]
[ar:Nujabes]
[offset:500]
[00:10.50][01:02.250]Chorus line
[00:05.00]Intro line
[bad:tag] ignored or plain
"#;
        let data = parse_lrc(raw);
        assert_eq!(data.synced.len(), 3);
        assert!((data.synced[0].time_secs - 4.5).abs() < 1e-6);
        assert_eq!(data.synced[0].text, "Intro line");
        assert!((data.synced[1].time_secs - 10.0).abs() < 1e-6);
        assert_eq!(data.synced[1].text, "Chorus line");
        assert!((data.synced[2].time_secs - 61.75).abs() < 1e-6);
        assert_eq!(data.synced[2].text, "Chorus line");

        let formatted = format_lrc(&data);
        assert!(formatted.contains("[00:04.50]Intro line"));
    }

    #[test]
    fn finds_active_line_index_with_binary_search_and_offset() {
        let lines = vec![
            SyncedLine {
                time_secs: 5.0,
                text: "One".to_owned(),
            },
            SyncedLine {
                time_secs: 12.5,
                text: "Two".to_owned(),
            },
            SyncedLine {
                time_secs: 20.0,
                text: "Three".to_owned(),
            },
        ];

        assert_eq!(active_line_index(&lines, 2.0, 0.0), None);
        assert_eq!(active_line_index(&lines, 5.0, 0.0), Some(0));
        assert_eq!(active_line_index(&lines, 12.4, 0.0), Some(0));
        assert_eq!(active_line_index(&lines, 12.4, 0.2), Some(1));
        assert_eq!(active_line_index(&lines, 99.0, 0.0), Some(2));
    }

    #[test]
    fn ranks_lrclib_candidates_preferring_synced_and_close_duration() {
        let plain_exact = LrcLibRecord {
            track_name: Some("Song".to_owned()),
            artist_name: Some("Artist".to_owned()),
            album_name: None,
            duration: Some(200.0),
            instrumental: false,
            plain_lyrics: Some("Plain words".to_owned()),
            synced_lyrics: None,
        };
        let synced_far = LrcLibRecord {
            track_name: Some("Song".to_owned()),
            artist_name: Some("Artist".to_owned()),
            album_name: None,
            duration: Some(240.0),
            instrumental: false,
            plain_lyrics: None,
            synced_lyrics: Some("[00:01.00]Far".to_owned()),
        };
        let synced_close = LrcLibRecord {
            track_name: Some("Song".to_owned()),
            artist_name: Some("Artist".to_owned()),
            album_name: None,
            duration: Some(201.5),
            instrumental: false,
            plain_lyrics: None,
            synced_lyrics: Some("[00:01.00]Close".to_owned()),
        };

        let candidates = [plain_exact, synced_far, synced_close];
        let best = select_best_lrclib_candidate(&candidates, Some(200.0)).unwrap();
        assert_eq!(best.synced_lyrics.as_deref(), Some("[00:01.00]Close"));
    }

    #[test]
    fn falls_back_to_plain_lrclib_when_no_synced_candidate_exists() {
        let instrumental = LrcLibRecord {
            track_name: Some("Song".to_owned()),
            artist_name: Some("Artist".to_owned()),
            album_name: None,
            duration: Some(200.0),
            instrumental: true,
            plain_lyrics: None,
            synced_lyrics: None,
        };
        let plain_close = LrcLibRecord {
            track_name: Some("Song".to_owned()),
            artist_name: Some("Artist".to_owned()),
            album_name: None,
            duration: Some(201.0),
            instrumental: false,
            plain_lyrics: Some("Line one\nLine two".to_owned()),
            synced_lyrics: None,
        };
        let plain_far = LrcLibRecord {
            track_name: Some("Song".to_owned()),
            artist_name: Some("Artist".to_owned()),
            album_name: None,
            duration: Some(260.0),
            instrumental: false,
            plain_lyrics: Some("Wrong duration plain".to_owned()),
            synced_lyrics: None,
        };

        let candidates = [instrumental, plain_far, plain_close];
        let best = select_best_lrclib_candidate(&candidates, Some(200.0)).unwrap();
        let res = record_to_result(best);
        assert_eq!(res.source, LyricsSource::LrcLibPlain);
        assert!(res.data.synced.is_empty());
        assert_eq!(res.data.plain.as_deref(), Some("Line one\nLine two"));
    }
}
