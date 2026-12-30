use eframe::egui::{self, Color32, CornerRadius, Pos2, Rect, Sense, Stroke, Vec2};
use moemusic_core::{
    AudioTelemetry, LEVEL_BARS, LyricsBackdropMode, PlaybackStatus, SyncedLine, VisualizerMode,
    WAVEFORM_SAMPLES, active_line_index,
};

use crate::theme::{AppPalette, ThemePreset, border_stroke};

const XY_TRAIL_FRAMES: usize = 3;

/// Context passed to the `LYRIC` timestamp-driven visualizer.
pub struct LyricVisualizerContext<'a> {
    pub synced: &'a [SyncedLine],
    pub position_secs: f64,
    pub offset_secs: f64,
}

/// Applies a fast 3-stop palette tint derived from the active `AppPalette` to RGBA8 pixels,
/// smoothly blended with the original color by `strength` (`0.0..=1.0`).
pub fn apply_theme_tint(
    rgba: &[u8],
    palette: &AppPalette,
    preset: ThemePreset,
    strength: f32,
) -> Vec<u8> {
    let s = strength.clamp(0.0, 1.0);
    if s <= 0.001 {
        return rgba.to_vec();
    }

    let (shadow, mid, highlight) = if preset == ThemePreset::PaperLight {
        (
            palette.text_primary,
            palette.accent_cyan,
            palette.bg_recessed,
        )
    } else {
        (palette.bg_deep, palette.accent_cyan, palette.accent_amber)
    };

    let mut out = Vec::with_capacity(rgba.len());
    for px in rgba.as_chunks::<4>().0 {
        let r = f32::from(px[0]) / 255.0;
        let g = f32::from(px[1]) / 255.0;
        let b = f32::from(px[2]) / 255.0;
        let a = px[3];

        let luma = (0.299 * r + 0.587 * g + 0.114 * b).clamp(0.0, 1.0);
        let (tr, tg, tb) = if luma < 0.5 {
            let t = luma * 2.0;
            lerp_color_f32(shadow, mid, t)
        } else {
            let t = (luma - 0.5) * 2.0;
            lerp_color_f32(mid, highlight, t)
        };

        let nr = ((r * (1.0 - s) + tr * s).clamp(0.0, 1.0) * 255.0).round() as u8;
        let ng = ((g * (1.0 - s) + tg * s).clamp(0.0, 1.0) * 255.0).round() as u8;
        let nb = ((b * (1.0 - s) + tb * s).clamp(0.0, 1.0) * 255.0).round() as u8;
        out.extend_from_slice(&[nr, ng, nb, a]);
    }
    out
}

fn lerp_color_f32(a: Color32, b: Color32, t: f32) -> (f32, f32, f32) {
    let t = t.clamp(0.0, 1.0);
    let ar = f32::from(a.r()) / 255.0;
    let ag = f32::from(a.g()) / 255.0;
    let ab = f32::from(a.b()) / 255.0;
    let br = f32::from(b.r()) / 255.0;
    let bg = f32::from(b.g()) / 255.0;
    let bb = f32::from(b.b()) / 255.0;
    (ar + (br - ar) * t, ag + (bg - ag) * t, ab + (bb - ab) * t)
}

fn with_alpha(c: Color32, alpha: u8) -> Color32 {
    Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), alpha)
}

/// Persistent animation state for the 6 modular audio visualizers (30/60 fps).
pub struct PlayerVisualizerState {
    smooth_wave_l: [f32; WAVEFORM_SAMPLES],
    smooth_wave_r: [f32; WAVEFORM_SAMPLES],
    prev_wave_l: [f32; WAVEFORM_SAMPLES],
    prev_wave_r: [f32; WAVEFORM_SAMPLES],
    xy_history: Vec<[(f32, f32); WAVEFORM_SAMPLES]>,
    peak_hold: [f32; LEVEL_BARS],
    smoothed_levels: [f32; LEVEL_BARS],
    bass_pulse: f32,
    last_lyric_idx: Option<usize>,
    lyric_burst: f32,
    tape_angle: f32,
    tape_velocity: f32,
    tape_rms: f32,
}

impl Default for PlayerVisualizerState {
    fn default() -> Self {
        Self {
            smooth_wave_l: [0.0; WAVEFORM_SAMPLES],
            smooth_wave_r: [0.0; WAVEFORM_SAMPLES],
            prev_wave_l: [0.0; WAVEFORM_SAMPLES],
            prev_wave_r: [0.0; WAVEFORM_SAMPLES],
            xy_history: Vec::with_capacity(XY_TRAIL_FRAMES),
            peak_hold: [0.0; LEVEL_BARS],
            smoothed_levels: [0.0; LEVEL_BARS],
            bass_pulse: 0.0,
            last_lyric_idx: None,
            lyric_burst: 0.0,
            tape_angle: 0.0,
            tape_velocity: 0.0,
            tape_rms: 0.0,
        }
    }
}

