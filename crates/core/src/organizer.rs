use std::path::{Path, PathBuf};

use crate::config::FeatPolicy;
use crate::error::{CoreError, Result};
use crate::logging::{LogCategory, truncate_utf8};
use crate::models::TrackMeta;
use crate::queue::collect_audio_paths;
use crate::tags::{clean_track_tags, read_track_metadata, resolve_artist_folder};

const MAX_COMPONENT_CHARS: usize = 120;

/// Controls whether organizing moves files or copies them into the library.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OrganizeMode {
    #[default]
    Move,
    Copy,
}

/// Preview entry describing one planned file placement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrganizePlanItem {
    pub source: PathBuf,
    pub target: PathBuf,
    pub artist_folder: String,
    pub album_folder: String,
    pub would_clean_tags: bool,
}

/// Result of organizing a single audio file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrganizeOutcome {
    pub source: PathBuf,
    pub target: PathBuf,
    pub moved_or_copied: bool,
    pub cleaned_tags: bool,
    pub sidecar_lrc_moved: bool,
    pub skipped_same_path: bool,
}

/// Aggregate result of `organize_directory`.
#[derive(Debug, Clone, Default)]
pub struct OrganizeSummary {
    pub planned: Vec<OrganizePlanItem>,
    pub total_scanned: usize,
    pub moved_or_copied: usize,
    pub skipped: usize,
    pub tags_cleaned: usize,
    pub errors: Vec<String>,
    pub dry_run: bool,
}

/// Sanitizes a single path component for safe cross-platform filesystem usage.
///
/// Replaces illegal characters (`/ \ : * ? " < > |`), strips control chars, prevents
/// `.` / `..` traversal, trims whitespace and trailing dots, and caps excessive length
/// on UTF-8 char boundaries.
pub fn sanitize_path_component(raw: &str, fallback: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if ch.is_control() {
            continue;
        }
        let illegal = matches!(ch, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|');
        if illegal {
            out.push('_');
        } else {
            out.push(ch);
        }
    }

    let collapsed: String = out.split_whitespace().collect::<Vec<_>>().join(" ");
    let trimmed = collapsed.trim().trim_matches('.');
    let capped = truncate_utf8(trimmed, MAX_COMPONENT_CHARS)
        .trim()
        .trim_end_matches('.');

    if capped.is_empty() || capped == "." || capped == ".." {
        fallback.to_owned()
    } else {
        capped.to_owned()
    }
}

/// Computes the canonical `<library_dir>/<ArtistFolder>/<AlbumFolder>/<TrackFilename>.<ext>` path.
pub fn compute_target_path(
    library_dir: &Path,
    meta: &TrackMeta,
    policy: FeatPolicy,
    extension: &str,
) -> PathBuf {
    let raw_artist = resolve_artist_folder(meta, policy);
    let artist_folder = sanitize_path_component(&raw_artist, "Unknown Artist");
    let album_folder = meta
        .album
        .as_deref()
        .map(|a| sanitize_path_component(a, "Singles"))
        .unwrap_or_else(|| "Singles".to_owned());

    let clean_title = sanitize_path_component(&meta.title, "Untitled");
    let track_stem = match (meta.disc_number, meta.track_number) {
        (Some(disc), Some(track)) if disc > 1 && track > 0 => {
            format!("{disc}-{track:02} - {clean_title}")
        }
        (_, Some(track)) if track > 0 => format!("{track:02} - {clean_title}"),
        _ => clean_title,
    };

    let clean_ext = extension
        .trim()
        .trim_start_matches('.')
        .to_ascii_lowercase();
    let filename = if clean_ext.is_empty() {
        track_stem
    } else {
        format!("{track_stem}.{clean_ext}")
    };

    library_dir
        .join(artist_folder)
        .join(album_folder)
        .join(filename)
}

