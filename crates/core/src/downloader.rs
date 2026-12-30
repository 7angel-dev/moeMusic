use std::path::{Path, PathBuf};

use lofty::config::WriteOptions;
use lofty::file::{AudioFile, TaggedFileExt};
use lofty::picture::{MimeType, Picture, PictureType};
use lofty::probe::Probe;
use lofty::tag::{Accessor, Tag};
use serde::{Deserialize, Serialize};

use crate::config::FeatPolicy;
use crate::cover_art::normalize_cover_to_square_jpeg;
use crate::error::Result;
use crate::http::HttpClient;
use crate::logging::LogCategory;
use crate::lyrics::{LyricsResolver, save_sidecar_lrc};
use crate::models::SourceKind;
use crate::organizer::{OrganizeMode, import_and_organize_file};
use crate::sources::YtDlpMetadataHint;
use crate::tags::{clean_track_tags, read_track_metadata};

/// Lifecycle state of a download job.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DownloadJobStatus {
    Queued,
    Downloading,
    PostProcessing,
    Completed,
    Failed(String),
    Cancelled,
}

impl DownloadJobStatus {
    pub fn is_active(&self) -> bool {
        matches!(
            self,
            Self::Queued | Self::Downloading | Self::PostProcessing
        )
    }
}

/// Real-time transfer metrics for an active download job.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct DownloadProgress {
    pub downloaded_bytes: u64,
    pub total_bytes: u64,
    pub speed_bps: u64,
    pub peers: usize,
    pub percent: f32,
}

/// Serializable snapshot of a download job for CLI/GUI display.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DownloadJobSnapshot {
    pub id: u64,
    pub title: String,
    pub source_kind: SourceKind,
    pub status: DownloadJobStatus,
    pub progress: DownloadProgress,
    pub imported_paths: Vec<PathBuf>,
}

/// Options governing the automatic post-download pipeline.
#[derive(Debug, Clone)]
pub struct PostDownloadOptions {
    pub library_dir: PathBuf,
    pub feat_policy: FeatPolicy,
    pub clean_tags: bool,
    pub auto_fetch_lyrics: bool,
    pub metadata_hint: Option<YtDlpMetadataHint>,
}

/// Executes the unified post-download pipeline for all audio files in `staging_dir`:
/// 1. Metadata & cover injection (pure Rust `lofty`)
/// 2. Tag cleaning (optional)
/// 3. `Artist/Album/Track` organization with `feat_policy`
/// 4. Auto-lyrics sidecar `.lrc` fetch (optional)
/// 5. Temporary staging directory cleanup
pub async fn finalize_downloaded_files(
    staging_dir: &Path,
    audio_files: &[PathBuf],
    http: &HttpClient,
    opts: &PostDownloadOptions,
) -> Result<Vec<PathBuf>> {
    // 1. Resolve cover art bytes (either from remote thumbnail_url or local staging folder).
    let cover_bytes = resolve_staging_cover(staging_dir, opts.metadata_hint.as_ref(), http).await;

    let mut imported_paths = Vec::with_capacity(audio_files.len());
    let hint = opts.metadata_hint.clone();
    let library_dir = opts.library_dir.clone();
    let feat_policy = opts.feat_policy;
    let clean_tags = opts.clean_tags;

    for audio_path in audio_files {
        if !audio_path.is_file() {
            continue;
        }

        // Inject metadata hints / cover art + clean tags + organize on blocking pool.
        let src = audio_path.clone();
        let lib = library_dir.clone();
        let hint_clone = hint.clone();
        let cover_clone = cover_bytes.clone();

        let org_res = tokio::task::spawn_blocking(move || {
            if hint_clone.is_some() || cover_clone.is_some() {
                inject_metadata_and_cover(&src, hint_clone.as_ref(), cover_clone.as_deref());
            }
            if clean_tags {
                let _ = clean_track_tags(&src, false);
            }
            import_and_organize_file(&src, &lib, feat_policy, false, OrganizeMode::Move, false)
        })
        .await;

        match org_res {
            Ok(Ok(outcome)) => {
                let final_path = outcome.target;
                crate::log_info!(
                    LogCategory::Download,
                    "POST",
                    "imported -> {}",
                    final_path.display()
                );

                // 4. Optional auto-lyrics fetch + sidecar `.lrc` save.
                if opts.auto_fetch_lyrics && !final_path.with_extension("lrc").is_file() {
                    let meta_path = final_path.clone();
                    if let Ok(Ok(meta)) =
                        tokio::task::spawn_blocking(move || read_track_metadata(&meta_path)).await
                    {
                        let resolver = LyricsResolver::new(http.clone());
                        let lyr = resolver.resolve_for_track(&meta, true).await;
                        if lyr.has_content() {
                            let lrc_target = final_path.clone();
                            let lyr_data = lyr.data;
                            let _ = tokio::task::spawn_blocking(move || {
                                save_sidecar_lrc(&lrc_target, &lyr_data)
                            })
                            .await;
                        }
                    }
                }

                imported_paths.push(final_path);
            }
            Ok(Err(err)) => {
                crate::log_warn!(
                    LogCategory::Download,
                    "POST",
                    "failed to organize {}: {err}",
                    audio_path.display()
                );
            }
            Err(err) => {
                crate::log_warn!(
                    LogCategory::Download,
                    "POST",
                    "post-process task panicked: {err}"
                );
            }
        }
    }

    // 5. Remove temporary staging directory.
    if staging_dir.exists() {
        let _ = tokio::fs::remove_dir_all(staging_dir).await;
    }

    Ok(imported_paths)
}

