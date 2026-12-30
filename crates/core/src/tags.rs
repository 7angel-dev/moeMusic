use std::path::{Path, PathBuf};

use lofty::config::WriteOptions;
use lofty::file::{AudioFile, FileType, TaggedFileExt};
use lofty::picture::{MimeType, Picture, PictureType};
use lofty::probe::Probe;
use lofty::tag::{Accessor, ItemKey, Tag, TagExt};

use crate::audio::decoder::{SymphoniaDecoder, parse_filename_fallback};
use crate::config::FeatPolicy;
use crate::error::{CoreError, Result};
use crate::logging::LogCategory;
use crate::models::{AudioFormat, SourceKind, TrackId, TrackMeta};

/// Parsed primary and featured artist credits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FeaturedArtists {
    pub primary_artist: String,
    pub featured_artists: Vec<String>,
}

/// User-editable tag & cover payload for the mini tag editor.
#[derive(Debug, Clone, Default)]
pub struct TrackTagEdit {
    pub title: String,
    pub artist: String,
    pub album_artist: String,
    pub album: String,
    pub track_number: Option<u32>,
    pub disc_number: Option<u32>,
    pub year: Option<u32>,
    pub genre: String,
    pub new_cover_bytes: Option<Vec<u8>>,
    pub remove_cover: bool,
}

/// Applies user tag and cover edits to an audio file via `lofty`, strictly preserving
/// embedded lyrics and untouched pictures, and returns refreshed `TrackMeta`.
pub fn apply_track_tag_edit(path: &Path, edit: &TrackTagEdit) -> Result<TrackMeta> {
    let mut tagged_file = open_lofty_file(path).map_err(|err| {
        CoreError::Audio(format!(
            "cannot open {} for tag edit: {err}",
            path.display()
        ))
    })?;

    if tagged_file.primary_tag_mut().is_none() {
        let tag_type = tagged_file.primary_tag_type();
        tagged_file.insert_tag(Tag::new(tag_type));
    }

    let Some(tag) = tagged_file.primary_tag_mut() else {
        return Err(CoreError::Audio(format!(
            "container {} does not support writable tags",
            path.display()
        )));
    };

    // Preserve existing embedded lyrics explicitly.
    let preserved_lyrics = tag.get_string(&ItemKey::Lyrics).map(str::to_owned);

    let title = edit.title.trim();
    if title.is_empty() {
        tag.remove_title();
    } else {
        tag.set_title(title.to_owned());
    }

    let artist = edit.artist.trim();
    if artist.is_empty() {
        tag.remove_artist();
    } else {
        tag.set_artist(artist.to_owned());
    }

    let album_artist = edit.album_artist.trim();
    if album_artist.is_empty() {
        tag.remove_key(&ItemKey::AlbumArtist);
    } else {
        tag.insert_text(ItemKey::AlbumArtist, album_artist.to_owned());
    }

    let album = edit.album.trim();
    if album.is_empty() {
        tag.remove_album();
    } else {
        tag.set_album(album.to_owned());
    }

    match edit.track_number.filter(|&n| n > 0) {
        Some(n) => tag.set_track(n),
        None => tag.remove_track(),
    }

    match edit.disc_number.filter(|&n| n > 0) {
        Some(n) => tag.set_disk(n),
        None => tag.remove_disk(),
    }

    match edit.year.filter(|&y| y > 0) {
        Some(y) => tag.set_year(y),
        None => tag.remove_year(),
    }

    let genre = edit.genre.trim();
    if genre.is_empty() {
        tag.remove_genre();
    } else {
        tag.set_genre(genre.to_owned());
    }

    if let Some(lyrics) = preserved_lyrics
        && !lyrics.trim().is_empty()
    {
        tag.insert_text(ItemKey::Lyrics, lyrics);
    }

    if edit.remove_cover {
        tag.remove_picture_type(PictureType::CoverFront);
        if !tag.pictures().is_empty() {
            let count = tag.pictures().len();
            for i in (0..count).rev() {
                tag.remove_picture(i);
            }
        }
    } else if let Some(ref raw_bytes) = edit.new_cover_bytes {
        let jpeg = crate::cover_art::normalize_cover_to_square_jpeg(raw_bytes)?;
        tag.remove_picture_type(PictureType::CoverFront);
        tag.push_picture(Picture::new_unchecked(
            PictureType::CoverFront,
            Some(MimeType::Jpeg),
            None,
            jpeg,
        ));
    }

    tagged_file
        .save_to_path(path, WriteOptions::default())
        .map_err(|err| {
            CoreError::Audio(format!(
                "failed to save edited tags to {}: {err}",
                path.display()
            ))
        })?;

    crate::log_info!(
        LogCategory::Library,
        "TAGS",
        "saved edited tags for {}",
        path.display()
    );

    read_track_metadata(path)
}