/// Imports and/or organizes a single audio file into `<library_dir>/<Artist>/<Album>/<Track>`.
pub fn import_and_organize_file(
    source: &Path,
    library_dir: &Path,
    policy: FeatPolicy,
    clean_tags: bool,
    mode: OrganizeMode,
    dry_run: bool,
) -> Result<OrganizeOutcome> {
    let meta = read_track_metadata(source)?;
    let ext = source.extension().and_then(|e| e.to_str()).unwrap_or("");
    let desired_target = compute_target_path(library_dir, &meta, policy, ext);

    let same_file = paths_refer_to_same_file(source, &desired_target);
    let final_target = if same_file {
        source.to_path_buf()
    } else {
        resolve_collision(&desired_target, source)
    };

    let mut cleaned_tags = false;
    if clean_tags {
        match clean_track_tags(source, dry_run) {
            Ok(report) => cleaned_tags = report.modified,
            Err(err) => {
                crate::log_warn!(
                    LogCategory::Library,
                    "ORGANIZE",
                    "tag clean skipped for {}: {err}",
                    source.display()
                );
            }
        }
    }

    if same_file {
        return Ok(OrganizeOutcome {
            source: source.to_path_buf(),
            target: final_target,
            moved_or_copied: false,
            cleaned_tags,
            sidecar_lrc_moved: false,
            skipped_same_path: true,
        });
    }

    if dry_run {
        return Ok(OrganizeOutcome {
            source: source.to_path_buf(),
            target: final_target,
            moved_or_copied: true,
            cleaned_tags,
            sidecar_lrc_moved: source.with_extension("lrc").is_file(),
            skipped_same_path: false,
        });
    }

    if let Some(parent) = final_target.parent() {
        std::fs::create_dir_all(parent).map_err(CoreError::Io)?;
    }

    transfer_file(source, &final_target, mode)?;

    // Also transfer sidecar `.lrc` lyrics file if present.
    let src_lrc = source.with_extension("lrc");
    let mut sidecar_lrc_moved = false;
    if src_lrc.is_file() {
        let dst_lrc = final_target.with_extension("lrc");
        if !paths_refer_to_same_file(&src_lrc, &dst_lrc)
            && transfer_file(&src_lrc, &dst_lrc, mode).is_ok()
        {
            sidecar_lrc_moved = true;
        }
    }

    if mode == OrganizeMode::Move
        && let Some(src_parent) = source.parent()
    {
        prune_empty_parents(src_parent, library_dir);
    }

    Ok(OrganizeOutcome {
        source: source.to_path_buf(),
        target: final_target,
        moved_or_copied: true,
        cleaned_tags,
        sidecar_lrc_moved,
        skipped_same_path: false,
    })
}

/// Organizes all supported audio files found under `source_dir` into `library_dir`.
pub fn organize_directory(
    source_dir: &Path,
    library_dir: &Path,
    policy: FeatPolicy,
    clean_tags: bool,
    mode: OrganizeMode,
    dry_run: bool,
) -> Result<OrganizeSummary> {
    let audio_files = collect_audio_paths(&[source_dir.to_path_buf()]);
    let mut summary = OrganizeSummary {
        total_scanned: audio_files.len(),
        dry_run,
        ..Default::default()
    };

    for src in audio_files {
        let meta = match read_track_metadata(&src) {
            Ok(m) => m,
            Err(err) => {
                summary.errors.push(format!("{}: {err}", src.display()));
                continue;
            }
        };

        let artist_folder =
            sanitize_path_component(&resolve_artist_folder(&meta, policy), "Unknown Artist");
        let album_folder = meta
            .album
            .as_deref()
            .map(|a| sanitize_path_component(a, "Singles"))
            .unwrap_or_else(|| "Singles".to_owned());

        match import_and_organize_file(&src, library_dir, policy, clean_tags, mode, dry_run) {
            Ok(outcome) => {
                if outcome.cleaned_tags {
                    summary.tags_cleaned += 1;
                }
                if outcome.skipped_same_path {
                    summary.skipped += 1;
                } else {
                    summary.moved_or_copied += 1;
                    summary.planned.push(OrganizePlanItem {
                        source: outcome.source,
                        target: outcome.target,
                        artist_folder,
                        album_folder,
                        would_clean_tags: outcome.cleaned_tags,
                    });
                }
            }
            Err(err) => {
                summary.errors.push(format!("{}: {err}", src.display()));
            }
        }
    }

    crate::log_info!(
        LogCategory::Library,
        "ORGANIZE",
        "dir={} dry_run={} scanned={} moved={} skipped={} cleaned={} errors={}",
        source_dir.display(),
        dry_run,
        summary.total_scanned,
        summary.moved_or_copied,
        summary.skipped,
        summary.tags_cleaned,
        summary.errors.len()
    );

    Ok(summary)
}

