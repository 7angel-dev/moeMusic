use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use directories::{ProjectDirs, UserDirs};
use serde::{Deserialize, Serialize};
use tokio::io::AsyncWriteExt;

use crate::error::{CoreError, Result};
use crate::i18n::{AppLanguage, Texts};

pub const DEFAULT_THEME: &str = "modular";
pub const DEFAULT_BG_ART_STRENGTH: f32 = 0.18;
pub const DEFAULT_BG_ART_SCALE: f32 = 1.0;
pub const DEFAULT_PLAYER_COVER_TINT: f32 = 0.45;
pub const DEFAULT_VOLUME: f32 = 0.85;
pub const DEFAULT_NYAA_URL: &str = "https://nyaa.si";
pub const DEFAULT_JACRED_URL: &str = "https://api.jacred.su";
pub const DEFAULT_JACRED_API_KEY: &str = "1";
pub const DEFAULT_DOWNLOAD_FORMAT: &str = "best";
pub const DEFAULT_SMOOTH_PAUSE_MS: u16 = 120;
pub const DEFAULT_CROSSFADE_SECS: f32 = 2.5;
pub const DEFAULT_VISUALIZER_FPS: u8 = 30;
const CONFIG_FILE_NAME: &str = "config.toml";

static CONFIG_TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Returns standard platform directories for moeMusic (`7angel` / `moemusic`).
pub fn project_dirs() -> Option<ProjectDirs> {
    ProjectDirs::from("", "7angel", "moemusic")
}

/// Controls how tracks featuring guest artists (`feat.`) are placed into folders.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FeatPolicy {
    #[default]
    PrimaryArtist,
    SeparateFeat,
}

impl FeatPolicy {
    pub const fn as_cli_str(self) -> &'static str {
        match self {
            Self::PrimaryArtist => "primary",
            Self::SeparateFeat => "separate",
        }
    }

    pub fn from_cli_str(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "primary" | "primary_artist" | "primary-artist" => Some(Self::PrimaryArtist),
            "separate" | "separate_feat" | "separate-feat" => Some(Self::SeparateFeat),
            _ => None,
        }
    }
}

/// Controls what is rendered in the background art canvas.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CoverArtBgMode {
    #[default]
    CustomArt,
    CoverBraille,
    CoverAscii,
    Off,
}

impl CoverArtBgMode {
    pub const fn all() -> [Self; 4] {
        [
            Self::CustomArt,
            Self::CoverBraille,
            Self::CoverAscii,
            Self::Off,
        ]
    }
}

/// Visual tint direction used when rendering background ASCII / Braille art.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BgArtTone {
    #[default]
    Darker,
    Lighter,
}

/// Cover art rendering style inside the dedicated `PLAYER` view.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlayerCoverMode {
    Normal,
    #[default]
    ThemeTinted,
    Braille,
    Ascii,
}

impl PlayerCoverMode {
    pub const fn all() -> [Self; 4] {
        [Self::Normal, Self::ThemeTinted, Self::Braille, Self::Ascii]
    }
}

/// Audio visualizer mode rendered inside the `PLAYER` view.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VisualizerMode {
    #[default]
    Scope,
    Lissajous,
    BrailleMatrix,
    Radial,
    LyricPulse,
    TapeDeck,
    Off,
}

impl VisualizerMode {
    pub const fn all() -> [Self; 7] {
        [
            Self::Scope,
            Self::Lissajous,
            Self::BrailleMatrix,
            Self::Radial,
            Self::LyricPulse,
            Self::TapeDeck,
            Self::Off,
        ]
    }
}

/// Frame-rate throttling policy when the desktop window is unfocused (but not minimized).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnfocusedFpsMode {
    #[default]
    Eco,
    Smooth15,
    Full,
}

impl UnfocusedFpsMode {
    pub const fn all() -> [Self; 3] {
        [Self::Eco, Self::Smooth15, Self::Full]
    }