impl PlayerVisualizerState {
    /// Updates peak-hold decay, ghost waveform, vectorscope trails, and lyric-trigger impulse.
    /// Returns `true` if any visualizer element is still actively animating/decaying.
    pub fn step(
        &mut self,
        tel: &AudioTelemetry,
        lyric_ctx: Option<&LyricVisualizerContext<'_>>,
        dt: f32,
    ) -> bool {
        let playing = tel.status == PlaybackStatus::Playing;
        let decay = (-dt * 8.0).exp();
        let peak_decay = dt * 0.55;
        let mut active = playing;

        for i in 0..LEVEL_BARS {
            let target = if playing {
                tel.levels[i].clamp(0.0, 1.0)
            } else {
                0.0
            };
            if target > self.smoothed_levels[i] {
                self.smoothed_levels[i] = self.smoothed_levels[i] * 0.25 + target * 0.75;
            } else {
                self.smoothed_levels[i] *= decay;
                if self.smoothed_levels[i] < 0.005 {
                    self.smoothed_levels[i] = 0.0;
                }
            }

            if self.smoothed_levels[i] >= self.peak_hold[i] {
                self.peak_hold[i] = self.smoothed_levels[i];
            } else {
                self.peak_hold[i] = (self.peak_hold[i] - peak_decay).max(0.0);
            }

            if self.smoothed_levels[i] > 0.0 || self.peak_hold[i] > 0.0 {
                active = true;
            }
        }

        let bass_raw = (self.smoothed_levels[0]
            + self.smoothed_levels[1]
            + self.smoothed_levels[2]
            + self.smoothed_levels[3])
            * 0.25;
        self.bass_pulse = self.bass_pulse * 0.65 + bass_raw * 0.35;
        if self.bass_pulse < 0.005 {
            self.bass_pulse = 0.0;
        } else {
            active = true;
        }

        // Update lyric timestamp trigger impulse (~0.45s exponential decay).
        if let Some(lctx) = lyric_ctx
            && !lctx.synced.is_empty()
        {
            let cur_idx = active_line_index(lctx.synced, lctx.position_secs, lctx.offset_secs);
            if cur_idx != self.last_lyric_idx {
                if cur_idx.is_some() {
                    self.lyric_burst = 1.0;
                }
                self.last_lyric_idx = cur_idx;
            }
        } else {
            self.last_lyric_idx = None;
        }
        if self.lyric_burst > 0.005 {
            self.lyric_burst *= (-dt * 5.2).exp();
            if self.lyric_burst < 0.005 {
                self.lyric_burst = 0.0;
            } else {
                active = true;
            }
        }

        if playing {
            // Snapshot previous smoothed wave for ghost trail, then apply gentle temporal + 3-tap spatial smoothing.
            self.prev_wave_l = self.smooth_wave_l;
            self.prev_wave_r = self.smooth_wave_r;

            let blend = (1.0 - (-dt * 28.0).exp()).clamp(0.25, 0.48);
            let mut tmp_l = [0.0_f32; WAVEFORM_SAMPLES];
            let mut tmp_r = [0.0_f32; WAVEFORM_SAMPLES];
            for i in 0..WAVEFORM_SAMPLES {
                let prev_i = i.saturating_sub(1);
                let next_i = (i + 1).min(WAVEFORM_SAMPLES - 1);
                let spat_l = 0.25 * tel.waveform_l[prev_i]
                    + 0.50 * tel.waveform_l[i]
                    + 0.25 * tel.waveform_l[next_i];
                let spat_r = 0.25 * tel.waveform_r[prev_i]
                    + 0.50 * tel.waveform_r[i]
                    + 0.25 * tel.waveform_r[next_i];
                tmp_l[i] = self.smooth_wave_l[i] + (spat_l - self.smooth_wave_l[i]) * blend;
                tmp_r[i] = self.smooth_wave_r[i] + (spat_r - self.smooth_wave_r[i]) * blend;
            }
            self.smooth_wave_l = tmp_l;
            self.smooth_wave_r = tmp_r;

            let mut frame_xy = [(0.0_f32, 0.0_f32); WAVEFORM_SAMPLES];
            for (i, slot) in frame_xy.iter_mut().enumerate() {
                *slot = (self.smooth_wave_l[i], self.smooth_wave_r[i]);
            }
            if self.xy_history.len() >= XY_TRAIL_FRAMES {
                self.xy_history.remove(0);
            }
            self.xy_history.push(frame_xy);
        } else if !self.xy_history.is_empty() {
            self.xy_history.clear();
            self.smooth_wave_l = [0.0; WAVEFORM_SAMPLES];
            self.smooth_wave_r = [0.0; WAVEFORM_SAMPLES];
            self.prev_wave_l = [0.0; WAVEFORM_SAMPLES];
            self.prev_wave_r = [0.0; WAVEFORM_SAMPLES];
        }

        // Reel-to-reel tape spindle inertia: smooth acceleration on play, smooth deceleration on pause.
        let target_vel = if playing { 1.0 } else { 0.0 };
        let vel_rate = if playing { 6.0 } else { 4.2 };
        let vel_alpha = 1.0 - (-dt * vel_rate).exp();
        self.tape_velocity += (target_vel - self.tape_velocity) * vel_alpha;
        if !playing && self.tape_velocity < 0.005 {
            self.tape_velocity = 0.0;
        } else if self.tape_velocity > 0.0 {
            self.tape_angle =
                (self.tape_angle + self.tape_velocity * dt * 2.6).rem_euclid(std::f32::consts::TAU);
            active = true;
        }
        let rms_target = if playing {
            self.smoothed_levels.iter().copied().sum::<f32>() / LEVEL_BARS as f32
        } else {
            0.0
        };
        self.tape_rms = self.tape_rms * 0.72 + rms_target * 0.28;

        active
    }

    /// Paints the selected audio visualizer inside a sharp recessed modular frame.
    pub fn render(
        &self,
        ui: &mut egui::Ui,
        palette: &AppPalette,
        mode: VisualizerMode,
        tel: &AudioTelemetry,
        lyric_ctx: Option<&LyricVisualizerContext<'_>>,
        height: f32,
    ) {
        if mode == VisualizerMode::Off {
            return;
        }

        let width = ui.available_width().max(120.0);
        let (rect, _) = ui.allocate_exact_size(Vec2::new(width, height), Sense::hover());
        let painter = ui.painter_at(rect);

        painter.rect_filled(rect, CornerRadius::ZERO, palette.bg_recessed);
        painter.rect_stroke(
            rect,
            CornerRadius::ZERO,
            border_stroke(palette.border),
            egui::StrokeKind::Inside,
        );

        let inner = rect.shrink(6.0);
        match mode {
            VisualizerMode::Scope => self.paint_scope(&painter, inner, palette, tel),
            VisualizerMode::Lissajous => self.paint_lissajous(&painter, inner, palette),
            VisualizerMode::BrailleMatrix => self.paint_matrix(&painter, inner, palette),
            VisualizerMode::Radial => self.paint_radial(&painter, inner, palette),
            VisualizerMode::LyricPulse => {
                self.paint_lyric_pulse(&painter, inner, palette, lyric_ctx)
            }
            VisualizerMode::TapeDeck => self.paint_tape_deck(&painter, inner, palette, tel),
            VisualizerMode::Off => {}
        }
    }

