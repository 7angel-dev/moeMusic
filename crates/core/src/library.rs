use std::collections::{BTreeMap, HashMap};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Instant, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::config::project_dirs;
use crate::error::{CoreError, Result};
use crate::logging::LogCategory;
use crate::models::TrackMeta;
use crate::queue::collect_audio_paths;
use crate::tags::read_track_metadata;

const INDEX_FILE_NAME: &str = "library_index.json";
static INDEX_TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Single indexed audio track with filesystem cache validation fields.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IndexedTrack {
    pub meta: TrackMeta,
    pub modified_unix_secs: u64,
    pub file_size_bytes: u64,
}

/// Summary statistics returned by `LibraryIndex::scan_library`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LibraryScanReport {
    pub total_tracks: usize,
    pub artist_count: usize,
    pub album_count: usize,
    pub total_duration_secs: f64,
    pub added: usize,
    pub updated: usize,
    pub removed: usize,
    pub elapsed_ms: u64,
}

/// Aggregated artist entry for sidebar browsing.
#[derive(Debug, Clone, PartialEq)]
pub struct ArtistSummary {
    pub name: String,
    pub album_count: usize,
    pub track_count: usize,
    pub total_duration_secs: f64,
}

/// Aggregated album entry for sidebar browsing.
#[derive(Debug, Clone, PartialEq)]
pub struct AlbumSummary {
    pub artist: String,
    pub album: String,
    pub year: Option<u32>,
    pub track_count: usize,
    pub total_duration_secs: f64,
}

/// Immutable snapshot of the library for GUI display.
#[derive(Debug, Clone, Default)]
pub struct LibrarySnapshot {
    pub tracks: Vec<TrackMeta>,
    pub artists: Vec<ArtistSummary>,
    pub albums: Vec<AlbumSummary>,
    pub total_duration_secs: f64,
}

/// Pure-Rust persistent offline library index (`library_index.json`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LibraryIndex {
    pub tracks: Vec<IndexedTrack>,
}

impl LibraryIndex {
    /// Returns the default `library_index.json` path inside `ProjectDirs::data_dir()`.
    pub fn default_path() -> PathBuf {
        project_dirs()
            .map(|dirs| dirs.data_dir().join(INDEX_FILE_NAME))
            .unwrap_or_else(|| {
                std::env::temp_dir()
                    .join("moemusic-data")
                    .join(INDEX_FILE_NAME)
            })
    }

    /// Loads the library index from the default path (returning an empty index if missing).
    pub fn load_default() -> Result<Self> {
        Self::load_from(&Self::default_path())
    }

    /// Loads the library index from `path` (returning an empty index if missing or corrupted).
    pub fn load_from(path: &Path) -> Result<Self> {
        match std::fs::read_to_string(path) {
            Ok(content) => {
                if content.trim().is_empty() {
                    return Ok(Self::default());
                }
                match serde_json::from_str::<Self>(&content) {
                    Ok(index) => Ok(index),
                    Err(err) => {
                        crate::log_warn!(
                            LogCategory::Library,
                            "LIB/INDEX",
                            "corrupted {}: {err}; starting fresh index",
                            path.display()
                        );
                        Ok(Self::default())
                    }
                }
            }
            Err(err) if err.kind() == ErrorKind::NotFound => Ok(Self::default()),
            Err(err) => Err(CoreError::Io(err)),
        }
    }

    /// Atomically persists the library index to the default path.
    pub fn save_default(&self) -> Result<()> {
        self.save_to(&Self::default_path())
    }

    /// Atomically persists the library index to `path` (temp file + rename).
    pub fn save_to(&self, path: &Path) -> Result<()> {
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        std::fs::create_dir_all(parent).map_err(CoreError::Io)?;

        let json = serde_json::to_string_pretty(self)
            .map_err(|e| CoreError::ConfigToml(format!("library index json error: {e}")))?;

        let seq = INDEX_TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let tmp_path = parent.join(format!(".library_index.{}.{seq}.tmp", std::process::id()));

        let write_res = (|| -> std::io::Result<()> {
            std::fs::write(&tmp_path, json.as_bytes())?;
            std::fs::rename(&tmp_path, path)?;
            Ok(())
        })();

        if let Err(err) = write_res {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(CoreError::Io(err));
        }
        Ok(())
    }