/// Summary of a tag cleaning operation on a single audio file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TagCleanReport {
    pub path: PathBuf,
    pub removed_items: usize,
    pub updated_fields: Vec<String>,
    pub modified: bool,
}

fn open_lofty_file(
    path: &Path,
) -> std::result::Result<lofty::file::TaggedFile, lofty::error::LoftyError> {
    let probe = Probe::open(path)?.guess_file_type()?;
    probe.read()
}

fn infer_fallback_album(path: &Path) -> Option<String> {
    if let Some(dirs) = crate::config::project_dirs()
        && path.starts_with(dirs.cache_dir())
    {
        return None;
    }

    let parent = path.parent()?;
    if parent.components().any(|c| {
        c.as_os_str()
            .to_str()
            .is_some_and(|s| s.eq_ignore_ascii_case("staging"))
    }) {
        return None;
    }

    let name = parent.file_name()?.to_str()?.trim();
    if name.is_empty() || is_non_album_dir_name(name) {
        return None;
    }
    Some(name.to_owned())
}

fn is_non_album_dir_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.starts_with("pid-")
        || lower.starts_with("moemusic-")
        || matches!(
            lower.as_str(),
            "staging" | "tmp" | "temp" | "downloads" | "desktop" | "music" | "moemusic" | "singles"
        )
}

/// Reads audio metadata using `lofty` with automatic fallback to `symphonia` and filename parsing.
pub fn read_track_metadata(path: &Path) -> Result<TrackMeta> {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Untitled");
    let (fallback_track_num, fallback_artist, fallback_title) = parse_filename_fallback(stem);
    let fallback_album = infer_fallback_album(path);

    let sidecar_lrc = path.with_extension("lrc").is_file();
    let path_str = path.to_string_lossy().into_owned();

    if let Ok(tagged_file) = open_lofty_file(path) {
        let props = tagged_file.properties();
        let bitrate_kbps = props.audio_bitrate().or_else(|| props.overall_bitrate());
        let duration_secs = {
            let secs = props.duration().as_secs_f64();
            if secs > 0.0 {
                Some(secs)
            } else {
                crate::audio::decoder::probe_packet_duration_secs(path).or_else(|| {
                    let br = bitrate_kbps?;
                    let file_size = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
                    let pic_bytes: u64 = tagged_file
                        .tags()
                        .iter()
                        .flat_map(|t| t.pictures())
                        .map(|p| p.data().len() as u64)
                        .sum();
                    crate::audio::decoder::estimate_duration_from_size_and_bitrate(
                        file_size, pic_bytes, br,
                    )
                })
            }
        };
        let sample_rate_hz = props.sample_rate();
        let format = format_from_lofty(tagged_file.file_type(), ext);

        let tag = tagged_file
            .primary_tag()
            .or_else(|| tagged_file.first_tag());

        let title = tag
            .and_then(|t| t.title())
            .map(|s| normalize_whitespace(&s))
            .filter(|s| !s.is_empty())
            .unwrap_or(fallback_title);

        let artist = tag
            .and_then(|t| t.artist())
            .map(|s| normalize_whitespace(&s))
            .filter(|s| !s.is_empty())
            .unwrap_or(fallback_artist);

        let album_artist = tag
            .and_then(|t| t.get_string(&ItemKey::AlbumArtist))
            .map(normalize_whitespace)
            .filter(|s| !s.is_empty());

        let album = tag
            .and_then(|t| t.album())
            .map(|s| normalize_whitespace(&s))
            .filter(|s| !s.is_empty())
            .or(fallback_album);

        let track_number = tag
            .and_then(|t| t.track())
            .filter(|&n| n > 0)
            .or(fallback_track_num);

        let disc_number = tag.and_then(|t| t.disk()).filter(|&n| n > 0);
        let year = tag.and_then(|t| t.year()).filter(|&y| y > 0);

        let has_cover = tag.is_some_and(|t| !t.pictures().is_empty());
        let has_embedded_lyrics = tag
            .and_then(|t| t.get_string(&ItemKey::Lyrics))
            .is_some_and(|s| !s.trim().is_empty());

        return Ok(TrackMeta {
            id: TrackId::new(path_str.clone()),
            title,
            artist,
            album_artist,
            album,
            track_number,
            disc_number,
            year,
            duration_secs,
            format,
            bitrate_kbps,
            sample_rate_hz,
            path_or_uri: path_str,
            source: SourceKind::Local,
            has_cover,
            has_lyrics: has_embedded_lyrics || sidecar_lrc,
        });
    }

    // Fallback to Symphonia technical probe + filename parsing.
    let decoder = SymphoniaDecoder::open(path)?;
    let info = decoder.info();

    Ok(TrackMeta {
        id: TrackId::new(path_str.clone()),
        title: fallback_title,
        artist: fallback_artist,
        album_artist: None,
        album: fallback_album,
        track_number: fallback_track_num,
        disc_number: None,
        year: None,
        duration_secs: info.duration_secs,
        format: info.format,
        bitrate_kbps: info.bitrate_kbps,
        sample_rate_hz: Some(info.sample_rate),
        path_or_uri: path_str,
        source: SourceKind::Local,
        has_cover: false,
        has_lyrics: sidecar_lrc,
    })
}

