use std::io::Cursor;
use std::path::Path;

use image::ImageFormat;
use image::imageops::FilterType;
use lofty::file::TaggedFileExt;
use lofty::picture::PictureType;
use lofty::probe::Probe;

use crate::error::{CoreError, Result};

const FOLDER_COVER_NAMES: [&str; 8] = [
    "cover.jpg",
    "cover.png",
    "folder.jpg",
    "folder.png",
    "front.jpg",
    "front.png",
    "album.jpg",
    "album.png",
];

const ASCII_RAMP: &[u8] = b" .:-=+*#%@";

/// Validates that encoded image bytes are not truncated (e.g. JPEG ends with `FF D9` EOI,
/// PNG ends with `IEND`, WebP satisfies its RIFF header size).
pub fn validate_image_bytes(bytes: &[u8]) -> bool {
    if bytes.len() < 16 {
        return false;
    }
    if bytes.starts_with(&[0xFF, 0xD8]) {
        let tail_start = bytes.len().saturating_sub(64);
        return bytes[tail_start..].windows(2).any(|w| w == [0xFF, 0xD9]);
    }
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        let tail_start = bytes.len().saturating_sub(32);
        return bytes[tail_start..].windows(4).any(|w| w == b"IEND");
    }
    if bytes.starts_with(b"RIFF") && &bytes[8..12] == b"WEBP" {
        let riff_len = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]) as usize;
        return bytes.len() >= riff_len.saturating_add(8);
    }
    true
}

/// Detects the classic partial-JPEG decode artifact where undecoded bottom MCU rows
/// are filled with flat mid-grey `RGB(128, 128, 128)` while the upper region has real content.
pub fn has_truncated_grey_band(rgb: &image::RgbImage) -> bool {
    let (w, h) = (rgb.width(), rgb.height());
    if w < 32 || h < 32 {
        return false;
    }
    let band_h = ((h as f32 * 0.15).round() as u32).max(8);
    let y_start = h - band_h;
    let is_mid_grey = |px: &image::Rgb<u8>| -> bool {
        (126..=130).contains(&px[0]) && (126..=130).contains(&px[1]) && (126..=130).contains(&px[2])
    };

    let mut bottom_total = 0usize;
    let mut bottom_grey = 0usize;
    for y in y_start..h {
        for x in (0..w).step_by(2) {
            bottom_total += 1;
            if is_mid_grey(rgb.get_pixel(x, y)) {
                bottom_grey += 1;
            }
        }
    }
    if bottom_total == 0 || (bottom_grey * 100) < (bottom_total * 98) {
        return false;
    }

    // Confirm the top half is NOT also solid mid-grey (avoid rejecting genuine solid grey art).
    let mut top_total = 0usize;
    let mut top_grey = 0usize;
    for y in (0..(h / 2)).step_by(2) {
        for x in (0..w).step_by(4) {
            top_total += 1;
            if is_mid_grey(rgb.get_pixel(x, y)) {
                top_grey += 1;
            }
        }
    }
    top_total > 0 && (top_grey * 100) < (top_total * 85)
}

fn hex_preview(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<Vec<_>>()
        .join("")
}

fn inspect_cover_candidate(bytes: &[u8], label: &str) -> (bool, bool) {
    let valid_framing = validate_image_bytes(bytes);
    if !valid_framing {
        let head = hex_preview(&bytes[..bytes.len().min(4)]);
        let tail = hex_preview(&bytes[bytes.len().saturating_sub(4)..]);
        crate::log_warn!(
            crate::logging::LogCategory::Library,
            "COVER",
            "truncated cover bytes ({label}): len={} head={head} tail={tail}",
            bytes.len()
        );
        return (false, false);
    }
    match image::load_from_memory(bytes) {
        Ok(img) => {
            let rgb = img.to_rgb8();
            if has_truncated_grey_band(&rgb) {
                let head = hex_preview(&bytes[..bytes.len().min(4)]);
                let tail = hex_preview(&bytes[bytes.len().saturating_sub(4)..]);
                crate::log_warn!(
                    crate::logging::LogCategory::Library,
                    "COVER",
                    "cover has flat grey bottom band ({label}): {}x{} len={} head={head} tail={tail}",
                    rgb.width(),
                    rgb.height(),
                    bytes.len()
                );
                (true, false)
            } else {
                (true, true)
            }
        }
        Err(err) => {
            crate::log_warn!(
                crate::logging::LogCategory::Library,
                "COVER",
                "failed to decode cover candidate ({label}): {err}"
            );
            (false, false)
        }
    }
}

