use eframe::egui::{self, Color32, CornerRadius, Pos2, Rect, RichText, Sense, Stroke, Vec2};
use moemusic_core::ButtonStyle;

use crate::theme::{AppPalette, border_stroke};

/// Semantic icon set for transport, player, and library action buttons.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UiIcon {
    Prev,
    Play,
    Pause,
    Stop,
    Next,
    Shuffle,
    RepeatOff,
    RepeatAll,
    RepeatOne,
    VolumeOn,
    Muted,
    Sleep,
    Translate,
    Fetch,
    Save,
    Follow,
    Resync,
    Share,
    MiniPlayer,
    ExpandWindow,
    Pin,
    EditTags,
    Scan,
    Organize,
    #[allow(dead_code)]
    Search,
    Backdrop,
}

impl UiIcon {
    /// Pure-ASCII monospace badge guaranteed to render with zero tofu boxes.
    pub const fn ascii_label(self) -> &'static str {
        match self {
            Self::Prev => "|<",
            Self::Play => "|>",
            Self::Pause => "||",
            Self::Stop => "[]",
            Self::Next => ">|",
            Self::Shuffle => "~>",
            Self::RepeatOff => "@0",
            Self::RepeatAll => "@A",
            Self::RepeatOne => "@1",
            Self::VolumeOn => "((",
            Self::Muted => "x/",
            Self::Sleep => "Zz",
            Self::Translate => "A>B",
            Self::Fetch => "!?",
            Self::Save => "[v]",
            Self::Follow => ">>",
            Self::Resync => "<>",
            Self::Share => "[#]",
            Self::MiniPlayer => "[_]",
            Self::ExpandWindow => "[^]",
            Self::Pin => "[+]",
            Self::EditTags => "ED",
            Self::Scan => "SN",
            Self::Organize => "OR",
            Self::Search => "??",
            Self::Backdrop => "BG",
        }
    }
}

/// Renders a crisp modular action button honoring `ButtonStyle` (`TEXT` | `ASCII` | `PIXEL`).
#[allow(clippy::too_many_arguments)]
pub fn action_button(
    ui: &mut egui::Ui,
    palette: &AppPalette,
    style: ButtonStyle,
    icon: UiIcon,
    text_label: &str,
    tooltip: &str,
    active: bool,
    accent: Color32,
) -> egui::Response {
    action_button_ext(
        ui, palette, style, icon, text_label, None, tooltip, active, accent, true,
    )
}

/// Variant of `action_button` supporting an optional short suffix (e.g. `14:32` for Sleep)
/// and an explicit `enabled` flag.
#[allow(clippy::too_many_arguments)]
pub fn action_button_ext(
    ui: &mut egui::Ui,
    palette: &AppPalette,
    style: ButtonStyle,
    icon: UiIcon,
    text_label: &str,
    suffix: Option<&str>,
    tooltip: &str,
    active: bool,
    accent: Color32,
    enabled: bool,
) -> egui::Response {
    let (bg, fg, border) = if !enabled {
        (palette.bg_recessed, palette.text_muted, palette.border)
    } else if active {
        (palette.bg_row_selected, accent, accent)
    } else {
        (palette.bg_recessed, accent, palette.border)
    };

    let resp = match style {
        ButtonStyle::Text => {
            let full = match suffix {
                Some(s) if !s.is_empty() => format!("{text_label} {s}"),
                _ => text_label.to_owned(),
            };
            ui.add_enabled(
                enabled,
                egui::Button::new(RichText::new(full).color(fg).small().strong())
                    .fill(bg)
                    .stroke(border_stroke(border))
                    .corner_radius(CornerRadius::ZERO)
                    .min_size(Vec2::new(26.0, 20.0)),
            )
        }
        ButtonStyle::Ascii => {
            let base = icon.ascii_label();
            let full = match suffix {
                Some(s) if !s.is_empty() => format!("{base} {s}"),
                _ => base.to_owned(),
            };
            ui.add_enabled(
                enabled,
                egui::Button::new(RichText::new(full).color(fg).small().strong())
                    .fill(bg)
                    .stroke(border_stroke(border))
                    .corner_radius(CornerRadius::ZERO)
                    .min_size(Vec2::new(26.0, 20.0)),
            )
        }
        ButtonStyle::Pixel => {
            let suffix_w = suffix
                .filter(|s| !s.is_empty())
                .map(|s| s.chars().count() as f32 * 6.5 + 6.0)
                .unwrap_or(0.0);
            let width = (24.0 + suffix_w).max(24.0);
            let sense = if enabled {
                Sense::click()
            } else {
                Sense::hover()
            };
            let (rect, resp) = ui.allocate_exact_size(Vec2::new(width, 20.0), sense);
            let eff_border = if enabled && resp.hovered() {
                palette.accent_amber
            } else {
                border
            };
            let painter = ui.painter();
            painter.rect_filled(rect, CornerRadius::ZERO, bg);
            painter.rect_stroke(
                rect,
                CornerRadius::ZERO,
                border_stroke(eff_border),
                egui::StrokeKind::Inside,
            );

            let icon_center = if suffix_w > 0.0 {
                Pos2::new(rect.left() + 12.0, rect.center().y)
            } else {
                rect.center()
            };
            paint_pixel_icon(painter, icon_center, icon, fg);

            if let Some(s) = suffix.filter(|s| !s.is_empty()) {
                painter.text(
                    Pos2::new(rect.left() + 22.0, rect.center().y),
                    egui::Align2::LEFT_CENTER,
                    s,
                    egui::FontId::new(10.5, egui::FontFamily::Monospace),
                    fg,
                );
            }
            resp
        }
    };

    resp.on_hover_text(tooltip)
}