    /// Resolves the unfocused repaint interval in milliseconds for `PLAYER` / Mini-Player.
    pub const fn repaint_interval_ms(self, visualizer_fps: u8) -> u64 {
        match self {
            Self::Eco => 250,
            Self::Smooth15 => 66,
            Self::Full => {
                if visualizer_fps >= 60 {
                    16
                } else {
                    33
                }
            }
        }
    }
}

/// Visual button label style for transport and action buttons.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ButtonStyle {
    #[default]
    Text,
    Ascii,
    Pixel,
}

impl ButtonStyle {
    pub const fn all() -> [Self; 3] {
        [Self::Text, Self::Ascii, Self::Pixel]
    }
}

/// Atmospheric background visualizer mode rendered behind scrolling lyrics in `PLAYER`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LyricsBackdropMode {
    #[default]
    Constellation,
    Scanline,
    RhythmRain,
    Off,
}

impl LyricsBackdropMode {
    pub const fn all() -> [Self; 4] {
        [
            Self::Constellation,
            Self::Scanline,
            Self::RhythmRain,
            Self::Off,
        ]
    }

    pub const fn next(self) -> Self {
        match self {
            Self::Constellation => Self::Scanline,
            Self::Scanline => Self::RhythmRain,
            Self::RhythmRain => Self::Off,
            Self::Off => Self::Constellation,
        }
    }
}

fn default_lyrics_translate_target() -> String {
    "auto".to_owned()
}

fn default_player_cover_tint() -> f32 {
    DEFAULT_PLAYER_COVER_TINT
}

fn default_theme() -> String {
    DEFAULT_THEME.to_owned()
}

fn default_true() -> bool {
    true
}

fn default_bg_art_strength() -> f32 {
    DEFAULT_BG_ART_STRENGTH
}

fn default_bg_art_scale() -> f32 {
    DEFAULT_BG_ART_SCALE
}

fn default_volume() -> f32 {
    DEFAULT_VOLUME
}

fn default_nyaa_url() -> String {
    DEFAULT_NYAA_URL.to_owned()
}

fn default_jacred_url() -> String {
    DEFAULT_JACRED_URL.to_owned()
}

fn default_jacred_api_key() -> String {
    DEFAULT_JACRED_API_KEY.to_owned()
}

fn default_smooth_pause_ms() -> u16 {
    DEFAULT_SMOOTH_PAUSE_MS
}

fn default_crossfade_secs() -> f32 {
    DEFAULT_CROSSFADE_SECS
}

fn default_visualizer_fps() -> u8 {
    DEFAULT_VISUALIZER_FPS
}

fn default_download_format() -> String {
    DEFAULT_DOWNLOAD_FORMAT.to_owned()
}

/// Returns the default music library directory (`<audio_dir>/moeMusic`).
pub fn default_library_dir() -> PathBuf {
    if let Some(user_dirs) = UserDirs::new()
        && let Some(audio_dir) = user_dirs.audio_dir()
    {
        return audio_dir.join("moeMusic");
    }

    project_dirs()
        .map(|dirs| dirs.data_local_dir().join("library"))
        .unwrap_or_else(|| std::env::temp_dir().join("moemusic-library"))
}