/// Extracts raw cover image bytes from embedded audio tags (`CoverFront` preferred)
/// or standard folder artwork files (`cover.jpg`, `folder.png`, etc.), falling back cleanly
/// to an intact image if the primary candidate is truncated or has a grey partial-decode band.
pub fn extract_cover_bytes(track_path: &Path) -> Option<Vec<u8>> {
    let mut candidates: Vec<(String, Vec<u8>)> = Vec::new();

    if let Ok(probe) = Probe::open(track_path)
        && let Ok(guessed) = probe.guess_file_type()
        && let Ok(tagged) = guessed.read()
        && let Some(tag) = tagged.primary_tag().or_else(|| tagged.first_tag())
    {
        let pics = tag.pictures();
        for (idx, pic) in pics
            .iter()
            .enumerate()
            .filter(|(_, p)| p.pic_type() == PictureType::CoverFront)
        {
            if !pic.data().is_empty() {
                candidates.push((format!("embedded-front#{idx}"), pic.data().to_vec()));
            }
        }
        for (idx, pic) in pics
            .iter()
            .enumerate()
            .filter(|(_, p)| p.pic_type() != PictureType::CoverFront)
        {
            if !pic.data().is_empty() {
                candidates.push((format!("embedded#{idx}"), pic.data().to_vec()));
            }
        }
    }

    if let Some(parent) = track_path.parent()
        && let Ok(entries) = std::fs::read_dir(parent)
    {
        let mut found: Vec<(usize, std::path::PathBuf)> = Vec::new();
        for entry in entries.flatten() {
            let p = entry.path();
            if !p.is_file() {
                continue;
            }
            let Some(name) = p.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if let Some(priority) = FOLDER_COVER_NAMES
                .iter()
                .position(|candidate| candidate.eq_ignore_ascii_case(name))
            {
                found.push((priority, p));
            }
        }
        found.sort_by_key(|(prio, _)| *prio);
        for (_, path) in found {
            if let Ok(bytes) = std::fs::read(&path)
                && !bytes.is_empty()
            {
                let label = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("sidecar")
                    .to_owned();
                candidates.push((label, bytes));
            }
        }
    }

    let mut degraded_fallback: Option<Vec<u8>> = None;
    for (label, bytes) in candidates {
        let (decodable, intact) = inspect_cover_candidate(&bytes, &label);
        if intact {
            return Some(bytes);
        }
        if decodable && degraded_fallback.is_none() {
            degraded_fallback = Some(bytes);
        }
    }

    degraded_fallback
}

/// Fast non-cryptographic 64-bit FNV-1a hash for caching converted cover art.
pub fn hash_bytes_fnv1a(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xCBF2_9CE4_8422_2325;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0100_0000_01B3);
    }
    hash
}

/// Decodes any supported image (`JPEG`, `PNG`, `WebP`), center-crops landscape images
/// (aspect ratio >= 1.35, such as YouTube 16:9 thumbnails) to a square, resizes down to
/// at most `800x800`, and encodes as standard RGB JPEG compatible with MP4/M4A `covr`,
/// ID3v2, FLAC, Vorbis, macOS Now Playing, and `egui`.
pub fn normalize_cover_to_square_jpeg(bytes: &[u8]) -> Result<Vec<u8>> {
    if !validate_image_bytes(bytes) {
        return Err(CoreError::Image(format!(
            "truncated or incomplete cover image ({} bytes)",
            bytes.len()
        )));
    }
    let mut img = image::load_from_memory(bytes)
        .map_err(|err| CoreError::Image(format!("failed to decode cover image: {err}")))?;

    let (w, h) = (img.width(), img.height());
    if w > h && h > 0 && (w as f32 / h as f32) >= 1.35 {
        let x0 = (w - h) / 2;
        img = img.crop_imm(x0, 0, h, h);
    }

    if img.width() > 800 || img.height() > 800 {
        img = img.resize(800, 800, FilterType::Triangle);
    }

    let rgb = img.to_rgb8();
    if has_truncated_grey_band(&rgb) {
        return Err(CoreError::Image(
            "truncated cover image detected (flat grey bottom band)".to_owned(),
        ));
    }
    let mut out = Cursor::new(Vec::new());
    rgb.write_to(&mut out, ImageFormat::Jpeg)
        .map_err(|err| CoreError::Image(format!("failed to encode cover JPEG: {err}")))?;
    Ok(out.into_inner())
}

