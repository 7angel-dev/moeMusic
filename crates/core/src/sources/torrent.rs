use std::collections::BTreeSet;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use librqbit::{
    AddTorrent, AddTorrentOptions, AddTorrentResponse, DhtSessionConfig, Session, SessionOptions,
};
use tokio::sync::{mpsc, watch};

use crate::config::project_dirs;
use crate::downloader::DownloadProgress;
use crate::error::{CoreError, Result};
use crate::logging::LogCategory;
use crate::models::AudioFormat;
use crate::queue::is_supported_audio_path;
use crate::sources::is_magnet_uri;

const METADATA_TIMEOUT: Duration = Duration::from_secs(25);
const COVER_EXTENSIONS: [&str; 3] = ["jpg", "jpeg", "png"];
const FALLBACK_TRACKERS: [&str; 3] = [
    "udp://tracker.opentrackr.org:1337/announce",
    "udp://open.stealth.si:80/announce",
    "udp://tracker.torrent.eu.org:451/announce",
];

static SESSION_SEQ: AtomicU64 = AtomicU64::new(0);

/// Single audio file discovered inside an opened BitTorrent release.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TorrentAudioFile {
    pub file_id: usize,
    pub name: String,
    pub size_bytes: u64,
    pub format: AudioFormat,
}

/// Enriches a magnet URI with public fallback trackers if fewer than 2 `tr=` params exist.
pub fn enrich_magnet_with_trackers(uri: &str) -> String {
    let trimmed = uri.trim();
    if !is_magnet_uri(trimmed) {
        return uri.to_owned();
    }
    let query = trimmed.get(8..).unwrap_or("");
    let mut existing: Vec<String> = Vec::new();
    for (k, v) in url::form_urlencoded::parse(query.as_bytes()) {
        if k.eq_ignore_ascii_case("tr") && !v.trim().is_empty() {
            existing.push(v.trim().to_ascii_lowercase());
        }
    }
    if existing.len() >= 2 {
        return trimmed.to_owned();
    }
    let mut out = trimmed.to_owned();
    for tr in FALLBACK_TRACKERS {
        let lower = tr.to_ascii_lowercase();
        if existing.contains(&lower) {
            continue;
        }
        if !out.ends_with('&') && !out.ends_with('?') {
            out.push('&');
        }
        let encoded: String = url::form_urlencoded::byte_serialize(tr.as_bytes()).collect();
        out.push_str("tr=");
        out.push_str(&encoded);
        existing.push(lower);
    }
    out
}

/// Base directory for PID-scoped temporary torrent staging caches.
pub fn staging_root_dir() -> PathBuf {
    project_dirs()
        .map(|d| d.cache_dir().join("staging"))
        .unwrap_or_else(|| std::env::temp_dir().join("moemusic-staging"))
}

/// Removes temporary staging caches created by the current process PID.
pub async fn cleanup_pid_staging_caches() {
    let root = staging_root_dir();
    let prefix = format!("pid-{}-", std::process::id());
    let Ok(mut rd) = tokio::fs::read_dir(&root).await else {
        return;
    };
    while let Ok(Some(entry)) = rd.next_entry().await {
        let name = entry.file_name();
        if name.to_string_lossy().starts_with(&prefix) {
            let _ = tokio::fs::remove_dir_all(entry.path()).await;
        }
    }
}

/// Builds hardened VPN-safe `librqbit` session options:
/// - `disable_upload: true` (never uploads/seeds pieces to peers)
/// - `listen: None` (no incoming TCP/uTP sockets, no UPnP port forwarding)
/// - `disable_local_service_discovery: true` (no LAN multicast announcements)
/// - `fastresume: false`, `persistence: None` (no persistent state)
/// - outbound-only `dht` enabled so trackerless magnets can still resolve peers
pub fn build_vpn_safe_session_options() -> SessionOptions {
    SessionOptions {
        dht: Some(DhtSessionConfig {
            persistence: None,
            ..Default::default()
        }),
        fastresume: false,
        persistence: None,
        listen: None,
        disable_local_service_discovery: true,
        disable_upload: true,
        ..Default::default()
    }
}