/// Application configuration persisted as TOML.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    #[serde(default = "default_theme")]
    pub theme: String,
    #[serde(default)]
    pub language: AppLanguage,
    #[serde(default = "default_library_dir")]
    pub library_dir: PathBuf,
    #[serde(default)]
    pub feat_policy: FeatPolicy,
    #[serde(default = "default_true")]
    pub auto_clean_tags: bool,
    #[serde(default = "default_true")]
    pub auto_fetch_lyrics: bool,
    #[serde(default)]
    pub auto_translate_lyrics: bool,
    #[serde(
        default = "default_lyrics_translate_target",
        alias = "lyrics_translate_lang"
    )]
    pub lyrics_translate_target: String,
    #[serde(default)]
    pub lyrics_backdrop: LyricsBackdropMode,
    #[serde(default)]
    pub button_style: ButtonStyle,
    #[serde(default)]
    pub cover_art_bg_mode: CoverArtBgMode,
    #[serde(default)]
    pub bg_art_enabled: bool,
    #[serde(default)]
    pub bg_art_selected: Option<String>,
    #[serde(default = "default_bg_art_strength")]
    pub bg_art_strength: f32,
    #[serde(default = "default_bg_art_scale")]
    pub bg_art_scale: f32,
    #[serde(default)]
    pub bg_art_tone: BgArtTone,
    #[serde(default)]
    pub player_cover_mode: PlayerCoverMode,
    #[serde(default = "default_player_cover_tint")]
    pub player_cover_tint_strength: f32,
    #[serde(default)]
    pub player_visualizer: VisualizerMode,
    #[serde(default = "default_visualizer_fps")]
    pub visualizer_fps: u8,
    #[serde(default)]
    pub unfocused_fps: UnfocusedFpsMode,
    #[serde(default = "default_true")]
    pub disable_upload: bool,
    #[serde(default = "default_true")]
    pub enable_torrent_search: bool,
    #[serde(default = "default_true")]
    pub enable_jacred: bool,
    #[serde(default = "default_true")]
    pub enable_knaben: bool,
    #[serde(default = "default_true")]
    pub enable_torrents_csv: bool,
    #[serde(default = "default_true")]
    pub enable_apibay: bool,
    #[serde(default = "default_true")]
    pub enable_online_search: bool,
    #[serde(default = "default_true")]
    pub enable_soundcloud_search: bool,
    #[serde(default = "default_true")]
    pub enable_media_controls: bool,
    #[serde(default = "default_true")]
    pub enable_ipc: bool,
    #[serde(default)]
    pub enable_discord_rpc: bool,
    #[serde(default)]
    pub discord_client_id: String,
    #[serde(default = "default_nyaa_url")]
    pub nyaa_url: String,
    #[serde(default = "default_jacred_url")]
    pub jacred_url: String,
    #[serde(default = "default_jacred_api_key")]
    pub jacred_api_key: String,
    #[serde(default)]
    pub torznab_url: String,
    #[serde(default)]
    pub torznab_api_key: String,
    #[serde(default = "default_download_format")]
    pub preferred_download_format: String,
    #[serde(default)]
    pub dismiss_missing_tools_notice: bool,
    #[serde(default)]
    pub proxy_url: String,
    #[serde(default)]
    pub ytdlp_path: String,
    #[serde(default)]
    pub ytdlp_cookies_browser: String,
    #[serde(default)]
    pub ytdlp_cookies_file: String,
    #[serde(default = "default_smooth_pause_ms")]
    pub smooth_pause_ms: u16,
    #[serde(default = "default_crossfade_secs")]
    pub crossfade_secs: f32,
    #[serde(default = "default_true")]
    pub restore_session: bool,
    #[serde(default = "default_volume")]
    pub volume: f32,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            theme: default_theme(),
            language: AppLanguage::default(),
            library_dir: default_library_dir(),
            feat_policy: FeatPolicy::default(),
            auto_clean_tags: true,
            auto_fetch_lyrics: true,
            auto_translate_lyrics: false,
            lyrics_translate_target: default_lyrics_translate_target(),
            lyrics_backdrop: LyricsBackdropMode::default(),
            button_style: ButtonStyle::default(),
            cover_art_bg_mode: CoverArtBgMode::default(),
            bg_art_enabled: false,
            bg_art_selected: None,
            bg_art_strength: DEFAULT_BG_ART_STRENGTH,
            bg_art_scale: DEFAULT_BG_ART_SCALE,
            bg_art_tone: BgArtTone::default(),
            player_cover_mode: PlayerCoverMode::default(),
            player_cover_tint_strength: DEFAULT_PLAYER_COVER_TINT,
            player_visualizer: VisualizerMode::default(),
            visualizer_fps: DEFAULT_VISUALIZER_FPS,
            unfocused_fps: UnfocusedFpsMode::default(),
            disable_upload: true,
            enable_torrent_search: true,
            enable_jacred: true,
            enable_knaben: true,
            enable_torrents_csv: true,
            enable_apibay: true,
            enable_online_search: true,
            enable_soundcloud_search: true,
            enable_media_controls: true,
            enable_ipc: true,
            enable_discord_rpc: false,
            discord_client_id: String::new(),
            nyaa_url: default_nyaa_url(),
            jacred_url: default_jacred_url(),
            jacred_api_key: default_jacred_api_key(),
            torznab_url: String::new(),
            torznab_api_key: String::new(),
            preferred_download_format: default_download_format(),
            dismiss_missing_tools_notice: false,
            proxy_url: String::new(),
            ytdlp_path: String::new(),
            ytdlp_cookies_browser: String::new(),
            ytdlp_cookies_file: String::new(),
            smooth_pause_ms: DEFAULT_SMOOTH_PAUSE_MS,
            crossfade_secs: DEFAULT_CROSSFADE_SECS,
            restore_session: true,
            volume: DEFAULT_VOLUME,
        }
    }
}

