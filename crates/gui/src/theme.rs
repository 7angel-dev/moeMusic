use eframe::egui::{
    self, Color32, CornerRadius, FontFamily, FontId, Margin, Shadow, Stroke, TextStyle, Visuals,
};

/// Available UI color theme presets (shared visual identity with AniStream).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ThemePreset {
    #[default]
    ModularDark,
    PhosphorCrt,
    IndustrialSteel,
    PaperLight,
}

impl ThemePreset {
    pub const fn all() -> [Self; 4] {
        [
            Self::ModularDark,
            Self::PhosphorCrt,
            Self::IndustrialSteel,
            Self::PaperLight,
        ]
    }

    pub const fn id(self) -> &'static str {
        match self {
            Self::ModularDark => "modular",
            Self::PhosphorCrt => "phosphor",
            Self::IndustrialSteel => "steel",
            Self::PaperLight => "paper",
        }
    }

    pub const fn display_name(self) -> &'static str {
        match self {
            Self::ModularDark => "Modular Dark",
            Self::PhosphorCrt => "Phosphor CRT",
            Self::IndustrialSteel => "Industrial Steel",
            Self::PaperLight => "Paper Light",
        }
    }

    pub fn from_id(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "phosphor" => Self::PhosphorCrt,
            "steel" => Self::IndustrialSteel,
            "paper" => Self::PaperLight,
            _ => Self::ModularDark,
        }
    }

    pub const fn palette(self) -> AppPalette {
        match self {
            Self::ModularDark => AppPalette {
                is_dark: true,
                bg_deep: Color32::from_rgb(0x0D, 0x0F, 0x12),
                bg_panel: Color32::from_rgb(0x14, 0x18, 0x1E),
                bg_recessed: Color32::from_rgb(0x0F, 0x12, 0x17),
                bg_row_alt: Color32::from_rgb(0x17, 0x1C, 0x23),
                bg_row_hover: Color32::from_rgb(0x1B, 0x22, 0x2B),
                bg_row_selected: Color32::from_rgb(0x1E, 0x29, 0x36),
                border: Color32::from_rgb(0x2A, 0x31, 0x3C),
                border_active: Color32::from_rgb(0x47, 0x54, 0x66),
                text_primary: Color32::from_rgb(0xDC, 0xE3, 0xEC),
                text_muted: Color32::from_rgb(0x7F, 0x8B, 0x9C),
                accent_amber: Color32::from_rgb(0xE5, 0xA9, 0x3C),
                accent_cyan: Color32::from_rgb(0x3E, 0xC1, 0xD3),
                accent_green: Color32::from_rgb(0x4C, 0xB8, 0x68),
                accent_red: Color32::from_rgb(0xE0, 0x5A, 0x5A),
                progress_fill: Color32::from_rgb(0x23, 0x57, 0x35),
                text_on_accent: Color32::from_rgb(0x0D, 0x0F, 0x12),
            },
            Self::PhosphorCrt => AppPalette {
                is_dark: true,
                bg_deep: Color32::from_rgb(0x05, 0x09, 0x06),
                bg_panel: Color32::from_rgb(0x08, 0x0D, 0x0A),
                bg_recessed: Color32::from_rgb(0x06, 0x0A, 0x07),
                bg_row_alt: Color32::from_rgb(0x0C, 0x14, 0x0F),
                bg_row_hover: Color32::from_rgb(0x12, 0x20, 0x17),
                bg_row_selected: Color32::from_rgb(0x16, 0x2C, 0x1E),
                border: Color32::from_rgb(0x1A, 0x33, 0x24),
                border_active: Color32::from_rgb(0x2C, 0x59, 0x3E),
                text_primary: Color32::from_rgb(0x88, 0xF5, 0x9C),
                text_muted: Color32::from_rgb(0x47, 0x88, 0x58),
                accent_amber: Color32::from_rgb(0xD8, 0xE8, 0x50),
                accent_cyan: Color32::from_rgb(0x4B, 0xE8, 0xB0),
                accent_green: Color32::from_rgb(0x3C, 0xF0, 0x6A),
                accent_red: Color32::from_rgb(0xF0, 0x58, 0x58),
                progress_fill: Color32::from_rgb(0x1A, 0x4D, 0x2A),
                text_on_accent: Color32::from_rgb(0x05, 0x09, 0x06),
            },
            Self::IndustrialSteel => AppPalette {
                is_dark: true,
                bg_deep: Color32::from_rgb(0x10, 0x13, 0x19),
                bg_panel: Color32::from_rgb(0x16, 0x19, 0x20),
                bg_recessed: Color32::from_rgb(0x1E, 0x22, 0x2B),
                bg_row_alt: Color32::from_rgb(0x1B, 0x1F, 0x28),
                bg_row_hover: Color32::from_rgb(0x24, 0x2A, 0x36),
                bg_row_selected: Color32::from_rgb(0x29, 0x33, 0x42),
                border: Color32::from_rgb(0x32, 0x3A, 0x4A),
                border_active: Color32::from_rgb(0x55, 0x64, 0x7D),
                text_primary: Color32::from_rgb(0xDC, 0xE4, 0xF0),
                text_muted: Color32::from_rgb(0x82, 0x90, 0xA6),
                accent_amber: Color32::from_rgb(0xF2, 0x8C, 0x38),
                accent_cyan: Color32::from_rgb(0x66, 0xC8, 0xF2),
                accent_green: Color32::from_rgb(0x52, 0xC7, 0x7A),
                accent_red: Color32::from_rgb(0xE8, 0x5D, 0x66),
                progress_fill: Color32::from_rgb(0x25, 0x4A, 0x66),
                text_on_accent: Color32::from_rgb(0x10, 0x13, 0x19),
            },
            Self::PaperLight => AppPalette {
                is_dark: false,
                bg_deep: Color32::from_rgb(0xE0, 0xE0, 0xD9),
                bg_panel: Color32::from_rgb(0xEC, 0xEC, 0xE6),
                bg_recessed: Color32::from_rgb(0xF7, 0xF7, 0xF2),
                bg_row_alt: Color32::from_rgb(0xE4, 0xE4, 0xDD),
                bg_row_hover: Color32::from_rgb(0xDA, 0xDA, 0xD2),
                bg_row_selected: Color32::from_rgb(0xCF, 0xD8, 0xE3),
                border: Color32::from_rgb(0x8C, 0x91, 0x99),
                border_active: Color32::from_rgb(0x4C, 0x52, 0x5C),
                text_primary: Color32::from_rgb(0x14, 0x16, 0x19),
                text_muted: Color32::from_rgb(0x4B, 0x51, 0x5B),
                accent_amber: Color32::from_rgb(0xB5, 0x5D, 0x00),
                accent_cyan: Color32::from_rgb(0x00, 0x6E, 0x8A),
                accent_green: Color32::from_rgb(0x1B, 0x7A, 0x34),
                accent_red: Color32::from_rgb(0xB8, 0x25, 0x25),
                progress_fill: Color32::from_rgb(0xA8, 0xD4, 0xB4),
                text_on_accent: Color32::from_rgb(0xF7, 0xF7, 0xF2),
            },
        }
    }
}