/// Extracts all `tr=` trackers from a magnet URI, preserving original trackers (e.g. RuTracker)
/// and appending public fallback trackers if fewer than 2 trackers are present.
pub fn extract_magnet_trackers(uri: &str) -> Vec<String> {
    let trimmed = uri.trim();
    if !is_magnet_uri(trimmed) {
        return Vec::new();
    }
    let query = trimmed.get(8..).unwrap_or("");
    let mut trackers: Vec<String> = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    for (k, v) in url::form_urlencoded::parse(query.as_bytes()) {
        let tr = v.trim();
        if k.eq_ignore_ascii_case("tr") && !tr.is_empty() {
            let lower = tr.to_ascii_lowercase();
            if !seen.contains(&lower) {
                seen.push(lower);
                trackers.push(tr.to_owned());
            }
        }
    }
    if trackers.len() < 2 {
        for tr in FALLBACK_TRACKERS {
            let lower = tr.to_ascii_lowercase();
            if !seen.contains(&lower) {
                seen.push(lower);
                trackers.push(tr.to_owned());
            }
        }
    }
    trackers
}

/// Builds atomic `AddTorrentOptions` for downloading specific `selected_ids` directly into
/// `output_dir` without calling `update_only_files` on an initializing torrent.
pub fn build_download_add_options(
    selected_ids: Vec<usize>,
    output_dir: &Path,
    initial_peers: Vec<SocketAddr>,
    trackers: Vec<String>,
) -> AddTorrentOptions {
    AddTorrentOptions {
        paused: false,
        list_only: false,
        only_files: Some(selected_ids),
        overwrite: true,
        output_folder: Some(output_dir.to_string_lossy().into_owned()),
        initial_peers: if initial_peers.is_empty() {
            None
        } else {
            Some(initial_peers)
        },
        trackers: if trackers.is_empty() {
            None
        } else {
            Some(trackers)
        },
        ..Default::default()
    }
}

/// Active `librqbit` music torrent handle ready for track inspection and selective download.
pub struct OpenedMusicTorrent {
    session: Arc<Session>,
    work_dir: PathBuf,
    source_uri: String,
    cached_torrent_bytes: Option<Vec<u8>>,
    seen_peers: Vec<SocketAddr>,
    trackers: Vec<String>,
    pub audio_files: Vec<TorrentAudioFile>,
    pub cover_file_id: Option<usize>,
    cover_size_bytes: Option<u64>,
}

impl OpenedMusicTorrent {
    /// Opens a magnet URI, `.torrent` URL, or local `.torrent` file and waits for metadata.
    pub async fn open(source_uri: &str, disable_upload: bool) -> Result<Self> {
        let seq = SESSION_SEQ.fetch_add(1, Ordering::Relaxed);
        let work_dir = staging_root_dir().join(format!("pid-{}-tor-{seq}", std::process::id()));
        Self::open_in_dir(source_uri, &work_dir, disable_upload).await
    }

    /// Opens a torrent inside a specific staging directory.
    /// Upload/seeding is unconditionally disabled regardless of `_disable_upload`.
    pub async fn open_in_dir(
        source_uri: &str,
        work_dir: &Path,
        disable_upload: bool,
    ) -> Result<Self> {
        Self::open_in_dir_with_bytes(source_uri, None, work_dir, disable_upload).await
    }