fn format_from_lofty(file_type: FileType, ext: &str) -> AudioFormat {
    let from_ext = AudioFormat::from_extension(ext);
    if from_ext != AudioFormat::Unknown {
        return from_ext;
    }
    match file_type {
        FileType::Flac => AudioFormat::Flac,
        FileType::Mpeg => AudioFormat::Mp3,
        FileType::Aac | FileType::Mp4 => AudioFormat::Aac,
        FileType::Opus | FileType::Vorbis | FileType::Speex => AudioFormat::Ogg,
        FileType::Wav => AudioFormat::Wav,
        _ => AudioFormat::Unknown,
    }
}

/// Parses primary and featured artists from `artist` and `title` strings.
///
/// Recognizes case-insensitive `feat.`, `feat `, `ft.`, `ft `, `featuring `,
/// as well as bracketed forms like `(feat. ...)` and `[ft. ...]`.
/// Normal band names without a feat marker (e.g. `Simon & Garfunkel`, `AC/DC`) remain intact.
pub fn parse_featured_artists(artist: &str, title: &str) -> FeaturedArtists {
    let (primary_raw, artist_feats) = split_feat_clause(artist);
    let (_, title_feats) = split_feat_clause(title);

    let primary_artist = normalize_whitespace(&primary_raw);
    let mut featured_artists = Vec::new();
    for candidate in artist_feats.into_iter().chain(title_feats) {
        let clean = normalize_whitespace(&candidate);
        if clean.is_empty() || clean.eq_ignore_ascii_case(&primary_artist) {
            continue;
        }
        if !featured_artists
            .iter()
            .any(|existing: &String| existing.eq_ignore_ascii_case(&clean))
        {
            featured_artists.push(clean);
        }
    }

    FeaturedArtists {
        primary_artist,
        featured_artists,
    }
}

/// Resolves the target artist folder name for a track according to `FeatPolicy`.
pub fn resolve_artist_folder(meta: &TrackMeta, policy: FeatPolicy) -> String {
    let artist_parsed = parse_featured_artists(&meta.artist, &meta.title);

    let (primary, mut featured) = if let Some(ref aa) = meta.album_artist {
        let aa_trimmed = normalize_whitespace(aa);
        if !aa_trimmed.is_empty() {
            let aa_parsed = parse_featured_artists(&aa_trimmed, "");
            let mut combined = aa_parsed.featured_artists;
            for f in artist_parsed.featured_artists {
                if !f.eq_ignore_ascii_case(&aa_parsed.primary_artist)
                    && !combined.iter().any(|e| e.eq_ignore_ascii_case(&f))
                {
                    combined.push(f);
                }
            }
            (aa_parsed.primary_artist, combined)
        } else {
            (artist_parsed.primary_artist, artist_parsed.featured_artists)
        }
    } else {
        (artist_parsed.primary_artist, artist_parsed.featured_artists)
    };

    let primary = if primary.is_empty() {
        "Unknown Artist".to_owned()
    } else {
        primary
    };

    match policy {
        FeatPolicy::PrimaryArtist => primary,
        FeatPolicy::SeparateFeat => {
            featured.retain(|f| !f.eq_ignore_ascii_case(&primary));
            if featured.is_empty() {
                primary
            } else {
                format!("{primary} feat. {}", featured.join(", "))
            }
        }
    }
}