    /// Incrementally scans `library_dir`, reusing cached entries when `(path, mtime, size)` match.
    pub fn scan_library(&mut self, library_dir: &Path) -> Result<LibraryScanReport> {
        let started = Instant::now();
        let existing: HashMap<String, IndexedTrack> = self
            .tracks
            .drain(..)
            .map(|item| (item.meta.path_or_uri.clone(), item))
            .collect();

        let paths = collect_audio_paths(&[library_dir.to_path_buf()]);
        let mut next_tracks = Vec::with_capacity(paths.len());
        let mut seen_keys = HashMap::with_capacity(paths.len());

        let mut added = 0usize;
        let mut updated = 0usize;

        for path in paths {
            let path_key = path.to_string_lossy().into_owned();
            let Ok(fs_meta) = std::fs::metadata(&path) else {
                continue;
            };
            let file_size_bytes = fs_meta.len();
            let modified_unix_secs = fs_meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_secs())
                .unwrap_or(0);

            seen_keys.insert(path_key.clone(), ());

            if let Some(cached) = existing.get(&path_key)
                && cached.modified_unix_secs == modified_unix_secs
                && cached.file_size_bytes == file_size_bytes
                && cached.meta.duration_secs.is_some_and(|d| d > 0.01)
            {
                next_tracks.push(cached.clone());
                continue;
            }

            match read_track_metadata(&path) {
                Ok(meta) => {
                    if existing.contains_key(&path_key) {
                        updated += 1;
                    } else {
                        added += 1;
                    }
                    next_tracks.push(IndexedTrack {
                        meta,
                        modified_unix_secs,
                        file_size_bytes,
                    });
                }
                Err(err) => {
                    crate::log_warn!(
                        LogCategory::Library,
                        "LIB/SCAN",
                        "skipping unreadable {}: {err}",
                        path.display()
                    );
                }
            }
        }

        let removed = existing
            .keys()
            .filter(|k| !seen_keys.contains_key(*k))
            .count();

        sort_indexed_tracks(&mut next_tracks);
        self.tracks = next_tracks;

        let artists = self.artists();
        let albums = self.albums_for_artist(None);
        let total_duration_secs: f64 = self
            .tracks
            .iter()
            .filter_map(|t| t.meta.duration_secs)
            .sum();
        let elapsed_ms = started.elapsed().as_millis() as u64;

        let report = LibraryScanReport {
            total_tracks: self.tracks.len(),
            artist_count: artists.len(),
            album_count: albums.len(),
            total_duration_secs,
            added,
            updated,
            removed,
            elapsed_ms,
        };

        crate::log_info!(
            LogCategory::Library,
            "LIB/SCAN",
            "scanned {} -> tracks={} artists={} albums={} (+{} ~{} -{}) in {}ms",
            library_dir.display(),
            report.total_tracks,
            report.artist_count,
            report.album_count,
            report.added,
            report.updated,
            report.removed,
            report.elapsed_ms
        );