    /// Opens a torrent inside a specific staging directory, reusing cached `.torrent` metadata
    /// bytes when available to skip redundant DHT metadata lookups and guarantee deterministic
    /// file IDs.
    pub async fn open_in_dir_with_bytes(
        source_uri: &str,
        cached_bytes: Option<Vec<u8>>,
        work_dir: &Path,
        _disable_upload: bool,
    ) -> Result<Self> {
        tokio::fs::create_dir_all(work_dir)
            .await
            .map_err(CoreError::Io)?;

        let session_opts = build_vpn_safe_session_options();
        let session = Session::new_with_opts(work_dir.to_path_buf(), session_opts)
            .await
            .map_err(|e| CoreError::Torrent(format!("session init failed: {e}")))?;

        let trimmed = source_uri.trim();
        let trackers = extract_magnet_trackers(trimmed);
        let effective = enrich_magnet_with_trackers(trimmed);
        let add_source = if let Some(ref bytes) = cached_bytes
            && !bytes.is_empty()
        {
            AddTorrent::from_bytes(bytes.clone())
        } else if Path::new(trimmed).is_file() {
            let bytes = tokio::fs::read(trimmed).await.map_err(CoreError::Io)?;
            AddTorrent::from_bytes(bytes)
        } else {
            AddTorrent::from_url(&effective)
        };

        let list_opts = AddTorrentOptions {
            paused: false,
            list_only: true,
            overwrite: true,
            ..Default::default()
        };

        let response = tokio::time::timeout(
            METADATA_TIMEOUT,
            session.add_torrent(add_source, Some(list_opts)),
        )
        .await
        .map_err(|_| CoreError::Torrent("metadata timeout (25s)".to_owned()))?
        .map_err(|e| CoreError::Torrent(format!("add torrent failed: {e}")))?;

        let list_resp = match response {
            AddTorrentResponse::ListOnly(resp) => resp,
            AddTorrentResponse::Added(id, _) | AddTorrentResponse::AlreadyManaged(id, _) => {
                let _ = session.delete(id.into(), true).await;
                let _ = session.stop().await;
                return Err(CoreError::Torrent(
                    "unexpected non-ListOnly response while inspecting torrent".to_owned(),
                ));
            }
        };

        let (audio_files, cover_file_id, cover_size_bytes) =
            extract_audio_and_cover_from_list_only(&list_resp);
        if audio_files.is_empty() {
            let _ = session.stop().await;
            let _ = tokio::fs::remove_dir_all(work_dir).await;
            return Err(CoreError::Torrent(
                "no supported audio files found in torrent".to_owned(),
            ));
        }

        let resolved_bytes = if !list_resp.torrent_bytes.is_empty() {
            Some(list_resp.torrent_bytes.to_vec())
        } else {
            cached_bytes.filter(|b| !b.is_empty())
        };
        let seen_peers = list_resp.seen_peers;

        crate::log_info!(
            LogCategory::Torrent,
            "RQBIT",
            "opened torrent (list_only): audio_files={} cover_file={:?} cached_bytes={} seen_peers={}",
            audio_files.len(),
            cover_file_id,
            resolved_bytes.as_ref().map_or(0, Vec::len),
            seen_peers.len()
        );

        Ok(Self {
            session,
            work_dir: work_dir.to_path_buf(),
            source_uri: trimmed.to_owned(),
            cached_torrent_bytes: resolved_bytes,
            seen_peers,
            trackers,
            audio_files,
            cover_file_id,
            cover_size_bytes,
        })
    }

    /// Returns cached raw `.torrent` metadata bytes if available.
    pub fn cached_torrent_bytes(&self) -> Option<&[u8]> {
        self.cached_torrent_bytes.as_deref()
    }