/// Decodes raw cover image bytes into resized RGBA8 pixels (at most `max_dim x max_dim`)
/// suitable for off-thread upload to `egui::ColorImage`.
pub fn decode_cover_rgba_resized(bytes: &[u8], max_dim: u32) -> Result<(usize, usize, Vec<u8>)> {
    let mut img = image::load_from_memory(bytes)
        .map_err(|err| CoreError::Image(format!("failed to decode cover image: {err}")))?;
    let limit = max_dim.max(32);
    if img.width() > limit || img.height() > limit {
        img = img.resize(limit, limit, FilterType::Triangle);
    }
    let rgba = img.to_rgba8();
    let (w, h) = (rgba.width() as usize, rgba.height() as usize);
    Ok((w, h, rgba.into_raw()))
}

/// Converts raw image bytes into Unicode Braille art (`U+2800..=U+28FF`) using
/// contrast normalization and Atkinson dithering.
pub fn cover_bytes_to_braille(bytes: &[u8], width_chars: usize) -> Result<String> {
    let img = image::load_from_memory(bytes)
        .map_err(|err| CoreError::Image(format!("failed to decode cover image: {err}")))?;
    let gray = img.to_luma8();

    let w_chars = width_chars.clamp(8, 120);
    let pix_w = (w_chars * 2) as u32;
    let aspect = gray.height().max(1) as f64 / gray.width().max(1) as f64;
    let h_chars = ((w_chars as f64 * aspect * 0.5).round() as usize).clamp(4, 80);
    let pix_h = (h_chars * 4) as u32;

    let resized = image::imageops::resize(&gray, pix_w, pix_h, FilterType::Triangle);
    let mut luma: Vec<f32> = resized
        .as_raw()
        .iter()
        .map(|&v| f32::from(v) / 255.0)
        .collect();

    normalize_contrast(&mut luma);

    // Atkinson error-diffusion dithering into binary dot mask.
    let w = pix_w as usize;
    let h = pix_h as usize;
    let mut dots = vec![false; w * h];

    for y in 0..h {
        for x in 0..w {
            let idx = y * w + x;
            let old = luma[idx];
            let on = old >= 0.5;
            dots[idx] = on;
            let err = (old - if on { 1.0 } else { 0.0 }) / 8.0;

            let offsets: [(isize, isize); 6] = [(1, 0), (2, 0), (-1, 1), (0, 1), (1, 1), (0, 2)];
            for (dx, dy) in offsets {
                let nx = x as isize + dx;
                let ny = y as isize + dy;
                if nx >= 0 && nx < w as isize && ny >= 0 && ny < h as isize {
                    let nidx = ny as usize * w + nx as usize;
                    luma[nidx] = (luma[nidx] + err).clamp(0.0, 1.0);
                }
            }
        }
    }

    let mut out = String::with_capacity(h_chars * (w_chars * 3 + 1));
    for cy in 0..h_chars {
        if cy > 0 {
            out.push('\n');
        }
        for cx in 0..w_chars {
            let bx = cx * 2;
            let by = cy * 4;
            let mut bits: u8 = 0;
            if dots[by * w + bx] {
                bits |= 1 << 0;
            }
            if dots[(by + 1) * w + bx] {
                bits |= 1 << 1;
            }
            if dots[(by + 2) * w + bx] {
                bits |= 1 << 2;
            }
            if dots[by * w + bx + 1] {
                bits |= 1 << 3;
            }
            if dots[(by + 1) * w + bx + 1] {
                bits |= 1 << 4;
            }
            if dots[(by + 2) * w + bx + 1] {
                bits |= 1 << 5;
            }
            if dots[(by + 3) * w + bx] {
                bits |= 1 << 6;
            }
            if dots[(by + 3) * w + bx + 1] {
                bits |= 1 << 7;
            }
            let ch = char::from_u32(0x2800 + u32::from(bits)).unwrap_or('\u{2800}');
            out.push(ch);
        }
    }

    Ok(out)
}

