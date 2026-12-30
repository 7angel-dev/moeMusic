use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use ab_glyph::{Font, FontArc, PxScale, ScaleFont};
use eframe::egui::Color32;
use image::{ImageFormat, Rgba, RgbaImage};
use moemusic_core::{
    LEVEL_BARS, PlayerCoverMode, TrackMeta, decode_braille_mask, sanitize_path_component,
};

use crate::player_view::apply_theme_tint;
use crate::theme::{AppPalette, ThemePreset};

/// Input payload for rendering a modular PNG share card.
#[derive(Debug, Clone)]
pub struct ShareCardInput {
    pub track: TrackMeta,
    pub palette: AppPalette,
    pub theme_preset: ThemePreset,
    pub cover_mode: PlayerCoverMode,
    pub cover_tint_strength: f32,
    pub cover_rgba: Option<(usize, usize, Vec<u8>)>,
    pub cover_braille: Option<String>,
    /// Selected quote lines as `(original_text, optional_translated_text)`.
    pub quote_lines: Vec<(String, Option<String>)>,
    pub levels: [f32; LEVEL_BARS],
}

struct ShareFonts {
    mono: Option<FontArc>,
    cjk: Option<FontArc>,
}

static SHARE_FONTS: OnceLock<ShareFonts> = OnceLock::new();

fn load_share_fonts() -> &'static ShareFonts {
    SHARE_FONTS.get_or_init(|| {
        #[cfg(target_os = "macos")]
        let mono_candidates: &[&str] = &[
            "/System/Library/Fonts/Menlo.ttc",
            "/System/Library/Fonts/SFNSMono.ttf",
            "/System/Library/Fonts/Courier.ttc",
            "/System/Library/Fonts/Supplemental/Courier New.ttf",
        ];
        #[cfg(target_os = "linux")]
        let mono_candidates: &[&str] = &[
            "/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf",
            "/usr/share/fonts/TTF/DejaVuSansMono.ttf",
            "/usr/share/fonts/truetype/liberation/LiberationMono-Regular.ttf",
            "/usr/share/fonts/truetype/noto/NotoSansMono-Regular.ttf",
        ];
        #[cfg(target_os = "windows")]
        let mono_candidates: &[&str] = &[r"C:\Windows\Fonts\consola.ttf", r"C:\Windows\Fonts\cour.ttf"];

        #[cfg(target_os = "macos")]
        let cjk_candidates: &[&str] = &[
            "/System/Library/Fonts/\u{30D2}\u{30E9}\u{30AE}\u{30CE}\u{89D2}\u{30B4}\u{30B7}\u{30C3}\u{30AF} W3.ttc",
            "/System/Library/Fonts/Hiragino Sans GB.ttc",
            "/System/Library/Fonts/Supplemental/Arial Unicode.ttf",
            "/System/Library/Fonts/AppleSDGothicNeo.ttc",
        ];
        #[cfg(target_os = "linux")]
        let cjk_candidates: &[&str] = &[
            "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
            "/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc",
            "/usr/share/fonts/google-noto-cjk/NotoSansCJK-Regular.ttc",
            "/usr/share/fonts/truetype/noto/NotoSansCJK-Regular.ttf",
            "/usr/share/fonts/TTF/SarasaMonoJ-Regular.ttf",
        ];
        #[cfg(target_os = "windows")]
        let cjk_candidates: &[&str] = &[r"C:\Windows\Fonts\YuGothR.ttc", r"C:\Windows\Fonts\meiryo.ttc"];

        let load_first = |list: &[&str]| -> Option<FontArc> {
            for p in list {
                if let Ok(bytes) = std::fs::read(p)
                    && let Ok(font) = FontArc::try_from_vec(bytes)
                {
                    return Some(font);
                }
            }
            None
        };

        ShareFonts {
            mono: load_first(mono_candidates),
            cjk: load_first(cjk_candidates),
        }
    })
}

fn c32_to_rgba(c: Color32) -> Rgba<u8> {
    Rgba([c.r(), c.g(), c.b(), c.a()])
}