impl AppConfig {
    /// Returns the default `config.toml` path via `directories::ProjectDirs`.
    pub fn default_path() -> PathBuf {
        project_dirs()
            .map(|dirs| dirs.config_dir().join(CONFIG_FILE_NAME))
            .unwrap_or_else(|| {
                std::env::temp_dir()
                    .join("moemusic-config")
                    .join(CONFIG_FILE_NAME)
            })
    }

    /// Clamps numeric fields into safe operating ranges.
    pub fn clamp_fields(&mut self) {
        self.volume = if self.volume.is_finite() {
            self.volume.clamp(0.0, 1.0)
        } else {
            DEFAULT_VOLUME
        };
        self.bg_art_strength = if self.bg_art_strength.is_finite() {
            self.bg_art_strength.clamp(0.03, 0.45)
        } else {
            DEFAULT_BG_ART_STRENGTH
        };
        self.bg_art_scale = if self.bg_art_scale.is_finite() {
            self.bg_art_scale.clamp(0.5, 2.5)
        } else {
            DEFAULT_BG_ART_SCALE
        };
        self.player_cover_tint_strength = if self.player_cover_tint_strength.is_finite() {
            self.player_cover_tint_strength.clamp(0.0, 1.0)
        } else {
            DEFAULT_PLAYER_COVER_TINT
        };
        self.smooth_pause_ms = self.smooth_pause_ms.min(400);
        self.visualizer_fps = if self.visualizer_fps >= 60 { 60 } else { 30 };
        // Always enforce zero-upload BitTorrent mode for VPN safety.
        self.disable_upload = true;
        self.crossfade_secs = if self.crossfade_secs.is_finite() {
            self.crossfade_secs.clamp(0.0, 8.0)
        } else {
            DEFAULT_CROSSFADE_SECS
        };
        let tr_target = self.lyrics_translate_target.trim().to_ascii_lowercase();
        self.lyrics_translate_target = if tr_target.is_empty() {
            default_lyrics_translate_target()
        } else {
            tr_target
        };
    }

    /// Loads configuration from the default path or creates a default file if missing.
    pub async fn load_or_create_default() -> Result<Self> {
        Self::load_or_create_at(&Self::default_path()).await
    }