/// Paints a crisp centered 10x10 / 12x12 1px geometric icon directly with `egui::Painter`.
pub fn paint_pixel_icon(painter: &egui::Painter, c: Pos2, icon: UiIcon, color: Color32) {
    let st = Stroke::new(1.25_f32, color);
    let px = |x: f32, y: f32, w: f32, h: f32| {
        painter.rect_filled(
            Rect::from_min_size(Pos2::new(c.x + x, c.y + y), Vec2::new(w, h)),
            CornerRadius::ZERO,
            color,
        );
    };
    let line = |x1: f32, y1: f32, x2: f32, y2: f32| {
        painter.line_segment(
            [Pos2::new(c.x + x1, c.y + y1), Pos2::new(c.x + x2, c.y + y2)],
            st,
        );
    };

    match icon {
        UiIcon::Play => {
            let tri = vec![
                Pos2::new(c.x - 3.5, c.y - 4.5),
                Pos2::new(c.x + 4.5, c.y),
                Pos2::new(c.x - 3.5, c.y + 4.5),
            ];
            painter.add(egui::Shape::convex_polygon(tri, color, Stroke::NONE));
        }
        UiIcon::Pause => {
            px(-4.0, -4.5, 2.5, 9.0);
            px(1.5, -4.5, 2.5, 9.0);
        }
        UiIcon::Stop => {
            px(-4.0, -4.0, 8.0, 8.0);
        }
        UiIcon::Prev => {
            px(-5.0, -4.5, 2.0, 9.0);
            let tri = vec![
                Pos2::new(c.x + 4.5, c.y - 4.5),
                Pos2::new(c.x - 2.0, c.y),
                Pos2::new(c.x + 4.5, c.y + 4.5),
            ];
            painter.add(egui::Shape::convex_polygon(tri, color, Stroke::NONE));
        }
        UiIcon::Next => {
            let tri = vec![
                Pos2::new(c.x - 4.5, c.y - 4.5),
                Pos2::new(c.x + 2.0, c.y),
                Pos2::new(c.x - 4.5, c.y + 4.5),
            ];
            painter.add(egui::Shape::convex_polygon(tri, color, Stroke::NONE));
            px(3.0, -4.5, 2.0, 9.0);
        }
        UiIcon::Shuffle => {
            line(-5.0, -3.0, -1.0, -3.0);
            line(-1.0, -3.0, 2.0, 3.0);
            line(2.0, 3.0, 5.0, 3.0);
            line(-5.0, 3.0, -1.0, 3.0);
            line(-1.0, 3.0, 2.0, -3.0);
            line(2.0, -3.0, 5.0, -3.0);
            px(3.5, -4.5, 2.0, 3.0);
            px(3.5, 1.5, 2.0, 3.0);
        }
        UiIcon::RepeatOff | UiIcon::RepeatAll | UiIcon::RepeatOne => {
            line(-4.5, -3.0, 4.5, -3.0);
            line(4.5, -3.0, 4.5, 1.0);
            line(4.5, 3.0, -4.5, 3.0);
            line(-4.5, 3.0, -4.5, -1.0);
            px(2.5, -4.8, 2.5, 2.5);
            px(-5.0, 2.0, 2.5, 2.5);
            if icon == UiIcon::RepeatOne {
                px(-0.8, -2.0, 1.6, 4.2);
            }
        }
        UiIcon::VolumeOn => {
            px(-5.0, -2.0, 2.5, 4.0);
            let cone = vec![
                Pos2::new(c.x - 2.5, c.y - 2.0),
                Pos2::new(c.x + 1.0, c.y - 4.5),
                Pos2::new(c.x + 1.0, c.y + 4.5),
                Pos2::new(c.x - 2.5, c.y + 2.0),
            ];
            painter.add(egui::Shape::convex_polygon(cone, color, Stroke::NONE));
            line(3.0, -2.5, 3.0, 2.5);
            line(5.0, -4.0, 5.0, 4.0);
        }
        UiIcon::Muted => {
            px(-5.0, -2.0, 2.5, 4.0);
            let cone = vec![
                Pos2::new(c.x - 2.5, c.y - 2.0),
                Pos2::new(c.x + 0.5, c.y - 4.5),
                Pos2::new(c.x + 0.5, c.y + 4.5),
                Pos2::new(c.x - 2.5, c.y + 2.0),
            ];
            painter.add(egui::Shape::convex_polygon(cone, color, Stroke::NONE));
            line(2.0, -3.0, 5.5, 3.0);
            line(5.5, -3.0, 2.0, 3.0);
        }
        UiIcon::Sleep => {
            // Crisp blocky Z + tiny z
            line(-4.5, -4.0, 0.5, -4.0);
            line(0.5, -4.0, -4.5, 1.5);
            line(-4.5, 1.5, 0.5, 1.5);
            line(1.5, 0.5, 4.5, 0.5);
            line(4.5, 0.5, 1.5, 4.0);
            line(1.5, 4.0, 4.5, 4.0);
        }
        UiIcon::Translate => {
            // Minimal swap bars A/B
            line(-4.5, -2.5, 4.5, -2.5);
            px(2.5, -4.0, 2.0, 3.0);
            line(4.5, 2.5, -4.5, 2.5);
            px(-4.5, 1.0, 2.0, 3.0);
        }
        UiIcon::Fetch | UiIcon::Scan => {
            painter.rect_stroke(
                Rect::from_center_size(c, Vec2::splat(8.5)),
                CornerRadius::ZERO,
                st,
                egui::StrokeKind::Inside,
            );
            px(-1.0, -1.0, 2.0, 2.0);
            px(2.0, -5.2, 2.5, 2.5);
        }
        UiIcon::Save => {
            line(0.0, -4.5, 0.0, 1.5);
            line(-3.0, -1.0, 0.0, 2.0);
            line(3.0, -1.0, 0.0, 2.0);
            line(-4.5, 4.0, 4.5, 4.0);
            line(-4.5, 2.0, -4.5, 4.0);
            line(4.5, 2.0, 4.5, 4.0);
        }
        UiIcon::Follow => {
            line(-4.5, -3.5, 0.0, 0.0);
            line(0.0, 0.0, -4.5, 3.5);
            line(0.5, -3.5, 5.0, 0.0);
            line(5.0, 0.0, 0.5, 3.5);
        }
        UiIcon::Resync => {
            line(-4.5, 0.0, 4.5, 0.0);
            px(-5.0, -2.0, 2.0, 4.0);
            px(3.0, -2.0, 2.0, 4.0);
        }
        UiIcon::Share => {
            // Card frame + quote bars
            painter.rect_stroke(
                Rect::from_center_size(c, Vec2::new(10.0, 8.5)),
                CornerRadius::ZERO,
                st,
                egui::StrokeKind::Inside,
            );
            px(-3.0, -2.0, 2.5, 4.0);
            line(1.0, -1.5, 3.5, -1.5);
            line(1.0, 1.5, 3.5, 1.5);
        }
        UiIcon::MiniPlayer => {
            painter.rect_stroke(
                Rect::from_center_size(c, Vec2::new(10.0, 8.0)),
                CornerRadius::ZERO,
                st,
                egui::StrokeKind::Inside,
            );
            px(0.5, 0.0, 3.5, 3.0);
        }
        UiIcon::ExpandWindow => {
            painter.rect_stroke(
                Rect::from_center_size(c, Vec2::new(10.0, 8.0)),
                CornerRadius::ZERO,
                st,
                egui::StrokeKind::Inside,
            );
            line(-2.5, 2.0, 2.5, -2.0);
            px(0.5, -2.5, 2.5, 2.5);
        }
        UiIcon::Pin => {
            px(-3.0, -4.5, 6.0, 2.0);
            px(-1.5, -2.5, 3.0, 3.0);
            line(0.0, 0.5, 0.0, 4.8);
        }
        UiIcon::EditTags => {
            line(-4.0, 4.0, 3.5, -3.5);
            line(-2.0, 4.5, 4.5, -2.0);
            px(-4.5, 2.5, 2.5, 2.5);
        }
        UiIcon::Organize => {
            px(-5.0, -4.0, 4.0, 2.0);
            painter.rect_stroke(
                Rect::from_min_size(Pos2::new(c.x - 5.0, c.y - 2.0), Vec2::new(10.0, 6.5)),
                CornerRadius::ZERO,
                st,
                egui::StrokeKind::Inside,
            );
        }
        UiIcon::Search => {
            painter.rect_stroke(
                Rect::from_min_size(Pos2::new(c.x - 4.5, c.y - 4.5), Vec2::splat(6.5)),
                CornerRadius::ZERO,
                st,
                egui::StrokeKind::Inside,
            );
            line(1.5, 1.5, 4.8, 4.8);
        }
        UiIcon::Backdrop => {
            px(-4.0, -3.5, 2.2, 2.2);
            px(2.0, -2.0, 2.2, 2.2);
            px(-1.5, 2.0, 2.2, 2.2);
            line(-3.0, -2.5, 3.0, -1.0);
            line(3.0, -1.0, -0.5, 3.0);
        }
    }
}