    /// Downloads the selected `file_ids` (plus detected cover image if present) into `work_dir`
    /// and returns the list of downloaded file paths on disk.
    pub async fn download_files(
        &self,
        file_ids: &[usize],
        progress_tx: Option<mpsc::UnboundedSender<DownloadProgress>>,
        mut cancel_rx: Option<watch::Receiver<bool>>,
    ) -> Result<Vec<PathBuf>> {
        if let Some(ref rx) = cancel_rx
            && *rx.borrow()
        {
            return Err(CoreError::Download("cancelled".to_owned()));
        }

        let selected_audio_ids: BTreeSet<usize> = if file_ids.is_empty() {
            self.audio_files.iter().map(|f| f.file_id).collect()
        } else {
            file_ids.iter().copied().collect()
        };
        let mut selected: BTreeSet<usize> = selected_audio_ids.clone();
        if let Some(cover_id) = self.cover_file_id {
            selected.insert(cover_id);
        }
        let selected_vec: Vec<usize> = selected.into_iter().collect();

        let effective_uri = enrich_magnet_with_trackers(&self.source_uri);
        let add_source = if let Some(ref bytes) = self.cached_torrent_bytes {
            AddTorrent::from_bytes(bytes.clone())
        } else if Path::new(&self.source_uri).is_file() {
            let bytes = tokio::fs::read(&self.source_uri)
                .await
                .map_err(CoreError::Io)?;
            AddTorrent::from_bytes(bytes)
        } else {
            AddTorrent::from_url(&effective_uri)
        };

        let add_opts = build_download_add_options(
            selected_vec.clone(),
            &self.work_dir,
            self.seen_peers.clone(),
            self.trackers.clone(),
        );

        crate::log_info!(
            LogCategory::Torrent,
            "TORRENT",
            "add_torrent: selected_files={} cached_bytes={} trackers={} initial_peers={}",
            selected_vec.len(),
            self.cached_torrent_bytes.as_ref().map_or(0, Vec::len),
            self.trackers.len(),
            self.seen_peers.len()
        );

        if let Some(ref tx) = progress_tx {
            let _ = tx.send(DownloadProgress {
                downloaded_bytes: 0,
                total_bytes: 0,
                speed_bps: 0,
                peers: self.seen_peers.len(),
                percent: 0.0,
            });
        }

        let response = tokio::time::timeout(
            METADATA_TIMEOUT,
            self.session.add_torrent(add_source, Some(add_opts)),
        )
        .await
        .map_err(|_| CoreError::Torrent("add_torrent timeout (25s)".to_owned()))?
        .map_err(|e| CoreError::Torrent(format!("add torrent for download failed: {e}")))?;

        let (torrent_id, handle) = match response {
            AddTorrentResponse::Added(id, h) | AddTorrentResponse::AlreadyManaged(id, h) => (id, h),
            AddTorrentResponse::ListOnly(_) => {
                return Err(CoreError::Torrent(
                    "unexpected ListOnly response during download".to_owned(),
                ));
            }
        };

        // Always wait for full initialization (respecting cancellation) before polling completion.
        let init_res = if let Some(ref mut rx) = cancel_rx {
            tokio::select! {
                res = handle.wait_until_initialized() => res,
                _ = rx.changed() => {
                    if *rx.borrow() {
                        let _ = self.session.pause(&handle).await;
                        let _ = self.session.delete(torrent_id.into(), true).await;
                        return Err(CoreError::Download("cancelled".to_owned()));
                    }
                    handle.wait_until_initialized().await
                }
            }
        } else {
            handle.wait_until_initialized().await
        };

        if let Err(err) = init_res {
            let _ = self.session.pause(&handle).await;
            let _ = self.session.delete(torrent_id.into(), true).await;
            return Err(CoreError::Torrent(format!(
                "torrent initialization failed: {err}"
            )));
        }

        let init_stats = handle.stats();
        let total_mib = init_stats.total_bytes as f64 / (1024.0 * 1024.0);
        crate::log_info!(
            LogCategory::Torrent,
            "TORRENT",
            "initialized {} selected files ({total_mib:.2} MiB)",
            selected_vec.len()
        );

        let mut tick = tokio::time::interval(Duration::from_millis(250));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

        loop {
            if let Some(ref mut rx) = cancel_rx
                && *rx.borrow()
            {
                let _ = self.session.pause(&handle).await;
                let _ = self.session.delete(torrent_id.into(), true).await;
                return Err(CoreError::Download("cancelled".to_owned()));
            }

            let stats = handle.stats();
            let total_bytes = stats.total_bytes;
            let downloaded_bytes = stats.progress_bytes;
            let (speed_bps, peers) = stats
                .live
                .as_ref()
                .map(|l| {
                    let mbps = l.download_speed.mbps;
                    let bps = (mbps * 1024.0 * 1024.0).max(0.0) as u64;
                    (bps, l.snapshot.peer_stats.live as usize)
                })
                .unwrap_or((0, 0));
            let percent = if total_bytes > 0 {
                ((downloaded_bytes as f64 / total_bytes as f64) * 100.0).clamp(0.0, 100.0) as f32
            } else {
                0.0
            };

            if let Some(ref tx) = progress_tx {
                let _ = tx.send(DownloadProgress {
                    downloaded_bytes,
                    total_bytes,
                    speed_bps,
                    peers,
                    percent,
                });
            }

            let cover_complete = match (self.cover_file_id, self.cover_size_bytes) {
                (Some(cid), Some(csize)) if csize > 0 && !stats.file_progress.is_empty() => {
                    stats.file_progress.get(cid).copied().unwrap_or(0) >= csize
                }
                _ => true,
            };
            let all_selected_complete = !selected_audio_ids.is_empty()
                && !stats.file_progress.is_empty()
                && cover_complete
                && self
                    .audio_files
                    .iter()
                    .filter(|f| selected_audio_ids.contains(&f.file_id))
                    .all(|f| {
                        stats.file_progress.get(f.file_id).copied().unwrap_or(0) >= f.size_bytes
                    });

            if stats.finished
                || all_selected_complete
                || (total_bytes > 0
                    && downloaded_bytes >= total_bytes
                    && stats.file_progress.is_empty())
            {
                let _ = self.session.pause(&handle).await;
                crate::log_info!(
                    LogCategory::Torrent,
                    "TORRENT",
                    "completed download ({downloaded_bytes}/{total_bytes} bytes, all_selected_complete={all_selected_complete})"
                );
                break;
            }

            if let Some(ref mut rx) = cancel_rx {
                tokio::select! {
                    _ = tick.tick() => {}
                    _ = rx.changed() => {
                        if *rx.borrow() {
                            let _ = self.session.pause(&handle).await;
                            let _ = self.session.delete(torrent_id.into(), true).await;
                            return Err(CoreError::Download("cancelled".to_owned()));
                        }
                    }
                }
            } else {
                tick.tick().await;
            }
        }

        // Resolve strictly the selected audio files directly from torrent metadata —
        // never recursively scan `work_dir`, which may contain unselected sparse boundary files.
        let metadata_paths: Vec<PathBuf> = handle
            .with_metadata(|meta| {
                selected_audio_ids
                    .iter()
                    .filter_map(|&fid| meta.file_infos.get(fid))
                    .map(|info| self.work_dir.join(&info.relative_filename))
                    .filter(|p| is_non_empty_file(p))
                    .collect()
            })
            .unwrap_or_default();

        let _ = tokio::time::timeout(
            Duration::from_secs(1),
            self.session.delete(torrent_id.into(), false),
        )
        .await;

        let downloaded = if !metadata_paths.is_empty() {
            metadata_paths
        } else {
            resolve_selected_audio_paths(&self.work_dir, &self.audio_files, &selected_audio_ids)
        };
        crate::log_info!(
            LogCategory::Torrent,
            "TORRENT",
            "resolved {} selected audio file(s) for post-processing",
            downloaded.len()
        );
        Ok(downloaded)
    }