fn blend_pixel(img: &mut RgbaImage, x: i32, y: i32, fg: Rgba<u8>, alpha: f32) {
    if x < 0 || y < 0 || x >= img.width() as i32 || y >= img.height() as i32 {
        return;
    }
    let a = (alpha.clamp(0.0, 1.0) * (f32::from(fg[3]) / 255.0)).clamp(0.0, 1.0);
    if a <= 0.001 {
        return;
    }
    let dst = img.get_pixel_mut(x as u32, y as u32);
    let inv = 1.0 - a;
    dst[0] = (f32::from(fg[0]) * a + f32::from(dst[0]) * inv).round() as u8;
    dst[1] = (f32::from(fg[1]) * a + f32::from(dst[1]) * inv).round() as u8;
    dst[2] = (f32::from(fg[2]) * a + f32::from(dst[2]) * inv).round() as u8;
    dst[3] = 255;
}

fn fill_rect(img: &mut RgbaImage, x: i32, y: i32, w: i32, h: i32, color: Color32) {
    let rgba = c32_to_rgba(color);
    let x0 = x.max(0);
    let y0 = y.max(0);
    let x1 = (x + w).min(img.width() as i32);
    let y1 = (y + h).min(img.height() as i32);
    for py in y0..y1 {
        for px in x0..x1 {
            blend_pixel(img, px, py, rgba, 1.0);
        }
    }
}

fn stroke_rect(img: &mut RgbaImage, x: i32, y: i32, w: i32, h: i32, color: Color32) {
    fill_rect(img, x, y, w, 1, color);
    fill_rect(img, x, y + h - 1, w, 1, color);
    fill_rect(img, x, y, 1, h, color);
    fill_rect(img, x + w - 1, y, 1, h, color);
}

fn pick_font_for_char(fonts: &ShareFonts, ch: char) -> Option<&FontArc> {
    if let Some(ref mono) = fonts.mono
        && mono.glyph_id(ch).0 != 0
    {
        return Some(mono);
    }
    if let Some(ref cjk) = fonts.cjk
        && cjk.glyph_id(ch).0 != 0
    {
        return Some(cjk);
    }
    fonts.mono.as_ref().or(fonts.cjk.as_ref())
}

fn measure_text_width(text: &str, size: f32) -> f32 {
    let fonts = load_share_fonts();
    let scale = PxScale::from(size);
    let mut w = 0.0_f32;
    for ch in text.chars() {
        if let Some(font) = pick_font_for_char(fonts, ch) {
            let sf = font.as_scaled(scale);
            w += sf.h_advance(font.glyph_id(ch));
        } else {
            w += size * 0.6;
        }
    }
    w
}

fn wrap_text_lines(text: &str, size: f32, max_w: f32) -> Vec<String> {
    let mut out = Vec::new();
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return out;
    }
    let mut current = String::new();
    for word in trimmed.split_whitespace() {
        let candidate = if current.is_empty() {
            word.to_owned()
        } else {
            format!("{current} {word}")
        };
        if measure_text_width(&candidate, size) <= max_w || current.is_empty() {
            current = candidate;
        } else {
            out.push(current);
            current = word.to_owned();
        }
    }
    if !current.is_empty() {
        out.push(current);
    }
    out
}

fn draw_text_line(
    img: &mut RgbaImage,
    x: f32,
    baseline_y: f32,
    text: &str,
    size: f32,
    color: Color32,
) {
    let fonts = load_share_fonts();
    let scale = PxScale::from(size);
    let fg = c32_to_rgba(color);
    let mut pen_x = x;

    for ch in text.chars() {
        let Some(font) = pick_font_for_char(fonts, ch) else {
            pen_x += size * 0.6;
            continue;
        };
        let sf = font.as_scaled(scale);
        let gid = font.glyph_id(ch);
        let glyph = gid.with_scale_and_position(scale, ab_glyph::point(pen_x, baseline_y));
        if let Some(outlined) = font.outline_glyph(glyph) {
            let bounds = outlined.px_bounds();
            outlined.draw(|gx, gy, cov| {
                let px = bounds.min.x.floor() as i32 + gx as i32;
                let py = bounds.min.y.floor() as i32 + gy as i32;
                blend_pixel(img, px, py, fg, cov);
            });
        }
        pen_x += sf.h_advance(gid);
    }
}