/// Converts raw image bytes into monospace-aspect-corrected ASCII art.
pub fn cover_bytes_to_ascii(bytes: &[u8], width_chars: usize) -> Result<String> {
    let img = image::load_from_memory(bytes)
        .map_err(|err| CoreError::Image(format!("failed to decode cover image: {err}")))?;
    let gray = img.to_luma8();

    let w_chars = width_chars.clamp(8, 120) as u32;
    let aspect = gray.height().max(1) as f64 / gray.width().max(1) as f64;
    // Monospace cells are roughly 2x taller than wide.
    let h_chars = ((f64::from(w_chars) * aspect * 0.5).round() as u32).clamp(4, 80);

    let resized = image::imageops::resize(&gray, w_chars, h_chars, FilterType::Triangle);
    let mut luma: Vec<f32> = resized
        .as_raw()
        .iter()
        .map(|&v| f32::from(v) / 255.0)
        .collect();
    normalize_contrast(&mut luma);

    let w = w_chars as usize;
    let h = h_chars as usize;
    let last_idx = ASCII_RAMP.len() - 1;
    let mut out = String::with_capacity(h * (w + 1));

    for y in 0..h {
        if y > 0 {
            out.push('\n');
        }
        for x in 0..w {
            let v = luma[y * w + x].clamp(0.0, 1.0);
            let ramp_idx = (v * last_idx as f32).round() as usize;
            out.push(ASCII_RAMP[ramp_idx.min(last_idx)] as char);
        }
    }

    Ok(out)
}

/// Queries MusicBrainz + Cover Art Archive (keyless, free) for a matching album/single cover
/// and returns normalized square JPEG bytes if found.
pub async fn fetch_cover_from_coverartarchive(
    http: &crate::http::HttpClient,
    artist: &str,
    album: &str,
    title: &str,
) -> Result<Option<Vec<u8>>> {
    let primary = crate::tags::parse_featured_artists(artist, title).primary_artist;
    let query_artist = if primary.trim().is_empty() {
        artist.trim()
    } else {
        primary.trim()
    };
    let release_term = if !album.trim().is_empty() && !album.eq_ignore_ascii_case("singles") {
        album.trim()
    } else {
        title.trim()
    };
    if query_artist.is_empty() && release_term.is_empty() {
        return Ok(None);
    }

    let lucene = if !query_artist.is_empty() && !release_term.is_empty() {
        format!("release:\"{release_term}\" AND artist:\"{query_artist}\"")
    } else if !release_term.is_empty() {
        format!("release:\"{release_term}\"")
    } else {
        format!("artist:\"{query_artist}\"")
    };

    let url = url::Url::parse_with_params(
        "https://musicbrainz.org/ws/2/release/",
        &[("query", lucene.as_str()), ("fmt", "json"), ("limit", "5")],
    )
    .map_err(|err| CoreError::Network(format!("invalid MusicBrainz URL: {err}")))?;

    let resp = http
        .get(url)
        .header("Accept", "application/json")
        .send()
        .await
        .map_err(|err| CoreError::Network(format!("MusicBrainz request failed: {err}")))?;

    if !resp.status().is_success() {
        return Err(CoreError::Network(format!(
            "MusicBrainz returned HTTP {}",
            resp.status().as_u16()
        )));
    }

    let raw = resp
        .bytes()
        .await
        .map_err(|err| CoreError::Network(format!("MusicBrainz body error: {err}")))?;
    let json: serde_json::Value = serde_json::from_slice(&raw)
        .map_err(|err| CoreError::Network(format!("MusicBrainz JSON error: {err}")))?;

    let Some(releases) = json.get("releases").and_then(|v| v.as_array()) else {
        return Ok(None);
    };

    for rel in releases.iter().take(5) {
        let Some(mbid) = rel.get("id").and_then(|v| v.as_str()) else {
            continue;
        };
        for suffix in ["front-500", "front"] {
            let caa_url = format!("https://coverartarchive.org/release/{mbid}/{suffix}");
            if let Ok(img_resp) = http.get(&caa_url).send().await
                && img_resp.status().is_success()
            {
                let expected_len = img_resp.content_length();
                if let Ok(img_bytes) = img_resp.bytes().await
                    && !img_bytes.is_empty()
                    && expected_len.is_none_or(|exp| (img_bytes.len() as u64) >= exp)
                    && validate_image_bytes(&img_bytes)
                    && let Ok(jpeg) = normalize_cover_to_square_jpeg(&img_bytes)
                {
                    crate::log_info!(
                        crate::logging::LogCategory::Library,
                        "COVER",
                        "fetched cover from Cover Art Archive (release {mbid})"
                    );
                    return Ok(Some(jpeg));
                }
            }
        }
    }

    Ok(None)
}