    pub fn work_dir(&self) -> &Path {
        &self.work_dir
    }

    /// Stops the BitTorrent session and optionally deletes temporary files.
    pub async fn shutdown(self, delete_files: bool) {
        let _ = tokio::time::timeout(Duration::from_secs(2), self.session.stop()).await;
        crate::log_info!(
            LogCategory::Torrent,
            "TORRENT",
            "session.stop() completed (delete_files={delete_files})"
        );
        if delete_files {
            let _ = tokio::fs::remove_dir_all(&self.work_dir).await;
        }
    }
}

fn extract_audio_and_cover_from_list_only(
    resp: &librqbit::ListOnlyResponse,
) -> (Vec<TorrentAudioFile>, Option<usize>, Option<u64>) {
    let mut audio_files = Vec::new();
    let mut cover_file_id: Option<usize> = None;
    let mut cover_size_bytes: Option<u64> = None;

    for (file_id, details) in resp.info.iter_file_details().enumerate() {
        let rel_path = details.filename.to_pathbuf();
        let name = rel_path.to_string_lossy().into_owned();
        if is_supported_audio_path(&rel_path) {
            let ext = rel_path.extension().and_then(|e| e.to_str()).unwrap_or("");
            audio_files.push(TorrentAudioFile {
                file_id,
                name,
                size_bytes: details.len,
                format: AudioFormat::from_extension(ext),
            });
        } else if cover_file_id.is_none() && is_cover_image_path(&rel_path) {
            cover_file_id = Some(file_id);
            cover_size_bytes = Some(details.len);
        }
    }

    audio_files.sort_by(|a, b| {
        a.name
            .to_ascii_lowercase()
            .cmp(&b.name.to_ascii_lowercase())
    });
    (audio_files, cover_file_id, cover_size_bytes)
}

fn is_non_empty_file(path: &Path) -> bool {
    path.is_file()
        && std::fs::metadata(path)
            .map(|m| m.len() > 0)
            .unwrap_or(false)
}

/// Resolves strictly the selected torrent audio file paths inside `staging_dir`,
/// ignoring any unselected sparse boundary files created by BitTorrent piece overlap.
pub fn resolve_selected_audio_paths(
    staging_dir: &Path,
    audio_files: &[TorrentAudioFile],
    selected_audio_ids: &BTreeSet<usize>,
) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for file in audio_files {
        if !selected_audio_ids.contains(&file.file_id) {
            continue;
        }
        let full = staging_dir.join(&file.name);
        if is_non_empty_file(&full) {
            out.push(full);
        }
    }
    out
}