    fn paint_tape_deck(
        &self,
        painter: &egui::Painter,
        rect: Rect,
        palette: &AppPalette,
        tel: &AudioTelemetry,
    ) {
        let w = rect.width().max(60.0);
        let h = rect.height().max(54.0);
        let playing = tel.status == PlaybackStatus::Playing;
        let progress = if tel.duration_secs > 0.0 {
            (tel.position_secs / tel.duration_secs).clamp(0.0, 1.0) as f32
        } else {
            0.0
        };

        // Recessed deck chassis window with crisp 1px border + 4 corner screws.
        let deck_rect = Rect::from_min_max(
            Pos2::new(rect.left(), rect.top()),
            Pos2::new(rect.right(), rect.bottom() - 10.0),
        );
        painter.rect_filled(deck_rect, CornerRadius::ZERO, palette.bg_deep);
        painter.rect_stroke(
            deck_rect,
            CornerRadius::ZERO,
            border_stroke(palette.border),
            egui::StrokeKind::Inside,
        );

        let screw_c = with_alpha(palette.text_muted, 110);
        for (sx, sy) in [
            (deck_rect.left() + 4.0, deck_rect.top() + 4.0),
            (deck_rect.right() - 6.0, deck_rect.top() + 4.0),
            (deck_rect.left() + 4.0, deck_rect.bottom() - 6.0),
            (deck_rect.right() - 6.0, deck_rect.bottom() - 6.0),
        ] {
            painter.rect_filled(
                Rect::from_min_size(Pos2::new(sx, sy), Vec2::splat(2.0)),
                CornerRadius::ZERO,
                screw_c,
            );
        }

        // Top corner micro-labels (sample rate / tape type on left, progress % on right).
        let left_tag = if tel.sample_rate_hz > 0 {
            format!("{:.1}k // CHROME", tel.sample_rate_hz as f32 / 1000.0)
        } else {
            "TYPE II // CHROME".to_owned()
        };
        let right_tag = format!("{:03}%", (progress * 100.0).round() as u32);
        let micro_font = egui::FontId::new(8.5, egui::FontFamily::Monospace);
        painter.text(
            Pos2::new(deck_rect.left() + 9.0, deck_rect.top() + 4.0),
            egui::Align2::LEFT_TOP,
            left_tag,
            micro_font.clone(),
            with_alpha(palette.text_muted, 175),
        );
        painter.text(
            Pos2::new(deck_rect.right() - 9.0, deck_rect.top() + 4.0),
            egui::Align2::RIGHT_TOP,
            right_tag,
            micro_font,
            if playing {
                palette.accent_amber
            } else {
                palette.text_muted
            },
        );

        // Two tape reels: left supply shrinks as progress grows, right take-up grows.
        let deck_h = deck_rect.height().max(36.0);
        let hub_r = (deck_h * 0.14).clamp(6.0, 10.0);
        let min_tape_r = hub_r + 3.0;
        let max_tape_r = (deck_h * 0.34).min(w * 0.21).max(min_tape_r + 4.0);
        let left_r = max_tape_r - (max_tape_r - min_tape_r) * progress;
        let right_r = min_tape_r + (max_tape_r - min_tape_r) * progress;

        let reel_y = deck_rect.top() + deck_h * 0.50;
        let reel_dx = (w * 0.24).max(max_tape_r + 8.0).min(w * 0.36);
        let left_c = Pos2::new(deck_rect.center().x - reel_dx, reel_y);
        let right_c = Pos2::new(deck_rect.center().x + reel_dx, reel_y);

        // Realistic constant-linear-speed angle ratio (emptier reel spins faster).
        let left_ang = self.tape_angle * (1.0 + progress * 0.45);
        let right_ang = self.tape_angle * (1.45 - progress * 0.45);

        let draw_reel = |center: Pos2, tape_r: f32, angle: f32, rim_color: Color32| {
            // Wound tape pack fill + outer rim.
            painter.circle_filled(center, tape_r, with_alpha(rim_color, 34));
            painter.circle_stroke(
                center,
                tape_r,
                Stroke::new(1.0_f32, with_alpha(rim_color, 185)),
            );
            // Subtle mid-pack groove ring when tape is thick enough.
            if tape_r - hub_r > 6.0 {
                painter.circle_stroke(
                    center,
                    (tape_r + hub_r) * 0.5,
                    Stroke::new(0.8_f32, with_alpha(palette.border, 130)),
                );
            }
            // Inner spindle hub + 3 rotating spokes.
            painter.circle_filled(center, hub_r, palette.bg_recessed);
            painter.circle_stroke(center, hub_r, Stroke::new(1.0_f32, palette.border_active));
            let spoke_color = if playing {
                palette.accent_cyan
            } else {
                palette.text_primary
            };
            for k in 0..3 {
                let a = angle + k as f32 * (std::f32::consts::TAU / 3.0);
                let p0 = Pos2::new(center.x + a.cos() * 2.0, center.y + a.sin() * 2.0);
                let p1 = Pos2::new(
                    center.x + a.cos() * (hub_r - 1.0),
                    center.y + a.sin() * (hub_r - 1.0),
                );
                painter.line_segment([p0, p1], Stroke::new(1.4_f32, spoke_color));
            }
            painter.rect_filled(
                Rect::from_center_size(center, Vec2::splat(2.5)),
                CornerRadius::ZERO,
                palette.accent_amber,
            );
        };

        draw_reel(left_c, left_r, left_ang, palette.accent_amber);
        draw_reel(right_c, right_r, right_ang, palette.accent_cyan);

        // Lower guide pins, magnetic read head, and taut 1px tape strand.
        let guide_y = deck_rect.bottom() - 8.0;
        let left_pin = Pos2::new(left_c.x + max_tape_r * 0.35, guide_y);
        let right_pin = Pos2::new(right_c.x - max_tape_r * 0.35, guide_y);
        let head_c = Pos2::new(deck_rect.center().x, guide_y);

        let tape_c = with_alpha(palette.accent_amber, 165);
        let left_exit = Pos2::new(left_c.x, left_c.y + left_r);
        let right_exit = Pos2::new(right_c.x, right_c.y + right_r);
        painter.line_segment([left_exit, left_pin], Stroke::new(1.0_f32, tape_c));
        painter.line_segment([left_pin, right_pin], Stroke::new(1.0_f32, tape_c));
        painter.line_segment([right_pin, right_exit], Stroke::new(1.0_f32, tape_c));

        for pin in [left_pin, right_pin] {
            painter.rect_filled(
                Rect::from_center_size(pin, Vec2::splat(4.0)),
                CornerRadius::ZERO,
                palette.border_active,
            );
        }

        // Magnetic read head block + reactive micro-LED.
        let head_rect = Rect::from_center_size(head_c, Vec2::new(14.0, 6.0));
        painter.rect_filled(head_rect, CornerRadius::ZERO, palette.bg_recessed);
        painter.rect_stroke(
            head_rect,
            CornerRadius::ZERO,
            border_stroke(palette.border_active),
            egui::StrokeKind::Inside,
        );
        let led_alpha = if playing {
            (130.0 + self.tape_rms * 125.0).clamp(130.0, 255.0) as u8
        } else {
            55
        };
        let led_color = if playing {
            if self.tape_rms > 0.45 {
                with_alpha(palette.accent_amber, led_alpha)
            } else {
                with_alpha(palette.accent_green, led_alpha)
            }
        } else {
            with_alpha(palette.text_muted, led_alpha)
        };
        painter.rect_filled(
            Rect::from_center_size(Pos2::new(head_c.x, head_c.y - 8.0), Vec2::splat(4.0)),
            CornerRadius::ZERO,
            led_color,
        );

        // Crisp stereo L/R level bar strip along the bottom edge of the tape deck chassis.
        let bar_y = deck_rect.bottom() + 4.0;
        let half_w = (w * 0.5 - 12.0).max(16.0);
        let lvl_l = (self.smoothed_levels[0]
            + self.smoothed_levels[2]
            + self.smoothed_levels[4]
            + self.smoothed_levels[6])
            * 0.25;
        let lvl_r = (self.smoothed_levels[1]
            + self.smoothed_levels[3]
            + self.smoothed_levels[5]
            + self.smoothed_levels[7])
            * 0.25;
        let segs = 12usize;
        let seg_gap = 2.0;
        let seg_w = ((half_w - seg_gap * (segs as f32 - 1.0)) / segs as f32).max(2.0);
        let active_l = (lvl_l.clamp(0.0, 1.0) * segs as f32).round() as usize;
        let active_r = (lvl_r.clamp(0.0, 1.0) * segs as f32).round() as usize;

        for s in 0..segs {
            let x_l = rect.center().x - 4.0 - (s as f32 + 1.0) * seg_w - s as f32 * seg_gap;
            let x_r = rect.center().x + 4.0 + s as f32 * (seg_w + seg_gap);
            let seg_color_l = if s < active_l {
                if s >= segs - 2 {
                    palette.accent_amber
                } else {
                    palette.accent_cyan
                }
            } else {
                with_alpha(palette.border, 90)
            };
            let seg_color_r = if s < active_r {
                if s >= segs - 2 {
                    palette.accent_amber
                } else {
                    palette.accent_cyan
                }
            } else {
                with_alpha(palette.border, 90)
            };
            painter.rect_filled(
                Rect::from_min_size(Pos2::new(x_l, bar_y), Vec2::new(seg_w, 4.0)),
                CornerRadius::ZERO,
                seg_color_l,
            );
            painter.rect_filled(
                Rect::from_min_size(Pos2::new(x_r, bar_y), Vec2::new(seg_w, 4.0)),
                CornerRadius::ZERO,
                seg_color_r,
            );
        }
        let _ = h;
    }