/// Cleans clutter/promo tags from an audio file while preserving essential metadata,
/// embedded lyrics, and cover art pictures.
pub fn clean_track_tags(path: &Path, dry_run: bool) -> Result<TagCleanReport> {
    let mut tagged_file = open_lofty_file(path).map_err(|err| {
        CoreError::Audio(format!("failed to read tags for {}: {err}", path.display()))
    })?;

    let tag_opt = if tagged_file.primary_tag().is_some() {
        tagged_file.primary_tag_mut()
    } else {
        tagged_file.first_tag_mut()
    };
    let Some(tag) = tag_opt else {
        return Ok(TagCleanReport {
            path: path.to_path_buf(),
            removed_items: 0,
            updated_fields: Vec::new(),
            modified: false,
        });
    };

    let mut removed_items = 0usize;
    for item in tag.items() {
        if !is_allowed_tag_key(item.key()) {
            removed_items += 1;
        }
    }

    let orig_title = tag.title().map(|s| s.into_owned());
    let orig_artist = tag.artist().map(|s| s.into_owned());
    let orig_album_artist = tag.get_string(&ItemKey::AlbumArtist).map(ToOwned::to_owned);
    let orig_album = tag.album().map(|s| s.into_owned());
    let orig_genre = tag.genre().map(|s| s.into_owned());
    let orig_lyrics = tag.get_string(&ItemKey::Lyrics).map(ToOwned::to_owned);

    let track = tag.track().filter(|&n| n > 0);
    let track_total = tag.track_total().filter(|&n| n > 0);
    let disk = tag.disk().filter(|&n| n > 0);
    let disk_total = tag.disk_total().filter(|&n| n > 0);
    let year = tag.year().filter(|&y| y > 0);
    let pictures = tag.pictures().to_vec();

    let mut updated_fields = Vec::new();

    let clean_title = orig_title
        .as_deref()
        .map(clean_promo_text)
        .filter(|s| !s.is_empty());
    if clean_title != orig_title {
        updated_fields.push("title".to_owned());
    }

    let clean_artist = orig_artist
        .as_deref()
        .map(normalize_whitespace)
        .filter(|s| !s.is_empty());
    if clean_artist != orig_artist {
        updated_fields.push("artist".to_owned());
    }

    let clean_album_artist = orig_album_artist
        .as_deref()
        .map(normalize_whitespace)
        .filter(|s| !s.is_empty());
    if clean_album_artist != orig_album_artist {
        updated_fields.push("album_artist".to_owned());
    }

    let clean_album = orig_album
        .as_deref()
        .map(clean_promo_text)
        .filter(|s| !s.is_empty());
    if clean_album != orig_album {
        updated_fields.push("album".to_owned());
    }

    let clean_genre = orig_genre
        .as_deref()
        .map(normalize_whitespace)
        .filter(|s| !s.is_empty());
    if clean_genre != orig_genre {
        updated_fields.push("genre".to_owned());
    }

    let modified = removed_items > 0 || !updated_fields.is_empty();

    if modified && !dry_run {
        tag.clear();
        if let Some(v) = clean_title {
            tag.set_title(v);
        }
        if let Some(v) = clean_artist {
            tag.set_artist(v);
        }
        if let Some(v) = clean_album_artist {
            tag.insert_text(ItemKey::AlbumArtist, v);
        }
        if let Some(v) = clean_album {
            tag.set_album(v);
        }
        if let Some(v) = track {
            tag.set_track(v);
        }
        if let Some(v) = track_total {
            tag.set_track_total(v);
        }
        if let Some(v) = disk {
            tag.set_disk(v);
        }
        if let Some(v) = disk_total {
            tag.set_disk_total(v);
        }
        if let Some(v) = year {
            tag.set_year(v);
        }
        if let Some(v) = clean_genre {
            tag.set_genre(v);
        }
        if let Some(lyrics) = orig_lyrics {
            let trimmed = lyrics.trim_end_matches('\0');
            if !trimmed.is_empty() {
                tag.insert_text(ItemKey::Lyrics, trimmed.to_owned());
            }
        }
        for pic in pictures {
            tag.push_picture(pic);
        }

        tagged_file
            .save_to_path(path, WriteOptions::default())
            .map_err(|err| {
                CoreError::Audio(format!(
                    "failed to save cleaned tags to {}: {err}",
                    path.display()
                ))
            })?;

        crate::log_info!(
            LogCategory::Library,
            "TAGS",
            "cleaned {}: removed={} updated={:?}",
            path.display(),
            removed_items,
            updated_fields
        );
    }

    Ok(TagCleanReport {
        path: path.to_path_buf(),
        removed_items,
        updated_fields,
        modified,
    })
}