/// Modular UI color palette.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AppPalette {
    pub is_dark: bool,
    pub bg_deep: Color32,
    pub bg_panel: Color32,
    pub bg_recessed: Color32,
    pub bg_row_alt: Color32,
    pub bg_row_hover: Color32,
    pub bg_row_selected: Color32,
    pub border: Color32,
    pub border_active: Color32,
    pub text_primary: Color32,
    pub text_muted: Color32,
    pub accent_amber: Color32,
    pub accent_cyan: Color32,
    pub accent_green: Color32,
    pub accent_red: Color32,
    pub progress_fill: Color32,
    pub text_on_accent: Color32,
}

pub fn border_stroke(color: Color32) -> Stroke {
    Stroke::new(1.0_f32, color)
}

/// Applies modular palette and crisp zero-radius geometry.
pub fn apply_modular_theme(ctx: &egui::Context, palette: &AppPalette) {
    let mut style = (*ctx.style()).clone();

    style.override_font_id = Some(FontId::new(13.0, FontFamily::Monospace));
    style
        .text_styles
        .insert(TextStyle::Small, FontId::new(11.5, FontFamily::Monospace));
    style
        .text_styles
        .insert(TextStyle::Body, FontId::new(13.0, FontFamily::Monospace));
    style
        .text_styles
        .insert(TextStyle::Button, FontId::new(12.5, FontFamily::Monospace));
    style
        .text_styles
        .insert(TextStyle::Heading, FontId::new(13.5, FontFamily::Monospace));
    style.text_styles.insert(
        TextStyle::Monospace,
        FontId::new(13.0, FontFamily::Monospace),
    );

    style.spacing.item_spacing = egui::vec2(6.0, 4.0);
    style.spacing.button_padding = egui::vec2(8.0, 3.0);
    style.spacing.window_margin = Margin::same(4);
    style.spacing.indent = 12.0;
    style.spacing.scroll.bar_width = 8.0;
    style.spacing.scroll.bar_inner_margin = 2.0;

    let mut visuals = if palette.is_dark {
        Visuals::dark()
    } else {
        Visuals::light()
    };
    visuals.dark_mode = palette.is_dark;
    visuals.panel_fill = palette.bg_panel;
    visuals.window_fill = palette.bg_panel;
    visuals.extreme_bg_color = palette.bg_recessed;
    visuals.faint_bg_color = palette.bg_row_alt;
    visuals.code_bg_color = palette.bg_recessed;
    visuals.override_text_color = Some(palette.text_primary);
    visuals.hyperlink_color = palette.accent_cyan;
    visuals.warn_fg_color = palette.accent_amber;
    visuals.error_fg_color = palette.accent_red;

    visuals.window_corner_radius = CornerRadius::ZERO;
    visuals.menu_corner_radius = CornerRadius::ZERO;
    visuals.window_stroke = border_stroke(palette.border);
    visuals.window_shadow = Shadow::NONE;
    visuals.popup_shadow = Shadow::NONE;
    visuals.selection.bg_fill = palette.bg_row_selected;
    visuals.selection.stroke = border_stroke(palette.accent_amber);

    visuals.widgets.noninteractive.bg_fill = palette.bg_panel;
    visuals.widgets.noninteractive.weak_bg_fill = palette.bg_recessed;
    visuals.widgets.noninteractive.bg_stroke = border_stroke(palette.border);
    visuals.widgets.noninteractive.fg_stroke = border_stroke(palette.text_primary);
    visuals.widgets.noninteractive.corner_radius = CornerRadius::ZERO;

    visuals.widgets.inactive.bg_fill = palette.bg_recessed;
    visuals.widgets.inactive.weak_bg_fill = palette.bg_recessed;
    visuals.widgets.inactive.bg_stroke = border_stroke(palette.border);
    visuals.widgets.inactive.fg_stroke = border_stroke(palette.text_primary);
    visuals.widgets.inactive.corner_radius = CornerRadius::ZERO;

    visuals.widgets.hovered.bg_fill = palette.bg_row_hover;
    visuals.widgets.hovered.weak_bg_fill = palette.bg_row_hover;
    visuals.widgets.hovered.bg_stroke = border_stroke(palette.border_active);
    visuals.widgets.hovered.fg_stroke = border_stroke(palette.text_primary);
    visuals.widgets.hovered.corner_radius = CornerRadius::ZERO;

    visuals.widgets.active.bg_fill = palette.bg_row_selected;
    visuals.widgets.active.weak_bg_fill = palette.bg_row_selected;
    visuals.widgets.active.bg_stroke = border_stroke(palette.accent_amber);
    visuals.widgets.active.fg_stroke = border_stroke(palette.text_primary);
    visuals.widgets.active.corner_radius = CornerRadius::ZERO;

    visuals.widgets.open.bg_fill = palette.bg_row_selected;
    visuals.widgets.open.weak_bg_fill = palette.bg_row_selected;
    visuals.widgets.open.bg_stroke = border_stroke(palette.accent_cyan);
    visuals.widgets.open.fg_stroke = border_stroke(palette.text_primary);
    visuals.widgets.open.corner_radius = CornerRadius::ZERO;

    style.visuals = visuals;
    ctx.set_style(style);
}