fn transfer_file(src: &Path, dst: &Path, mode: OrganizeMode) -> Result<()> {
    match mode {
        OrganizeMode::Copy => {
            std::fs::copy(src, dst).map_err(CoreError::Io)?;
            Ok(())
        }
        OrganizeMode::Move => match std::fs::rename(src, dst) {
            Ok(()) => Ok(()),
            Err(_) => {
                // Cross-filesystem move fallback: copy then remove original.
                std::fs::copy(src, dst).map_err(CoreError::Io)?;
                std::fs::remove_file(src).map_err(CoreError::Io)?;
                Ok(())
            }
        },
    }
}

fn resolve_collision(desired: &Path, source: &Path) -> PathBuf {
    if !desired.exists() || paths_refer_to_same_file(desired, source) {
        return desired.to_path_buf();
    }

    let parent = desired.parent().unwrap_or_else(|| Path::new("."));
    let stem = desired
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("track");
    let ext = desired.extension().and_then(|e| e.to_str()).unwrap_or("");

    for n in 2..=9999 {
        let candidate_name = if ext.is_empty() {
            format!("{stem} ({n})")
        } else {
            format!("{stem} ({n}).{ext}")
        };
        let candidate = parent.join(candidate_name);
        if !candidate.exists() || paths_refer_to_same_file(&candidate, source) {
            return candidate;
        }
    }

    desired.to_path_buf()
}

fn paths_refer_to_same_file(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => false,
    }
}

fn prune_empty_parents(start_dir: &Path, root_guard: &Path) {
    let Ok(canon_root) = std::fs::canonicalize(root_guard) else {
        return;
    };
    let mut current = start_dir.to_path_buf();
    while let Ok(canon_cur) = std::fs::canonicalize(&current) {
        if canon_cur == canon_root || !canon_cur.starts_with(&canon_root) {
            break;
        }
        let is_empty = std::fs::read_dir(&current)
            .map(|mut it| it.next().is_none())
            .unwrap_or(false);
        if !is_empty {
            break;
        }
        if std::fs::remove_dir(&current).is_err() {
            break;
        }
        let Some(parent) = current.parent() else {
            break;
        };
        current = parent.to_path_buf();
    }
}

#[cfg(test)]
mod tests {
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::*;
    use crate::models::{AudioFormat, SourceKind, TrackId};