    /// Loads configuration from the specified path or creates a default file if missing.
    pub async fn load_or_create_at(path: &Path) -> Result<Self> {
        match tokio::fs::read_to_string(path).await {
            Ok(content) => {
                if content.trim().is_empty() {
                    let cfg = Self::default();
                    cfg.save_to(path).await?;
                    return Ok(cfg);
                }
                match toml::from_str::<Self>(&content) {
                    Ok(mut cfg) => {
                        cfg.clamp_fields();
                        Ok(cfg)
                    }
                    Err(err) => {
                        crate::log_warn!(
                            crate::logging::LogCategory::System,
                            "CONFIG",
                            "corrupted {}: {err}; falling back to defaults",
                            path.display()
                        );
                        Ok(Self::default())
                    }
                }
            }
            Err(err) if err.kind() == ErrorKind::NotFound => {
                let cfg = Self::default();
                cfg.save_to(path).await?;
                Ok(cfg)
            }
            Err(err) => Err(CoreError::Io(err)),
        }
    }

    /// Atomically writes configuration to the default `config.toml`.
    pub async fn save(&self) -> Result<()> {
        self.save_to(&Self::default_path()).await
    }

    /// Atomically writes configuration to the target TOML file (temp file + `rename`).
    pub async fn save_to(&self, path: &Path) -> Result<()> {
        let mut normalized = self.clone();
        normalized.clamp_fields();

        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(CoreError::Io)?;

        let body = toml::to_string_pretty(&normalized)
            .map_err(|e| CoreError::ConfigToml(e.to_string()))?;

        let seq = CONFIG_TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let tmp_path = parent.join(format!(".config.{pid}.{seq}.tmp"));

        let write_result = async {
            let mut file = tokio::fs::File::create(&tmp_path).await?;
            file.write_all(body.as_bytes()).await?;
            file.sync_all().await?;
            drop(file);
            tokio::fs::rename(&tmp_path, path).await?;
            Ok::<(), std::io::Error>(())
        }
        .await;

        if let Err(err) = write_result {
            let _ = tokio::fs::remove_file(&tmp_path).await;
            return Err(CoreError::Io(err));
        }

        Ok(())
    }

    /// Serializes this configuration as pretty-printed TOML.
    pub fn to_toml_pretty(&self) -> Result<String> {
        let mut normalized = self.clone();
        normalized.clamp_fields();
        toml::to_string_pretty(&normalized).map_err(|e| CoreError::ConfigToml(e.to_string()))
    }