fn blit_cover(img: &mut RgbaImage, x: i32, y: i32, side: i32, input: &ShareCardInput) {
    let p = &input.palette;
    fill_rect(img, x, y, side, side, p.bg_recessed);

    if input.cover_mode == PlayerCoverMode::Braille
        && let Some(ref braille) = input.cover_braille
    {
        fill_rect(img, x + 1, y + 1, side - 2, side - 2, p.bg_deep);
        let lines: Vec<Vec<char>> = braille.lines().map(|l| l.chars().collect()).collect();
        let rows = lines.len().max(1);
        let cols = lines.iter().map(Vec::len).max().unwrap_or(1).max(1);
        let inner = (side - 12).max(16) as f32;
        let dot_w = (inner / (cols * 2) as f32).max(1.0);
        let dot_h = (inner / (rows * 4) as f32).max(1.0);
        let step = dot_w.min(dot_h);
        let ox = x as f32 + (side as f32 - cols as f32 * 2.0 * step) * 0.5;
        let oy = y as f32 + (side as f32 - rows as f32 * 4.0 * step) * 0.5;
        let dot_sz = (step * 0.78).max(1.0).round() as i32;
        for (r, row) in lines.iter().enumerate() {
            for (c, &ch) in row.iter().enumerate() {
                if let Some(mask) = decode_braille_mask(ch) {
                    for (dy, drow) in mask.iter().enumerate() {
                        for (dx, &on) in drow.iter().enumerate() {
                            if on {
                                let px = (ox + ((c * 2 + dx) as f32) * step).round() as i32;
                                let py = (oy + ((r * 4 + dy) as f32) * step).round() as i32;
                                fill_rect(img, px, py, dot_sz, dot_sz, p.accent_cyan);
                            }
                        }
                    }
                }
            }
        }
        stroke_rect(img, x, y, side, side, p.border_active);
        return;
    }

    if let Some((cw, ch, ref rgba)) = input.cover_rgba
        && cw > 0
        && ch > 0
    {
        let owned_tinted;
        let src_bytes: &[u8] = if input.cover_mode == PlayerCoverMode::ThemeTinted {
            owned_tinted = apply_theme_tint(
                rgba,
                &input.palette,
                input.theme_preset,
                input.cover_tint_strength,
            );
            &owned_tinted
        } else {
            rgba
        };
        if let Some(src_img) = RgbaImage::from_raw(cw as u32, ch as u32, src_bytes.to_vec()) {
            let resized = image::imageops::resize(
                &src_img,
                (side - 2).max(1) as u32,
                (side - 2).max(1) as u32,
                image::imageops::FilterType::Triangle,
            );
            for py in 0..resized.height() {
                for px in 0..resized.width() {
                    let pixel = *resized.get_pixel(px, py);
                    blend_pixel(img, x + 1 + px as i32, y + 1 + py as i32, pixel, 1.0);
                }
            }
        }
    } else {
        // Fallback: 9x9 canonical pixel music glyph.
        let grid = crate::icon::GLYPH_GRID_SIZE as i32;
        let cell = ((side as f32 * 0.42) / grid as f32).floor().max(4.0) as i32;
        let gw = cell * grid;
        let x0 = x + (side - gw) / 2;
        let y0 = y + (side - gw) / 2;
        for (gy, row) in crate::icon::GLYPH_MATRIX.iter().enumerate() {
            for (gx, b) in row.bytes().enumerate() {
                if b == b'#' {
                    fill_rect(
                        img,
                        x0 + gx as i32 * cell,
                        y0 + gy as i32 * cell,
                        (cell - 1).max(1),
                        (cell - 1).max(1),
                        p.border_active,
                    );
                }
            }
        }
    }

    stroke_rect(img, x, y, side, side, p.border_active);
}