    fn paint_scope(
        &self,
        painter: &egui::Painter,
        rect: Rect,
        palette: &AppPalette,
        _tel: &AudioTelemetry,
    ) {
        let grid_c = with_alpha(palette.border, 130);
        let mid_y = rect.center().y;
        painter.line_segment(
            [
                Pos2::new(rect.left(), mid_y),
                Pos2::new(rect.right(), mid_y),
            ],
            Stroke::new(1.0_f32, grid_c),
        );
        for frac in [0.25_f32, 0.5, 0.75] {
            let x = rect.left() + rect.width() * frac;
            painter.line_segment(
                [Pos2::new(x, rect.top()), Pos2::new(x, rect.bottom())],
                Stroke::new(1.0_f32, with_alpha(palette.border, 80)),
            );
        }

        // Rising zero-crossing trigger near the middle of the first half with linear sub-sample interpolation.
        let mut trig = 0usize;
        let mut frac_offset = 0.0_f32;
        let search_start = WAVEFORM_SAMPLES / 8;
        let search_end = WAVEFORM_SAMPLES / 2;
        for i in search_start.max(1)..search_end {
            let prev = (self.smooth_wave_l[i - 1] + self.smooth_wave_r[i - 1]) * 0.5;
            let curr = (self.smooth_wave_l[i] + self.smooth_wave_r[i]) * 0.5;
            if prev <= 0.0 && curr > 0.0 {
                trig = i - 1;
                let denom = (curr - prev).max(1e-6);
                frac_offset = (-prev / denom).clamp(0.0, 1.0);
                break;
            }
        }

        let visible = (WAVEFORM_SAMPLES - trig).saturating_sub(1);
        if visible < 2 {
            return;
        }
        let amp = rect.height() * 0.42;
        let step_x = rect.width() / (visible - 1) as f32;

        let sample_interp = |buf: &[f32; WAVEFORM_SAMPLES], i: usize| -> f32 {
            let idx = trig + i;
            let a = buf[idx];
            let b = buf[(idx + 1).min(WAVEFORM_SAMPLES - 1)];
            a + (b - a) * frac_offset
        };

        // 1. Subtle ghost persistence trail (~35% alpha).
        let ghost_pts: Vec<Pos2> = (0..visible)
            .map(|i| {
                let s = (sample_interp(&self.prev_wave_l, i) + sample_interp(&self.prev_wave_r, i))
                    * 0.5;
                Pos2::new(rect.left() + i as f32 * step_x, mid_y - s * amp)
            })
            .collect();
        painter.add(egui::Shape::line(
            ghost_pts,
            Stroke::new(1.0_f32, with_alpha(palette.accent_cyan, 88)),
        ));

        // 2. Delicate stereo-side shadow ((L - R) * 0.5, ~35% alpha amber).
        let side_pts: Vec<Pos2> = (0..visible)
            .map(|i| {
                let s = (sample_interp(&self.smooth_wave_l, i)
                    - sample_interp(&self.smooth_wave_r, i))
                    * 0.5;
                Pos2::new(rect.left() + i as f32 * step_x, mid_y - s * amp)
            })
            .collect();
        painter.add(egui::Shape::line(
            side_pts,
            Stroke::new(1.0_f32, with_alpha(palette.accent_amber, 90)),
        ));

        // 3. Primary silky mono/mid CRT trace ((L + R) * 0.5, 1.8px cyan).
        let mid_pts: Vec<Pos2> = (0..visible)
            .map(|i| {
                let s = (sample_interp(&self.smooth_wave_l, i)
                    + sample_interp(&self.smooth_wave_r, i))
                    * 0.5;
                Pos2::new(rect.left() + i as f32 * step_x, mid_y - s * amp)
            })
            .collect();
        painter.add(egui::Shape::line(
            mid_pts,
            Stroke::new(1.8_f32, palette.accent_cyan),
        ));
    }

    fn paint_lissajous(&self, painter: &egui::Painter, rect: Rect, palette: &AppPalette) {
        let center = rect.center();
        let outer_radius = rect.width().min(rect.height()) * 0.46;
        let plot_radius = outer_radius * 0.80;
        let axis_c = with_alpha(palette.border, 125);

        painter.line_segment(
            [
                Pos2::new(center.x - outer_radius, center.y),
                Pos2::new(center.x + outer_radius, center.y),
            ],
            Stroke::new(1.0_f32, axis_c),
        );
        painter.line_segment(
            [
                Pos2::new(center.x, center.y - outer_radius),
                Pos2::new(center.x, center.y + outer_radius),
            ],
            Stroke::new(1.0_f32, axis_c),
        );
        painter.circle_stroke(
            center,
            outer_radius,
            Stroke::new(1.0_f32, with_alpha(palette.border, 85)),
        );

        let inv_sqrt2 = std::f32::consts::FRAC_1_SQRT_2;
        let history_len = self.xy_history.len();

        for (age_idx, frame) in self.xy_history.iter().enumerate() {
            let is_newest = age_idx + 1 == history_len;
            let (alpha, width, base_color) = match history_len.saturating_sub(age_idx) {
                1 => (165u8, 1.25_f32, palette.accent_green),
                2 => (82u8, 1.0_f32, palette.accent_cyan),
                _ => (46u8, 1.0_f32, palette.accent_cyan),
            };
            let stroke_color = with_alpha(base_color, alpha);

            let mut pts = Vec::with_capacity(WAVEFORM_SAMPLES);
            for &(l, r) in frame {
                let x_ms = ((r - l) * inv_sqrt2).clamp(-1.0, 1.0);
                let y_ms = ((l + r) * inv_sqrt2).clamp(-1.0, 1.0);
                let p = Pos2::new(center.x + x_ms * plot_radius, center.y - y_ms * plot_radius);
                pts.push(p);
                if is_newest {
                    let energy = (x_ms * x_ms + y_ms * y_ms).sqrt();
                    let dot_color = if energy > 0.68 {
                        with_alpha(palette.accent_amber, 220)
                    } else {
                        with_alpha(palette.accent_green, 195)
                    };
                    painter.circle_filled(p, 1.5_f32, dot_color);
                }
            }
            painter.add(egui::Shape::line(pts, Stroke::new(width, stroke_color)));
        }
    }