    /// Returns the localization dictionary for the selected UI language.
    pub fn texts(&self) -> &'static Texts {
        self.language.texts()
    }

    /// Resolves the effective lyrics translation target ISO language code.
    /// `"auto"` or blank falls back to the active UI language (`"en"` or `"ru"`).
    pub fn resolved_lyrics_translate_target(&self) -> String {
        let trimmed = self.lyrics_translate_target.trim().to_ascii_lowercase();
        if trimmed.is_empty() || trimmed == "auto" {
            return self.language.code().to_owned();
        }
        let clean: String = trimmed
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
            .take(12)
            .collect();
        if clean.is_empty() || clean == "auto" {
            self.language.code().to_owned()
        } else {
            clean
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::*;

    fn temp_config_dir(tag: &str) -> PathBuf {
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        std::env::temp_dir().join(format!("moemusic-cfg-{tag}-{}-{ts}", std::process::id()))
    }

    #[tokio::test]
    async fn creates_default_config_and_reloads_partial_toml() {
        let dir = temp_config_dir("default");
        let path = dir.join("config.toml");

        let created = AppConfig::load_or_create_at(&path).await.unwrap();
        assert_eq!(created, AppConfig::default());
        assert_eq!(created.language, AppLanguage::En);
        assert_eq!(created.feat_policy, FeatPolicy::PrimaryArtist);
        assert_eq!(created.cover_art_bg_mode, CoverArtBgMode::CustomArt);
        assert!((created.volume - DEFAULT_VOLUME).abs() < f32::EPSILON);
        assert!(path.exists());

        let partial = r#"
theme = "phosphor"
feat_policy = "separate_feat"
volume = 1.75
auto_clean_tags = false
"#;
        tokio::fs::write(&path, partial).await.unwrap();
        let reloaded = AppConfig::load_or_create_at(&path).await.unwrap();
        assert_eq!(reloaded.theme, "phosphor");
        assert_eq!(reloaded.feat_policy, FeatPolicy::SeparateFeat);
        assert!(!reloaded.auto_clean_tags);
        assert!(reloaded.auto_fetch_lyrics);
        assert!((reloaded.volume - 1.0).abs() < f32::EPSILON);

        let _ = tokio::fs::remove_dir_all(&dir).await;
    }

    #[tokio::test]
    async fn saves_atomically_without_leaving_temp_files() {
        let dir = temp_config_dir("atomic");
        let path = dir.join("config.toml");

        let cfg = AppConfig {
            theme: "steel".to_owned(),
            language: AppLanguage::Ru,
            disable_upload: false,
            volume: -0.5,
            ..Default::default()
        };
        cfg.save_to(&path).await.unwrap();

        let reloaded = AppConfig::load_or_create_at(&path).await.unwrap();
        assert_eq!(reloaded.theme, "steel");
        assert_eq!(reloaded.language, AppLanguage::Ru);
        assert!(
            reloaded.disable_upload,
            "disable_upload must always be enforced as true"
        );
        assert!((reloaded.volume - 0.0).abs() < f32::EPSILON);

        let files: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter_map(|e| e.file_name().into_string().ok())
            .collect();
        assert_eq!(files, vec!["config.toml".to_owned()]);

        let _ = tokio::fs::remove_dir_all(&dir).await;
    }

    #[tokio::test]
    async fn falls_back_to_default_on_corrupted_toml() {
        let dir = temp_config_dir("corrupt");
        let path = dir.join("config.toml");
        tokio::fs::create_dir_all(&dir).await.unwrap();
        tokio::fs::write(&path, "not = [valid toml").await.unwrap();

        let loaded = AppConfig::load_or_create_at(&path).await.unwrap();
        assert_eq!(loaded, AppConfig::default());

        let _ = tokio::fs::remove_dir_all(&dir).await;
    }

    #[test]
    fn resolves_lyrics_translate_target_independently_of_ui_language() {
        let mut cfg = AppConfig {
            language: AppLanguage::En,
            lyrics_translate_target: "auto".to_owned(),
            ..Default::default()
        };
        assert_eq!(cfg.resolved_lyrics_translate_target(), "en");

        cfg.language = AppLanguage::Ru;
        assert_eq!(cfg.resolved_lyrics_translate_target(), "ru");

        cfg.language = AppLanguage::En;
        cfg.lyrics_translate_target = " RU ".to_owned();
        assert_eq!(cfg.resolved_lyrics_translate_target(), "ru");

        cfg.lyrics_translate_target = "   ".to_owned();
        assert_eq!(cfg.resolved_lyrics_translate_target(), "en");

        cfg.lyrics_translate_target = "zh-CN".to_owned();
        assert_eq!(cfg.resolved_lyrics_translate_target(), "zh-cn");
    }

    #[test]
    fn resolves_unfocused_fps_mode_defaults_and_intervals() {
        let partial: AppConfig = toml::from_str("theme = \"modular\"\n").unwrap();
        assert_eq!(partial.unfocused_fps, UnfocusedFpsMode::Eco);

        assert_eq!(UnfocusedFpsMode::Eco.repaint_interval_ms(30), 250);
        assert_eq!(UnfocusedFpsMode::Eco.repaint_interval_ms(60), 250);
        assert_eq!(UnfocusedFpsMode::Smooth15.repaint_interval_ms(30), 66);
        assert_eq!(UnfocusedFpsMode::Smooth15.repaint_interval_ms(60), 66);
        assert_eq!(UnfocusedFpsMode::Full.repaint_interval_ms(30), 33);
        assert_eq!(UnfocusedFpsMode::Full.repaint_interval_ms(60), 16);
    }
}