/// Renders the modular share card into an RGBA buffer `(width, height, bytes)`.
pub fn render_share_card_rgba(input: &ShareCardInput) -> (usize, usize, Vec<u8>) {
    let p = &input.palette;
    let card_w: i32 = 960;
    let outer_pad: i32 = 28;
    let inner_pad: i32 = 26;
    let cover_side: i32 = 180;
    let quote_text_w = (card_w - (outer_pad + inner_pad) * 2 - 36) as f32;

    // Pre-wrap quote lines to compute exact dynamic card height.
    let mut wrapped_quotes: Vec<(Vec<String>, Vec<String>)> = Vec::new();
    let mut quote_box_h: i32 = 0;
    for (orig, tr) in input.quote_lines.iter().take(4) {
        let orig_lines = wrap_text_lines(orig, 24.0, quote_text_w);
        let tr_lines = tr
            .as_deref()
            .map(|s| wrap_text_lines(s, 17.5, quote_text_w))
            .unwrap_or_default();
        if orig_lines.is_empty() {
            continue;
        }
        quote_box_h += (orig_lines.len() as i32) * 32;
        if !tr_lines.is_empty() {
            quote_box_h += (tr_lines.len() as i32) * 24 + 4;
        }
        quote_box_h += 14;
        wrapped_quotes.push((orig_lines, tr_lines));
    }

    let has_quotes = !wrapped_quotes.is_empty();
    let quote_section_h = if has_quotes { quote_box_h + 44 } else { 0 };
    let footer_h = 56;
    let card_h =
        (outer_pad * 2 + inner_pad * 2 + cover_side + quote_section_h + footer_h).clamp(340, 820);

    let mut img = RgbaImage::from_pixel(card_w as u32, card_h as u32, c32_to_rgba(p.bg_deep));

    // Main card frame
    let cx = outer_pad;
    let cy = outer_pad;
    let cw = card_w - outer_pad * 2;
    let ch = card_h - outer_pad * 2;
    fill_rect(&mut img, cx, cy, cw, ch, p.bg_panel);
    stroke_rect(&mut img, cx, cy, cw, ch, p.border);

    // Subtle modular corner accent ticks (top-left amber, bottom-right cyan)
    fill_rect(&mut img, cx, cy, 24, 2, p.accent_amber);
    fill_rect(&mut img, cx, cy, 2, 24, p.accent_amber);
    fill_rect(&mut img, cx + cw - 24, cy + ch - 2, 24, 2, p.accent_cyan);
    fill_rect(&mut img, cx + cw - 2, cy + ch - 24, 2, 24, p.accent_cyan);

    // Top section: Cover + Track Metadata
    let top_x = cx + inner_pad;
    let top_y = cy + inner_pad;
    blit_cover(&mut img, top_x, top_y, cover_side, input);

    let meta_x = (top_x + cover_side + 24) as f32;
    let meta_max_w = (cx + cw - inner_pad) as f32 - meta_x;
    let title_lines = wrap_text_lines(&input.track.title, 30.0, meta_max_w);
    let mut ty = top_y as f32 + 36.0;
    for line in title_lines.iter().take(2) {
        draw_text_line(&mut img, meta_x, ty, line, 30.0, p.text_primary);
        ty += 36.0;
    }

    ty += 6.0;
    let artist_lines = wrap_text_lines(&input.track.artist, 22.0, meta_max_w);
    if let Some(first) = artist_lines.first() {
        draw_text_line(&mut img, meta_x, ty, first, 22.0, p.accent_cyan);
        ty += 30.0;
    }

    let album_line = match (&input.track.album, input.track.year) {
        (Some(alb), Some(yr)) if !alb.is_empty() => format!("{alb} ({yr})"),
        (Some(alb), None) if !alb.is_empty() => alb.clone(),
        (None, Some(yr)) => format!("{yr}"),
        _ => String::new(),
    };
    if !album_line.is_empty() {
        let alb_wrapped = wrap_text_lines(&album_line, 16.5, meta_max_w);
        if let Some(first) = alb_wrapped.first() {
            draw_text_line(&mut img, meta_x, ty, first, 16.5, p.text_muted);
        }
    }

    // Technical spec pills near bottom of cover row
    let pill_y = top_y + cover_side - 28;
    let mut pill_x = meta_x as i32;
    let mut pills = vec![(input.track.format.badge().to_owned(), p.accent_green)];
    if let Some(sr) = input.track.sample_rate_hz {
        pills.push((format!("{:.1}kHz", sr as f64 / 1000.0), p.accent_cyan));
    }
    if let Some(br) = input.track.bitrate_kbps {
        pills.push((format!("{br}kbps"), p.text_muted));
    }
    for (label, color) in pills {
        let pw = (measure_text_width(&label, 14.0).ceil() as i32 + 16).max(48);
        fill_rect(&mut img, pill_x, pill_y, pw, 24, p.bg_recessed);
        stroke_rect(&mut img, pill_x, pill_y, pw, 24, p.border);
        draw_text_line(
            &mut img,
            (pill_x + 8) as f32,
            (pill_y + 17) as f32,
            &label,
            14.0,
            color,
        );
        pill_x += pw + 8;
    }

    // Middle section: Lyric Quote Box
    if has_quotes {
        let qx = top_x;
        let qy = top_y + cover_side + 22;
        let qw = cw - inner_pad * 2;
        let qh = quote_box_h + 18;
        fill_rect(&mut img, qx, qy, qw, qh, p.bg_recessed);
        stroke_rect(&mut img, qx, qy, qw, qh, p.border);
        // 3px amber vertical accent bar on left
        fill_rect(&mut img, qx, qy, 3, qh, p.accent_amber);

        let mut cur_y = (qy + 34) as f32;
        for (orig_lines, tr_lines) in &wrapped_quotes {
            for line in orig_lines {
                draw_text_line(
                    &mut img,
                    (qx + 20) as f32,
                    cur_y,
                    line,
                    24.0,
                    p.text_primary,
                );
                cur_y += 32.0;
            }
            for tline in tr_lines {
                draw_text_line(
                    &mut img,
                    (qx + 20) as f32,
                    cur_y - 2.0,
                    tline,
                    17.5,
                    p.accent_cyan,
                );
                cur_y += 24.0;
            }
            cur_y += 12.0;
        }
    }

    // Bottom footer strip: 20-bar mini spectrum silhouette + `// moeMusic` badge
    let fy = cy + ch - inner_pad - 24;
    let bar_w = 6;
    let bar_gap = 3;
    for (i, &lvl) in input.levels.iter().enumerate() {
        // Fallback pleasing silhouette if paused (all zeros)
        let v = if lvl > 0.02 {
            lvl.clamp(0.08, 1.0)
        } else {
            ((i as f32 * 0.65).sin().abs() * 0.65 + 0.18).clamp(0.15, 0.85)
        };
        let bh = (v * 20.0).round() as i32;
        let bx = top_x + i as i32 * (bar_w + bar_gap);
        let bc = if v > 0.72 {
            p.accent_amber
        } else if v > 0.42 {
            p.accent_green
        } else {
            p.accent_cyan
        };
        fill_rect(&mut img, bx, fy + (20 - bh), bar_w, bh.max(2), bc);
    }

    let badge = "// moeMusic";
    let bw = measure_text_width(badge, 16.0);
    draw_text_line(
        &mut img,
        (cx + cw - inner_pad) as f32 - bw,
        (fy + 16) as f32,
        badge,
        16.0,
        p.accent_amber,
    );

    let w = img.width() as usize;
    let h = img.height() as usize;
    (w, h, img.into_raw())
}