        Ok(report)
    }

    /// Returns sorted artist summaries across the library.
    pub fn artists(&self) -> Vec<ArtistSummary> {
        let mut by_artist: BTreeMap<
            String,
            (String, std::collections::BTreeSet<String>, usize, f64),
        > = BTreeMap::new();

        for item in &self.tracks {
            let name = display_artist(&item.meta);
            let key = name.to_ascii_lowercase();
            let entry = by_artist
                .entry(key)
                .or_insert_with(|| (name, std::collections::BTreeSet::new(), 0, 0.0));
            let album_name = item
                .meta
                .album
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or("Singles")
                .to_ascii_lowercase();
            entry.1.insert(album_name);
            entry.2 += 1;
            entry.3 += item.meta.duration_secs.unwrap_or(0.0);
        }

        by_artist
            .into_values()
            .map(
                |(name, albums, track_count, total_duration_secs)| ArtistSummary {
                    name,
                    album_count: albums.len(),
                    track_count,
                    total_duration_secs,
                },
            )
            .collect()
    }

    /// Returns sorted album summaries, optionally filtered to a specific artist.
    pub fn albums_for_artist(&self, artist_filter: Option<&str>) -> Vec<AlbumSummary> {
        let artist_needle = artist_filter.map(|s| s.trim().to_ascii_lowercase());
        let mut by_album: BTreeMap<(String, String), AlbumSummary> = BTreeMap::new();

        for item in &self.tracks {
            let artist = display_artist(&item.meta);
            let artist_lower = artist.to_ascii_lowercase();
            if let Some(ref needle) = artist_needle
                && artist_lower != *needle
            {
                continue;
            }
            let album = item
                .meta
                .album
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or("Singles")
                .to_owned();
            let key = (artist_lower, album.to_ascii_lowercase());
            let entry = by_album.entry(key).or_insert_with(|| AlbumSummary {
                artist: artist.clone(),
                album: album.clone(),
                year: item.meta.year,
                track_count: 0,
                total_duration_secs: 0.0,
            });
            if entry.year.is_none() {
                entry.year = item.meta.year;
            }
            entry.track_count += 1;
            entry.total_duration_secs += item.meta.duration_secs.unwrap_or(0.0);
        }

        by_album.into_values().collect()
    }

    /// Returns tracks matching optional artist/album exact filters and substring search query,
    /// sorted naturally by artist, album, disc_number, track_number, and title.
    pub fn tracks_filtered(
        &self,
        artist: Option<&str>,
        album: Option<&str>,
        search_query: &str,
    ) -> Vec<TrackMeta> {
        let artist_needle = artist
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_lowercase);
        let album_needle = album
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_lowercase);
        let query_needle = search_query.trim().to_ascii_lowercase();

        let mut matched: Vec<TrackMeta> = self
            .tracks
            .iter()
            .filter(|item| {
                let disp_artist = display_artist(&item.meta).to_ascii_lowercase();
                if let Some(ref a) = artist_needle
                    && disp_artist != *a
                {
                    return false;
                }
                let disp_album = item
                    .meta
                    .album
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or("Singles")
                    .to_ascii_lowercase();
                if let Some(ref al) = album_needle
                    && disp_album != *al
                {
                    return false;
                }
                if !query_needle.is_empty() {
                    let hay = format!(
                        "{} {} {} {}",
                        item.meta.artist,
                        item.meta.album_artist.as_deref().unwrap_or(""),
                        item.meta.album.as_deref().unwrap_or(""),
                        item.meta.title
                    )
                    .to_ascii_lowercase();
                    if !hay.contains(&query_needle) {
                        return false;
                    }
                }
                true
            })
            .map(|item| item.meta.clone())
            .collect();

        sort_tracks(&mut matched);
        matched
    }

    /// Builds a complete immutable snapshot for the GUI.
    pub fn snapshot(&self) -> LibrarySnapshot {
        let mut tracks: Vec<TrackMeta> = self.tracks.iter().map(|i| i.meta.clone()).collect();
        sort_tracks(&mut tracks);
        let total_duration_secs: f64 = tracks.iter().filter_map(|t| t.duration_secs).sum();
        LibrarySnapshot {
            artists: self.artists(),
            albums: self.albums_for_artist(None),
            tracks,
            total_duration_secs,
        }
    }
}

fn display_artist(meta: &TrackMeta) -> String {
    meta.album_artist
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            let trimmed = meta.artist.trim();
            (!trimmed.is_empty()).then_some(trimmed)
        })
        .unwrap_or("Unknown Artist")
        .to_owned()
}

fn sort_indexed_tracks(items: &mut [IndexedTrack]) {
    items.sort_by(|a, b| compare_tracks(&a.meta, &b.meta));
}

fn sort_tracks(items: &mut [TrackMeta]) {
    items.sort_by(compare_tracks);
}

fn compare_tracks(a: &TrackMeta, b: &TrackMeta) -> std::cmp::Ordering {
    let artist_a = display_artist(a).to_ascii_lowercase();
    let artist_b = display_artist(b).to_ascii_lowercase();
    let album_a = a.album.as_deref().unwrap_or("Singles").to_ascii_lowercase();
    let album_b = b.album.as_deref().unwrap_or("Singles").to_ascii_lowercase();

    artist_a
        .cmp(&artist_b)
        .then_with(|| album_a.cmp(&album_b))
        .then_with(|| a.disc_number.unwrap_or(1).cmp(&b.disc_number.unwrap_or(1)))
        .then_with(|| {
            a.track_number
                .unwrap_or(u32::MAX)
                .cmp(&b.track_number.unwrap_or(u32::MAX))
        })
        .then_with(|| {
            a.title
                .to_ascii_lowercase()
                .cmp(&b.title.to_ascii_lowercase())
        })
}