    fn paint_matrix(&self, painter: &egui::Painter, rect: Rect, palette: &AppPalette) {
        let cols = LEVEL_BARS;
        let rows = 12usize;
        let col_gap = 2.0;
        let row_gap = 2.0;
        let cell_w =
            ((rect.width() - col_gap * (cols.saturating_sub(1) as f32)) / cols as f32).max(2.0);
        let cell_h =
            ((rect.height() - row_gap * (rows.saturating_sub(1) as f32)) / rows as f32).max(2.0);

        for c in 0..cols {
            let level = self.smoothed_levels[c].clamp(0.0, 1.0);
            let lit_rows = (level * rows as f32).round() as usize;
            let peak_row = ((self.peak_hold[c].clamp(0.0, 1.0)) * (rows.saturating_sub(1) as f32))
                .round() as usize;
            let x = rect.left() + c as f32 * (cell_w + col_gap);

            for r in 0..rows {
                let y = rect.bottom() - (r + 1) as f32 * cell_h - r as f32 * row_gap;
                let cell_rect = Rect::from_min_size(Pos2::new(x, y), Vec2::new(cell_w, cell_h));

                let color = if self.peak_hold[c] > 0.02 && r == peak_row {
                    palette.accent_amber
                } else if r < lit_rows {
                    let frac = r as f32 / (rows.saturating_sub(1) as f32);
                    if frac >= 0.78 {
                        palette.accent_amber
                    } else if frac >= 0.45 {
                        palette.accent_green
                    } else {
                        palette.accent_cyan
                    }
                } else {
                    with_alpha(palette.border, 55)
                };

                painter.rect_filled(cell_rect, CornerRadius::ZERO, color);
            }
        }
    }

    fn paint_radial(&self, painter: &egui::Painter, rect: Rect, palette: &AppPalette) {
        let center = rect.center();
        let max_r = rect.width().min(rect.height()) * 0.46;
        let base_r = max_r * 0.34;
        let pulse_r = base_r * (0.78 + self.bass_pulse * 0.36);

        for frac in [0.55_f32, 0.80, 1.0] {
            painter.circle_stroke(
                center,
                max_r * frac,
                Stroke::new(1.0_f32, with_alpha(palette.border, 85)),
            );
        }

        painter.circle_stroke(
            center,
            pulse_r,
            Stroke::new(1.5_f32, with_alpha(palette.accent_amber, 210)),
        );

        let mut poly_pts = Vec::with_capacity(LEVEL_BARS);
        let step = std::f32::consts::TAU / LEVEL_BARS as f32;

        for (i, &level) in self.smoothed_levels.iter().enumerate() {
            let angle = i as f32 * step - std::f32::consts::FRAC_PI_2;
            let (sin_a, cos_a) = angle.sin_cos();
            let val = level.clamp(0.0, 1.0);
            let r_outer = base_r + val * (max_r - base_r);
            let p_in = Pos2::new(center.x + cos_a * base_r, center.y + sin_a * base_r);
            let p_out = Pos2::new(center.x + cos_a * r_outer, center.y + sin_a * r_outer);

            let bar_color = if val > 0.72 {
                palette.accent_amber
            } else if val > 0.4 {
                palette.accent_green
            } else {
                palette.accent_cyan
            };
            painter.line_segment([p_in, p_out], Stroke::new(2.0_f32, bar_color));
            poly_pts.push(p_out);
        }

        if poly_pts.len() >= 3 {
            painter.add(egui::Shape::closed_line(
                poly_pts,
                Stroke::new(1.0_f32, with_alpha(palette.accent_cyan, 165)),
            ));
        }
    }

    fn paint_lyric_pulse(
        &self,
        painter: &egui::Painter,
        rect: Rect,
        palette: &AppPalette,
        lyric_ctx: Option<&LyricVisualizerContext<'_>>,
    ) {
        let mid_y = rect.center().y;
        let synced = lyric_ctx.map(|c| c.synced).unwrap_or(&[]);

        // Fallback mode when track has no synced `.lrc` timestamps.
        if synced.is_empty() {
            let bar_w = rect.width() / LEVEL_BARS as f32;
            for (i, &lvl) in self.smoothed_levels.iter().enumerate() {
                let h = (lvl * rect.height() * 0.42).max(1.5);
                let x = rect.left() + i as f32 * bar_w + 1.0;
                let w = (bar_w - 2.0).max(2.0);
                let color = if lvl > 0.65 {
                    palette.accent_amber
                } else {
                    palette.accent_cyan
                };
                painter.rect_filled(
                    Rect::from_min_max(Pos2::new(x, mid_y - h), Pos2::new(x + w, mid_y + h)),
                    CornerRadius::ZERO,
                    with_alpha(color, 185),
                );
            }
            painter.text(
                Pos2::new(rect.right() - 4.0, rect.top() + 8.0),
                egui::Align2::RIGHT_CENTER,
                "[NO SYNC LRC]",
                egui::FontId::new(9.5, egui::FontFamily::Monospace),
                palette.text_muted,
            );
            return;
        }

        let lctx = lyric_ctx.expect("non-empty synced");
        let eff_pos = lctx.position_secs + lctx.offset_secs;
        let active_idx = active_line_index(synced, lctx.position_secs, lctx.offset_secs);

        // Determine phrase timing & instrumental gap anticipation (> 4.0s before next entry).
        let (phrase_progress, time_to_next, is_gap, active_text) = match active_idx {
            None => {
                let first_t = synced[0].time_secs;
                let to_next = (first_t - eff_pos).max(0.0);
                (0.0_f32, Some(to_next), to_next > 0.2, "")
            }
            Some(idx) => {
                let cur_t = synced[idx].time_secs;
                let text = synced[idx].text.trim();
                if let Some(next_line) = synced.get(idx + 1) {
                    let span = (next_line.time_secs - cur_t).max(0.25);
                    let elapsed = (eff_pos - cur_t).max(0.0);
                    let to_next = (next_line.time_secs - eff_pos).max(0.0);
                    let prog = (elapsed / span).clamp(0.0, 1.0) as f32;
                    let gap = (span > 4.5 && elapsed > 3.5 && to_next > 0.4) || text.is_empty();
                    (prog, Some(to_next), gap, text)
                } else {
                    let prog = ((eff_pos - cur_t) / 4.0).clamp(0.0, 1.0) as f32;
                    (prog, None, false, text)
                }
            }
        };

        // 1. Expanding timestamp shockwave burst on every new `.lrc` line crossing.
        if self.lyric_burst > 0.02 {
            let expand = 1.0 - self.lyric_burst;
            let wave_rect = rect.shrink2(Vec2::new(
                rect.width() * 0.42 * (1.0 - expand),
                rect.height() * 0.42 * (1.0 - expand),
            ));
            let burst_alpha = (self.lyric_burst * 220.0).round() as u8;
            let burst_color = if self.lyric_burst > 0.5 {
                with_alpha(palette.accent_amber, burst_alpha)
            } else {
                with_alpha(palette.accent_cyan, burst_alpha)
            };
            painter.rect_stroke(
                wave_rect,
                CornerRadius::ZERO,
                Stroke::new(1.5_f32, burst_color),
                egui::StrokeKind::Inside,
            );
        }

        // 2. Instrumental gap anticipation HUD (converging charge bars + countdown).
        if is_gap && let Some(rem) = time_to_next {
            let charge = (1.0 - (rem / 5.0).clamp(0.0, 1.0)) as f32;
            let bar_h = 10.0;
            let half_w = rect.width() * 0.46;
            let fill_w = half_w * charge;

            let left_track = Rect::from_min_size(
                Pos2::new(rect.left() + 4.0, mid_y - bar_h * 0.5),
                Vec2::new(half_w - 4.0, bar_h),
            );
            let right_track = Rect::from_min_size(
                Pos2::new(rect.center().x + 2.0, mid_y - bar_h * 0.5),
                Vec2::new(half_w - 4.0, bar_h),
            );
            painter.rect_filled(left_track, CornerRadius::ZERO, palette.bg_panel);
            painter.rect_filled(right_track, CornerRadius::ZERO, palette.bg_panel);

            let left_fill = Rect::from_min_max(
                Pos2::new(
                    left_track.right() - fill_w.min(left_track.width()),
                    left_track.top(),
                ),
                left_track.right_bottom(),
            );
            let right_fill = Rect::from_min_max(
                right_track.left_top(),
                Pos2::new(
                    right_track.left() + fill_w.min(right_track.width()),
                    right_track.bottom(),
                ),
            );
            let bar_c = if rem < 1.2 {
                palette.accent_amber
            } else {
                palette.accent_cyan
            };
            painter.rect_filled(left_fill, CornerRadius::ZERO, bar_c);
            painter.rect_filled(right_fill, CornerRadius::ZERO, bar_c);

            painter.text(
                Pos2::new(rect.center().x, mid_y - 20.0),
                egui::Align2::CENTER_CENTER,
                format!("NEXT LINE IN {rem:04.1}s"),
                egui::FontId::new(11.0, egui::FontFamily::Monospace),
                palette.accent_amber,
            );
            return;
        }

        // 3. Phrase timeline sweep + syllable/character cadence needles.
        let timeline_y = rect.bottom() - 8.0;
        let timeline_rect = Rect::from_min_max(
            Pos2::new(rect.left() + 2.0, timeline_y),
            Pos2::new(rect.right() - 2.0, rect.bottom() - 2.0),
        );
        painter.rect_filled(timeline_rect, CornerRadius::ZERO, palette.bg_panel);
        let sweep_x = timeline_rect.left() + timeline_rect.width() * phrase_progress;
        painter.rect_filled(
            Rect::from_min_max(
                timeline_rect.left_top(),
                Pos2::new(sweep_x, timeline_rect.bottom()),
            ),
            CornerRadius::ZERO,
            palette.accent_amber,
        );

        let cadence_top = rect.top() + 18.0;
        let cadence_bot = timeline_y - 8.0;
        let cadence_mid = (cadence_top + cadence_bot) * 0.5;
        let max_needle = ((cadence_bot - cadence_top) * 0.46).max(6.0);

        let cols = LEVEL_BARS;
        let col_w = (rect.width() - 4.0) / cols as f32;
        let active_col = ((phrase_progress * cols as f32).floor() as usize).min(cols - 1);

        for (i, &lvl) in self.smoothed_levels.iter().enumerate() {
            let x = rect.left() + 2.0 + i as f32 * col_w + col_w * 0.5;
            let dist = (i as isize - active_col as isize).unsigned_abs();
            let focus_boost = match dist {
                0 => 1.0 + self.lyric_burst * 0.45,
                1 => 0.82,
                2 => 0.62,
                _ => 0.42,
            };
            let h = ((lvl * 0.85 + 0.12 + self.lyric_burst * 0.25) * focus_boost * max_needle)
                .clamp(2.0, max_needle);

            let color = if i == active_col {
                palette.accent_amber
            } else if i < active_col {
                palette.accent_green
            } else {
                with_alpha(palette.accent_cyan, 160)
            };

            painter.line_segment(
                [Pos2::new(x, cadence_mid - h), Pos2::new(x, cadence_mid + h)],
                Stroke::new(if i == active_col { 3.0_f32 } else { 1.8_f32 }, color),
            );
        }

        // Subtle phrase snippet & percentage in the top strip.
        let snippet: String = active_text.chars().take(28).collect();
        painter.text(
            Pos2::new(rect.left() + 4.0, rect.top() + 8.0),
            egui::Align2::LEFT_CENTER,
            snippet,
            egui::FontId::new(10.0, egui::FontFamily::Monospace),
            palette.text_primary,
        );
        painter.text(
            Pos2::new(rect.right() - 4.0, rect.top() + 8.0),
            egui::Align2::RIGHT_CENTER,
            format!("{:>3.0}%", phrase_progress * 100.0),
            egui::FontId::new(9.5, egui::FontFamily::Monospace),
            palette.accent_cyan,
        );
    }
}