/// Renders the share card directly to PNG bytes.
pub fn render_share_card_png(input: &ShareCardInput) -> Result<Vec<u8>, String> {
    let (w, h, raw) = render_share_card_rgba(input);
    let img = RgbaImage::from_raw(w as u32, h as u32, raw)
        .ok_or_else(|| "failed to construct share card RGBA buffer".to_owned())?;
    let mut cursor = Cursor::new(Vec::new());
    img.write_to(&mut cursor, ImageFormat::Png)
        .map_err(|err| format!("failed to encode share card PNG: {err}"))?;
    Ok(cursor.into_inner())
}

/// Copies PNG bytes to the system clipboard using native OS tooling (zero extra crates).
pub fn copy_png_to_clipboard(png_bytes: &[u8]) -> Result<(), String> {
    let tmp_path = std::env::temp_dir().join(format!("moemusic-share-{}.png", std::process::id()));
    std::fs::write(&tmp_path, png_bytes)
        .map_err(|err| format!("failed to write temp PNG: {err}"))?;

    #[cfg(target_os = "macos")]
    {
        let escaped = tmp_path.display().to_string().replace('"', "\\\"");
        let script = format!(
            "set the clipboard to (read (POSIX file \"{escaped}\") as \u{00AB}class PNGf\u{00BB})"
        );
        let status = moemusic_core::hidden_std_command("osascript")
            .args(["-e", &script])
            .stdin(std::process::Stdio::null())
            .status()
            .map_err(|err| format!("osascript failed: {err}"))?;
        let _ = std::fs::remove_file(&tmp_path);
        if status.success() {
            Ok(())
        } else {
            Err("macOS clipboard copy failed".to_owned())
        }
    }

    #[cfg(target_os = "linux")]
    {
        use std::process::Stdio;
        let try_wl = moemusic_core::hidden_std_command("wl-copy")
            .args(["--type", "image/png"])
            .stdin(Stdio::piped())
            .spawn();
        if let Ok(mut child) = try_wl {
            if let Some(mut stdin) = child.stdin.take() {
                let _ = std::io::Write::write_all(&mut stdin, png_bytes);
            }
            if child.wait().is_ok_and(|s| s.success()) {
                let _ = std::fs::remove_file(&tmp_path);
                return Ok(());
            }
        }
        let try_xclip = moemusic_core::hidden_std_command("xclip")
            .args(["-selection", "clipboard", "-t", "image/png", "-i"])
            .arg(&tmp_path)
            .stdin(Stdio::null())
            .status();
        let _ = std::fs::remove_file(&tmp_path);
        if try_xclip.is_ok_and(|s| s.success()) {
            Ok(())
        } else {
            Err("clipboard copy requires wl-copy (Wayland) or xclip (X11)".to_owned())
        }
    }

    #[cfg(target_os = "windows")]
    {
        let _ = std::fs::remove_file(&tmp_path);
        Err("PNG clipboard copy not yet implemented on Windows (use SAVE PNG)".to_owned())
    }
}