#[cfg(test)]
mod tests {
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        std::env::temp_dir().join(format!("moemusic-lib-{tag}-{}-{nanos}", std::process::id()))
    }

    fn write_minimal_wav(path: &Path) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        let mut wav = Vec::with_capacity(48);
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(40u32).to_le_bytes());
        wav.extend_from_slice(b"WAVE");
        wav.extend_from_slice(b"fmt ");
        wav.extend_from_slice(&(16u32).to_le_bytes());
        wav.extend_from_slice(&(1u16).to_le_bytes());
        wav.extend_from_slice(&(2u16).to_le_bytes());
        wav.extend_from_slice(&(44_100u32).to_le_bytes());
        wav.extend_from_slice(&(176_400u32).to_le_bytes());
        wav.extend_from_slice(&(4u16).to_le_bytes());
        wav.extend_from_slice(&(16u16).to_le_bytes());
        wav.extend_from_slice(b"data");
        // Write 4410 bytes (~25ms of 44.1kHz stereo 16-bit PCM) so duration > 0.01s.
        let data_len: u32 = 4412;
        wav.extend_from_slice(&data_len.to_le_bytes());
        wav.resize(wav.len() + data_len as usize, 0u8);
        let riff_size = (wav.len() - 8) as u32;
        wav[4..8].copy_from_slice(&riff_size.to_le_bytes());
        std::fs::write(path, wav).unwrap();
    }

    #[test]
    fn incremental_scan_caches_unchanged_tracks_and_groups_correctly() {
        let root = temp_dir("scan");
        let lib = root.join("music");
        let idx_path = root.join("library_index.json");

        let t1 = lib
            .join("Nujabes")
            .join("Modal Soul")
            .join("01. Nujabes - Feather.wav");
        let t2 = lib
            .join("Nujabes")
            .join("Modal Soul")
            .join("02. Nujabes - Ordinary Joe.wav");
        let t3 = lib
            .join("Daft Punk")
            .join("Discovery")
            .join("01. Daft Punk - One More Time.wav");
        write_minimal_wav(&t1);
        write_minimal_wav(&t2);
        write_minimal_wav(&t3);

        let mut index = LibraryIndex::default();
        let r1 = index.scan_library(&lib).unwrap();
        assert_eq!(r1.total_tracks, 3);
        assert_eq!(r1.added, 3);
        assert_eq!(r1.updated, 0);
        assert_eq!(r1.removed, 0);
        assert_eq!(r1.artist_count, 2);
        assert_eq!(r1.album_count, 2);

        index.save_to(&idx_path).unwrap();
        let mut reloaded = LibraryIndex::load_from(&idx_path).unwrap();
        assert_eq!(reloaded.tracks.len(), 3);

        // Second scan without file changes should add/update/remove 0 entries.
        let r2 = reloaded.scan_library(&lib).unwrap();
        assert_eq!(r2.total_tracks, 3);
        assert_eq!(r2.added, 0);
        assert_eq!(r2.updated, 0);
        assert_eq!(r2.removed, 0);

        // Stale cached `00:00` duration must trigger automatic re-probe on scan.
        reloaded.tracks[0].meta.duration_secs = Some(0.0);
        let r_reprobe = reloaded.scan_library(&lib).unwrap();
        assert_eq!(r_reprobe.updated, 1);
        assert!(
            reloaded
                .tracks
                .iter()
                .all(|t| t.meta.duration_secs.is_some_and(|d| d > 0.01))
        );

        // Removing a file removes it from the index on rescan.
        std::fs::remove_file(&t3).unwrap();
        let r3 = reloaded.scan_library(&lib).unwrap();
        assert_eq!(r3.total_tracks, 2);
        assert_eq!(r3.removed, 1);

        // Grouping & filtering helpers.
        let artists = reloaded.artists();
        assert_eq!(artists.len(), 1);
        assert_eq!(artists[0].name, "Nujabes");
        assert_eq!(artists[0].track_count, 2);

        let filtered = reloaded.tracks_filtered(Some("Nujabes"), Some("Modal Soul"), "feather");
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].title, "Feather");

        let _ = std::fs::remove_dir_all(&root);
    }
}