async fn resolve_staging_cover(
    staging_dir: &Path,
    hint: Option<&YtDlpMetadataHint>,
    http: &HttpClient,
) -> Option<Vec<u8>> {
    if let Some(url) = hint
        .and_then(|h| h.thumbnail_url.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        match http.get(url).send().await {
            Ok(resp) if resp.status().is_success() => match resp.bytes().await {
                Ok(bytes) if !bytes.is_empty() => return Some(bytes.to_vec()),
                Ok(_) => {
                    crate::log_warn!(
                        LogCategory::Download,
                        "COVER",
                        "thumbnail response was empty for {url}"
                    );
                }
                Err(err) => {
                    crate::log_warn!(
                        LogCategory::Download,
                        "COVER",
                        "failed reading thumbnail bytes from {url}: {err}"
                    );
                }
            },
            Ok(resp) => {
                crate::log_warn!(
                    LogCategory::Download,
                    "COVER",
                    "thumbnail fetch returned HTTP {} for {url}",
                    resp.status().as_u16()
                );
            }
            Err(err) => {
                crate::log_warn!(
                    LogCategory::Download,
                    "COVER",
                    "thumbnail fetch failed for {url}: {err}"
                );
            }
        }
    }

    let dir = staging_dir.to_path_buf();
    tokio::task::spawn_blocking(move || find_cover_in_tree(&dir))
        .await
        .ok()
        .flatten()
}

fn find_cover_in_tree(dir: &Path) -> Option<Vec<u8>> {
    let entries = std::fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_dir() {
            if let Some(found) = find_cover_in_tree(&p) {
                return Some(found);
            }
        } else if p.is_file() {
            let name = p
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            let is_img =
                name.ends_with(".jpg") || name.ends_with(".jpeg") || name.ends_with(".png");
            let is_cover_name = name.contains("cover")
                || name.contains("folder")
                || name.contains("front")
                || name.contains("album");
            if is_img
                && is_cover_name
                && let Ok(bytes) = std::fs::read(&p)
                && !bytes.is_empty()
            {
                return Some(bytes);
            }
        }
    }
    None
}