#[derive(Clone, Copy)]
struct BackdropNode {
    x: f32,
    y: f32,
    vx: f32,
    vy: f32,
    size: f32,
}

/// Atmospheric low-contrast background visualizer painted behind the scrolling lyrics panel.
const RAIN_DROP_COUNT: usize = 22;

#[derive(Clone, Copy)]
struct RainDrop {
    x: f32,
    y: f32,
    base_speed: f32,
    trail_len: f32,
    band_idx: usize,
}

pub struct LyricsBackdropState {
    nodes: Vec<BackdropNode>,
    drops: [RainDrop; RAIN_DROP_COUNT],
    last_line_idx: Option<usize>,
    sonar_pulse: f32,
    scan_wave: f32,
    energy: f32,
    bass: f32,
}

impl Default for LyricsBackdropState {
    fn default() -> Self {
        let mut seed: u64 = 0x7A9E_1337_CAFE_BABE;
        let mut next_f32 = || -> f32 {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            ((seed >> 40) as f32) / ((1u64 << 24) as f32)
        };
        let mut nodes = Vec::with_capacity(18);
        for _ in 0..18 {
            nodes.push(BackdropNode {
                x: next_f32(),
                y: next_f32(),
                vx: (next_f32() - 0.5) * 0.045,
                vy: (next_f32() - 0.5) * 0.045,
                size: 1.5 + next_f32() * 1.1,
            });
        }
        let mut drops = [RainDrop {
            x: 0.0,
            y: 0.0,
            base_speed: 0.12,
            trail_len: 0.08,
            band_idx: 0,
        }; RAIN_DROP_COUNT];
        for (idx, drop) in drops.iter_mut().enumerate() {
            let col_center = (idx as f32 + 0.5) / RAIN_DROP_COUNT as f32;
            let jitter = (next_f32() - 0.5) * (0.65 / RAIN_DROP_COUNT as f32);
            *drop = RainDrop {
                x: (col_center + jitter).clamp(0.02, 0.98),
                y: next_f32(),
                base_speed: 0.075 + next_f32() * 0.095,
                trail_len: 0.055 + next_f32() * 0.065,
                band_idx: idx % LEVEL_BARS,
            };
        }
        Self {
            nodes,
            drops,
            last_line_idx: None,
            sonar_pulse: 0.0,
            scan_wave: 0.0,
            energy: 0.0,
            bass: 0.0,
        }
    }
}