fn is_allowed_tag_key(key: &ItemKey) -> bool {
    matches!(
        key,
        ItemKey::TrackTitle
            | ItemKey::TrackArtist
            | ItemKey::AlbumArtist
            | ItemKey::AlbumTitle
            | ItemKey::TrackNumber
            | ItemKey::TrackTotal
            | ItemKey::DiscNumber
            | ItemKey::DiscTotal
            | ItemKey::Year
            | ItemKey::RecordingDate
            | ItemKey::Genre
            | ItemKey::Lyrics
    )
}

/// Collapses consecutive whitespace into single spaces and trims ends.
pub fn normalize_whitespace(raw: &str) -> String {
    raw.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Strips common promotional URLs / download-site bracket spam from titles and album names.
pub fn clean_promo_text(raw: &str) -> String {
    let mut result = String::with_capacity(raw.len());
    let chars: Vec<char> = raw.chars().collect();
    let mut i = 0;

    while i < chars.len() {
        let ch = chars[i];
        if ch == '[' || ch == '(' {
            let close = if ch == '[' { ']' } else { ')' };
            if let Some(rel_end) = chars[i + 1..].iter().position(|&c| c == close) {
                let inner: String = chars[i + 1..i + 1 + rel_end].iter().collect();
                if is_promo_junk(&inner) {
                    i += rel_end + 2;
                    continue;
                }
            }
        }
        result.push(ch);
        i += 1;
    }

    // Also strip bare trailing URL tokens (e.g. "Track Title www.example.com").
    let filtered_tokens: Vec<&str> = result
        .split_whitespace()
        .filter(|tok| !looks_like_url_token(tok))
        .collect();
    filtered_tokens.join(" ")
}

fn is_promo_junk(inner: &str) -> bool {
    let lower = inner.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return false;
    }
    lower.contains("http://")
        || lower.contains("https://")
        || lower.contains("www.")
        || lower.contains(".com")
        || lower.contains(".net")
        || lower.contains(".org")
        || lower.contains(".ru")
        || lower.contains(".su")
        || lower.contains(".cc")
        || lower.contains(".io")
        || lower.contains("mp3")
        || lower.contains("flac.ru")
        || lower.contains("download")
        || lower.contains("vk.com")
        || lower.contains("t.me/")
}

fn looks_like_url_token(tok: &str) -> bool {
    let lower = tok
        .trim_matches(|c: char| matches!(c, '(' | ')' | '[' | ']' | ',' | ';'))
        .to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://") || lower.starts_with("www.")
}