fn inject_metadata_and_cover(
    path: &Path,
    hint: Option<&YtDlpMetadataHint>,
    cover_bytes: Option<&[u8]>,
) {
    let Ok(probe) = Probe::open(path) else {
        return;
    };
    let Ok(guessed) = probe.guess_file_type() else {
        return;
    };
    let Ok(mut tagged_file) = guessed.read() else {
        return;
    };

    let tag_type = tagged_file.primary_tag_type();
    if tagged_file.primary_tag().is_none() {
        tagged_file.insert_tag(Tag::new(tag_type));
    }
    let Some(tag) = tagged_file.primary_tag_mut() else {
        return;
    };

    let mut changed = false;

    if let Some(h) = hint {
        let has_title = tag.title().is_some_and(|t| !t.trim().is_empty());
        if !has_title
            && let Some(ref title) = h.title
            && !title.trim().is_empty()
        {
            tag.set_title(title.trim().to_owned());
            changed = true;
        }
        let has_artist = tag.artist().is_some_and(|a| !a.trim().is_empty());
        if !has_artist
            && let Some(ref artist) = h.artist
            && !artist.trim().is_empty()
        {
            tag.set_artist(artist.trim().to_owned());
            changed = true;
        }
        let has_album = tag.album().is_some_and(|a| !a.trim().is_empty());
        if !has_album
            && let Some(ref album) = h.album
            && !album.trim().is_empty()
        {
            tag.set_album(album.trim().to_owned());
            changed = true;
        }
        if tag.year().is_none()
            && let Some(year) = h.year
            && year > 0
        {
            tag.set_year(year);
            changed = true;
        }
    }

    if let Some(bytes) = cover_bytes
        && !bytes.is_empty()
    {
        match normalize_cover_to_square_jpeg(bytes) {
            Ok(jpeg_bytes) => {
                tag.remove_picture_type(PictureType::CoverFront);
                let pic = Picture::new_unchecked(
                    PictureType::CoverFront,
                    Some(MimeType::Jpeg),
                    None,
                    jpeg_bytes,
                );
                tag.push_picture(pic);
                changed = true;
            }
            Err(err) => {
                crate::log_warn!(
                    LogCategory::Download,
                    "COVER",
                    "failed to normalize cover to square JPEG for {}: {err}",
                    path.display()
                );
            }
        }
    }

    if changed && let Err(err) = tagged_file.save_to_path(path, WriteOptions::default()) {
        crate::log_warn!(
            LogCategory::Download,
            "TAGS",
            "failed to inject tags/cover for {}: {err}",
            path.display()
        );
    }
}

#[cfg(test)]
mod tests {
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::*;
    use crate::http::build_http_client;

    fn temp_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        std::env::temp_dir().join(format!("moemusic-dl-{tag}-{}-{nanos}", std::process::id()))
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
        wav.extend_from_slice(&(4u32).to_le_bytes());
        wav.extend_from_slice(&[0u8; 4]);
        std::fs::write(path, wav).unwrap();
    }

    #[tokio::test]
    async fn finalizes_staged_audio_into_organized_library_and_cleans_staging() {
        let root = temp_dir("post");
        let staging = root.join("staging");
        let library = root.join("library");
        std::fs::create_dir_all(&staging).unwrap();
        std::fs::create_dir_all(&library).unwrap();

        let staged_file = staging.join("02. Aimer feat. Taka - Insane Dream.wav");
        write_minimal_wav(&staged_file);

        let http = build_http_client(None).unwrap();
        let opts = PostDownloadOptions {
            library_dir: library.clone(),
            feat_policy: FeatPolicy::PrimaryArtist,
            clean_tags: false,
            auto_fetch_lyrics: false,
            metadata_hint: None,
        };

        let imported = finalize_downloaded_files(&staging, &[staged_file], &http, &opts)
            .await
            .unwrap();
        assert_eq!(imported.len(), 1);
        assert!(imported[0].is_file());
        assert!(imported[0].starts_with(library.join("Aimer")));
        assert!(!staging.exists(), "staging directory must be cleaned up");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn does_not_leak_staging_pid_folder_name_into_album() {
        let root = temp_dir("pid-leak");
        let staging = root.join("staging").join("pid-12345-job-9");
        let library = root.join("library");
        std::fs::create_dir_all(&staging).unwrap();
        std::fs::create_dir_all(&library).unwrap();

        let staged_file = staging.join("madk1d - song.wav");
        write_minimal_wav(&staged_file);

        let http = build_http_client(None).unwrap();
        let opts = PostDownloadOptions {
            library_dir: library.clone(),
            feat_policy: FeatPolicy::PrimaryArtist,
            clean_tags: false,
            auto_fetch_lyrics: false,
            metadata_hint: None,
        };

        let imported = finalize_downloaded_files(&staging, &[staged_file], &http, &opts)
            .await
            .unwrap();
        assert_eq!(imported.len(), 1);
        let final_path = &imported[0];
        assert!(
            final_path.starts_with(library.join("madk1d").join("Singles")),
            "expected <library>/madk1d/Singles/..., got {}",
            final_path.display()
        );
        assert!(
            !final_path.to_string_lossy().contains("pid-12345-job-9"),
            "staging pid folder must never leak into album path"
        );

        let _ = std::fs::remove_dir_all(&root);
    }
}