impl LyricsBackdropState {
    /// Steps node drift and timestamp sonar pulse. Returns `true` if still animating.
    pub fn step(
        &mut self,
        tel: &AudioTelemetry,
        lctx: Option<&LyricVisualizerContext<'_>>,
        mode: LyricsBackdropMode,
        dt: f32,
    ) -> bool {
        if mode == LyricsBackdropMode::Off {
            self.sonar_pulse = 0.0;
            self.scan_wave = 0.0;
            return false;
        }
        let playing = tel.status == PlaybackStatus::Playing;
        let avg_lvl = if playing {
            tel.levels.iter().copied().sum::<f32>() / LEVEL_BARS as f32
        } else {
            0.0
        };
        let bass_lvl = if playing {
            (tel.levels[0] + tel.levels[1] + tel.levels[2] + tel.levels[3]) * 0.25
        } else {
            0.0
        };
        self.energy = self.energy * 0.80 + avg_lvl * 0.20;
        self.bass = self.bass * 0.78 + bass_lvl * 0.22;

        let mut triggered = false;
        let mut in_gap = false;
        if let Some(ctx) = lctx
            && !ctx.synced.is_empty()
        {
            let cur = active_line_index(ctx.synced, ctx.position_secs, ctx.offset_secs);
            if cur != self.last_line_idx {
                if cur.is_some() {
                    self.sonar_pulse = 1.0;
                    self.scan_wave = 1.0;
                    triggered = true;
                }
                self.last_line_idx = cur;
            }
            let eff = ctx.position_secs + ctx.offset_secs;
            in_gap = match cur {
                None => ctx.synced[0].time_secs - eff > 0.5,
                Some(idx) => ctx.synced.get(idx + 1).is_some_and(|n| {
                    (n.time_secs - ctx.synced[idx].time_secs) > 4.5
                        && (eff - ctx.synced[idx].time_secs) > 3.0
                }),
            };
        }

        if self.sonar_pulse > 0.005 {
            self.sonar_pulse *= (-dt * 2.8).exp();
            if self.sonar_pulse < 0.005 {
                self.sonar_pulse = 0.0;
            }
        }
        if self.scan_wave > 0.005 {
            self.scan_wave = (self.scan_wave - dt / 0.55).max(0.0);
        }

        if mode == LyricsBackdropMode::RhythmRain {
            if playing || self.scan_wave > 0.005 {
                let impulse = if triggered { 0.025 } else { 0.0 };
                for drop in &mut self.drops {
                    let band_energy = if playing {
                        tel.levels[drop.band_idx].clamp(0.0, 1.0)
                    } else {
                        0.0
                    };
                    let speed = drop.base_speed * (0.65 + 1.8 * band_energy);
                    drop.y += speed * dt + impulse + self.scan_wave * 0.08 * dt;
                    if drop.y > 1.08 {
                        drop.y -= 1.14;
                    }
                }
                return true;
            }
            return false;
        }

        if playing || self.sonar_pulse > 0.005 {
            let speed = 0.55 + self.energy * 2.2;
            for node in &mut self.nodes {
                if triggered {
                    let dx = node.x - 0.5;
                    let dy = node.y - 0.45;
                    let dist = (dx * dx + dy * dy).sqrt().max(0.05);
                    if dist < 0.45 {
                        node.vx += (dx / dist) * 0.03;
                        node.vy += (dy / dist) * 0.03;
                    }
                }
                if in_gap {
                    // Gently orbit toward center during instrumental breaks.
                    let dx = 0.5 - node.x;
                    let dy = 0.45 - node.y;
                    node.vx += (dx * 0.06 - dy * 0.04) * dt;
                    node.vy += (dy * 0.06 + dx * 0.04) * dt;
                }
                node.vx = (node.vx * 0.992).clamp(-0.14, 0.14);
                node.vy = (node.vy * 0.992).clamp(-0.14, 0.14);
                node.x += node.vx * speed * dt;
                node.y += node.vy * speed * dt;
                if node.x < 0.02 || node.x > 0.98 {
                    node.vx = -node.vx;
                    node.x = node.x.clamp(0.02, 0.98);
                }
                if node.y < 0.02 || node.y > 0.98 {
                    node.vy = -node.vy;
                    node.y = node.y.clamp(0.02, 0.98);
                }
            }
            return true;
        }
        false
    }

    /// Paints the low-contrast kinetic backdrop behind the scrolling lyrics.
    #[allow(clippy::too_many_arguments)]
    pub fn paint(
        &self,
        painter: &egui::Painter,
        rect: Rect,
        palette: &AppPalette,
        mode: LyricsBackdropMode,
        tel: &AudioTelemetry,
        lctx: Option<&LyricVisualizerContext<'_>>,
        active_y: Option<f32>,
    ) {
        if mode == LyricsBackdropMode::Off {
            return;
        }
        let phrase_progress = compute_phrase_progress(lctx);
        let focus_y = active_y.unwrap_or_else(|| rect.top() + rect.height() * 0.42);

        match mode {
            LyricsBackdropMode::Constellation => {
                self.paint_constellation(painter, rect, palette, phrase_progress, focus_y);
            }
            LyricsBackdropMode::Scanline => {
                self.paint_scanline(painter, rect, palette, tel, phrase_progress, focus_y);
            }
            LyricsBackdropMode::RhythmRain => {
                self.paint_rhythm_rain(painter, rect, palette, tel, focus_y);
            }
            LyricsBackdropMode::Off => {}
        }
    }

    fn paint_rhythm_rain(
        &self,
        painter: &egui::Painter,
        rect: Rect,
        palette: &AppPalette,
        tel: &AudioTelemetry,
        focus_y: f32,
    ) {
        let w = rect.width().max(1.0);
        let h = rect.height().max(1.0);
        let playing = tel.status == PlaybackStatus::Playing;

        for drop in &self.drops {
            let x = rect.left() + drop.x * w;
            let head_y = rect.top() + drop.y * h;
            let band_energy = if playing {
                tel.levels[drop.band_idx].clamp(0.0, 1.0)
            } else {
                0.0
            };
            let trail_px = (drop.trail_len * h * (0.85 + band_energy * 0.7)).clamp(14.0, 84.0);

            // 4 stepped 1px fading vertical trail segments above the square head.
            let segs = 4usize;
            let seg_len = trail_px / segs as f32;
            let base_c = if band_energy > 0.58 {
                palette.accent_amber
            } else {
                palette.accent_cyan
            };
            for s in 0..segs {
                let y0 = head_y - (s as f32) * seg_len;
                let y1 = head_y - ((s + 1) as f32) * seg_len;
                if y0 < rect.top() || y1 > rect.bottom() {
                    continue;
                }
                let fade = 1.0 - (s as f32 / segs as f32);
                let alpha = (fade * (22.0 + band_energy * 32.0)).clamp(6.0, 56.0) as u8;
                painter.line_segment(
                    [
                        Pos2::new(x, y0.clamp(rect.top(), rect.bottom())),
                        Pos2::new(x, y1.clamp(rect.top(), rect.bottom())),
                    ],
                    Stroke::new(1.0_f32, with_alpha(base_c, alpha)),
                );
            }

            if head_y >= rect.top() && head_y <= rect.bottom() {
                let head_alpha = (54.0 + band_energy * 44.0).clamp(48.0, 98.0) as u8;
                painter.rect_filled(
                    Rect::from_center_size(Pos2::new(x, head_y), Vec2::splat(2.0)),
                    CornerRadius::ZERO,
                    with_alpha(base_c, head_alpha),
                );
            }
        }

        // Crisp 1px horizontal scanline wave expanding outward at active lyric Y on timestamp crossings.
        if self.scan_wave > 0.01 {
            let rail_y = focus_y.clamp(rect.top() + 12.0, rect.bottom() - 12.0);
            let expand = (1.0 - self.scan_wave).sqrt();
            let half_span = (w * 0.5 - 8.0).max(8.0) * expand;
            let alpha = (self.scan_wave * 92.0).clamp(6.0, 96.0) as u8;
            let wave_c = if self.scan_wave > 0.5 {
                with_alpha(palette.accent_amber, alpha)
            } else {
                with_alpha(palette.accent_cyan, alpha)
            };
            painter.line_segment(
                [
                    Pos2::new(rect.center().x - half_span, rail_y),
                    Pos2::new(rect.center().x + half_span, rail_y),
                ],
                Stroke::new(1.0_f32, wave_c),
            );
        }
    }