/// Splits a string at the first recognized `feat.` / `ft.` / `featuring` marker.
fn split_feat_clause(input: &str) -> (String, Vec<String>) {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return (String::new(), Vec::new());
    }

    // 1. Check bracketed forms first: "(feat. X)", "[ft. X]", "(featuring X)".
    let chars: Vec<char> = trimmed.chars().collect();
    for i in 0..chars.len() {
        let open = chars[i];
        if open != '(' && open != '[' {
            continue;
        }
        let close = if open == '(' { ')' } else { ']' };
        let Some(rel_end) = chars[i + 1..].iter().position(|&c| c == close) else {
            continue;
        };
        let inner: String = chars[i + 1..i + 1 + rel_end].iter().collect();
        if let Some(after_marker) = strip_feat_prefix(&inner) {
            let before: String = chars[..i].iter().collect();
            let after: String = chars[i + 1 + rel_end + 1..].iter().collect();
            let primary = normalize_whitespace(&format!("{before} {after}"));
            let feats = split_artist_list(after_marker);
            return (primary, feats);
        }
    }

    // 2. Check unbracketed inline markers: " feat. ", " feat ", " ft. ", " ft ", " featuring ".
    let lower = trimmed.to_ascii_lowercase();
    const MARKERS: [&str; 5] = [" featuring ", " feat. ", " feat ", " ft. ", " ft "];

    let mut earliest: Option<(usize, usize)> = None;
    for marker in MARKERS {
        if let Some(pos) = lower.find(marker) {
            let is_earlier = earliest.is_none_or(|(best_pos, _)| pos < best_pos);
            if is_earlier {
                earliest = Some((pos, marker.len()));
            }
        }
    }

    if let Some((pos, mlen)) = earliest {
        let primary = trimmed[..pos].trim().to_owned();
        let rest = trimmed[pos + mlen..].trim();
        let feats = split_artist_list(rest);
        return (primary, feats);
    }

    (trimmed.to_owned(), Vec::new())
}

fn strip_feat_prefix(raw: &str) -> Option<&str> {
    let trimmed = raw.trim();
    let lower = trimmed.to_ascii_lowercase();
    for prefix in ["featuring ", "feat. ", "feat ", "ft. ", "ft "] {
        if lower.starts_with(prefix) {
            return Some(trimmed[prefix.len()..].trim());
        }
    }
    None
}

fn split_artist_list(raw: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let normalized = raw
        .replace(" & ", ", ")
        .replace(" and ", ", ")
        .replace(" AND ", ", ")
        .replace(" x ", ", ")
        .replace(" X ", ", ");
    for item in normalized.split(',') {
        let clean = normalize_whitespace(item);
        if !clean.is_empty() {
            parts.push(clean);
        }
    }
    parts
}

#[cfg(test)]
mod tests {
    use super::*;

    fn meta_with(artist: &str, album_artist: Option<&str>, title: &str) -> TrackMeta {
        TrackMeta {
            id: TrackId::new("test"),
            title: title.to_owned(),
            artist: artist.to_owned(),
            album_artist: album_artist.map(ToOwned::to_owned),
            album: Some("Album".to_owned()),
            track_number: Some(1),
            disc_number: None,
            year: Some(2024),
            duration_secs: Some(210.0),
            format: AudioFormat::Flac,
            bitrate_kbps: Some(900),
            sample_rate_hz: Some(44_100),
            path_or_uri: "/tmp/test.flac".to_owned(),
            source: SourceKind::Local,
            has_cover: false,
            has_lyrics: false,
        }
    }

    #[test]
    fn parses_featured_artists_from_artist_and_title() {
        let a = parse_featured_artists("Kenshi Yonezu feat. Suda Masaki", "Haiiro to Ao");
        assert_eq!(a.primary_artist, "Kenshi Yonezu");
        assert_eq!(a.featured_artists, vec!["Suda Masaki"]);

        let b = parse_featured_artists("Kenshi Yonezu", "Haiiro to Ao (feat. Suda Masaki)");
        assert_eq!(b.primary_artist, "Kenshi Yonezu");
        assert_eq!(b.featured_artists, vec!["Suda Masaki"]);

        let c = parse_featured_artists("Aimer", "StarRingChild [ft. Sawano & Guest]");
        assert_eq!(c.primary_artist, "Aimer");
        assert_eq!(c.featured_artists, vec!["Sawano", "Guest"]);

        // Normal band names must NOT be split.
        let d = parse_featured_artists("Simon & Garfunkel", "The Sound of Silence");
        assert_eq!(d.primary_artist, "Simon & Garfunkel");
        assert!(d.featured_artists.is_empty());

        let e = parse_featured_artists("AC/DC", "Back in Black");
        assert_eq!(e.primary_artist, "AC/DC");
        assert!(e.featured_artists.is_empty());
    }