    fn temp_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        std::env::temp_dir().join(format!("moemusic-org-{tag}-{}-{nanos}", std::process::id()))
    }

    /// Writes a minimal valid 1-frame PCM WAV file (48 bytes) for end-to-end organizer tests.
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
        wav.extend_from_slice(&(1u16).to_le_bytes()); // PCM
        wav.extend_from_slice(&(2u16).to_le_bytes()); // stereo
        wav.extend_from_slice(&(44_100u32).to_le_bytes());
        wav.extend_from_slice(&(176_400u32).to_le_bytes());
        wav.extend_from_slice(&(4u16).to_le_bytes());
        wav.extend_from_slice(&(16u16).to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&(4u32).to_le_bytes());
        wav.extend_from_slice(&[0u8; 4]);
        std::fs::write(path, wav).unwrap();
    }

    #[test]
    fn sanitizes_path_components_and_computes_target_paths() {
        assert_eq!(
            sanitize_path_component("AC/DC: Live?", "Unknown"),
            "AC_DC_ Live_"
        );
        assert_eq!(sanitize_path_component("...", "Fallback"), "Fallback");

        let meta = TrackMeta {
            id: TrackId::new("1"),
            title: "Haiiro to Ao".to_owned(),
            artist: "Kenshi Yonezu feat. Suda Masaki".to_owned(),
            album_artist: None,
            album: Some("BOOTLEG".to_owned()),
            track_number: Some(4),
            disc_number: Some(2),
            year: Some(2017),
            duration_secs: Some(230.0),
            format: AudioFormat::Flac,
            bitrate_kbps: Some(900),
            sample_rate_hz: Some(44_100),
            path_or_uri: "/tmp/in.flac".to_owned(),
            source: SourceKind::Local,
            has_cover: false,
            has_lyrics: false,
        };

        let lib = Path::new("/music");
        let primary = compute_target_path(lib, &meta, FeatPolicy::PrimaryArtist, "flac");
        assert_eq!(
            primary,
            PathBuf::from("/music/Kenshi Yonezu/BOOTLEG/2-04 - Haiiro to Ao.flac")
        );

        let separate = compute_target_path(lib, &meta, FeatPolicy::SeparateFeat, "flac");
        assert_eq!(
            separate,
            PathBuf::from(
                "/music/Kenshi Yonezu feat. Suda Masaki/BOOTLEG/2-04 - Haiiro to Ao.flac"
            )
        );
    }

    #[test]
    fn organizes_directory_with_dry_run_sidecar_lrc_and_collision_handling() {
        let root = temp_dir("e2e");
        let incoming = root.join("incoming");
        let library = root.join("library");
        std::fs::create_dir_all(&incoming).unwrap();
        std::fs::create_dir_all(&library).unwrap();

        let src_a = incoming.join("01. Nujabes feat. Shing02 - Luv(sic).wav");
        write_minimal_wav(&src_a);
        std::fs::write(src_a.with_extension("lrc"), "[00:01.00]Lyrics line").unwrap();

        // Dry run must NOT touch files.
        let dry = organize_directory(
            &incoming,
            &library,
            FeatPolicy::PrimaryArtist,
            false,
            OrganizeMode::Move,
            true,
        )
        .unwrap();
        assert_eq!(dry.moved_or_copied, 1);
        assert!(src_a.exists());

        // Real run with SeparateFeat moves both audio and sidecar .lrc.
        let real = organize_directory(
            &incoming,
            &library,
            FeatPolicy::SeparateFeat,
            false,
            OrganizeMode::Move,
            false,
        )
        .unwrap();
        assert_eq!(real.moved_or_copied, 1);
        assert!(!src_a.exists());
        let expected_target = library
            .join("Nujabes feat. Shing02")
            .join("incoming")
            .join("01 - Luv(sic).wav");
        assert!(expected_target.is_file());
        assert!(expected_target.with_extension("lrc").is_file());

        // Collision avoidance when importing a second file with the same metadata.
        let src_dup = incoming.join("01. Nujabes feat. Shing02 - Luv(sic).wav");
        write_minimal_wav(&src_dup);
        let dup_outcome = import_and_organize_file(
            &src_dup,
            &library,
            FeatPolicy::SeparateFeat,
            false,
            OrganizeMode::Copy,
            false,
        )
        .unwrap();
        assert!(dup_outcome.target.to_string_lossy().contains("(2).wav"));
        assert!(dup_outcome.target.is_file());

        let _ = std::fs::remove_dir_all(&root);
    }
}