/// Saves the rendered PNG card into `Pictures/moeMusic/<Artist> - <Title>.png`.
pub fn save_share_card_png(
    png_bytes: &[u8],
    track: &TrackMeta,
    fallback_dir: &Path,
) -> Result<PathBuf, String> {
    let base_dir = directories::UserDirs::new()
        .and_then(|u| u.picture_dir().map(|p| p.join("moeMusic")))
        .unwrap_or_else(|| fallback_dir.to_path_buf());
    std::fs::create_dir_all(&base_dir)
        .map_err(|err| format!("failed to create {}: {err}", base_dir.display()))?;

    let artist = sanitize_path_component(&track.artist, "Unknown Artist");
    let title = sanitize_path_component(&track.title, "Track");
    let file_name = format!("{artist} - {title}.png");
    let mut target = base_dir.join(&file_name);
    let mut counter = 2u32;
    while target.exists() {
        target = base_dir.join(format!("{artist} - {title} ({counter}).png"));
        counter += 1;
    }
    std::fs::write(&target, png_bytes)
        .map_err(|err| format!("failed to save PNG {}: {err}", target.display()))?;
    Ok(target)
}

#[cfg(test)]
mod tests {
    use super::*;
    use moemusic_core::{AudioFormat, SourceKind, TrackId};

    fn sample_track() -> TrackMeta {
        TrackMeta {
            id: TrackId::from("share-1"),
            title: "Resonance".to_owned(),
            artist: "HOME".to_owned(),
            album_artist: None,
            album: Some("Odyssey".to_owned()),
            track_number: Some(8),
            disc_number: None,
            year: Some(2014),
            duration_secs: Some(212.0),
            format: AudioFormat::Flac,
            bitrate_kbps: Some(980),
            sample_rate_hz: Some(44_100),
            path_or_uri: "/music/resonance.flac".to_owned(),
            source: SourceKind::Local,
            has_cover: false,
            has_lyrics: true,
        }
    }

    #[test]
    fn renders_valid_png_for_track_only_and_lyric_quote_cards() {
        let preset = ThemePreset::ModularDark;
        let base = ShareCardInput {
            track: sample_track(),
            palette: preset.palette(),
            theme_preset: preset,
            cover_mode: PlayerCoverMode::ThemeTinted,
            cover_tint_strength: 0.45,
            cover_rgba: None,
            cover_braille: None,
            quote_lines: Vec::new(),
            levels: [0.0; LEVEL_BARS],
        };

        let png_only = render_share_card_png(&base).unwrap();
        assert!(png_only.starts_with(b"\x89PNG\r\n\x1a\n"));
        assert!(png_only.len() > 256);

        let mut with_quote = base;
        with_quote.quote_lines = vec![
            (
                "Midnight echoes across the analog horizon".to_owned(),
                Some("Translated second line".to_owned()),
            ),
            ("Drifting softly into static".to_owned(), None),
        ];
        let png_quote = render_share_card_png(&with_quote).unwrap();
        assert!(png_quote.starts_with(b"\x89PNG\r\n\x1a\n"));
        assert!(png_quote.len() > 256);
    }
}