    fn paint_constellation(
        &self,
        painter: &egui::Painter,
        rect: Rect,
        palette: &AppPalette,
        phrase_progress: f32,
        focus_y: f32,
    ) {
        let w = rect.width().max(1.0);
        let h = rect.height().max(1.0);
        let max_link_dist = (w.min(h) * 0.24).clamp(65.0, 145.0);
        let max_link_sq = max_link_dist * max_link_dist;

        let pts: Vec<(Pos2, f32)> = self
            .nodes
            .iter()
            .map(|n| {
                (
                    Pos2::new(rect.left() + n.x * w, rect.top() + n.y * h),
                    n.size,
                )
            })
            .collect();

        // Proximity hairline links.
        for i in 0..pts.len() {
            for j in (i + 1)..pts.len() {
                let dx = pts[i].0.x - pts[j].0.x;
                let dy = pts[i].0.y - pts[j].0.y;
                let d2 = dx * dx + dy * dy;
                if d2 < max_link_sq {
                    let frac = 1.0 - (d2.sqrt() / max_link_dist);
                    let alpha = ((frac * (26.0 + self.energy * 32.0)).clamp(0.0, 42.0)) as u8;
                    if alpha >= 8 {
                        painter.line_segment(
                            [pts[i].0, pts[j].0],
                            Stroke::new(1.0_f32, with_alpha(palette.accent_cyan, alpha)),
                        );
                    }
                }
            }
        }

        // Crisp square constellation nodes.
        for &(p, sz) in &pts {
            let alpha = (34.0 + self.energy * 42.0).clamp(24.0, 68.0) as u8;
            painter.rect_filled(
                Rect::from_center_size(p, Vec2::splat(sz)),
                CornerRadius::ZERO,
                with_alpha(palette.accent_cyan, alpha),
            );
        }

        // Subtle phrase-progress rail across the active line band.
        let rail_y = focus_y.clamp(rect.top() + 12.0, rect.bottom() - 12.0);
        painter.line_segment(
            [
                Pos2::new(rect.left() + 12.0, rail_y),
                Pos2::new(rect.left() + 12.0 + (w - 24.0) * phrase_progress, rail_y),
            ],
            Stroke::new(1.0_f32, with_alpha(palette.accent_amber, 34)),
        );

        // Expanding octagonal/diamond sonar pulse centered at active lyric Y on timestamp crossings.
        if self.sonar_pulse > 0.02 {
            let center = Pos2::new(rect.center().x, rail_y);
            let expand = 1.0 - self.sonar_pulse;
            let r = 24.0 + expand * (w.min(h) * 0.44);
            let alpha = (self.sonar_pulse * 60.0).round().clamp(4.0, 62.0) as u8;
            let pulse_color = if self.sonar_pulse > 0.5 {
                with_alpha(palette.accent_amber, alpha)
            } else {
                with_alpha(palette.accent_cyan, alpha)
            };
            let oct: Vec<Pos2> = (0..8)
                .map(|k| {
                    let ang = k as f32 * std::f32::consts::FRAC_PI_4;
                    Pos2::new(center.x + ang.cos() * r, center.y + ang.sin() * r * 0.62)
                })
                .collect();
            painter.add(egui::Shape::closed_line(
                oct,
                Stroke::new(1.2_f32, pulse_color),
            ));
        }
    }

    fn paint_scanline(
        &self,
        painter: &egui::Painter,
        rect: Rect,
        palette: &AppPalette,
        tel: &AudioTelemetry,
        phrase_progress: f32,
        focus_y: f32,
    ) {
        let w = rect.width().max(1.0);
        let h = rect.height().max(1.0);
        let bands = 10usize;
        let step_y = h / (bands as f32 + 1.0);

        for b in 0..bands {
            let y = rect.top() + step_y * (b as f32 + 1.0);
            let lvl = tel.levels[(b * 2).min(LEVEL_BARS - 1)].clamp(0.0, 1.0);
            let half_span = (w * (0.08 + lvl * 0.36)).clamp(8.0, w * 0.46);
            let alpha = (16.0 + lvl * 30.0 + self.sonar_pulse * 18.0).clamp(12.0, 48.0) as u8;
            let color = if b % 3 == 0 {
                with_alpha(palette.accent_amber, alpha)
            } else {
                with_alpha(palette.accent_cyan, alpha)
            };
            painter.rect_filled(
                Rect::from_center_size(
                    Pos2::new(rect.center().x, y),
                    Vec2::new(half_span * 2.0, 2.0),
                ),
                CornerRadius::ZERO,
                color,
            );
        }

        // Crisp left/right edge tick marks flashing softly on timestamp change + phrase sweep.
        let tick_y = rect.top() + 8.0 + (h - 16.0) * phrase_progress;
        let tick_alpha = (45.0 + self.sonar_pulse * 95.0).clamp(35.0, 140.0) as u8;
        let tick_c = with_alpha(palette.accent_amber, tick_alpha);
        painter.rect_filled(
            Rect::from_min_size(
                Pos2::new(rect.left() + 2.0, tick_y - 6.0),
                Vec2::new(3.0, 12.0),
            ),
            CornerRadius::ZERO,
            tick_c,
        );
        painter.rect_filled(
            Rect::from_min_size(
                Pos2::new(rect.right() - 5.0, tick_y - 6.0),
                Vec2::new(3.0, 12.0),
            ),
            CornerRadius::ZERO,
            tick_c,
        );

        let rail_y = focus_y.clamp(rect.top() + 12.0, rect.bottom() - 12.0);
        painter.line_segment(
            [
                Pos2::new(rect.left() + 8.0, rail_y),
                Pos2::new(rect.right() - 8.0, rail_y),
            ],
            Stroke::new(1.0_f32, with_alpha(palette.accent_cyan, 22)),
        );
    }
}

fn compute_phrase_progress(lctx: Option<&LyricVisualizerContext<'_>>) -> f32 {
    let Some(ctx) = lctx else {
        return 0.0;
    };
    if ctx.synced.is_empty() {
        return 0.0;
    }
    let eff = ctx.position_secs + ctx.offset_secs;
    match active_line_index(ctx.synced, ctx.position_secs, ctx.offset_secs) {
        None => 0.0,
        Some(idx) => {
            let cur_t = ctx.synced[idx].time_secs;
            let span = ctx
                .synced
                .get(idx + 1)
                .map(|n| (n.time_secs - cur_t).max(0.25))
                .unwrap_or(4.0);
            ((eff - cur_t) / span).clamp(0.0, 1.0) as f32
        }
    }
}