/// Creates a modular panel frame style (sharp corners, 1px border).
pub fn module_frame(palette: &AppPalette) -> egui::Frame {
    egui::Frame::new()
        .fill(palette.bg_panel)
        .stroke(border_stroke(palette.border))
        .corner_radius(CornerRadius::ZERO)
        .inner_margin(Margin::same(6))
}

/// Probes standard OS system CJK fonts at runtime (zero bundled font bloat) and appends the
/// first available font as a fallback for both `Monospace` and `Proportional` families so
/// Japanese/Chinese/Korean glyphs render crisply without tofu boxes.
pub fn install_cjk_fallback_fonts(ctx: &egui::Context) {
    #[cfg(target_os = "macos")]
    const CANDIDATES: &[&str] = &[
        "/System/Library/Fonts/\u{30D2}\u{30E9}\u{30AE}\u{30CE}\u{89D2}\u{30B4}\u{30B7}\u{30C3}\u{30AF} W3.ttc",
        "/System/Library/Fonts/Hiragino Sans GB.ttc",
        "/System/Library/Fonts/Supplemental/Arial Unicode.ttf",
        "/System/Library/Fonts/AppleSDGothicNeo.ttc",
        "/System/Library/Fonts/STHeiti Light.ttc",
    ];

    #[cfg(target_os = "linux")]
    const CANDIDATES: &[&str] = &[
        "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
        "/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc",
        "/usr/share/fonts/google-noto-cjk/NotoSansCJK-Regular.ttc",
        "/usr/share/fonts/truetype/noto/NotoSansCJK-Regular.ttc",
        "/usr/share/fonts/TTF/SarasaMonoJ-Regular.ttf",
        "/usr/share/fonts/truetype/droid/DroidSansFallbackFull.ttf",
    ];

    #[cfg(target_os = "windows")]
    const CANDIDATES: &[&str] = &[
        r"C:\Windows\Fonts\YuGothR.ttc",
        r"C:\Windows\Fonts\meiryo.ttc",
        r"C:\Windows\Fonts\msgothic.ttc",
    ];

    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    const CANDIDATES: &[&str] = &[];

    for &path_str in CANDIDATES {
        let path = std::path::Path::new(path_str);
        if let Ok(bytes) = std::fs::read(path)
            && !bytes.is_empty()
        {
            let mut fonts = egui::FontDefinitions::default();
            let mut font_data = egui::FontData::from_owned(bytes);
            font_data.index = 0;
            fonts.font_data.insert(
                "sys_cjk_fallback".to_owned(),
                std::sync::Arc::new(font_data),
            );
            fonts
                .families
                .entry(egui::FontFamily::Monospace)
                .or_default()
                .push("sys_cjk_fallback".to_owned());
            fonts
                .families
                .entry(egui::FontFamily::Proportional)
                .or_default()
                .push("sys_cjk_fallback".to_owned());
            ctx.set_fonts(fonts);
            moemusic_core::log_info!(
                moemusic_core::LogCategory::System,
                "UI/FONT",
                "loaded system CJK fallback font: {}",
                path.display()
            );
            return;
        }
    }

    moemusic_core::log_info!(
        moemusic_core::LogCategory::System,
        "UI/FONT",
        "no system CJK fallback font found; using default egui fonts"
    );
}