fn normalize_contrast(luma: &mut [f32]) {
    let mut min_v = 1.0_f32;
    let mut max_v = 0.0_f32;
    for &v in luma.iter() {
        min_v = min_v.min(v);
        max_v = max_v.max(v);
    }
    let span = max_v - min_v;
    if span > 0.05 {
        for v in luma.iter_mut() {
            *v = ((*v - min_v) / span).clamp(0.0, 1.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use image::{ImageFormat, Rgb, RgbImage};

    use super::*;
    use crate::bg_art::is_braille_art;

    fn synthetic_gradient_png(w: u32, h: u32) -> Vec<u8> {
        let mut img = RgbImage::new(w, h);
        for y in 0..h {
            for x in 0..w {
                let v = (((x + y) * 255) / (w + h).max(1)) as u8;
                img.put_pixel(x, y, Rgb([v, v, v]));
            }
        }
        let mut buf = Cursor::new(Vec::new());
        img.write_to(&mut buf, ImageFormat::Png).unwrap();
        buf.into_inner()
    }

    #[test]
    fn converts_synthetic_png_to_braille_and_ascii_with_expected_dimensions() {
        let png = synthetic_gradient_png(64, 64);

        let braille = cover_bytes_to_braille(&png, 24).unwrap();
        assert!(is_braille_art(&braille));
        let b_lines: Vec<&str> = braille.lines().collect();
        assert_eq!(b_lines.len(), 12);
        assert_eq!(b_lines[0].chars().count(), 24);

        let ascii = cover_bytes_to_ascii(&png, 24).unwrap();
        assert!(!is_braille_art(&ascii));
        let a_lines: Vec<&str> = ascii.lines().collect();
        assert_eq!(a_lines.len(), 12);
        assert_eq!(a_lines[0].len(), 24);
        assert!(
            ascii
                .chars()
                .filter(|&c| c != '\n')
                .all(|c| ASCII_RAMP.contains(&(c as u8)))
        );
    }

    #[test]
    fn normalizes_16_by_9_image_to_square_jpeg() {
        let wide_png = synthetic_gradient_png(320, 180);
        let jpeg = normalize_cover_to_square_jpeg(&wide_png).unwrap();
        assert!(
            jpeg.starts_with(&[0xFF, 0xD8]),
            "expected valid JPEG SOI header"
        );
        let decoded = image::load_from_memory(&jpeg).unwrap();
        assert_eq!(decoded.width(), 180);
        assert_eq!(decoded.height(), 180);
    }

    #[test]
    fn rejects_truncated_jpeg_and_detects_flat_grey_bottom_band() {
        let mut img = image::RgbImage::new(64, 64);
        for y in 0..64 {
            for x in 0..64 {
                if y < 40 {
                    img.put_pixel(x, y, image::Rgb([(x * 4) as u8, (y * 6) as u8, 200]));
                } else {
                    img.put_pixel(x, y, image::Rgb([128, 128, 128]));
                }
            }
        }
        assert!(has_truncated_grey_band(&img));

        let mut jpg = Cursor::new(Vec::new());
        img.write_to(&mut jpg, ImageFormat::Jpeg).unwrap();
        let bytes = jpg.into_inner();
        assert!(validate_image_bytes(&bytes));
        // Truncate off the FF D9 EOI trailer.
        let truncated = &bytes[..bytes.len().saturating_sub(10)];
        assert!(!validate_image_bytes(truncated));
        assert!(normalize_cover_to_square_jpeg(truncated).is_err());
    }
}