    #[test]
    fn resolves_artist_folder_for_both_feat_policies() {
        let track = meta_with("Kenshi Yonezu feat. Suda Masaki", None, "Haiiro to Ao");
        assert_eq!(
            resolve_artist_folder(&track, FeatPolicy::PrimaryArtist),
            "Kenshi Yonezu"
        );
        assert_eq!(
            resolve_artist_folder(&track, FeatPolicy::SeparateFeat),
            "Kenshi Yonezu feat. Suda Masaki"
        );

        let title_feat = meta_with("Kenshi Yonezu", None, "Haiiro to Ao (feat. Suda Masaki)");
        assert_eq!(
            resolve_artist_folder(&title_feat, FeatPolicy::PrimaryArtist),
            "Kenshi Yonezu"
        );
        assert_eq!(
            resolve_artist_folder(&title_feat, FeatPolicy::SeparateFeat),
            "Kenshi Yonezu feat. Suda Masaki"
        );

        let solo = meta_with("Daft Punk", None, "Voyager");
        assert_eq!(
            resolve_artist_folder(&solo, FeatPolicy::SeparateFeat),
            "Daft Punk"
        );
    }

    #[test]
    fn strips_promo_junk_brackets_and_urls() {
        assert_eq!(clean_promo_text("  Feather  [www.example.com] "), "Feather");
        assert_eq!(
            clean_promo_text("Luv(sic) pt3 (https://badsite.org) [MP3-FREE]"),
            "Luv(sic) pt3"
        );
        assert_eq!(
            clean_promo_text("Reflection Eternal (Remix)"),
            "Reflection Eternal (Remix)"
        );
    }

    #[test]
    fn applies_track_tag_edit_and_preserves_embedded_lyrics() {
        let dir =
            std::env::temp_dir().join(format!("moemusic-tag-edit-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("sample.wav");

        // Minimal valid 16-bit mono PCM WAV (44 bytes header + 32 bytes silence).
        let data_len: u32 = 32;
        let riff_len: u32 = 36 + data_len;
        let mut wav = Vec::with_capacity(76);
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&riff_len.to_le_bytes());
        wav.extend_from_slice(b"WAVE");
        wav.extend_from_slice(b"fmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&44100u32.to_le_bytes());
        wav.extend_from_slice(&88200u32.to_le_bytes());
        wav.extend_from_slice(&2u16.to_le_bytes());
        wav.extend_from_slice(&16u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&data_len.to_le_bytes());
        wav.extend_from_slice(&vec![0u8; data_len as usize]);
        std::fs::write(&path, wav).unwrap();

        // Seed embedded lyrics into an ID3v2 tag on the WAV file.
        let mut tf = open_lofty_file(&path).unwrap();
        let mut id3 = Tag::new(tf.primary_tag_type());
        id3.insert_text(ItemKey::Lyrics, "[00:01.00]Preserved line".to_owned());
        tf.insert_tag(id3);
        tf.save_to_path(&path, WriteOptions::default()).unwrap();

        let edit = TrackTagEdit {
            title: "Edited Title".to_owned(),
            artist: "Edited Artist".to_owned(),
            album_artist: "Edited Artist".to_owned(),
            album: "Edited Album".to_owned(),
            track_number: Some(3),
            disc_number: Some(1),
            year: Some(2025),
            genre: "Synthwave".to_owned(),
            new_cover_bytes: None,
            remove_cover: false,
        };
        let updated = apply_track_tag_edit(&path, &edit).unwrap();
        assert_eq!(updated.title, "Edited Title");
        assert_eq!(updated.artist, "Edited Artist");
        assert_eq!(updated.album.as_deref(), Some("Edited Album"));
        assert_eq!(updated.track_number, Some(3));
        assert_eq!(updated.year, Some(2025));

        // Verify embedded lyrics survived untouched.
        let tf_after = open_lofty_file(&path).unwrap();
        let lyr = tf_after
            .primary_tag()
            .and_then(|t| t.get_string(&ItemKey::Lyrics));
        assert_eq!(lyr, Some("[00:01.00]Preserved line"));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