fn is_cover_image_path(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    if !COVER_EXTENSIONS.iter().any(|c| ext.eq_ignore_ascii_case(c)) {
        return false;
    }
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    stem.contains("cover")
        || stem.contains("folder")
        || stem.contains("front")
        || stem.contains("album")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enforces_zero_upload_no_listener_and_no_lsd_in_session_options() {
        let opts = build_vpn_safe_session_options();
        assert!(opts.disable_upload, "upload/seeding must be disabled");
        assert!(
            opts.listen.is_none(),
            "incoming TCP/uTP listener and UPnP must be disabled"
        );
        assert!(
            opts.disable_local_service_discovery,
            "LAN LSD announcements must be disabled"
        );
        assert!(!opts.fastresume, "fastresume must be disabled");
        assert!(opts.persistence.is_none(), "persistence must be disabled");
        assert!(
            opts.dht.is_some(),
            "outbound DHT should remain enabled for trackerless magnets"
        );
    }

    #[test]
    fn builds_atomic_download_add_options_with_only_files_and_preserved_trackers() {
        let staging = Path::new("/tmp/moemusic-test-staging");
        let magnet = "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567&tr=http%3A%2F%2Fbt4.t-ru.org%2Fann%3Fmagnet";
        let trackers = extract_magnet_trackers(magnet);
        assert_eq!(trackers[0], "http://bt4.t-ru.org/ann?magnet");
        assert!(trackers.len() >= 2, "fallback trackers should be appended");

        let selected = vec![2, 5, 8];
        let opts = build_download_add_options(selected.clone(), staging, Vec::new(), trackers);
        assert_eq!(opts.only_files, Some(selected));
        assert!(!opts.paused);
        assert!(!opts.list_only);
        assert!(opts.overwrite);
        assert_eq!(
            opts.output_folder.as_deref(),
            Some("/tmp/moemusic-test-staging")
        );
        assert!(
            opts.trackers
                .as_ref()
                .is_some_and(|t| t.iter().any(|u| u.contains("bt4.t-ru.org")))
        );
    }

    #[test]
    fn resolves_only_selected_audio_paths_ignoring_unselected_sparse_placeholders() {
        let staging =
            std::env::temp_dir().join(format!("moemusic-tor-sel-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&staging);

        let selected_rel = "Albums/2020 - Main/01 - Real.flac";
        let unselected_ep = "EP/2018 - Side/01 - BoundaryPlaceholder.flac";
        let unselected_single = "Singles/01 - SparseZero.mp3";

        let selected_path = staging.join(selected_rel);
        let ep_path = staging.join(unselected_ep);
        let single_path = staging.join(unselected_single);

        std::fs::create_dir_all(selected_path.parent().unwrap()).unwrap();
        std::fs::create_dir_all(ep_path.parent().unwrap()).unwrap();
        std::fs::create_dir_all(single_path.parent().unwrap()).unwrap();

        std::fs::write(&selected_path, b"fLaCvalid-audio-bytes").unwrap();
        // Simulate BitTorrent piece-boundary sparse/zero-filled placeholders on unselected files.
        std::fs::write(&ep_path, vec![0u8; 4096]).unwrap();
        std::fs::write(&single_path, vec![0u8; 1024]).unwrap();

        let audio_files = vec![
            TorrentAudioFile {
                file_id: 0,
                name: selected_rel.to_owned(),
                size_bytes: 21,
                format: AudioFormat::Flac,
            },
            TorrentAudioFile {
                file_id: 1,
                name: unselected_ep.to_owned(),
                size_bytes: 4096,
                format: AudioFormat::Flac,
            },
            TorrentAudioFile {
                file_id: 2,
                name: unselected_single.to_owned(),
                size_bytes: 1024,
                format: AudioFormat::Mp3,
            },
        ];

        let mut selected_ids = BTreeSet::new();
        selected_ids.insert(0);

        let resolved = resolve_selected_audio_paths(&staging, &audio_files, &selected_ids);
        assert_eq!(resolved, vec![selected_path]);

        let _ = std::fs::remove_dir_all(&staging);
    }
}
