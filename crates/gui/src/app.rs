use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::mpsc as std_mpsc;
use std::time::{Duration, Instant};

use eframe::egui::{self, Align, Color32, CornerRadius, Key, Layout, RichText, Sense, Vec2};
use moemusic_core::{
    AppConfig, AppLanguage, AudioLiveMeter, AudioTelemetry, BgArtTone, ButtonStyle, CoverArtBgMode,
    DiscordRpcStatus, DownloadJobSnapshot, DownloadJobStatus, FeatPolicy, LEVEL_BARS,
    LibrarySnapshot, LogCategory, LogLevel, LyricsBackdropMode, LyricsResult, LyricsSource,
    OrganizeSummary, PlaybackStatus, PlayerCoverMode, QueueSnapshot, RepeatMode, SearchResultItem,
    SearchSourceFilter, SleepTimerMode, SleepTimerSnapshot, SourceKind, SourceReport, Texts,
    TorrentAudioFile, TrackMeta, TrackTagEdit, TranslatedLyrics, UnfocusedFpsMode, VisualizerMode,
    active_line_index, arts_dir, clear_global_logs, decode_braille_mask, decode_cover_rgba_resized,
    default_library_dir, delete_bg_art, detect_ffmpeg, detect_ytdlp, extract_cover_bytes,
    format_bytes, format_duration, format_global_logs, global_logs_filtered,
    global_warn_err_counts, is_braille_art, is_direct_audio_url, is_magnet_uri,
    is_torrent_url_or_file, is_web_url, list_bg_arts, load_bg_art, save_bg_art,
};
use tokio::sync::mpsc;

use crate::backend::{BackendCommand, BackendEvent};
use crate::icons_ui::{UiIcon, action_button, action_button_ext};
use crate::player_view::{
    LyricVisualizerContext, LyricsBackdropState, PlayerVisualizerState, apply_theme_tint,
};
use crate::share_card::{
    ShareCardInput, copy_png_to_clipboard, render_share_card_png, render_share_card_rgba,
    save_share_card_png,
};
use crate::theme::{AppPalette, ThemePreset, apply_modular_theme, border_stroke, module_frame};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ViewMode {
    Library,
    Search,
    Queue,
    Player,
    Settings,
    Debug,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActivePane {
    SearchInput,
    LeftList,
    RightDetails,
    FullView,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LibraryBrowseMode {
    All,
    Artists,
    Albums,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum LibraryGroupSelection {
    AllTracks,
    Artist(String),
    Album { artist: String, album: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DebugLogFilter {
    All,
    WarnErr,
    Audio,
    Library,
    Search,
    Download,
    Torrent,
    Lyrics,
    Net,
    System,
}

struct OrganizeModalState {
    policy: FeatPolicy,
    clean_tags: bool,
    loading: bool,
    preview: Option<OrganizeSummary>,
}

struct TagEditorModalState {
    path: PathBuf,
    title: String,
    artist: String,
    album_artist: String,
    album: String,
    track_number: String,
    disc_number: String,
    year: String,
    genre: String,
    cover_path_input: String,
    cover_bytes: Option<Vec<u8>>,
    cover_preview_tex: Option<egui::TextureHandle>,
    remove_cover: bool,
    reorganize: bool,
    finding_cover: bool,
    saving: bool,
    notice: Option<(String, bool)>,
}

struct ShareCardModalState {
    track: TrackMeta,
    lines: Vec<(String, Option<String>)>,
    selected_indices: BTreeSet<usize>,
    include_translation: bool,
    preview_dirty: bool,
    preview_tex: Option<(egui::TextureHandle, Vec2)>,
    saved_dir: Option<PathBuf>,
    status_msg: Option<(String, bool)>,
}

enum BgArtKind {
    Braille {
        texture: egui::TextureHandle,
        base_size: Vec2,
    },
    Ascii {
        trimmed: String,
    },
}

struct CachedBgArt {
    name: String,
    kind: BgArtKind,
}

pub struct MoeMusicGuiApp {
    cmd_tx: mpsc::UnboundedSender<BackendCommand>,
    evt_rx: std_mpsc::Receiver<BackendEvent>,
    rt_handle: tokio::runtime::Handle,

    config: AppConfig,
    draft_config: AppConfig,
    draft_library_dir: String,
    theme_preset: ThemePreset,
    palette: AppPalette,

    mode: ViewMode,
    previous_mode: ViewMode,
    active_pane: ActivePane,

    search_input: String,
    magnet_input: String,
    search_source: SearchSourceFilter,
    searching: bool,
    search_results: Vec<SearchResultItem>,
    search_sources: Vec<SourceReport>,
    search_selected: Option<usize>,

    // Torrent inspector & downloads state
    opening_torrent: bool,
    opened_torrent_title: String,
    opened_torrent_uri: String,
    opened_torrent_files: Vec<TorrentAudioFile>,
    opened_torrent_selected: Option<usize>,
    selected_torrent_file_ids: BTreeSet<usize>,
    expanded_torrent_folders: BTreeSet<String>,
    downloads: Vec<DownloadJobSnapshot>,

    // Optional external tools installer state
    ytdlp_found: bool,
    ytdlp_managed: bool,
    ffmpeg_found: bool,
    deno_found: bool,
    deno_path: Option<String>,
    tool_installing: Option<(String, f32, String)>,

    // Library state
    library: LibrarySnapshot,
    library_scanning: bool,
    library_browse: LibraryBrowseMode,
    library_group: LibraryGroupSelection,
    library_scoped_artist: Option<String>,
    library_filter: String,
    library_left_idx: usize,
    library_track_selected: Option<usize>,
    organize_modal: Option<OrganizeModalState>,
    tag_editor_modal: Option<TagEditorModalState>,
    share_card_modal: Option<ShareCardModalState>,
    mini_mode: bool,
    mini_always_on_top: bool,
    saved_full_window_size: Vec2,

    // Playback & Queue state
    telemetry: AudioTelemetry,
    live_meter: Option<AudioLiveMeter>,
    queue: QueueSnapshot,
    queue_selected: Option<usize>,
    queue_path_input: String,

    status_message: String,
    status_is_error: bool,

    // Settings state
    settings_saving: bool,
    settings_status: Option<(String, bool)>,
    config_dirty: bool,
    config_dirty_since: Option<Instant>,
    config_dirty_delay_ms: u64,
    last_auto_saved_at: Option<Instant>,
    media_controls_active: bool,
    ipc_active: bool,
    ipc_endpoint: String,
    discord_status: DiscordRpcStatus,
    sleep_timer: SleepTimerSnapshot,

    // Background art state
    bg_art_list: Vec<String>,
    bg_art_cache: Option<CachedBgArt>,
    cover_bg_art_raw: Option<(String, String)>,
    cover_bg_art_cache: Option<CachedBgArt>,
    bg_art_add_open: bool,
    bg_art_new_name: String,
    bg_art_new_content: String,

    // Player, cover & lyrics state
    now_playing_cover_key: Option<String>,
    now_playing_cover_rgba: Option<(usize, usize, Vec<u8>)>,
    now_playing_cover_braille: Option<String>,
    now_playing_cover_ascii: Option<String>,
    now_playing_normal_tex: Option<(String, egui::TextureHandle)>,
    now_playing_tinted_tex: Option<(String, ThemePreset, u8, egui::TextureHandle)>,
    now_playing_braille_tex: Option<(String, egui::TextureHandle, Vec2)>,
    visualizer_state: PlayerVisualizerState,
    visualizer_animating: bool,
    lyrics_backdrop_state: LyricsBackdropState,
    lyrics_backdrop_animating: bool,
    lyrics_active_screen_y: Option<f32>,

    lyrics_req_id: u64,
    lyrics_track_path: Option<String>,
    lyrics_result: LyricsResult,
    lyrics_loading: bool,
    lyrics_translated: Option<TranslatedLyrics>,
    lyrics_translate_enabled: bool,
    lyrics_translating: bool,
    lyrics_offset_secs: f64,
    lyrics_auto_follow: bool,
    lyrics_scroll_y: f32,
    lyrics_target_y: f32,
    lyrics_last_frame: Option<Instant>,

    // Debug view state
    debug_filter: DebugLogFilter,
    debug_search_text: String,
    debug_seen_warns: usize,
    debug_seen_errors: usize,
}

impl MoeMusicGuiApp {
    pub fn new(
        cmd_tx: mpsc::UnboundedSender<BackendCommand>,
        evt_rx: std_mpsc::Receiver<BackendEvent>,
        initial_config: AppConfig,
        rt_handle: tokio::runtime::Handle,
    ) -> Self {
        let theme_preset = ThemePreset::from_id(&initial_config.theme);
        let palette = theme_preset.palette();
        let initial_hint = initial_config.texts().shortcuts_hint.to_owned();
        let draft_library_dir = initial_config.library_dir.display().to_string();
        let initial_volume = initial_config.volume;
        let initial_auto_translate = initial_config.auto_translate_lyrics;
        let initial_ytdlp_found = detect_ytdlp(&initial_config.ytdlp_path).is_some();
        let initial_ytdlp_managed = moemusic_core::is_managed_ytdlp(&initial_config.ytdlp_path);
        let initial_deno = moemusic_core::resolve_deno_binary();
        let initial_deno_found = initial_deno.is_some();
        let initial_deno_path = initial_deno.map(|p| p.display().to_string());
        let bg_art_list = list_bg_arts(&arts_dir());
        let _ = cmd_tx.send(BackendCommand::Init);

        Self {
            cmd_tx,
            evt_rx,
            rt_handle,
            draft_config: initial_config.clone(),
            config: initial_config,
            draft_library_dir,
            theme_preset,
            palette,
            mode: ViewMode::Player,
            previous_mode: ViewMode::Player,
            active_pane: ActivePane::FullView,
            search_input: String::new(),
            magnet_input: String::new(),
            search_source: SearchSourceFilter::All,
            searching: false,
            search_results: Vec::new(),
            search_sources: Vec::new(),
            search_selected: None,
            opening_torrent: false,
            opened_torrent_title: String::new(),
            opened_torrent_uri: String::new(),
            opened_torrent_files: Vec::new(),
            opened_torrent_selected: None,
            selected_torrent_file_ids: BTreeSet::new(),
            expanded_torrent_folders: BTreeSet::new(),
            downloads: Vec::new(),
            ytdlp_found: initial_ytdlp_found,
            ytdlp_managed: initial_ytdlp_managed,
            ffmpeg_found: detect_ffmpeg(),
            deno_found: initial_deno_found,
            deno_path: initial_deno_path,
            tool_installing: None,
            library: LibrarySnapshot::default(),
            library_scanning: false,
            library_browse: LibraryBrowseMode::Artists,
            library_group: LibraryGroupSelection::AllTracks,
            library_scoped_artist: None,
            library_filter: String::new(),
            library_left_idx: 0,
            library_track_selected: None,
            organize_modal: None,
            tag_editor_modal: None,
            share_card_modal: None,
            mini_mode: false,
            mini_always_on_top: false,
            saved_full_window_size: Vec2::new(1120.0, 740.0),
            telemetry: AudioTelemetry {
                volume: initial_volume,
                ..Default::default()
            },
            live_meter: None,
            queue: QueueSnapshot::default(),
            queue_selected: None,
            queue_path_input: String::new(),
            status_message: initial_hint,
            status_is_error: false,
            settings_saving: false,
            settings_status: None,
            config_dirty: false,
            config_dirty_since: None,
            config_dirty_delay_ms: 100,
            last_auto_saved_at: None,
            media_controls_active: false,
            ipc_active: false,
            ipc_endpoint: moemusic_core::default_ipc_socket_path()
                .display()
                .to_string(),
            discord_status: DiscordRpcStatus::Off,
            sleep_timer: SleepTimerSnapshot::default(),
            bg_art_list,
            bg_art_cache: None,
            cover_bg_art_raw: None,
            cover_bg_art_cache: None,
            bg_art_add_open: false,
            bg_art_new_name: String::new(),
            bg_art_new_content: String::new(),
            now_playing_cover_key: None,
            now_playing_cover_rgba: None,
            now_playing_cover_braille: None,
            now_playing_cover_ascii: None,
            now_playing_normal_tex: None,
            now_playing_tinted_tex: None,
            now_playing_braille_tex: None,
            visualizer_state: PlayerVisualizerState::default(),
            visualizer_animating: false,
            lyrics_backdrop_state: LyricsBackdropState::default(),
            lyrics_backdrop_animating: false,
            lyrics_active_screen_y: None,
            lyrics_req_id: 0,
            lyrics_track_path: None,
            lyrics_result: LyricsResult::default(),
            lyrics_loading: false,
            lyrics_translated: None,
            lyrics_translate_enabled: initial_auto_translate,
            lyrics_translating: false,
            lyrics_offset_secs: 0.0,
            lyrics_auto_follow: true,
            lyrics_scroll_y: 0.0,
            lyrics_target_y: 0.0,
            lyrics_last_frame: None,
            debug_filter: DebugLogFilter::All,
            debug_search_text: String::new(),
            debug_seen_warns: 0,
            debug_seen_errors: 0,
        }
    }

    fn texts(&self) -> &'static Texts {
        if self.mode == ViewMode::Settings {
            self.draft_config.texts()
        } else {
            self.config.texts()
        }
    }

    fn effective_translate_lang(&self) -> String {
        self.config.resolved_lyrics_translate_target()
    }

    fn apply_theme_preset(&mut self, ctx: &egui::Context, preset: ThemePreset) {
        self.theme_preset = preset;
        self.palette = preset.palette();
        apply_modular_theme(ctx, &self.palette);
    }

    fn refresh_bg_art_list(&mut self) {
        self.bg_art_list = list_bg_arts(&arts_dir());
    }

    fn build_sanitized_draft_config(&mut self) -> AppConfig {
        let trimmed_dir = self.draft_library_dir.trim();
        self.draft_config.library_dir = if trimmed_dir.is_empty() {
            default_library_dir()
        } else {
            PathBuf::from(trimmed_dir)
        };
        self.draft_config.proxy_url = self.draft_config.proxy_url.trim().to_owned();
        self.draft_config.ytdlp_path = self.draft_config.ytdlp_path.trim().to_owned();
        self.draft_config.volume = self.telemetry.volume.clamp(0.0, 1.0);
        self.draft_config.clone()
    }

    fn dispatch_save_draft_config(&mut self) {
        let cfg = self.build_sanitized_draft_config();
        self.config_dirty = false;
        self.config_dirty_since = None;
        self.settings_saving = true;
        self.settings_status = None;
        let _ = self.cmd_tx.send(BackendCommand::SaveConfig(Box::new(cfg)));
    }

    fn toggle_settings_mode(&mut self) {
        if self.mode == ViewMode::Settings {
            self.mode = self.previous_mode;
            self.active_pane = self.default_pane_for_mode(self.mode);
        } else {
            if !matches!(self.mode, ViewMode::Settings | ViewMode::Debug) {
                self.previous_mode = self.mode;
            }
            self.draft_config = self.config.clone();
            self.draft_library_dir = self.draft_config.library_dir.display().to_string();
            self.settings_status = None;
            self.refresh_bg_art_list();
            self.mode = ViewMode::Settings;
            self.active_pane = ActivePane::FullView;
        }
    }

    fn toggle_debug_mode(&mut self) {
        if self.mode == ViewMode::Debug {
            self.mode = self.previous_mode;
            self.active_pane = self.default_pane_for_mode(self.mode);
        } else {
            if !matches!(self.mode, ViewMode::Settings | ViewMode::Debug) {
                self.previous_mode = self.mode;
            }
            let (warns, errs) = global_warn_err_counts();
            self.debug_seen_warns = warns;
            self.debug_seen_errors = errs;
            self.mode = ViewMode::Debug;
            self.active_pane = ActivePane::FullView;
        }
    }

    fn open_organize_modal(&mut self) {
        let policy = self.config.feat_policy;
        let clean_tags = self.config.auto_clean_tags;
        self.organize_modal = Some(OrganizeModalState {
            policy,
            clean_tags,
            loading: true,
            preview: None,
        });
        let _ = self.cmd_tx.send(BackendCommand::OrganizeLibrary {
            input_dir: None,
            feat_policy: policy,
            clean_tags,
            copy_mode: false,
            dry_run: true,
        });
    }

    fn default_pane_for_mode(&self, mode: ViewMode) -> ActivePane {
        match mode {
            ViewMode::Library | ViewMode::Search | ViewMode::Queue => ActivePane::LeftList,
            ViewMode::Player | ViewMode::Settings | ViewMode::Debug => ActivePane::FullView,
        }
    }

    fn is_split_view(mode: ViewMode) -> bool {
        matches!(mode, ViewMode::Library | ViewMode::Search | ViewMode::Queue)
    }

    fn filtered_library_tracks(&self) -> Vec<TrackMeta> {
        let needle = self.library_filter.trim().to_ascii_lowercase();

        self.library
            .tracks
            .iter()
            .filter(|tr| {
                let disp_artist = tr
                    .album_artist
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(&tr.artist);
                let disp_album = tr
                    .album
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or("Singles");

                match &self.library_group {
                    LibraryGroupSelection::AllTracks => {}
                    LibraryGroupSelection::Artist(a) => {
                        if !disp_artist.eq_ignore_ascii_case(a) {
                            return false;
                        }
                    }
                    LibraryGroupSelection::Album { artist, album } => {
                        if !disp_artist.eq_ignore_ascii_case(artist)
                            || !disp_album.eq_ignore_ascii_case(album)
                        {
                            return false;
                        }
                    }
                }

                if !needle.is_empty() {
                    let hay = format!(
                        "{} {} {} {}",
                        tr.artist,
                        tr.album_artist.as_deref().unwrap_or(""),
                        disp_album,
                        tr.title
                    )
                    .to_ascii_lowercase();
                    if !hay.contains(&needle) {
                        return false;
                    }
                }
                true
            })
            .cloned()
            .collect()
    }

    fn library_left_entries(&self) -> Vec<(String, usize, LibraryGroupSelection)> {
        let t = self.texts();
        let needle = self.library_filter.trim().to_lowercase();

        if let Some(ref artist) = self.library_scoped_artist {
            let artist_tracks = self
                .library
                .artists
                .iter()
                .find(|a| a.name.eq_ignore_ascii_case(artist))
                .map(|a| a.track_count)
                .unwrap_or(0);
            let mut entries = vec![(
                t.lib_all_albums.to_owned(),
                artist_tracks,
                LibraryGroupSelection::Artist(artist.clone()),
            )];
            for al in &self.library.albums {
                if !al.artist.eq_ignore_ascii_case(artist) {
                    continue;
                }
                if !needle.is_empty() && !al.album.to_lowercase().contains(&needle) {
                    continue;
                }
                let label = match al.year {
                    Some(yr) => format!("{yr} — {}", al.album),
                    None => al.album.clone(),
                };
                entries.push((
                    label,
                    al.track_count,
                    LibraryGroupSelection::Album {
                        artist: al.artist.clone(),
                        album: al.album.clone(),
                    },
                ));
            }
            return entries;
        }

        let mut entries = vec![(
            t.lib_all_tracks.to_owned(),
            self.library.tracks.len(),
            LibraryGroupSelection::AllTracks,
        )];

        match self.library_browse {
            LibraryBrowseMode::All | LibraryBrowseMode::Artists => {
                for a in &self.library.artists {
                    if !needle.is_empty() && !a.name.to_lowercase().contains(&needle) {
                        continue;
                    }
                    entries.push((
                        a.name.clone(),
                        a.track_count,
                        LibraryGroupSelection::Artist(a.name.clone()),
                    ));
                }
            }
            LibraryBrowseMode::Albums => {
                for al in &self.library.albums {
                    if !needle.is_empty()
                        && !al.album.to_lowercase().contains(&needle)
                        && !al.artist.to_lowercase().contains(&needle)
                    {
                        continue;
                    }
                    let label = format!("{} — {}", al.artist, al.album);
                    entries.push((
                        label,
                        al.track_count,
                        LibraryGroupSelection::Album {
                            artist: al.artist.clone(),
                            album: al.album.clone(),
                        },
                    ));
                }
            }
        }
        entries
    }

    fn poll_backend_events(&mut self, ctx: &egui::Context) {
        while let Ok(evt) = self.evt_rx.try_recv() {
            match evt {
                BackendEvent::Initialized { config, live_meter } => {
                    let preset = ThemePreset::from_id(&config.theme);
                    self.config = *config;
                    self.draft_config = self.config.clone();
                    self.draft_library_dir = self.draft_config.library_dir.display().to_string();
                    self.telemetry.volume = self.config.volume;
                    self.lyrics_translate_enabled = self.config.auto_translate_lyrics;
                    if live_meter.is_some() {
                        self.live_meter = live_meter;
                    }
                    self.apply_theme_preset(ctx, preset);
                }
                BackendEvent::ConfigSaved { config } => {
                    let prev_tr_target = self.config.resolved_lyrics_translate_target();
                    let preset = ThemePreset::from_id(&config.theme);
                    self.config = *config;
                    let next_tr_target = self.config.resolved_lyrics_translate_target();
                    // Never clobber in-progress user edits while another change is debouncing.
                    if !self.config_dirty {
                        self.draft_config = self.config.clone();
                        self.draft_library_dir =
                            self.draft_config.library_dir.display().to_string();
                        self.apply_theme_preset(ctx, preset);
                    }
                    if prev_tr_target != next_tr_target
                        && self.lyrics_translate_enabled
                        && self.lyrics_result.has_content()
                        && let Some(ref path) = self.lyrics_track_path
                    {
                        self.lyrics_translated = None;
                        self.lyrics_translating = true;
                        let _ = self.cmd_tx.send(BackendCommand::TranslateLyrics {
                            track_path: path.clone(),
                            lyrics: self.lyrics_result.data.clone(),
                            target_lang: next_tr_target,
                            is_auto: false,
                        });
                    }
                    self.settings_saving = false;
                    self.last_auto_saved_at = Some(Instant::now());
                    self.settings_status = None;
                }
                BackendEvent::ConfigSaveFailed(err) => {
                    self.settings_saving = false;
                    self.settings_status = Some((err.clone(), true));
                    self.status_is_error = true;
                    self.status_message = err;
                }
                BackendEvent::LibraryLoaded(snap) => {
                    self.library = *snap;
                    if self.library_track_selected.is_none() && !self.library.tracks.is_empty() {
                        self.library_track_selected = Some(0);
                    }
                }
                BackendEvent::LibraryScanCompleted(report) => {
                    self.library_scanning = false;
                    self.status_is_error = false;
                    self.status_message = format!(
                        "{}: {} tracks ({} artists, {} albums) in {} ms",
                        self.texts().msg_library_scanned,
                        report.total_tracks,
                        report.artist_count,
                        report.album_count,
                        report.elapsed_ms
                    );
                }
                BackendEvent::LibraryOrganizePreview(summary) => {
                    if let Some(ref mut modal) = self.organize_modal {
                        modal.loading = false;
                        modal.preview = Some(*summary);
                    }
                }
                BackendEvent::LibraryOrganizeCompleted(summary) => {
                    self.organize_modal = None;
                    self.status_is_error = !summary.errors.is_empty();
                    self.status_message = format!(
                        "{}: moved={} skipped={} cleaned={} errors={}",
                        self.texts().msg_library_organized,
                        summary.moved_or_copied,
                        summary.skipped,
                        summary.tags_cleaned,
                        summary.errors.len()
                    );
                }
                BackendEvent::TagsCleaned { count, modified } => {
                    self.status_is_error = false;
                    self.status_message = format!(
                        "{}: {modified}/{count} files updated",
                        self.texts().msg_tags_cleaned
                    );
                }
                BackendEvent::TrackTagsSaved { old_path, updated } => {
                    self.tag_editor_modal = None;
                    if self
                        .telemetry
                        .current_track
                        .as_ref()
                        .is_some_and(|tr| std::path::Path::new(&tr.path_or_uri) == old_path)
                    {
                        self.telemetry.current_track = Some(*updated);
                    }
                    self.status_is_error = false;
                    self.status_message = self.texts().msg_tags_saved.to_owned();
                }
                BackendEvent::TrackTagsSaveFailed(err) => {
                    if let Some(ref mut modal) = self.tag_editor_modal {
                        modal.saving = false;
                        modal.notice = Some((err.clone(), true));
                    }
                    self.status_is_error = true;
                    self.status_message = err;
                }
                BackendEvent::TrackCoverFound { bytes, error } => {
                    let msg_found = self.texts().msg_cover_found.to_owned();
                    let msg_not_found = self.texts().msg_cover_not_found.to_owned();
                    if let Some(ref mut modal) = self.tag_editor_modal {
                        modal.finding_cover = false;
                        if let Some(img_bytes) = bytes {
                            modal.cover_bytes = Some(img_bytes);
                            modal.cover_preview_tex = None;
                            modal.remove_cover = false;
                            modal.notice = Some((msg_found, false));
                        } else if let Some(err) = error {
                            modal.notice = Some((err, true));
                        } else {
                            modal.notice = Some((msg_not_found, true));
                        }
                    }
                }
                BackendEvent::SearchCompleted(report) => {
                    self.searching = false;
                    self.search_results = report.results;
                    self.search_sources = report.sources;
                    self.search_selected = (!self.search_results.is_empty()).then_some(0);
                    self.status_is_error = false;
                    self.status_message = format!("Found {} result(s)", self.search_results.len());
                }
                BackendEvent::TorrentOpened { title, uri, files } => {
                    self.opening_torrent = false;
                    self.opened_torrent_title = title;
                    self.opened_torrent_uri = uri;
                    self.selected_torrent_file_ids = files.iter().map(|f| f.file_id).collect();
                    let mut folders: Vec<String> = Vec::new();
                    for f in &files {
                        let folder = torrent_parent_folder(&f.name);
                        if !folders.contains(&folder) {
                            folders.push(folder);
                        }
                    }
                    self.expanded_torrent_folders.clear();
                    if folders.len() <= 3 {
                        for folder in folders {
                            self.expanded_torrent_folders.insert(folder);
                        }
                    } else if let Some(first) = folders.into_iter().next() {
                        self.expanded_torrent_folders.insert(first);
                    }
                    self.opened_torrent_files = files;
                    self.opened_torrent_selected =
                        (!self.opened_torrent_files.is_empty()).then_some(0);
                    self.status_is_error = false;
                    self.status_message = format!(
                        "Torrent opened: {} audio track(s)",
                        self.opened_torrent_files.len()
                    );
                }
                BackendEvent::TorrentOpenFailed(err) => {
                    self.opening_torrent = false;
                    self.status_is_error = true;
                    self.status_message = err;
                }
                BackendEvent::TorrentOpenCancelled => {
                    self.opening_torrent = false;
                    self.status_is_error = false;
                    self.status_message = "Torrent metadata load cancelled.".to_owned();
                }
                BackendEvent::DownloadsUpdated(jobs) => {
                    self.downloads = jobs;
                }
                BackendEvent::LyricsLoaded {
                    request_id,
                    track_path,
                    result,
                } => {
                    if request_id < self.lyrics_req_id {
                        continue;
                    }
                    self.lyrics_req_id = request_id;
                    self.lyrics_track_path = Some(track_path.clone());
                    self.lyrics_result = *result;
                    self.lyrics_loading = false;
                    self.lyrics_auto_follow = true;
                    self.lyrics_scroll_y = 0.0;
                    self.lyrics_target_y = 0.0;
                    self.lyrics_translated = None;
                    self.lyrics_translating = false;
                    self.lyrics_active_screen_y = None;

                    if (self.lyrics_translate_enabled || self.config.auto_translate_lyrics)
                        && self.lyrics_result.has_content()
                    {
                        self.lyrics_translate_enabled = true;
                        self.lyrics_translating = true;
                        let _ = self.cmd_tx.send(BackendCommand::TranslateLyrics {
                            track_path,
                            lyrics: self.lyrics_result.data.clone(),
                            target_lang: self.effective_translate_lang(),
                            is_auto: true,
                        });
                    }
                }
                BackendEvent::LyricsTranslated { track_path, result } => {
                    self.lyrics_translating = false;
                    if self.lyrics_track_path.as_deref() == Some(track_path.as_str()) {
                        match result {
                            Ok(tr) => {
                                self.lyrics_translated = Some(*tr);
                            }
                            Err(err) => {
                                self.status_is_error = true;
                                self.status_message = format!("Lyrics translate failed: {err}");
                            }
                        }
                    }
                }
                BackendEvent::CoverBgArtReady {
                    track_key,
                    art_text,
                } => {
                    self.cover_bg_art_cache = None;
                    self.cover_bg_art_raw = art_text.map(|txt| (track_key, txt));
                }
                BackendEvent::NowPlayingCoverReady {
                    track_key,
                    rgba,
                    braille,
                    ascii,
                } => {
                    self.now_playing_cover_key = Some(track_key);
                    self.now_playing_cover_rgba = rgba;
                    self.now_playing_cover_braille = braille;
                    self.now_playing_cover_ascii = ascii;
                    self.now_playing_normal_tex = None;
                    self.now_playing_tinted_tex = None;
                    self.now_playing_braille_tex = None;
                }
                BackendEvent::SidecarLrcSaved { path } => {
                    self.lyrics_result.source = LyricsSource::Sidecar;
                    self.status_is_error = false;
                    self.status_message =
                        format!("{}: {}", self.texts().msg_lrc_saved, path.display());
                }
                BackendEvent::SystemIntegrationStatus {
                    media_controls_active,
                    ipc_active,
                    ipc_endpoint,
                    discord_status,
                } => {
                    self.media_controls_active = media_controls_active;
                    self.ipc_active = ipc_active;
                    self.ipc_endpoint = ipc_endpoint;
                    self.discord_status = discord_status;
                }
                BackendEvent::ToolsStatus {
                    ytdlp_found,
                    ytdlp_managed,
                    ffmpeg_found,
                    deno_found,
                    deno_path,
                } => {
                    self.ytdlp_found = ytdlp_found;
                    self.ytdlp_managed = ytdlp_managed;
                    self.ffmpeg_found = ffmpeg_found;
                    self.deno_found = deno_found;
                    self.deno_path = deno_path;
                }
                BackendEvent::ToolInstallProgress(prog) => {
                    self.tool_installing = Some((prog.tool, prog.percent, prog.message));
                }
                BackendEvent::ToolInstallFinished { tool, ok, message } => {
                    self.tool_installing = None;
                    self.status_is_error = !ok;
                    self.status_message = format!("[{tool}] {message}");
                }
                BackendEvent::PlaybackTelemetry(tel) => {
                    let prev_id = self
                        .telemetry
                        .current_track
                        .as_ref()
                        .map(|t| t.path_or_uri.clone());
                    let next_id = tel.current_track.as_ref().map(|t| t.path_or_uri.clone());
                    if prev_id != next_id && next_id.is_some() {
                        self.lyrics_offset_secs = 0.0;
                        self.lyrics_auto_follow = true;
                        self.lyrics_translated = None;
                        self.lyrics_translating = false;
                        self.lyrics_loading = false;
                        self.lyrics_active_screen_y = None;
                    }
                    self.telemetry = *tel;
                    let live_vol = self.telemetry.volume.clamp(0.0, 1.0);
                    self.config.volume = live_vol;
                    self.draft_config.volume = live_vol;
                }
                BackendEvent::QueueUpdated(snapshot) => {
                    self.queue = snapshot;
                    if let Some(sel) = self.queue_selected {
                        if self.queue.items.is_empty() {
                            self.queue_selected = None;
                        } else if sel >= self.queue.items.len() {
                            self.queue_selected = Some(self.queue.items.len() - 1);
                        }
                    } else if !self.queue.items.is_empty() {
                        self.queue_selected = self.queue.current_index.or(Some(0));
                    }
                }
                BackendEvent::SleepTimerUpdated(snap) => {
                    self.sleep_timer = snap;
                }
                BackendEvent::Notice { message, is_error } => {
                    self.status_message = message;
                    self.status_is_error = is_error;
                }
            }
        }
    }

    fn handle_dropped_files(&mut self, ctx: &egui::Context) {
        let dropped = ctx.input(|i| i.raw.dropped_files.clone());
        if dropped.is_empty() {
            return;
        }
        let paths: Vec<PathBuf> = dropped.into_iter().filter_map(|f| f.path).collect();
        if paths.is_empty() {
            return;
        }
        if let Some(torrent_path) = paths.iter().find(|p| {
            p.extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("torrent"))
        }) {
            let uri = torrent_path.to_string_lossy().into_owned();
            self.magnet_input = uri.clone();
            self.open_magnet_or_torrent(&uri);
            return;
        }
        let _ = self.cmd_tx.send(BackendCommand::EnqueuePaths(paths));
        if !matches!(self.mode, ViewMode::Queue) {
            self.mode = ViewMode::Queue;
            self.previous_mode = ViewMode::Queue;
            self.active_pane = ActivePane::LeftList;
        }
    }

    fn navigate_to_library_artist(&mut self, track: &TrackMeta, target_album: Option<&str>) {
        let mut candidates: Vec<String> = Vec::new();
        if let Some(ref aa) = track.album_artist {
            let trimmed = aa.trim();
            if !trimmed.is_empty() {
                candidates.push(trimmed.to_owned());
            }
        }
        let trimmed_artist = track.artist.trim();
        if !trimmed_artist.is_empty() {
            candidates.push(trimmed_artist.to_owned());
        }
        let folder_policy =
            moemusic_core::tags::resolve_artist_folder(track, self.config.feat_policy);
        if !folder_policy.is_empty() {
            candidates.push(folder_policy.clone());
        }
        let folder_primary =
            moemusic_core::tags::resolve_artist_folder(track, FeatPolicy::PrimaryArtist);
        if !folder_primary.is_empty() {
            candidates.push(folder_primary);
        }

        let matched_artist = candidates
            .iter()
            .find_map(|cand| {
                let cand_low = cand.to_lowercase();
                self.library
                    .artists
                    .iter()
                    .find(|a| a.name.to_lowercase() == cand_low)
                    .map(|a| a.name.clone())
            })
            .or_else(|| {
                candidates.iter().find_map(|cand| {
                    let cand_low = cand.to_lowercase();
                    self.library
                        .albums
                        .iter()
                        .find(|al| al.artist.to_lowercase() == cand_low)
                        .map(|al| al.artist.clone())
                })
            })
            .or_else(|| candidates.into_iter().next())
            .unwrap_or_else(|| track.artist.clone());

        self.mode = ViewMode::Library;
        self.previous_mode = ViewMode::Library;
        self.library_browse = LibraryBrowseMode::Artists;
        self.library_filter.clear();
        self.library_scoped_artist = Some(matched_artist.clone());

        if let Some(alb) = target_album.map(str::trim).filter(|s| !s.is_empty()) {
            let alb_low = alb.to_lowercase();
            let matched_album = self
                .library
                .albums
                .iter()
                .find(|a| {
                    a.artist.eq_ignore_ascii_case(&matched_artist)
                        && a.album.to_lowercase() == alb_low
                })
                .map(|a| a.album.clone())
                .unwrap_or_else(|| alb.to_owned());

            let target_group = LibraryGroupSelection::Album {
                artist: matched_artist,
                album: matched_album,
            };
            let entries = self.library_left_entries();
            self.library_left_idx = entries
                .iter()
                .position(|(_, _, g)| *g == target_group)
                .unwrap_or(0);
            self.library_group = target_group;
        } else {
            self.library_group = LibraryGroupSelection::Artist(matched_artist);
            self.library_left_idx = 0;
        }

        self.library_track_selected = Some(0);
        self.active_pane = ActivePane::RightDetails;
    }

    fn open_magnet_or_torrent(&mut self, raw: &str) -> bool {
        let trimmed = raw.trim().trim_matches('"').trim_matches('\'').trim();
        if !(is_magnet_uri(trimmed) || is_torrent_url_or_file(trimmed)) {
            return false;
        }
        let title = derive_torrent_title(trimmed);
        self.mode = ViewMode::Search;
        self.previous_mode = ViewMode::Search;
        self.opening_torrent = true;
        self.opened_torrent_files.clear();
        self.selected_torrent_file_ids.clear();
        self.expanded_torrent_folders.clear();
        self.active_pane = ActivePane::RightDetails;
        let _ = self.cmd_tx.send(BackendCommand::OpenTorrent {
            title,
            uri: trimmed.to_owned(),
        });
        true
    }

    fn handle_keyboard_shortcuts(&mut self, ctx: &egui::Context) {
        let wants_keyboard = ctx.wants_keyboard_input();

        let escape_pressed = ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::Escape));
        if escape_pressed {
            if self.tag_editor_modal.is_some() {
                self.tag_editor_modal = None;
                return;
            }
            if self.share_card_modal.is_some() {
                self.share_card_modal = None;
                return;
            }
            if self.organize_modal.is_some() {
                self.organize_modal = None;
                return;
            }
            if self.opening_torrent {
                self.opening_torrent = false;
                let _ = self.cmd_tx.send(BackendCommand::CancelOpenTorrent);
                return;
            }
            if wants_keyboard {
                if let Some(id) = ctx.memory(|m| m.focused()) {
                    ctx.memory_mut(|m| m.surrender_focus(id));
                }
                self.active_pane = ActivePane::LeftList;
                return;
            }
            if self.mode == ViewMode::Library && self.library_scoped_artist.is_some() {
                self.library_scoped_artist = None;
                self.library_group = LibraryGroupSelection::AllTracks;
                self.library_left_idx = 0;
                self.library_track_selected = None;
                return;
            }
        }

        if self.organize_modal.is_some()
            || self.tag_editor_modal.is_some()
            || self.share_card_modal.is_some()
        {
            return;
        }

        let toggle_mini = ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, Key::M));
        if toggle_mini {
            self.toggle_mini_mode(ctx);
            return;
        }

        let focus_search = ctx.input_mut(|i| {
            i.consume_key(egui::Modifiers::COMMAND, Key::F)
                || (!wants_keyboard && i.consume_key(egui::Modifiers::NONE, Key::Slash))
        });
        if focus_search {
            ctx.memory_mut(|m| m.request_focus(egui::Id::new("search_input")));
            self.active_pane = ActivePane::SearchInput;
            return;
        }

        let toggle_settings =
            ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, Key::Comma));
        if toggle_settings {
            self.toggle_settings_mode();
            return;
        }

        let toggle_debug = ctx.input_mut(|i| {
            i.consume_key(egui::Modifiers::NONE, Key::F12)
                || i.consume_key(egui::Modifiers::COMMAND, Key::D)
        });
        if toggle_debug {
            self.toggle_debug_mode();
            return;
        }

        if wants_keyboard {
            return;
        }

        if self.mode == ViewMode::Library
            && self.library_scoped_artist.is_some()
            && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::Backspace))
        {
            self.library_scoped_artist = None;
            self.library_group = LibraryGroupSelection::AllTracks;
            self.library_left_idx = 0;
            self.library_track_selected = None;
            return;
        }

        let (
            play_pause,
            next_k,
            prev_k,
            mute_k,
            seek_back,
            seek_fwd,
            left_k,
            right_k,
            tab_k,
            up_k,
            down_k,
            enter_k,
        ) = ctx.input_mut(|i| {
            (
                i.consume_key(egui::Modifiers::NONE, Key::Space),
                i.consume_key(egui::Modifiers::NONE, Key::N),
                i.consume_key(egui::Modifiers::NONE, Key::P),
                i.consume_key(egui::Modifiers::NONE, Key::M),
                i.consume_key(egui::Modifiers::NONE, Key::OpenBracket),
                i.consume_key(egui::Modifiers::NONE, Key::CloseBracket),
                i.consume_key(egui::Modifiers::NONE, Key::ArrowLeft),
                i.consume_key(egui::Modifiers::NONE, Key::ArrowRight),
                i.consume_key(egui::Modifiers::NONE, Key::Tab),
                i.consume_key(egui::Modifiers::NONE, Key::ArrowUp),
                i.consume_key(egui::Modifiers::NONE, Key::ArrowDown),
                i.consume_key(egui::Modifiers::NONE, Key::Enter),
            )
        });

        if play_pause {
            let _ = self.cmd_tx.send(BackendCommand::TogglePlayPause);
            ctx.request_repaint_after(Duration::from_millis(40));
            return;
        }
        if next_k {
            let _ = self.cmd_tx.send(BackendCommand::NextTrack);
            return;
        }
        if prev_k {
            let _ = self.cmd_tx.send(BackendCommand::PrevTrack);
            return;
        }
        if mute_k {
            let _ = self.cmd_tx.send(BackendCommand::ToggleMute);
            return;
        }
        if seek_back {
            let target = (self.telemetry.position_secs - 5.0).max(0.0);
            let _ = self.cmd_tx.send(BackendCommand::Seek(target));
            return;
        }
        if seek_fwd {
            let max_dur = self.telemetry.duration_secs.max(0.0);
            let target = if max_dur > 0.0 {
                (self.telemetry.position_secs + 5.0).min(max_dur)
            } else {
                self.telemetry.position_secs + 5.0
            };
            let _ = self.cmd_tx.send(BackendCommand::Seek(target));
            return;
        }

        if Self::is_split_view(self.mode) {
            if left_k {
                self.active_pane = ActivePane::LeftList;
                return;
            }
            if right_k {
                self.active_pane = ActivePane::RightDetails;
                return;
            }
            if tab_k {
                self.active_pane = if self.active_pane == ActivePane::LeftList {
                    ActivePane::RightDetails
                } else {
                    ActivePane::LeftList
                };
                return;
            }
        }

        if self.mode == ViewMode::Library {
            if self.active_pane == ActivePane::LeftList {
                let entries = self.library_left_entries();
                if !entries.is_empty() {
                    if up_k {
                        if let Some(next) =
                            step_index(Some(self.library_left_idx), entries.len(), -1)
                        {
                            self.library_left_idx = next;
                            self.library_group = entries[next].2.clone();
                            self.library_track_selected = Some(0);
                        }
                    } else if down_k {
                        if let Some(next) =
                            step_index(Some(self.library_left_idx), entries.len(), 1)
                        {
                            self.library_left_idx = next;
                            self.library_group = entries[next].2.clone();
                            self.library_track_selected = Some(0);
                        }
                    } else if enter_k {
                        self.active_pane = ActivePane::RightDetails;
                    }
                }
            } else if self.active_pane == ActivePane::RightDetails {
                let tracks = self.filtered_library_tracks();
                if !tracks.is_empty() {
                    if up_k {
                        self.library_track_selected =
                            step_index(self.library_track_selected, tracks.len(), -1);
                    } else if down_k {
                        self.library_track_selected =
                            step_index(self.library_track_selected, tracks.len(), 1);
                    } else if enter_k {
                        let idx = self
                            .library_track_selected
                            .unwrap_or(0)
                            .min(tracks.len() - 1);
                        let _ = self.cmd_tx.send(BackendCommand::PlayTracks {
                            tracks,
                            start_index: idx,
                        });
                    }
                }
            }
        } else if self.mode == ViewMode::Queue && !self.queue.items.is_empty() {
            let len = self.queue.items.len();
            if up_k {
                self.queue_selected = step_index(self.queue_selected, len, -1);
            } else if down_k {
                self.queue_selected = step_index(self.queue_selected, len, 1);
            } else if enter_k && let Some(idx) = self.queue_selected {
                let _ = self.cmd_tx.send(BackendCommand::PlayQueueIndex(idx));
            }
        }
    }

    fn trigger_search(&mut self) {
        let query = self.search_input.trim().to_owned();
        if query.is_empty() {
            self.status_is_error = true;
            self.status_message = self.texts().msg_enter_search_query.to_owned();
            return;
        }

        // Direct paste support: magnet or .torrent opens torrent inspector immediately.
        if is_magnet_uri(&query) || is_torrent_url_or_file(&query) {
            self.mode = ViewMode::Search;
            self.previous_mode = ViewMode::Search;
            self.active_pane = ActivePane::RightDetails;
            self.opening_torrent = true;
            self.opened_torrent_files.clear();
            let _ = self.cmd_tx.send(BackendCommand::OpenTorrent {
                title: query.clone(),
                uri: query,
            });
            return;
        }

        // Direct paste support: direct audio URL or web URL starts download immediately.
        if is_direct_audio_url(&query) || is_web_url(&query) {
            self.mode = ViewMode::Search;
            self.previous_mode = ViewMode::Search;
            self.active_pane = ActivePane::RightDetails;
            let kind = if is_direct_audio_url(&query) {
                SourceKind::DirectUrl
            } else {
                SourceKind::Online
            };
            let item = SearchResultItem {
                id: format!("direct:{}", query.len()),
                title: query.clone(),
                artist: None,
                album: None,
                duration_secs: None,
                size_bytes: None,
                seeders: None,
                format_badge: if kind == SourceKind::DirectUrl {
                    "URL".to_owned()
                } else {
                    "WEB".to_owned()
                },
                source_name: if kind == SourceKind::DirectUrl {
                    "DIRECT".to_owned()
                } else {
                    "YT-DLP".to_owned()
                },
                source_kind: kind,
                uri: query,
                thumbnail_url: None,
                is_pack: false,
            };
            let _ = self
                .cmd_tx
                .send(BackendCommand::DownloadSearchItem { item });
            return;
        }

        self.mode = ViewMode::Search;
        self.previous_mode = ViewMode::Search;
        self.active_pane = ActivePane::LeftList;
        self.searching = true;
        self.status_is_error = false;
        self.status_message = format!("{} ('{query}')", self.texts().msg_searching);
        let _ = self.cmd_tx.send(BackendCommand::Search {
            query,
            filter: self.search_source,
        });
    }

    fn ensure_bg_art_loaded(&mut self, ctx: &egui::Context, name: &str) {
        if self
            .bg_art_cache
            .as_ref()
            .is_some_and(|cached| cached.name == name)
        {
            return;
        }
        let dir = arts_dir();
        let kind = match load_bg_art(&dir, name) {
            Ok(raw) => {
                if is_braille_art(&raw) {
                    match Self::build_braille_texture(ctx, name, &raw) {
                        Some((texture, base_size)) => BgArtKind::Braille { texture, base_size },
                        None => BgArtKind::Ascii {
                            trimmed: String::new(),
                        },
                    }
                } else {
                    BgArtKind::Ascii {
                        trimmed: Self::trim_ascii_art(&raw),
                    }
                }
            }
            Err(err) => {
                moemusic_core::log_warn!(
                    LogCategory::System,
                    "UI/ART",
                    "Failed to load background art \"{name}\": {err}"
                );
                BgArtKind::Ascii {
                    trimmed: String::new(),
                }
            }
        };
        self.bg_art_cache = Some(CachedBgArt {
            name: name.to_owned(),
            kind,
        });
    }

    fn build_braille_texture(
        ctx: &egui::Context,
        name: &str,
        text: &str,
    ) -> Option<(egui::TextureHandle, Vec2)> {
        let lines: Vec<Vec<char>> = text.lines().map(|l| l.chars().collect()).collect();
        let mut min_row = usize::MAX;
        let mut max_row = 0usize;
        let mut min_col = usize::MAX;
        let mut max_col = 0usize;

        for (r, row) in lines.iter().enumerate() {
            for (c, &ch) in row.iter().enumerate() {
                if let Some(mask) = decode_braille_mask(ch)
                    && mask.iter().flatten().any(|&dot| dot)
                {
                    min_row = min_row.min(r);
                    max_row = max_row.max(r);
                    min_col = min_col.min(c);
                    max_col = max_col.max(c);
                }
            }
        }
        if min_row > max_row || min_col > max_col {
            return None;
        }

        let char_cols = max_col - min_col + 1;
        let char_rows = max_row - min_row + 1;
        let img_w = (char_cols * 4).saturating_sub(1).max(1);
        let img_h = (char_rows * 8).saturating_sub(1).max(1);
        let mut rgba = vec![0u8; img_w * img_h * 4];

        for (r, row) in lines.iter().enumerate().take(max_row + 1).skip(min_row) {
            let end_col = row.len().min(max_col + 1);
            for (c, &ch) in row.iter().enumerate().take(end_col).skip(min_col) {
                let Some(mask) = decode_braille_mask(ch) else {
                    continue;
                };
                let base_x = (c - min_col) * 4;
                let base_y = (r - min_row) * 8;
                for (dy, dot_row) in mask.iter().enumerate() {
                    for (dx, &active) in dot_row.iter().enumerate() {
                        if !active {
                            continue;
                        }
                        let px = base_x + dx * 2;
                        let py = base_y + dy * 2;
                        if px < img_w && py < img_h {
                            let idx = (py * img_w + px) * 4;
                            rgba[idx] = 255;
                            rgba[idx + 1] = 255;
                            rgba[idx + 2] = 255;
                            rgba[idx + 3] = 255;
                        }
                    }
                }
            }
        }

        let color_img = egui::ColorImage::from_rgba_unmultiplied([img_w, img_h], &rgba);
        let texture = ctx.load_texture(
            format!("bg_art_{name}"),
            color_img,
            egui::TextureOptions::NEAREST,
        );
        Some((texture, Vec2::new(img_w as f32, img_h as f32)))
    }

    fn trim_ascii_art(raw: &str) -> String {
        let normalized = raw.replace("\r\n", "\n");
        let lines: Vec<&str> = normalized.lines().map(str::trim_end).collect();
        let Some(first_non_empty) = lines.iter().position(|l| !l.trim().is_empty()) else {
            return String::new();
        };
        let last_non_empty = lines
            .iter()
            .rposition(|l| !l.trim().is_empty())
            .unwrap_or(first_non_empty);
        let slice = &lines[first_non_empty..=last_non_empty];
        let common_indent = slice
            .iter()
            .filter(|l| !l.trim().is_empty())
            .map(|l| l.bytes().take_while(|b| *b == b' ').count())
            .min()
            .unwrap_or(0);
        slice
            .iter()
            .map(|l| {
                if l.trim().is_empty() {
                    ""
                } else {
                    l.get(common_indent..).unwrap_or("")
                }
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn ensure_cover_bg_art_loaded(&mut self, ctx: &egui::Context) {
        let Some((ref key, ref raw)) = self.cover_bg_art_raw else {
            self.cover_bg_art_cache = None;
            return;
        };
        if self
            .cover_bg_art_cache
            .as_ref()
            .is_some_and(|cached| cached.name == *key)
        {
            return;
        }
        let kind = if is_braille_art(raw) {
            match Self::build_braille_texture(ctx, key, raw) {
                Some((texture, base_size)) => BgArtKind::Braille { texture, base_size },
                None => BgArtKind::Ascii {
                    trimmed: String::new(),
                },
            }
        } else {
            BgArtKind::Ascii {
                trimmed: Self::trim_ascii_art(raw),
            }
        };
        self.cover_bg_art_cache = Some(CachedBgArt {
            name: key.clone(),
            kind,
        });
    }

    fn render_central_background_art(&mut self, ctx: &egui::Context, ui: &egui::Ui) {
        let (cover_mode, enabled, selected, strength, scale, tone) =
            if self.mode == ViewMode::Settings {
                (
                    self.draft_config.cover_art_bg_mode,
                    self.draft_config.bg_art_enabled,
                    self.draft_config.bg_art_selected.clone(),
                    self.draft_config.bg_art_strength,
                    self.draft_config.bg_art_scale,
                    self.draft_config.bg_art_tone,
                )
            } else {
                (
                    self.config.cover_art_bg_mode,
                    self.config.bg_art_enabled,
                    self.config.bg_art_selected.clone(),
                    self.config.bg_art_strength,
                    self.config.bg_art_scale,
                    self.config.bg_art_tone,
                )
            };

        if cover_mode == CoverArtBgMode::Off {
            return;
        }

        let use_cover = matches!(
            cover_mode,
            CoverArtBgMode::CoverBraille | CoverArtBgMode::CoverAscii
        ) && self.cover_bg_art_raw.is_some();

        if use_cover {
            self.ensure_cover_bg_art_loaded(ctx);
        } else if enabled && let Some(ref name) = selected.filter(|s| !s.trim().is_empty()) {
            self.ensure_bg_art_loaded(ctx, name);
        } else {
            return;
        }

        let cached_opt = if use_cover {
            self.cover_bg_art_cache.as_ref()
        } else {
            self.bg_art_cache.as_ref()
        };
        let Some(cached) = cached_opt else {
            return;
        };

        let alpha = (strength.clamp(0.03, 0.45) * 255.0).round() as u8;
        let tint = match tone {
            BgArtTone::Darker => Color32::from_rgba_unmultiplied(0, 0, 0, alpha),
            BgArtTone::Lighter => Color32::from_rgba_unmultiplied(255, 255, 255, alpha),
        };
        let clamped_scale = scale.clamp(0.5, 2.5);
        let panel_rect = ui.max_rect();
        let anchor = panel_rect.left_bottom() + Vec2::new(12.0, -12.0);
        let painter = ui.painter().with_clip_rect(panel_rect);

        match &cached.kind {
            BgArtKind::Braille { texture, base_size } => {
                let draw_size = *base_size * clamped_scale;
                let dest_rect = egui::Rect::from_min_size(
                    egui::pos2(anchor.x, anchor.y - draw_size.y),
                    draw_size,
                );
                let uv = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
                painter.image(texture.id(), dest_rect, uv, tint);
            }
            BgArtKind::Ascii { trimmed } => {
                if trimmed.is_empty() {
                    return;
                }
                let font = egui::FontId::new(11.0 * clamped_scale, egui::FontFamily::Monospace);
                let galley = painter.layout_no_wrap(trimmed.clone(), font, tint);
                let pos = egui::pos2(anchor.x, anchor.y - galley.size().y);
                painter.galley(pos, galley, tint);
            }
        }
    }

    fn open_directory_in_file_manager(dir: &std::path::Path) {
        if let Err(err) = std::fs::create_dir_all(dir) {
            moemusic_core::log_warn!(
                LogCategory::System,
                "UI",
                "Failed to create directory {}: {err}",
                dir.display()
            );
            return;
        }

        #[cfg(target_os = "macos")]
        let cmd = ("open", vec![dir.as_os_str().to_owned()]);
        #[cfg(target_os = "linux")]
        let cmd = ("xdg-open", vec![dir.as_os_str().to_owned()]);
        #[cfg(target_os = "windows")]
        let cmd = ("explorer", vec![dir.as_os_str().to_owned()]);

        if let Err(err) = std::process::Command::new(cmd.0).args(cmd.1).spawn() {
            moemusic_core::log_warn!(
                LogCategory::System,
                "UI",
                "Failed to open directory {}: {err}",
                dir.display()
            );
        }
    }

    fn render_top_bar(&mut self, ctx: &egui::Context) {
        let palette = self.palette;
        let t = self.texts();

        egui::TopBottomPanel::top("command_bar")
            .frame(module_frame(&palette))
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    if mode_button(ui, &palette, t.tab_lyrics, self.mode == ViewMode::Player)
                        .clicked()
                    {
                        self.mode = ViewMode::Player;
                        self.previous_mode = ViewMode::Player;
                        self.active_pane = ActivePane::FullView;
                    }
                    let lib_label = if self.library.tracks.is_empty() {
                        t.tab_library.to_owned()
                    } else {
                        format!("{} [{}]", t.tab_library, self.library.tracks.len())
                    };
                    if mode_button(ui, &palette, &lib_label, self.mode == ViewMode::Library)
                        .clicked()
                    {
                        self.mode = ViewMode::Library;
                        self.previous_mode = ViewMode::Library;
                        self.active_pane = ActivePane::LeftList;
                    }
                    let queue_label = if self.queue.items.is_empty() {
                        t.tab_queue.to_owned()
                    } else {
                        format!("{} [{}]", t.tab_queue, self.queue.items.len())
                    };
                    if mode_button(ui, &palette, &queue_label, self.mode == ViewMode::Queue)
                        .clicked()
                    {
                        self.mode = ViewMode::Queue;
                        self.previous_mode = ViewMode::Queue;
                        self.active_pane = ActivePane::LeftList;
                    }
                    if mode_button(ui, &palette, t.tab_search, self.mode == ViewMode::Search)
                        .clicked()
                    {
                        self.mode = ViewMode::Search;
                        self.previous_mode = ViewMode::Search;
                        self.active_pane = ActivePane::LeftList;
                    }
                    if mode_button(
                        ui,
                        &palette,
                        t.tab_settings,
                        self.mode == ViewMode::Settings,
                    )
                    .on_hover_text(t.settings_tooltip)
                    .clicked()
                    {
                        self.toggle_settings_mode();
                    }

                    let (total_warns, total_errs) = global_warn_err_counts();
                    if self.mode == ViewMode::Debug {
                        self.debug_seen_warns = total_warns;
                        self.debug_seen_errors = total_errs;
                    }
                    let unread_errs = total_errs.saturating_sub(self.debug_seen_errors);
                    let unread_warns = total_warns.saturating_sub(self.debug_seen_warns);
                    let (dbg_label, dbg_accent) = if unread_errs > 0 {
                        (
                            format!("{} [{unread_errs} ERR]", t.tab_debug),
                            Some(palette.accent_red),
                        )
                    } else if unread_warns > 0 {
                        (
                            format!("{} [{unread_warns} WARN]", t.tab_debug),
                            Some(palette.accent_amber),
                        )
                    } else {
                        (t.tab_debug.to_owned(), None)
                    };
                    let dbg_active = self.mode == ViewMode::Debug;
                    let (dbg_bg, dbg_fg, dbg_border) = if dbg_active {
                        (
                            palette.accent_amber,
                            palette.text_on_accent,
                            palette.accent_amber,
                        )
                    } else if let Some(accent) = dbg_accent {
                        (palette.bg_recessed, accent, accent)
                    } else {
                        (palette.bg_recessed, palette.text_muted, palette.border)
                    };
                    if ui
                        .add(
                            egui::Button::new(RichText::new(dbg_label).color(dbg_fg).strong())
                                .fill(dbg_bg)
                                .stroke(border_stroke(dbg_border))
                                .corner_radius(CornerRadius::ZERO)
                                .min_size(Vec2::new(66.0, 22.0)),
                        )
                        .on_hover_text(t.debug_tooltip)
                        .clicked()
                    {
                        self.toggle_debug_mode();
                    }

                    ui.separator();

                    let search_btn_width = 72.0;
                    let source_pills_width = 204.0;
                    let clear_btn_width = if self.search_input.is_empty() {
                        0.0
                    } else {
                        24.0
                    };
                    let input_width = (ui.available_width()
                        - search_btn_width
                        - source_pills_width
                        - clear_btn_width
                        - 20.0)
                        .max(80.0);

                    let edit = egui::TextEdit::singleline(&mut self.search_input)
                        .id(egui::Id::new("search_input"))
                        .hint_text(t.search_hint)
                        .desired_width(input_width);
                    let search_resp = ui.add(edit);
                    if search_resp.gained_focus() || search_resp.has_focus() {
                        self.active_pane = ActivePane::SearchInput;
                    }
                    if search_resp.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                        self.trigger_search();
                    }

                    if !self.search_input.is_empty() {
                        let clear_btn = egui::Button::new(
                            RichText::new("×").color(palette.text_muted).strong(),
                        )
                        .fill(palette.bg_recessed)
                        .stroke(border_stroke(palette.border))
                        .corner_radius(CornerRadius::ZERO)
                        .min_size(Vec2::new(20.0, 22.0));
                        if ui.add(clear_btn).clicked() {
                            self.search_input.clear();
                        }
                    }

                    let search_btn = egui::Button::new(
                        RichText::new(t.btn_search)
                            .color(palette.text_on_accent)
                            .strong(),
                    )
                    .fill(palette.accent_amber)
                    .stroke(border_stroke(palette.accent_amber))
                    .corner_radius(CornerRadius::ZERO)
                    .min_size(Vec2::new(search_btn_width, 22.0));
                    if ui.add(search_btn).clicked() {
                        self.trigger_search();
                    }

                    for (kind, label, tip) in [
                        (SearchSourceFilter::All, t.src_all, t.src_all_tooltip),
                        (SearchSourceFilter::Local, t.src_local, t.src_local_tooltip),
                        (SearchSourceFilter::Torrent, t.src_tor, t.src_tor_tooltip),
                        (SearchSourceFilter::Online, t.src_net, t.src_net_tooltip),
                    ] {
                        if source_pill(ui, &palette, label, self.search_source == kind)
                            .on_hover_text(tip)
                            .clicked()
                        {
                            self.search_source = kind;
                        }
                    }
                });

                ui.add_space(3.0);

                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(t.status_ready)
                            .color(palette.accent_cyan)
                            .small(),
                    );
                    ui.separator();
                    let msg_color = if self.status_is_error {
                        palette.accent_red
                    } else {
                        palette.text_muted
                    };
                    ui.label(RichText::new(&self.status_message).color(msg_color).small());

                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.add(
                            egui::Button::new(
                                RichText::new(t.engine_badge)
                                    .color(palette.accent_green)
                                    .small(),
                            )
                            .fill(palette.bg_recessed)
                            .stroke(border_stroke(palette.border))
                            .corner_radius(CornerRadius::ZERO)
                            .sense(Sense::hover()),
                        );
                    });
                });

                if self.mode == ViewMode::Search && !self.search_sources.is_empty() {
                    ui.add_space(3.0);
                    ui.horizontal_wrapped(|ui| {
                        for src in &self.search_sources {
                            let (chip_text, chip_color, hover_text) = if let Some(ref err) =
                                src.error
                            {
                                (
                                    format!("[{}: {err}]", src.name),
                                    palette.accent_red,
                                    format!("{} — error ({} ms): {err}", src.name, src.duration_ms),
                                )
                            } else if src.count > 0 {
                                (
                                    format!("[{}: {}]", src.name, src.count),
                                    palette.accent_green,
                                    format!(
                                        "{}: {} result(s) ({} ms)",
                                        src.name, src.count, src.duration_ms
                                    ),
                                )
                            } else {
                                (
                                    format!("[{}: 0]", src.name),
                                    palette.accent_amber,
                                    format!("{}: 0 results ({} ms)", src.name, src.duration_ms),
                                )
                            };
                            ui.add(
                                egui::Button::new(
                                    RichText::new(chip_text).color(chip_color).small().strong(),
                                )
                                .fill(palette.bg_recessed)
                                .stroke(border_stroke(chip_color))
                                .corner_radius(CornerRadius::ZERO)
                                .sense(Sense::hover()),
                            )
                            .on_hover_text(hover_text);
                        }
                    });
                }
            });
    }

    fn render_bottom_player_dock(&mut self, ctx: &egui::Context) {
        let palette = self.palette;
        let t = self.texts();
        let tel = self.telemetry.clone();
        let repeat = self.queue.repeat;
        let shuffle = self.queue.shuffle;

        let mut pending_cmd: Option<BackendCommand> = None;

        egui::TopBottomPanel::bottom("player_dock")
            .frame(module_frame(&palette))
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    let (status_text, status_color) = match tel.status {
                        PlaybackStatus::Playing => ("[PLAY]", palette.accent_green),
                        PlaybackStatus::Paused => ("[PAUSE]", palette.accent_amber),
                        PlaybackStatus::Buffering => ("[BUFF]", palette.accent_cyan),
                        PlaybackStatus::Stopped => ("[STOP]", palette.text_muted),
                    };
                    ui.add(
                        egui::Button::new(
                            RichText::new(status_text)
                                .color(status_color)
                                .small()
                                .strong(),
                        )
                        .fill(palette.bg_recessed)
                        .stroke(border_stroke(status_color))
                        .corner_radius(CornerRadius::ZERO)
                        .sense(Sense::hover()),
                    );

                    if let Some(ref tr) = tel.current_track {
                        let label = truncate_chars(&format!("{} — {}", tr.artist, tr.title), 48);
                        let dock_title_resp = ui.add(
                            egui::Label::new(
                                RichText::new(label).color(palette.text_primary).strong(),
                            )
                            .sense(Sense::click()),
                        );
                        if dock_title_resp.hovered() && self.mode != ViewMode::Player {
                            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                        }
                        if dock_title_resp.clicked() && self.mode != ViewMode::Player {
                            self.mode = ViewMode::Player;
                            self.previous_mode = ViewMode::Player;
                            self.active_pane = ActivePane::FullView;
                        }
                        let rate_khz =
                            tr.sample_rate_hz.unwrap_or(tel.sample_rate_hz) as f64 / 1000.0;
                        ui.add(
                            egui::Button::new(
                                RichText::new(format!("{} {rate_khz:.1}kHz", tr.format.badge()))
                                    .color(palette.accent_cyan)
                                    .small(),
                            )
                            .fill(palette.bg_recessed)
                            .stroke(border_stroke(palette.border))
                            .corner_radius(CornerRadius::ZERO)
                            .sense(Sense::hover()),
                        );
                    } else {
                        ui.label(RichText::new(t.dock_no_track).color(palette.text_muted));
                    }

                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let vol_pct = (tel.volume.clamp(0.0, 1.0) * 100.0).round() as u32;
                        let vol_label = format!("{} {:>3}%", t.dock_vol_label, vol_pct);
                        if let Some(new_vol) = draw_interactive_bar(
                            ui,
                            &palette,
                            88.0,
                            20.0,
                            if tel.muted { 0.0 } else { tel.volume },
                            &vol_label,
                            if tel.muted {
                                palette.text_muted
                            } else {
                                palette.accent_cyan
                            },
                        ) {
                            pending_cmd = Some(BackendCommand::SetVolume(new_vol));
                        }

                        let btn_style = self.config.button_style;

                        if action_button(
                            ui,
                            &palette,
                            btn_style,
                            UiIcon::MiniPlayer,
                            t.btn_mini_player,
                            "Mini-Player [Ctrl/Cmd+M]",
                            self.mini_mode,
                            palette.accent_cyan,
                        )
                        .clicked()
                        {
                            self.toggle_mini_mode(ctx);
                        }

                        let mute_lbl = if tel.muted {
                            t.dock_unmute
                        } else {
                            t.dock_mute
                        };
                        let mute_icon = if tel.muted {
                            UiIcon::Muted
                        } else {
                            UiIcon::VolumeOn
                        };
                        let mute_accent = if tel.muted {
                            palette.accent_red
                        } else {
                            palette.text_muted
                        };
                        if action_button(
                            ui,
                            &palette,
                            btn_style,
                            mute_icon,
                            mute_lbl,
                            "Mute [M]",
                            tel.muted,
                            mute_accent,
                        )
                        .clicked()
                        {
                            pending_cmd = Some(BackendCommand::ToggleMute);
                        }

                        // Compact Sleep Timer (`SLP`) pill + sharp popup menu.
                        let (slp_suffix, slp_active) = match self.sleep_timer.mode {
                            SleepTimerMode::Off => (None, false),
                            SleepTimerMode::EndOfTrack => (Some("EOT".to_owned()), true),
                            SleepTimerMode::Minutes(_) => {
                                let rem = self.sleep_timer.remaining_secs.unwrap_or(0.0);
                                (Some(format_duration(rem)), true)
                            }
                        };
                        let slp_accent = if slp_active {
                            palette.accent_amber
                        } else {
                            palette.text_muted
                        };
                        let slp_resp = action_button_ext(
                            ui,
                            &palette,
                            btn_style,
                            UiIcon::Sleep,
                            t.dock_sleep,
                            slp_suffix.as_deref(),
                            "Sleep Timer",
                            slp_active,
                            slp_accent,
                            true,
                        );
                        egui::Popup::menu(&slp_resp)
                            .frame(
                                egui::Frame::new()
                                    .fill(palette.bg_panel)
                                    .stroke(border_stroke(palette.accent_amber))
                                    .corner_radius(CornerRadius::ZERO)
                                    .inner_margin(egui::Margin::same(6)),
                            )
                            .show(|ui| {
                                ui.set_min_width(132.0);
                                for (mode, label) in [
                                    (SleepTimerMode::Off, t.sleep_off),
                                    (SleepTimerMode::Minutes(15), t.sleep_15m),
                                    (SleepTimerMode::Minutes(30), t.sleep_30m),
                                    (SleepTimerMode::Minutes(45), t.sleep_45m),
                                    (SleepTimerMode::Minutes(60), t.sleep_60m),
                                    (SleepTimerMode::EndOfTrack, t.sleep_eot),
                                ] {
                                    let selected = self.sleep_timer.mode == mode;
                                    let (bg, fg) = if selected {
                                        (palette.bg_row_selected, palette.accent_amber)
                                    } else {
                                        (Color32::TRANSPARENT, palette.text_primary)
                                    };
                                    if ui
                                        .add(
                                            egui::Button::new(
                                                RichText::new(label).color(fg).small(),
                                            )
                                            .fill(bg)
                                            .stroke(egui::Stroke::NONE)
                                            .corner_radius(CornerRadius::ZERO)
                                            .min_size(Vec2::new(124.0, 22.0)),
                                        )
                                        .clicked()
                                    {
                                        pending_cmd = Some(BackendCommand::SetSleepTimer(mode));
                                        ui.close();
                                    }
                                }
                            });

                        let (rpt_lbl, rpt_icon, rpt_active) = match repeat {
                            RepeatMode::Off => (t.dock_rpt_off, UiIcon::RepeatOff, false),
                            RepeatMode::All => (t.dock_rpt_all, UiIcon::RepeatAll, true),
                            RepeatMode::One => (t.dock_rpt_one, UiIcon::RepeatOne, true),
                        };
                        let r_accent = if rpt_active {
                            palette.accent_amber
                        } else {
                            palette.text_muted
                        };
                        if action_button(
                            ui, &palette, btn_style, rpt_icon, rpt_lbl, rpt_lbl, rpt_active,
                            r_accent,
                        )
                        .clicked()
                        {
                            pending_cmd = Some(BackendCommand::CycleRepeat);
                        }

                        let s_accent = if shuffle {
                            palette.accent_cyan
                        } else {
                            palette.text_muted
                        };
                        if action_button(
                            ui,
                            &palette,
                            btn_style,
                            UiIcon::Shuffle,
                            t.dock_shf,
                            "Shuffle",
                            shuffle,
                            s_accent,
                        )
                        .clicked()
                        {
                            pending_cmd = Some(BackendCommand::ToggleShuffle);
                        }

                        if action_button(
                            ui,
                            &palette,
                            btn_style,
                            UiIcon::Stop,
                            t.dock_stop,
                            t.dock_stop,
                            false,
                            palette.accent_red,
                        )
                        .clicked()
                        {
                            pending_cmd = Some(BackendCommand::StopPlayback);
                        }
                        if action_button(
                            ui,
                            &palette,
                            btn_style,
                            UiIcon::Next,
                            ">|",
                            "Next [N]",
                            false,
                            palette.text_primary,
                        )
                        .clicked()
                        {
                            pending_cmd = Some(BackendCommand::NextTrack);
                        }

                        let (pp_lbl, pp_icon, pp_accent) = if tel.status == PlaybackStatus::Playing
                        {
                            (t.dock_pause, UiIcon::Pause, palette.accent_amber)
                        } else {
                            (t.dock_play, UiIcon::Play, palette.accent_green)
                        };
                        if action_button(
                            ui,
                            &palette,
                            btn_style,
                            pp_icon,
                            pp_lbl,
                            "Play / Pause [Space]",
                            true,
                            pp_accent,
                        )
                        .clicked()
                        {
                            pending_cmd = Some(BackendCommand::TogglePlayPause);
                            ctx.request_repaint_after(Duration::from_millis(40));
                        }

                        if action_button(
                            ui,
                            &palette,
                            btn_style,
                            UiIcon::Prev,
                            "|<",
                            "Previous [P]",
                            false,
                            palette.text_primary,
                        )
                        .clicked()
                        {
                            pending_cmd = Some(BackendCommand::PrevTrack);
                        }
                    });
                });

                ui.add_space(4.0);

                ui.horizontal(|ui| {
                    let viz_width = 164.0;
                    let seek_width = (ui.available_width() - viz_width - 10.0).max(140.0);
                    let ratio = if tel.duration_secs > 0.0 {
                        (tel.position_secs / tel.duration_secs).clamp(0.0, 1.0) as f32
                    } else {
                        0.0
                    };
                    let time_label = format!(
                        "{} / {}",
                        format_duration(tel.position_secs),
                        format_duration(tel.duration_secs)
                    );
                    if let Some(new_ratio) = draw_interactive_bar(
                        ui,
                        &palette,
                        seek_width,
                        18.0,
                        ratio,
                        &time_label,
                        palette.progress_fill,
                    ) && tel.duration_secs > 0.0
                    {
                        let target_secs = f64::from(new_ratio) * tel.duration_secs;
                        pending_cmd = Some(BackendCommand::Seek(target_secs));
                    }

                    ui.add_space(6.0);
                    draw_level_visualizer(ui, &palette, viz_width, 18.0, &tel.levels);
                });
            });

        if let Some(cmd) = pending_cmd {
            let _ = self.cmd_tx.send(cmd);
        }
    }

    fn selected_or_playing_track(&self) -> Option<&TrackMeta> {
        if self.mode == ViewMode::Queue {
            if let Some(sel) = self.queue_selected
                && let Some(tr) = self.queue.items.get(sel)
            {
                return Some(tr);
            }
            if let Some(cur) = self.queue.current_index
                && let Some(tr) = self.queue.items.get(cur)
            {
                return Some(tr);
            }
        }
        self.telemetry.current_track.as_ref()
    }

    fn render_right_panel(&mut self, ctx: &egui::Context) {
        if !Self::is_split_view(self.mode) {
            return;
        }
        let palette = self.palette;
        let active = self.active_pane == ActivePane::RightDetails;
        let mut frame = module_frame(&palette);
        if active {
            frame = frame.stroke(border_stroke(palette.accent_amber));
        }

        let default_w = if self.mode == ViewMode::Library {
            680.0
        } else {
            380.0
        };

        egui::SidePanel::right("right_panel")
            .default_width(default_w)
            .min_width(300.0)
            .resizable(true)
            .frame(frame)
            .show(ctx, |ui| {
                let panel_rect = ui.max_rect();
                if ui.input(|i| {
                    i.pointer.any_pressed()
                        && i.pointer
                            .interact_pos()
                            .is_some_and(|p| panel_rect.contains(p))
                }) {
                    self.active_pane = ActivePane::RightDetails;
                }

                if self.mode == ViewMode::Library {
                    self.render_library_tracks_pane(ui, active);
                } else if self.mode == ViewMode::Search {
                    self.render_search_inspector_pane(ui, active);
                } else {
                    self.render_track_details_pane(ui, active);
                }
            });
    }

    fn render_library_tracks_pane(&mut self, ui: &mut egui::Ui, active: bool) {
        let palette = self.palette;
        let t = self.texts();
        let tracks = self.filtered_library_tracks();
        let total_dur: f64 = tracks.iter().filter_map(|tr| tr.duration_secs).sum();

        let group_title = match &self.library_group {
            LibraryGroupSelection::AllTracks => t.lib_all_tracks.to_owned(),
            LibraryGroupSelection::Artist(a) => a.clone(),
            LibraryGroupSelection::Album { artist, album } => format!("{artist} — {album}"),
        };

        ui.horizontal(|ui| {
            ui.label(
                RichText::new(format!("{} [{}]", t.hdr_tracks, tracks.len()))
                    .color(if active {
                        palette.accent_amber
                    } else {
                        palette.text_muted
                    })
                    .strong(),
            );
            ui.separator();
            ui.label(
                RichText::new(truncate_chars(&group_title, 44))
                    .color(palette.accent_cyan)
                    .small(),
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.label(
                    RichText::new(format_duration(total_dur))
                        .color(palette.text_muted)
                        .small(),
                );
            });
        });

        let mut pending_cmd: Option<BackendCommand> = None;
        let mut jump_to_settings = false;
        let mut open_tag_edit: Option<TrackMeta> = None;
        let btn_style = self.config.button_style;

        // Footer control bar inside the right pane.
        egui::TopBottomPanel::bottom("library_tracks_footer")
            .frame(
                egui::Frame::new()
                    .fill(palette.bg_recessed)
                    .stroke(border_stroke(palette.border))
                    .corner_radius(CornerRadius::ZERO)
                    .inner_margin(egui::Margin::same(6)),
            )
            .show_inside(ui, |ui| {
                ui.horizontal(|ui| {
                    let has_tracks = !tracks.is_empty();
                    let play_btn = egui::Button::new(
                        RichText::new(format!("▶ {}", t.btn_play))
                            .color(palette.text_on_accent)
                            .small()
                            .strong(),
                    )
                    .fill(palette.accent_green)
                    .stroke(border_stroke(palette.accent_green))
                    .corner_radius(CornerRadius::ZERO);
                    if ui.add_enabled(has_tracks, play_btn).clicked() {
                        let idx = self
                            .library_track_selected
                            .unwrap_or(0)
                            .min(tracks.len().saturating_sub(1));
                        pending_cmd = Some(BackendCommand::PlayTracks {
                            tracks: tracks.clone(),
                            start_index: idx,
                        });
                    }

                    let q_btn = egui::Button::new(
                        RichText::new(t.btn_enqueue)
                            .color(palette.accent_cyan)
                            .small()
                            .strong(),
                    )
                    .fill(palette.bg_panel)
                    .stroke(border_stroke(palette.accent_cyan))
                    .corner_radius(CornerRadius::ZERO);
                    if ui.add_enabled(has_tracks, q_btn).clicked() {
                        let to_add = if let Some(idx) = self.library_track_selected
                            && let Some(tr) = tracks.get(idx)
                        {
                            vec![tr.clone()]
                        } else {
                            tracks.clone()
                        };
                        pending_cmd = Some(BackendCommand::EnqueueTracks(to_add));
                    }

                    let clean_btn = egui::Button::new(
                        RichText::new(t.btn_clean_tags)
                            .color(palette.accent_amber)
                            .small(),
                    )
                    .fill(palette.bg_panel)
                    .stroke(border_stroke(palette.accent_amber))
                    .corner_radius(CornerRadius::ZERO);
                    if ui.add_enabled(has_tracks, clean_btn).clicked() {
                        let paths: Vec<PathBuf> = if let Some(idx) = self.library_track_selected
                            && let Some(tr) = tracks.get(idx)
                        {
                            vec![PathBuf::from(&tr.path_or_uri)]
                        } else {
                            tracks
                                .iter()
                                .map(|tr| PathBuf::from(&tr.path_or_uri))
                                .collect()
                        };
                        pending_cmd = Some(BackendCommand::CleanTrackTags { paths });
                    }

                    let selected_track = if has_tracks {
                        let idx = self
                            .library_track_selected
                            .unwrap_or(0)
                            .min(tracks.len().saturating_sub(1));
                        tracks.get(idx).cloned()
                    } else {
                        None
                    };
                    if action_button_ext(
                        ui,
                        &palette,
                        btn_style,
                        UiIcon::EditTags,
                        t.btn_edit_tags,
                        None,
                        t.btn_edit_tags,
                        false,
                        palette.accent_cyan,
                        selected_track.is_some(),
                    )
                    .clicked()
                    {
                        open_tag_edit = selected_track;
                    }

                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let policy_badge = match self.config.feat_policy {
                            FeatPolicy::PrimaryArtist => "FEAT: PRIMARY",
                            FeatPolicy::SeparateFeat => "FEAT: SEPARATE",
                        };
                        let policy_btn = egui::Button::new(
                            RichText::new(policy_badge)
                                .color(palette.accent_cyan)
                                .small(),
                        )
                        .fill(palette.bg_panel)
                        .stroke(border_stroke(palette.border))
                        .corner_radius(CornerRadius::ZERO);
                        if ui
                            .add(policy_btn)
                            .on_hover_text(t.feat_policy_hint)
                            .clicked()
                        {
                            jump_to_settings = true;
                        }
                    });
                });
            });

        // Column header: # | FMT | DUR | ARTIST | TITLE
        ui.add_space(2.0);
        ui.horizontal(|ui| {
            ui.label(RichText::new("#  ").color(palette.text_muted).small());
            ui.add_space(6.0);
            ui.label(
                RichText::new(t.col_format)
                    .color(palette.text_muted)
                    .small(),
            );
            ui.add_space(12.0);
            ui.label(
                RichText::new(t.col_duration)
                    .color(palette.text_muted)
                    .small(),
            );
            ui.add_space(14.0);
            ui.label(
                RichText::new(t.col_artist)
                    .color(palette.text_muted)
                    .small(),
            );
            ui.add_space(90.0);
            ui.label(RichText::new(t.col_title).color(palette.text_muted).small());
        });
        draw_hline(ui, palette.border);

        if tracks.is_empty() {
            ui.centered_and_justified(|ui| {
                ui.label(RichText::new(t.empty_library).color(palette.text_muted));
            });
        } else {
            let playing_id = self
                .telemetry
                .current_track
                .as_ref()
                .map(|tr| tr.id.as_str());
            let is_playing = self.telemetry.status == PlaybackStatus::Playing;
            let mut next_selected = self.library_track_selected;
            let mut drill_artist: Option<String> = None;

            egui::ScrollArea::vertical()
                .id_salt("library_tracks_scroll")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    for (idx, tr) in tracks.iter().enumerate() {
                        let is_selected = self.library_track_selected == Some(idx);
                        let is_current = playing_id == Some(tr.id.as_str());

                        let row_fill = if is_selected {
                            palette.bg_row_selected
                        } else if idx % 2 == 1 {
                            palette.bg_row_alt
                        } else {
                            Color32::TRANSPARENT
                        };
                        let row_border = if is_selected {
                            border_stroke(palette.accent_amber)
                        } else {
                            egui::Stroke::NONE
                        };

                        let mut artist_clicked = false;
                        let resp = egui::Frame::new()
                            .fill(row_fill)
                            .stroke(row_border)
                            .corner_radius(CornerRadius::ZERO)
                            .inner_margin(egui::Margin::symmetric(5, 3))
                            .show(ui, |ui| {
                                ui.set_min_width(ui.available_width());
                                ui.horizontal(|ui| {
                                    let marker = if is_current && is_playing {
                                        "[▶]".to_owned()
                                    } else if let Some(tn) = tr.track_number {
                                        format!("{tn:>2} ")
                                    } else {
                                        format!("{:>2} ", idx + 1)
                                    };
                                    let m_color = if is_current {
                                        palette.accent_green
                                    } else {
                                        palette.text_muted
                                    };
                                    ui.label(RichText::new(marker).color(m_color).strong());

                                    ui.label(
                                        RichText::new(format!("{:<4}", tr.format.badge()))
                                            .color(palette.accent_cyan)
                                            .small(),
                                    );
                                    let dur = tr
                                        .duration_secs
                                        .map(format_duration)
                                        .unwrap_or_else(|| "--:--".to_owned());
                                    ui.label(RichText::new(dur).color(palette.text_muted).small());

                                    let artist_text =
                                        format!("{:<18}", truncate_chars(&tr.artist, 18));
                                    let artist_resp = ui.add(
                                        egui::Label::new(
                                            RichText::new(artist_text)
                                                .color(palette.accent_cyan)
                                                .small(),
                                        )
                                        .sense(Sense::click()),
                                    );
                                    if artist_resp.hovered() {
                                        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                                    }
                                    if artist_resp.clicked() {
                                        artist_clicked = true;
                                        drill_artist = Some(tr.artist.clone());
                                    }

                                    let title_color = if is_current {
                                        palette.accent_green
                                    } else if is_selected {
                                        palette.accent_amber
                                    } else {
                                        palette.text_primary
                                    };
                                    ui.label(
                                        RichText::new(truncate_chars(&tr.title, 36))
                                            .color(title_color),
                                    );

                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        if tr.has_lyrics {
                                            ui.label(
                                                RichText::new("[LRC]")
                                                    .color(palette.accent_cyan)
                                                    .small(),
                                            );
                                        }
                                        if tr.has_cover {
                                            ui.label(
                                                RichText::new("[ART]")
                                                    .color(palette.accent_amber)
                                                    .small(),
                                            );
                                        }
                                    });
                                });
                            })
                            .response
                            .interact(Sense::click());

                        if !artist_clicked && resp.clicked() {
                            next_selected = Some(idx);
                            self.active_pane = ActivePane::RightDetails;
                        }
                        if !artist_clicked && resp.double_clicked() {
                            next_selected = Some(idx);
                            pending_cmd = Some(BackendCommand::PlayTracks {
                                tracks: tracks.clone(),
                                start_index: idx,
                            });
                        }
                    }
                });

            self.library_track_selected = next_selected;
            if let Some(artist) = drill_artist {
                self.library_scoped_artist = Some(artist.clone());
                self.library_group = LibraryGroupSelection::Artist(artist);
                self.library_left_idx = 0;
                self.library_track_selected = Some(0);
            }
        }

        if let Some(tr) = open_tag_edit {
            self.open_tag_editor_modal(&tr);
        }
        if let Some(cmd) = pending_cmd {
            let _ = self.cmd_tx.send(cmd);
        }
        if jump_to_settings {
            self.toggle_settings_mode();
        }
    }

    fn render_track_details_pane(&mut self, ui: &mut egui::Ui, active: bool) {
        let palette = self.palette;
        let t = self.texts();
        let inspected = self.selected_or_playing_track().cloned();
        let live_channels = self.telemetry.channels;
        let btn_style = self.config.button_style;
        let mut open_tag_edit: Option<TrackMeta> = None;

        ui.horizontal(|ui| {
            ui.label(
                RichText::new(t.hdr_track_details)
                    .color(if active {
                        palette.accent_amber
                    } else {
                        palette.text_muted
                    })
                    .strong(),
            );
            if let Some(ref tr) = inspected {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if action_button_ext(
                        ui,
                        &palette,
                        btn_style,
                        UiIcon::EditTags,
                        t.btn_edit_tags,
                        None,
                        t.btn_edit_tags,
                        false,
                        palette.accent_cyan,
                        std::path::Path::new(&tr.path_or_uri).is_file(),
                    )
                    .clicked()
                    {
                        open_tag_edit = Some(tr.clone());
                    }
                });
            }
        });
        if let Some(tr) = open_tag_edit {
            self.open_tag_editor_modal(&tr);
        }
        draw_hline(ui, palette.border);

        let Some(track) = inspected else {
            ui.centered_and_justified(|ui| {
                ui.label(RichText::new(t.empty_details).color(palette.text_muted));
            });
            return;
        };

        ui.add_space(4.0);
        egui::ScrollArea::vertical()
            .id_salt("track_details_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                detail_row(
                    ui,
                    &palette,
                    t.detail_title,
                    &track.title,
                    palette.text_primary,
                );
                detail_row(
                    ui,
                    &palette,
                    t.detail_artist,
                    &track.artist,
                    palette.accent_cyan,
                );
                if let Some(ref album) = track.album {
                    detail_row(ui, &palette, t.detail_album, album, palette.text_primary);
                }
                ui.add_space(4.0);
                draw_hline(ui, palette.border);
                ui.add_space(4.0);

                detail_row(
                    ui,
                    &palette,
                    t.detail_format,
                    track.format.badge(),
                    palette.accent_amber,
                );
                let sr_text = track
                    .sample_rate_hz
                    .map(|hz| format!("{hz} Hz ({:.1} kHz)", f64::from(hz) / 1000.0))
                    .unwrap_or_else(|| "-".to_owned());
                detail_row(
                    ui,
                    &palette,
                    t.detail_sample_rate,
                    &sr_text,
                    palette.text_primary,
                );
                detail_row(
                    ui,
                    &palette,
                    t.detail_channels,
                    &format!("{live_channels} ch"),
                    palette.text_primary,
                );
                let br_text = track
                    .bitrate_kbps
                    .map(|kb| format!("{kb} kbps"))
                    .unwrap_or_else(|| "-".to_owned());
                detail_row(
                    ui,
                    &palette,
                    t.detail_bitrate,
                    &br_text,
                    palette.text_primary,
                );
                let dur_text = track
                    .duration_secs
                    .map(format_duration)
                    .unwrap_or_else(|| "00:00".to_owned());
                detail_row(
                    ui,
                    &palette,
                    t.detail_duration,
                    &dur_text,
                    palette.accent_green,
                );

                ui.add_space(4.0);
                draw_hline(ui, palette.border);
                ui.add_space(4.0);
                ui.label(
                    RichText::new(t.detail_path)
                        .color(palette.text_muted)
                        .small(),
                );
                ui.add(
                    egui::Label::new(
                        RichText::new(&track.path_or_uri)
                            .color(palette.text_primary)
                            .small(),
                    )
                    .wrap(),
                );
            });
    }

    fn render_central_panel(&mut self, ctx: &egui::Context) {
        let palette = self.palette;
        let left_active =
            Self::is_split_view(self.mode) && self.active_pane == ActivePane::LeftList;
        let mut frame = module_frame(&palette).fill(palette.bg_deep);
        if left_active {
            frame = frame.stroke(border_stroke(palette.accent_amber));
        }

        egui::CentralPanel::default().frame(frame).show(ctx, |ui| {
            let panel_rect = ui.max_rect();
            if Self::is_split_view(self.mode)
                && ui.input(|i| {
                    i.pointer.any_pressed()
                        && i.pointer
                            .interact_pos()
                            .is_some_and(|p| panel_rect.contains(p))
                })
            {
                self.active_pane = ActivePane::LeftList;
            }

            self.render_central_background_art(ctx, ui);

            match self.mode {
                ViewMode::Library => self.render_library_left_pane(ui, left_active),
                ViewMode::Search => self.render_search_results_pane(ui, left_active),
                ViewMode::Queue => self.render_queue_body(ui, left_active),
                ViewMode::Player => self.render_player_body(ctx, ui),
                ViewMode::Settings => self.render_settings_body(ctx, ui),
                ViewMode::Debug => self.render_debug_body(ctx, ui),
            }
        });
    }

    fn render_library_left_pane(&mut self, ui: &mut egui::Ui, active: bool) {
        let palette = self.palette;
        let t = self.texts();

        ui.horizontal(|ui| {
            ui.label(
                RichText::new(format!("{} [{}]", t.hdr_library, self.library.tracks.len()))
                    .color(if active {
                        palette.accent_amber
                    } else {
                        palette.text_muted
                    })
                    .strong(),
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let btn_style = self.config.button_style;
                if action_button(
                    ui,
                    &palette,
                    btn_style,
                    UiIcon::Organize,
                    t.btn_organize,
                    t.btn_organize,
                    false,
                    palette.accent_amber,
                )
                .clicked()
                {
                    self.open_organize_modal();
                }

                let scan_label = if self.library_scanning {
                    t.btn_scanning
                } else {
                    t.btn_scan
                };
                if action_button_ext(
                    ui,
                    &palette,
                    btn_style,
                    UiIcon::Scan,
                    scan_label,
                    None,
                    t.btn_scan,
                    self.library_scanning,
                    palette.accent_cyan,
                    !self.library_scanning,
                )
                .clicked()
                {
                    self.library_scanning = true;
                    let _ = self.cmd_tx.send(BackendCommand::ScanLibrary);
                }
            });
        });

        ui.add_space(3.0);

        // Browse mode pills (ALL / ARTISTS / ALBUMS) or active artist drill-down breadcrumb.
        if let Some(ref scoped_artist) = self.library_scoped_artist.clone() {
            ui.horizontal(|ui| {
                let back_btn = egui::Button::new(
                    RichText::new(t.lib_back_artists)
                        .color(palette.accent_cyan)
                        .small()
                        .strong(),
                )
                .fill(palette.bg_recessed)
                .stroke(border_stroke(palette.accent_cyan))
                .corner_radius(CornerRadius::ZERO);
                if ui.add(back_btn).clicked() {
                    self.library_scoped_artist = None;
                    self.library_group = LibraryGroupSelection::AllTracks;
                    self.library_left_idx = 0;
                    self.library_track_selected = None;
                }
                ui.label(RichText::new("/").color(palette.text_muted).small());
                ui.label(
                    RichText::new(truncate_chars(scoped_artist, 22))
                        .color(palette.accent_amber)
                        .small()
                        .strong(),
                );
            });
        } else {
            ui.horizontal(|ui| {
                for (mode, label) in [
                    (LibraryBrowseMode::All, t.lib_filter_all),
                    (LibraryBrowseMode::Artists, t.lib_filter_artists),
                    (LibraryBrowseMode::Albums, t.lib_filter_albums),
                ] {
                    if option_pill(ui, &palette, label, self.library_browse == mode).clicked() {
                        self.library_browse = mode;
                        self.library_left_idx = 0;
                        if mode == LibraryBrowseMode::All {
                            self.library_group = LibraryGroupSelection::AllTracks;
                        }
                    }
                }
            });
        }

        ui.add_space(2.0);
        ui.allocate_ui_with_layout(
            Vec2::new(ui.available_width(), 22.0),
            Layout::right_to_left(Align::Center),
            |ui| {
                ui.spacing_mut().item_spacing = Vec2::new(4.0, 0.0);
                if !self.library_filter.is_empty() {
                    let clear_btn =
                        egui::Button::new(RichText::new("×").color(palette.text_muted).strong())
                            .fill(palette.bg_recessed)
                            .stroke(border_stroke(palette.border))
                            .corner_radius(CornerRadius::ZERO)
                            .min_size(Vec2::new(20.0, 22.0));
                    if ui.add(clear_btn).clicked() {
                        self.library_filter.clear();
                    }
                }
                let filter_w = ui.available_width().max(80.0);
                ui.add(
                    egui::TextEdit::singleline(&mut self.library_filter)
                        .hint_text(t.lib_filter_hint)
                        .desired_width(filter_w),
                );
            },
        );

        draw_hline(ui, palette.border);

        let entries = self.library_left_entries();
        egui::ScrollArea::vertical()
            .id_salt("library_left_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                for (idx, (label, count, group)) in entries.iter().enumerate() {
                    let is_selected = self.library_group == *group;
                    let row_fill = if is_selected {
                        palette.bg_row_selected
                    } else if idx % 2 == 1 {
                        palette.bg_row_alt
                    } else {
                        Color32::TRANSPARENT
                    };
                    let row_border = if is_selected {
                        border_stroke(palette.accent_amber)
                    } else {
                        egui::Stroke::NONE
                    };

                    let resp = egui::Frame::new()
                        .fill(row_fill)
                        .stroke(row_border)
                        .corner_radius(CornerRadius::ZERO)
                        .inner_margin(egui::Margin::symmetric(6, 3))
                        .show(ui, |ui| {
                            ui.set_min_width(ui.available_width());
                            ui.horizontal(|ui| {
                                let fg = if is_selected {
                                    palette.accent_amber
                                } else {
                                    palette.text_primary
                                };
                                ui.label(RichText::new(truncate_chars(label, 36)).color(fg));

                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    ui.label(
                                        RichText::new(format!("[{count}]"))
                                            .color(palette.text_muted)
                                            .small(),
                                    );
                                });
                            });
                        })
                        .response
                        .interact(Sense::click());

                    if resp.clicked() {
                        if self.library_scoped_artist.is_none()
                            && let LibraryGroupSelection::Artist(ref artist_name) = *group
                        {
                            self.library_scoped_artist = Some(artist_name.clone());
                            self.library_left_idx = 0;
                        } else {
                            self.library_left_idx = idx;
                        }
                        self.library_group = group.clone();
                        self.library_track_selected = Some(0);
                        self.active_pane = ActivePane::LeftList;
                    }
                    if resp.double_clicked() {
                        self.library_left_idx = idx;
                        self.library_group = group.clone();
                        let tracks = self.filtered_library_tracks();
                        if !tracks.is_empty() {
                            let _ = self.cmd_tx.send(BackendCommand::PlayTracks {
                                tracks,
                                start_index: 0,
                            });
                        }
                    }
                }
            });
    }

    fn render_organize_modal(&mut self, ctx: &egui::Context) {
        if self.organize_modal.is_none() {
            return;
        }
        let palette = self.palette;
        let t = self.texts();

        let mut close_modal = false;
        let mut re_preview: Option<(FeatPolicy, bool)> = None;
        let mut trigger_apply: Option<(FeatPolicy, bool)> = None;

        egui::Window::new(t.modal_organize_title)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
            .fixed_size(Vec2::new(620.0, 360.0))
            .frame(
                egui::Frame::new()
                    .fill(palette.bg_panel)
                    .stroke(border_stroke(palette.accent_amber))
                    .corner_radius(CornerRadius::ZERO)
                    .inner_margin(egui::Margin::same(10)),
            )
            .show(ctx, |ui| {
                let Some(ref mut modal) = self.organize_modal else {
                    return;
                };

                // Policy & auto-clean controls right inside the modal.
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new(t.lbl_feat_policy).color(palette.text_muted));
                    if option_pill(
                        ui,
                        &palette,
                        t.feat_policy_primary,
                        modal.policy == FeatPolicy::PrimaryArtist,
                    )
                    .clicked()
                        && modal.policy != FeatPolicy::PrimaryArtist
                    {
                        modal.policy = FeatPolicy::PrimaryArtist;
                        modal.loading = true;
                        re_preview = Some((modal.policy, modal.clean_tags));
                    }
                    if option_pill(
                        ui,
                        &palette,
                        t.feat_policy_separate,
                        modal.policy == FeatPolicy::SeparateFeat,
                    )
                    .clicked()
                        && modal.policy != FeatPolicy::SeparateFeat
                    {
                        modal.policy = FeatPolicy::SeparateFeat;
                        modal.loading = true;
                        re_preview = Some((modal.policy, modal.clean_tags));
                    }
                });

                ui.add_space(4.0);
                if ui
                    .checkbox(&mut modal.clean_tags, t.chk_auto_clean_tags)
                    .changed()
                {
                    modal.loading = true;
                    re_preview = Some((modal.policy, modal.clean_tags));
                }

                ui.add_space(4.0);
                draw_hline(ui, palette.border);
                ui.add_space(4.0);

                if modal.loading {
                    ui.label(RichText::new(t.modal_organize_scanning).color(palette.accent_cyan));
                } else if let Some(ref preview) = modal.preview {
                    ui.label(
                        RichText::new(format!(
                            "{}: {} (scanned={}, skipped={}, clean={})",
                            t.modal_organize_summary,
                            preview.moved_or_copied,
                            preview.total_scanned,
                            preview.skipped,
                            preview.tags_cleaned
                        ))
                        .color(palette.accent_amber)
                        .strong(),
                    );
                    ui.add_space(4.0);

                    if preview.planned.is_empty() {
                        ui.label(
                            RichText::new(t.modal_organize_nothing).color(palette.accent_green),
                        );
                    } else {
                        egui::ScrollArea::vertical()
                            .id_salt("organize_preview_scroll")
                            .max_height(180.0)
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                for item in preview.planned.iter().take(40) {
                                    let src_name = item
                                        .source
                                        .file_name()
                                        .and_then(|s| s.to_str())
                                        .unwrap_or("?");
                                    let dst_name = item
                                        .target
                                        .file_name()
                                        .and_then(|s| s.to_str())
                                        .unwrap_or("?");
                                    let line = format!(
                                        "{src_name}  ->  {}/{}/{dst_name}",
                                        item.artist_folder, item.album_folder
                                    );
                                    ui.label(
                                        RichText::new(truncate_chars(&line, 86))
                                            .color(palette.text_primary)
                                            .small(),
                                    );
                                }
                            });
                    }
                }

                ui.add_space(8.0);
                draw_hline(ui, palette.border);
                ui.add_space(6.0);

                ui.horizontal(|ui| {
                    let can_apply = !modal.loading
                        && modal
                            .preview
                            .as_ref()
                            .is_some_and(|p| p.moved_or_copied > 0 || p.tags_cleaned > 0);
                    let apply_btn = egui::Button::new(
                        RichText::new(t.btn_apply)
                            .color(palette.text_on_accent)
                            .strong(),
                    )
                    .fill(palette.accent_green)
                    .stroke(border_stroke(palette.accent_green))
                    .corner_radius(CornerRadius::ZERO)
                    .min_size(Vec2::new(100.0, 24.0));
                    if ui.add_enabled(can_apply, apply_btn).clicked() {
                        trigger_apply = Some((modal.policy, modal.clean_tags));
                    }

                    let cancel_btn =
                        egui::Button::new(RichText::new(t.btn_cancel).color(palette.text_primary))
                            .fill(palette.bg_recessed)
                            .stroke(border_stroke(palette.border))
                            .corner_radius(CornerRadius::ZERO)
                            .min_size(Vec2::new(100.0, 24.0));
                    if ui.add(cancel_btn).clicked() {
                        close_modal = true;
                    }
                });
            });

        if close_modal {
            self.organize_modal = None;
        } else if let Some((policy, clean_tags)) = re_preview {
            let _ = self.cmd_tx.send(BackendCommand::OrganizeLibrary {
                input_dir: None,
                feat_policy: policy,
                clean_tags,
                copy_mode: false,
                dry_run: true,
            });
        } else if let Some((policy, clean_tags)) = trigger_apply {
            if let Some(ref mut modal) = self.organize_modal {
                modal.loading = true;
            }
            let _ = self.cmd_tx.send(BackendCommand::OrganizeLibrary {
                input_dir: None,
                feat_policy: policy,
                clean_tags,
                copy_mode: false,
                dry_run: false,
            });
        }
    }

    fn render_queue_body(&mut self, ui: &mut egui::Ui, active: bool) {
        let palette = self.palette;
        let t = self.texts();

        ui.horizontal(|ui| {
            ui.label(
                RichText::new(format!("{} [{}]", t.hdr_queue, self.queue.items.len()))
                    .color(if active {
                        palette.accent_amber
                    } else {
                        palette.text_muted
                    })
                    .strong(),
            );
        });

        ui.add_space(3.0);

        let mut pending_cmd: Option<BackendCommand> = None;
        ui.horizontal(|ui| {
            let btns_w = 186.0;
            let input_w = (ui.available_width() - btns_w).max(100.0);
            let resp = ui.add(
                egui::TextEdit::singleline(&mut self.queue_path_input)
                    .hint_text(t.queue_path_hint)
                    .desired_width(input_w),
            );
            let submit_enter = resp.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));

            let add_btn = egui::Button::new(
                RichText::new(t.btn_add)
                    .color(palette.accent_cyan)
                    .small()
                    .strong(),
            )
            .fill(palette.bg_recessed)
            .stroke(border_stroke(palette.accent_cyan))
            .corner_radius(CornerRadius::ZERO);
            if ui.add(add_btn).clicked() || submit_enter {
                let raw = self
                    .queue_path_input
                    .trim()
                    .trim_matches('"')
                    .trim_matches('\'');
                if !raw.is_empty() {
                    pending_cmd = Some(BackendCommand::EnqueuePaths(vec![PathBuf::from(raw)]));
                    self.queue_path_input.clear();
                }
            }

            let play_btn = egui::Button::new(
                RichText::new(t.btn_play)
                    .color(palette.text_on_accent)
                    .small()
                    .strong(),
            )
            .fill(palette.accent_green)
            .stroke(border_stroke(palette.accent_green))
            .corner_radius(CornerRadius::ZERO);
            if ui.add(play_btn).clicked() {
                let raw = self
                    .queue_path_input
                    .trim()
                    .trim_matches('"')
                    .trim_matches('\'');
                if !raw.is_empty() {
                    pending_cmd = Some(BackendCommand::PlayPaths(vec![PathBuf::from(raw)]));
                    self.queue_path_input.clear();
                } else if let Some(idx) = self.queue_selected {
                    pending_cmd = Some(BackendCommand::PlayQueueIndex(idx));
                }
            }

            let clear_btn =
                egui::Button::new(RichText::new(t.btn_clear).color(palette.accent_red).small())
                    .fill(palette.bg_recessed)
                    .stroke(border_stroke(palette.accent_red))
                    .corner_radius(CornerRadius::ZERO);
            if ui.add(clear_btn).clicked() {
                pending_cmd = Some(BackendCommand::ClearQueue);
            }
        });

        ui.add_space(3.0);

        ui.horizontal(|ui| {
            ui.label(RichText::new("#   ").color(palette.text_muted).small());
            ui.add_space(8.0);
            ui.label(
                RichText::new(t.col_format)
                    .color(palette.text_muted)
                    .small(),
            );
            ui.add_space(16.0);
            ui.label(
                RichText::new(t.col_duration)
                    .color(palette.text_muted)
                    .small(),
            );
            ui.add_space(18.0);
            ui.label(RichText::new(t.col_title).color(palette.text_muted).small());
        });
        draw_hline(ui, palette.border);

        if self.queue.items.is_empty() {
            ui.centered_and_justified(|ui| {
                ui.label(RichText::new(t.empty_queue).color(palette.text_muted));
            });
        } else {
            let current_playing_idx = self.queue.current_index;
            let is_playing = self.telemetry.status == PlaybackStatus::Playing;
            let mut select_idx: Option<usize> = None;

            egui::ScrollArea::vertical()
                .id_salt("queue_table_scroll")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    for (idx, item) in self.queue.items.iter().enumerate() {
                        let is_selected = self.queue_selected == Some(idx);
                        let is_current = current_playing_idx == Some(idx);

                        let row_fill = if is_selected {
                            palette.bg_row_selected
                        } else if idx % 2 == 1 {
                            palette.bg_row_alt
                        } else {
                            Color32::TRANSPARENT
                        };
                        let row_border = if is_selected {
                            border_stroke(palette.accent_amber)
                        } else {
                            egui::Stroke::NONE
                        };

                        let mut removed_this_row = false;
                        let mut clicked_this_row = false;
                        let mut dbl_clicked_this_row = false;

                        egui::Frame::new()
                            .fill(row_fill)
                            .stroke(row_border)
                            .corner_radius(CornerRadius::ZERO)
                            .inner_margin(egui::Margin::symmetric(6, 3))
                            .show(ui, |ui| {
                                let row_w = ui.available_width().max(80.0);
                                ui.allocate_ui_with_layout(
                                    Vec2::new(row_w, 24.0),
                                    Layout::right_to_left(Align::Center),
                                    |ui| {
                                        // Allocate `[x]` FIRST in its own non-overlapping right-hand rect
                                        // so row clicks never swallow the remove button.
                                        let rm_btn = egui::Button::new(
                                            RichText::new("[x]").color(palette.accent_red).small(),
                                        )
                                        .fill(Color32::TRANSPARENT)
                                        .stroke(egui::Stroke::NONE)
                                        .corner_radius(CornerRadius::ZERO);
                                        if ui.add(rm_btn).clicked() {
                                            removed_this_row = true;
                                            pending_cmd =
                                                Some(BackendCommand::RemoveQueueItem(idx));
                                        }

                                        let left_w = ui.available_width().max(40.0);
                                        let left_resp = ui
                                            .allocate_ui_with_layout(
                                                Vec2::new(left_w, 22.0),
                                                Layout::left_to_right(Align::Center),
                                                |ui| {
                                                    let idx_label = if is_current && is_playing {
                                                        "[▶]".to_owned()
                                                    } else {
                                                        format!("{:>3}", idx + 1)
                                                    };
                                                    let idx_color = if is_current {
                                                        palette.accent_green
                                                    } else {
                                                        palette.text_muted
                                                    };
                                                    ui.label(
                                                        RichText::new(idx_label)
                                                            .color(idx_color)
                                                            .strong(),
                                                    );

                                                    ui.add_space(6.0);
                                                    ui.label(
                                                        RichText::new(format!(
                                                            "{:<4}",
                                                            item.format.badge()
                                                        ))
                                                        .color(palette.accent_cyan)
                                                        .small(),
                                                    );

                                                    ui.add_space(8.0);
                                                    let dur = item
                                                        .duration_secs
                                                        .map(format_duration)
                                                        .unwrap_or_else(|| "--:--".to_owned());
                                                    ui.label(
                                                        RichText::new(dur)
                                                            .color(palette.text_muted)
                                                            .small(),
                                                    );

                                                    ui.add_space(10.0);
                                                    let title_color = if is_current {
                                                        palette.accent_green
                                                    } else if is_selected {
                                                        palette.accent_amber
                                                    } else {
                                                        palette.text_primary
                                                    };
                                                    let display_title =
                                                        format!("{} — {}", item.artist, item.title);
                                                    ui.add(
                                                        egui::Label::new(
                                                            RichText::new(display_title)
                                                                .color(title_color),
                                                        )
                                                        .truncate(),
                                                    );
                                                },
                                            )
                                            .response
                                            .interact(Sense::click());

                                        if left_resp.clicked() {
                                            clicked_this_row = true;
                                        }
                                        if left_resp.double_clicked() {
                                            dbl_clicked_this_row = true;
                                        }
                                    },
                                );
                            });

                        if !removed_this_row && clicked_this_row {
                            select_idx = Some(idx);
                            self.active_pane = ActivePane::LeftList;
                        }
                        if !removed_this_row && dbl_clicked_this_row {
                            select_idx = Some(idx);
                            pending_cmd = Some(BackendCommand::PlayQueueIndex(idx));
                        }
                    }
                });

            if let Some(idx) = select_idx {
                self.queue_selected = Some(idx);
            }
        }

        if let Some(cmd) = pending_cmd {
            let _ = self.cmd_tx.send(cmd);
        }
    }

    fn render_drop_overlay(&self, ctx: &egui::Context) {
        let hovering = ctx.input(|i| !i.raw.hovered_files.is_empty());
        if !hovering {
            return;
        }
        let palette = self.palette;
        let t = self.texts();
        let screen = ctx.content_rect();
        let painter = ctx.layer_painter(egui::LayerId::new(
            egui::Order::Foreground,
            egui::Id::new("drop_overlay"),
        ));
        painter.rect_filled(
            screen,
            CornerRadius::ZERO,
            Color32::from_rgba_unmultiplied(
                palette.bg_deep.r(),
                palette.bg_deep.g(),
                palette.bg_deep.b(),
                215,
            ),
        );
        let box_rect = egui::Rect::from_center_size(screen.center(), Vec2::new(460.0, 96.0));
        painter.rect_filled(box_rect, CornerRadius::ZERO, palette.bg_panel);
        painter.rect_stroke(
            box_rect,
            CornerRadius::ZERO,
            border_stroke(palette.accent_amber),
            egui::StrokeKind::Inside,
        );
        let title_font = egui::FontId::new(14.0, egui::FontFamily::Monospace);
        let hint_font = egui::FontId::new(11.5, egui::FontFamily::Monospace);
        let title_g = painter.layout_no_wrap(
            t.drop_overlay_title.to_owned(),
            title_font,
            palette.accent_amber,
        );
        let hint_g = painter.layout_no_wrap(
            t.drop_overlay_hint.to_owned(),
            hint_font,
            palette.accent_cyan,
        );
        painter.galley(
            egui::pos2(
                box_rect.center().x - title_g.size().x * 0.5,
                box_rect.center().y - 18.0,
            ),
            title_g,
            palette.accent_amber,
        );
        painter.galley(
            egui::pos2(
                box_rect.center().x - hint_g.size().x * 0.5,
                box_rect.center().y + 6.0,
            ),
            hint_g,
            palette.accent_cyan,
        );
    }

    fn render_search_results_pane(&mut self, ui: &mut egui::Ui, active: bool) {
        let palette = self.palette;
        let t = self.texts();

        ui.horizontal(|ui| {
            ui.label(
                RichText::new(format!(
                    "{} [{}]",
                    t.hdr_search_results,
                    self.search_results.len()
                ))
                .color(if active {
                    palette.accent_amber
                } else {
                    palette.text_muted
                })
                .strong(),
            );
            if self.searching {
                ui.separator();
                ui.label(
                    RichText::new(t.msg_searching)
                        .color(palette.accent_cyan)
                        .small(),
                );
            }
        });
        self.render_missing_tools_banner(ui);
        ui.add_space(3.0);

        // Quick Magnet / .torrent import bar (bypasses web search for RuTracker discographies).
        let mut open_magnet_now: Option<String> = None;
        ui.allocate_ui_with_layout(
            Vec2::new(ui.available_width(), 24.0),
            Layout::right_to_left(Align::Center),
            |ui| {
                ui.spacing_mut().item_spacing = Vec2::new(4.0, 0.0);
                let open_btn = egui::Button::new(
                    RichText::new(t.btn_open_magnet)
                        .color(palette.accent_amber)
                        .small()
                        .strong(),
                )
                .fill(palette.bg_recessed)
                .stroke(border_stroke(palette.accent_amber))
                .corner_radius(CornerRadius::ZERO);
                if ui
                    .add_enabled(!self.magnet_input.trim().is_empty(), open_btn)
                    .clicked()
                {
                    open_magnet_now = Some(self.magnet_input.clone());
                }

                let paste_btn = egui::Button::new(
                    RichText::new(t.btn_paste)
                        .color(palette.accent_cyan)
                        .small()
                        .strong(),
                )
                .fill(palette.bg_recessed)
                .stroke(border_stroke(palette.accent_cyan))
                .corner_radius(CornerRadius::ZERO);
                if ui.add(paste_btn).clicked() {
                    if let Some(clip) = read_os_clipboard_text() {
                        let trimmed = clip.trim().trim_matches('"').trim_matches('\'').trim();
                        if is_magnet_uri(trimmed) || is_torrent_url_or_file(trimmed) {
                            self.magnet_input = trimmed.to_owned();
                            open_magnet_now = Some(trimmed.to_owned());
                        } else {
                            self.status_message = t.msg_clipboard_no_magnet.to_owned();
                            self.status_is_error = true;
                        }
                    } else {
                        self.status_message = t.msg_clipboard_no_magnet.to_owned();
                        self.status_is_error = true;
                    }
                }

                let input_w = ui.available_width().max(80.0);
                let magnet_edit = ui.add(
                    egui::TextEdit::singleline(&mut self.magnet_input)
                        .hint_text(t.hint_magnet_bar)
                        .desired_width(input_w),
                );
                if magnet_edit.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                    open_magnet_now = Some(self.magnet_input.clone());
                }
            },
        );
        if let Some(raw_uri) = open_magnet_now
            && !self.open_magnet_or_torrent(&raw_uri)
        {
            self.status_message = t.msg_clipboard_no_magnet.to_owned();
            self.status_is_error = true;
        }

        ui.add_space(2.0);
        ui.horizontal(|ui| {
            ui.label(RichText::new("SRC    ").color(palette.text_muted).small());
            ui.label(RichText::new("S/DUR  ").color(palette.text_muted).small());
            ui.label(
                RichText::new("SIZE      ")
                    .color(palette.text_muted)
                    .small(),
            );
            ui.label(RichText::new("TAGS  ").color(palette.text_muted).small());
            ui.label(RichText::new(t.col_title).color(palette.text_muted).small());
        });
        draw_hline(ui, palette.border);

        if self.search_results.is_empty() {
            ui.centered_and_justified(|ui| {
                let text = if self.searching {
                    t.msg_searching
                } else {
                    t.empty_search
                };
                ui.label(RichText::new(text).color(palette.text_muted));
            });
            return;
        }

        let mut next_selected = self.search_selected;
        let mut pending_cmd: Option<BackendCommand> = None;

        egui::ScrollArea::vertical()
            .id_salt("search_results_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                for (idx, item) in self.search_results.iter().enumerate() {
                    let is_selected = self.search_selected == Some(idx);
                    let row_fill = if is_selected {
                        palette.bg_row_selected
                    } else if idx % 2 == 1 {
                        palette.bg_row_alt
                    } else {
                        Color32::TRANSPARENT
                    };
                    let row_border = if is_selected {
                        border_stroke(palette.accent_amber)
                    } else {
                        egui::Stroke::NONE
                    };

                    let resp = egui::Frame::new()
                        .fill(row_fill)
                        .stroke(row_border)
                        .corner_radius(CornerRadius::ZERO)
                        .inner_margin(egui::Margin::symmetric(6, 3))
                        .show(ui, |ui| {
                            ui.set_min_width(ui.available_width());
                            ui.horizontal(|ui| {
                                let src_color = match item.source_kind {
                                    SourceKind::Local => palette.accent_green,
                                    SourceKind::Torrent => palette.accent_cyan,
                                    SourceKind::Online | SourceKind::DirectUrl => {
                                        palette.accent_amber
                                    }
                                };
                                ui.label(
                                    RichText::new(format!("{:<6}", item.source_name))
                                        .color(src_color)
                                        .small(),
                                );

                                let metric = if let Some(seeds) = item.seeders {
                                    format!("{seeds:>5} ")
                                } else if let Some(dur) = item.duration_secs {
                                    format!("{:<6}", format_duration(dur))
                                } else {
                                    "    - ".to_owned()
                                };
                                let metric_color = if item.seeders.is_some_and(|s| s >= 10) {
                                    palette.accent_green
                                } else {
                                    palette.text_muted
                                };
                                ui.label(RichText::new(metric).color(metric_color).small());

                                let size_str = item
                                    .size_bytes
                                    .map(|b| format!("{:<9}", format_bytes(b)))
                                    .unwrap_or_else(|| "        -".to_owned());
                                ui.label(RichText::new(size_str).color(palette.text_muted).small());

                                let fmt_color = match item.format_badge.as_str() {
                                    "FLAC" | "ALAC" => palette.accent_green,
                                    "MP3" | "M4A" | "AAC" => palette.accent_cyan,
                                    "PACK" => palette.accent_amber,
                                    _ => palette.text_muted,
                                };
                                ui.label(
                                    RichText::new(format!("[{:<4}]", item.format_badge))
                                        .color(fmt_color)
                                        .small(),
                                );

                                let title_color = if is_selected {
                                    palette.accent_amber
                                } else {
                                    palette.text_primary
                                };
                                ui.label(
                                    RichText::new(truncate_chars(&item.title, 62))
                                        .color(title_color),
                                );
                            });
                        })
                        .response
                        .interact(Sense::click());

                    if resp.clicked() {
                        next_selected = Some(idx);
                        self.active_pane = ActivePane::LeftList;
                        if item.source_kind == SourceKind::Torrent {
                            self.opening_torrent = true;
                            self.opened_torrent_files.clear();
                            pending_cmd = Some(BackendCommand::OpenTorrent {
                                title: item.title.clone(),
                                uri: item.uri.clone(),
                            });
                        } else {
                            self.opening_torrent = false;
                            self.opened_torrent_files.clear();
                        }
                    }
                    if resp.double_clicked() {
                        next_selected = Some(idx);
                        if item.source_kind == SourceKind::Local {
                            pending_cmd =
                                Some(BackendCommand::PlayPaths(vec![PathBuf::from(&item.uri)]));
                        } else if item.source_kind != SourceKind::Torrent {
                            pending_cmd =
                                Some(BackendCommand::DownloadSearchItem { item: item.clone() });
                        }
                    }
                }
            });

        self.search_selected = next_selected;
        if let Some(cmd) = pending_cmd {
            let _ = self.cmd_tx.send(cmd);
        }
    }

    fn render_search_inspector_pane(&mut self, ui: &mut egui::Ui, active: bool) {
        let palette = self.palette;
        let t = self.texts();
        let mut pending_cmd: Option<BackendCommand> = None;

        ui.horizontal(|ui| {
            ui.label(
                RichText::new(t.hdr_inspector_downloads)
                    .color(if active {
                        palette.accent_amber
                    } else {
                        palette.text_muted
                    })
                    .strong(),
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.add(
                    egui::Button::new(
                        RichText::new(t.badge_no_upload)
                            .color(palette.accent_green)
                            .small()
                            .strong(),
                    )
                    .fill(palette.bg_recessed)
                    .stroke(border_stroke(palette.accent_green))
                    .corner_radius(CornerRadius::ZERO)
                    .sense(Sense::hover()),
                )
                .on_hover_text(t.tip_no_upload);

                let policy_badge = match self.config.feat_policy {
                    FeatPolicy::PrimaryArtist => "FEAT: PRIMARY",
                    FeatPolicy::SeparateFeat => "FEAT: SEPARATE",
                };
                ui.label(
                    RichText::new(policy_badge)
                        .color(palette.accent_cyan)
                        .small(),
                );
            });
        });
        draw_hline(ui, palette.border);

        // Bottom downloads dock inside the right inspector when any jobs exist.
        if !self.downloads.is_empty() {
            egui::TopBottomPanel::bottom("search_downloads_panel")
                .resizable(true)
                .default_height(170.0)
                .min_height(90.0)
                .frame(
                    egui::Frame::new()
                        .fill(palette.bg_recessed)
                        .stroke(border_stroke(palette.border))
                        .corner_radius(CornerRadius::ZERO)
                        .inner_margin(egui::Margin::same(6)),
                )
                .show_inside(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(format!(
                                "{} [{}]",
                                t.hdr_downloads,
                                self.downloads.len()
                            ))
                            .color(palette.accent_cyan)
                            .small()
                            .strong(),
                        );

                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if dock_btn(
                                ui,
                                &palette,
                                t.btn_clear_finished,
                                palette.text_muted,
                                palette.border,
                                46.0,
                            )
                            .clicked()
                            {
                                pending_cmd = Some(BackendCommand::ClearFinishedDownloads);
                            }

                            let needs_cookie_help = self.downloads.iter().any(|j| {
                                if let DownloadJobStatus::Failed(ref err) = j.status {
                                    let l = err.to_ascii_lowercase();
                                    l.contains("bot")
                                        || l.contains("cookie")
                                        || l.contains("sign in to confirm")
                                        || l.contains("full disk access")
                                } else {
                                    false
                                }
                            });
                            if needs_cookie_help
                                && dock_btn(
                                    ui,
                                    &palette,
                                    t.btn_cookies_settings,
                                    palette.accent_amber,
                                    palette.accent_amber,
                                    134.0,
                                )
                                .clicked()
                            {
                                self.toggle_settings_mode();
                            }
                        });
                    });
                    draw_hline(ui, palette.border);

                    egui::ScrollArea::vertical()
                        .id_salt("downloads_list_scroll")
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            for job in self.downloads.iter().rev() {
                                let (tag, tag_color) = match &job.status {
                                    DownloadJobStatus::Queued => ("[QUE ]", palette.text_muted),
                                    DownloadJobStatus::Downloading => {
                                        ("[DL  ]", palette.accent_cyan)
                                    }
                                    DownloadJobStatus::PostProcessing => {
                                        ("[POST]", palette.accent_amber)
                                    }
                                    DownloadJobStatus::Completed => {
                                        ("[DONE]", palette.accent_green)
                                    }
                                    DownloadJobStatus::Cancelled => ("[CANC]", palette.text_muted),
                                    DownloadJobStatus::Failed(_) => ("[ERR ]", palette.accent_red),
                                };
                                let row_resp = ui.horizontal(|ui| {
                                    ui.label(RichText::new(tag).color(tag_color).small().strong());
                                    ui.label(
                                        RichText::new(truncate_chars(&job.title, 30))
                                            .color(palette.text_primary)
                                            .small(),
                                    );
                                    if job.status.is_active() {
                                        ui.with_layout(
                                            Layout::right_to_left(Align::Center),
                                            |ui| {
                                                if dock_btn(
                                                    ui,
                                                    &palette,
                                                    "X",
                                                    palette.accent_red,
                                                    palette.accent_red,
                                                    20.0,
                                                )
                                                .clicked()
                                                {
                                                    pending_cmd = Some(
                                                        BackendCommand::CancelDownload(job.id),
                                                    );
                                                }
                                            },
                                        );
                                    }
                                });
                                if let DownloadJobStatus::Failed(ref err) = job.status {
                                    row_resp.response.on_hover_text(err);
                                }

                                let bar_label = match &job.status {
                                    DownloadJobStatus::Failed(err) => truncate_chars(err, 42),
                                    DownloadJobStatus::Completed => format!(
                                        "100% ({} track(s) imported)",
                                        job.imported_paths.len()
                                    ),
                                    DownloadJobStatus::PostProcessing => {
                                        "Tagging -> Organizing -> Lyrics...".to_owned()
                                    }
                                    _ => {
                                        let spd = if job.progress.speed_bps > 0 {
                                            format!(" {}/s", format_bytes(job.progress.speed_bps))
                                        } else {
                                            String::new()
                                        };
                                        let peers = if job.progress.peers > 0 {
                                            format!(" P:{}", job.progress.peers)
                                        } else {
                                            String::new()
                                        };
                                        format!("{:.1}%{spd}{peers}", job.progress.percent)
                                    }
                                };
                                let bar_w = ui.available_width().max(100.0);
                                let _ = draw_interactive_bar(
                                    ui,
                                    &palette,
                                    bar_w,
                                    14.0,
                                    job.progress.percent / 100.0,
                                    &bar_label,
                                    palette.progress_fill,
                                );
                                ui.add_space(3.0);
                            }
                        });
                });
        }

        // Top half: Torrent loading / opened torrent tracks / selected search item inspector.
        if self.opening_torrent {
            ui.centered_and_justified(|ui| {
                ui.vertical_centered(|ui| {
                    ui.label(
                        RichText::new(t.msg_loading_torrent)
                            .color(palette.accent_cyan)
                            .strong(),
                    );
                    ui.add_space(8.0);
                    let cancel_btn = egui::Button::new(
                        RichText::new(t.btn_cancel)
                            .color(palette.accent_red)
                            .strong(),
                    )
                    .fill(palette.bg_recessed)
                    .stroke(border_stroke(palette.accent_red))
                    .corner_radius(CornerRadius::ZERO);
                    if ui.add(cancel_btn).clicked() {
                        pending_cmd = Some(BackendCommand::CancelOpenTorrent);
                    }
                });
            });
        } else if !self.opened_torrent_files.is_empty() {
            ui.label(
                RichText::new(truncate_chars(&self.opened_torrent_title, 48))
                    .color(palette.text_primary)
                    .strong(),
            );
            ui.add_space(4.0);

            let total_files = self.opened_torrent_files.len();
            let sel_count = self.selected_torrent_file_ids.len();

            // Inline post-download options synced with AppConfig (auto-saved immediately).
            let mut inline_cfg_changed = false;
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = Vec2::new(6.0, 3.0);
                if ui
                    .checkbox(
                        &mut self.config.auto_clean_tags,
                        RichText::new(t.lbl_inline_clean_tags)
                            .color(palette.text_muted)
                            .small(),
                    )
                    .changed()
                {
                    self.draft_config.auto_clean_tags = self.config.auto_clean_tags;
                    inline_cfg_changed = true;
                }
                if ui
                    .checkbox(
                        &mut self.config.auto_fetch_lyrics,
                        RichText::new(t.lbl_inline_lyrics)
                            .color(palette.text_muted)
                            .small(),
                    )
                    .changed()
                {
                    self.draft_config.auto_fetch_lyrics = self.config.auto_fetch_lyrics;
                    inline_cfg_changed = true;
                }
                let feat_label = match self.config.feat_policy {
                    FeatPolicy::PrimaryArtist => "FEAT: PRIMARY",
                    FeatPolicy::SeparateFeat => "FEAT: SEPARATE",
                };
                if option_pill(ui, &palette, feat_label, true).clicked() {
                    let next = match self.config.feat_policy {
                        FeatPolicy::PrimaryArtist => FeatPolicy::SeparateFeat,
                        FeatPolicy::SeparateFeat => FeatPolicy::PrimaryArtist,
                    };
                    self.config.feat_policy = next;
                    self.draft_config.feat_policy = next;
                    inline_cfg_changed = true;
                }
            });
            if inline_cfg_changed {
                let _ = self
                    .cmd_tx
                    .send(BackendCommand::SaveConfig(Box::new(self.config.clone())));
            }
            ui.add_space(3.0);

            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = Vec2::new(4.0, 4.0);
                if dock_btn(
                    ui,
                    &palette,
                    t.btn_select_all,
                    palette.text_primary,
                    palette.border,
                    36.0,
                )
                .clicked()
                {
                    self.selected_torrent_file_ids = self
                        .opened_torrent_files
                        .iter()
                        .map(|f| f.file_id)
                        .collect();
                }
                if dock_btn(
                    ui,
                    &palette,
                    t.btn_select_none,
                    palette.text_muted,
                    palette.border,
                    42.0,
                )
                .clicked()
                {
                    self.selected_torrent_file_ids.clear();
                }
                ui.label(
                    RichText::new(format!("{sel_count}/{total_files}"))
                        .color(palette.accent_cyan)
                        .small(),
                );

                let dl_sel_btn = egui::Button::new(
                    RichText::new(t.btn_download_selected)
                        .color(palette.accent_amber)
                        .small()
                        .strong(),
                )
                .fill(palette.bg_recessed)
                .stroke(border_stroke(palette.accent_amber))
                .corner_radius(CornerRadius::ZERO);
                if ui.add_enabled(sel_count > 0, dl_sel_btn).clicked() {
                    let chosen_ids: Vec<usize> = self
                        .opened_torrent_files
                        .iter()
                        .filter(|f| self.selected_torrent_file_ids.contains(&f.file_id))
                        .map(|f| f.file_id)
                        .collect();
                    pending_cmd = Some(BackendCommand::DownloadTorrentFiles {
                        title: self.opened_torrent_title.clone(),
                        uri: self.opened_torrent_uri.clone(),
                        file_ids: chosen_ids,
                    });
                }

                let sel_file_id = self
                    .opened_torrent_selected
                    .and_then(|i| self.opened_torrent_files.get(i))
                    .map(|f| f.file_id);
                let dl_track_btn = egui::Button::new(
                    RichText::new(t.btn_download_track)
                        .color(palette.accent_cyan)
                        .small(),
                )
                .fill(palette.bg_recessed)
                .stroke(border_stroke(palette.accent_cyan))
                .corner_radius(CornerRadius::ZERO);
                if ui
                    .add_enabled(sel_file_id.is_some(), dl_track_btn)
                    .clicked()
                    && let Some(fid) = sel_file_id
                {
                    let name = self
                        .opened_torrent_selected
                        .and_then(|i| self.opened_torrent_files.get(i))
                        .map(|f| f.name.clone())
                        .unwrap_or_else(|| self.opened_torrent_title.clone());
                    pending_cmd = Some(BackendCommand::DownloadTorrentFiles {
                        title: name,
                        uri: self.opened_torrent_uri.clone(),
                        file_ids: vec![fid],
                    });
                }
            });

            draw_hline(ui, palette.border);

            // Group audio files by album / parent folder for clean discography selection.
            let mut groups: BTreeMap<String, Vec<(usize, &TorrentAudioFile)>> = BTreeMap::new();
            for (idx, file) in self.opened_torrent_files.iter().enumerate() {
                groups
                    .entry(torrent_parent_folder(&file.name))
                    .or_default()
                    .push((idx, file));
            }

            let mut next_tor_sel = self.opened_torrent_selected;
            let mut toggle_folder_expand: Option<String> = None;
            let mut toggle_folder_check: Option<(Vec<usize>, bool)> = None;
            let mut toggle_file_check: Option<usize> = None;

            egui::ScrollArea::vertical()
                .id_salt("opened_torrent_files_scroll")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    for (folder, entries) in &groups {
                        let folder_ids: Vec<usize> =
                            entries.iter().map(|(_, f)| f.file_id).collect();
                        let checked_in_folder = folder_ids
                            .iter()
                            .filter(|id| self.selected_torrent_file_ids.contains(id))
                            .count();
                        let all_checked = checked_in_folder == folder_ids.len();
                        let some_checked = checked_in_folder > 0 && !all_checked;
                        let is_expanded = self.expanded_torrent_folders.contains(folder);
                        let folder_size: u64 = entries.iter().map(|(_, f)| f.size_bytes).sum();

                        egui::Frame::new()
                            .fill(palette.bg_recessed)
                            .stroke(border_stroke(palette.border))
                            .corner_radius(CornerRadius::ZERO)
                            .inner_margin(egui::Margin::symmetric(5, 3))
                            .show(ui, |ui| {
                                ui.set_min_width(ui.available_width());
                                ui.horizontal(|ui| {
                                    let chk_str = if all_checked {
                                        "[x]"
                                    } else if some_checked {
                                        "[-]"
                                    } else {
                                        "[ ]"
                                    };
                                    let chk_color = if all_checked {
                                        palette.accent_green
                                    } else if some_checked {
                                        palette.accent_amber
                                    } else {
                                        palette.text_muted
                                    };
                                    if ui
                                        .add(
                                            egui::Button::new(
                                                RichText::new(chk_str).color(chk_color).small(),
                                            )
                                            .fill(Color32::TRANSPARENT)
                                            .stroke(egui::Stroke::NONE)
                                            .corner_radius(CornerRadius::ZERO),
                                        )
                                        .clicked()
                                    {
                                        toggle_folder_check =
                                            Some((folder_ids.clone(), !all_checked));
                                    }

                                    let arrow = if is_expanded { "v" } else { ">" };
                                    let header_resp = ui.add(
                                        egui::Label::new(
                                            RichText::new(format!(
                                                "{arrow} {} ({} • {})",
                                                truncate_chars(folder, 28),
                                                entries.len(),
                                                format_bytes(folder_size)
                                            ))
                                            .color(palette.accent_amber)
                                            .small()
                                            .strong(),
                                        )
                                        .sense(Sense::click()),
                                    );
                                    if header_resp.hovered() {
                                        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                                    }
                                    if header_resp.clicked() {
                                        toggle_folder_expand = Some(folder.clone());
                                    }
                                });
                            });

                        if is_expanded {
                            for &(idx, file) in entries {
                                let is_sel = self.opened_torrent_selected == Some(idx);
                                let is_checked =
                                    self.selected_torrent_file_ids.contains(&file.file_id);
                                let row_fill = if is_sel {
                                    palette.bg_row_selected
                                } else if idx % 2 == 1 {
                                    palette.bg_row_alt
                                } else {
                                    Color32::TRANSPARENT
                                };
                                let leaf_name = file.name.rsplit('/').next().unwrap_or(&file.name);

                                let mut chk_clicked = false;
                                let resp = egui::Frame::new()
                                    .fill(row_fill)
                                    .stroke(if is_sel {
                                        border_stroke(palette.accent_amber)
                                    } else {
                                        egui::Stroke::NONE
                                    })
                                    .corner_radius(CornerRadius::ZERO)
                                    .inner_margin(egui::Margin::symmetric(8, 2))
                                    .show(ui, |ui| {
                                        ui.set_min_width(ui.available_width());
                                        ui.horizontal(|ui| {
                                            if ui
                                                .add(
                                                    egui::Button::new(
                                                        RichText::new(if is_checked {
                                                            "[x]"
                                                        } else {
                                                            "[ ]"
                                                        })
                                                        .color(if is_checked {
                                                            palette.accent_green
                                                        } else {
                                                            palette.text_muted
                                                        })
                                                        .small(),
                                                    )
                                                    .fill(Color32::TRANSPARENT)
                                                    .stroke(egui::Stroke::NONE)
                                                    .corner_radius(CornerRadius::ZERO),
                                                )
                                                .clicked()
                                            {
                                                chk_clicked = true;
                                                toggle_file_check = Some(file.file_id);
                                            }
                                            ui.label(
                                                RichText::new(format!(
                                                    "{:<4}",
                                                    file.format.badge()
                                                ))
                                                .color(palette.accent_cyan)
                                                .small(),
                                            );
                                            ui.label(
                                                RichText::new(format!(
                                                    "{:<7}",
                                                    format_bytes(file.size_bytes)
                                                ))
                                                .color(palette.text_muted)
                                                .small(),
                                            );
                                            ui.label(
                                                RichText::new(truncate_chars(leaf_name, 30))
                                                    .color(if is_sel {
                                                        palette.accent_amber
                                                    } else {
                                                        palette.text_primary
                                                    })
                                                    .small(),
                                            );
                                        });
                                    })
                                    .response
                                    .interact(Sense::click());
                                if !chk_clicked && resp.clicked() {
                                    next_tor_sel = Some(idx);
                                }
                            }
                        }
                        ui.add_space(2.0);
                    }
                });

            if let Some(folder) = toggle_folder_expand
                && !self.expanded_torrent_folders.remove(&folder)
            {
                self.expanded_torrent_folders.insert(folder);
            }
            if let Some((ids, select_all)) = toggle_folder_check {
                for id in ids {
                    if select_all {
                        self.selected_torrent_file_ids.insert(id);
                    } else {
                        self.selected_torrent_file_ids.remove(&id);
                    }
                }
            }
            if let Some(fid) = toggle_file_check
                && !self.selected_torrent_file_ids.remove(&fid)
            {
                self.selected_torrent_file_ids.insert(fid);
            }
            self.opened_torrent_selected = next_tor_sel;
        } else if let Some(item) = self
            .search_selected
            .and_then(|i| self.search_results.get(i))
            .cloned()
        {
            detail_row(
                ui,
                &palette,
                t.detail_title,
                &item.title,
                palette.text_primary,
            );
            if let Some(ref artist) = item.artist {
                detail_row(ui, &palette, t.detail_artist, artist, palette.accent_cyan);
            }
            if let Some(dur) = item.duration_secs {
                detail_row(
                    ui,
                    &palette,
                    t.detail_duration,
                    &format_duration(dur),
                    palette.accent_green,
                );
            }
            detail_row(
                ui,
                &palette,
                "SOURCE",
                &item.source_name,
                palette.accent_amber,
            );
            ui.add_space(4.0);
            ui.add(
                egui::Label::new(RichText::new(&item.uri).color(palette.text_muted).small()).wrap(),
            );
            ui.add_space(8.0);

            if item.source_kind == SourceKind::Local {
                let play_btn = egui::Button::new(
                    RichText::new(format!("▶ {}", t.btn_play))
                        .color(palette.text_on_accent)
                        .strong(),
                )
                .fill(palette.accent_green)
                .stroke(border_stroke(palette.accent_green))
                .corner_radius(CornerRadius::ZERO);
                if ui.add(play_btn).clicked() {
                    pending_cmd = Some(BackendCommand::PlayPaths(vec![PathBuf::from(&item.uri)]));
                }
            } else {
                let dl_btn = egui::Button::new(
                    RichText::new(format!("↓ {}", t.btn_download))
                        .color(palette.text_on_accent)
                        .strong(),
                )
                .fill(palette.accent_amber)
                .stroke(border_stroke(palette.accent_amber))
                .corner_radius(CornerRadius::ZERO);
                if ui.add(dl_btn).clicked() {
                    pending_cmd = Some(BackendCommand::DownloadSearchItem { item });
                }
            }
        } else {
            ui.centered_and_justified(|ui| {
                ui.label(RichText::new(t.empty_details).color(palette.text_muted));
            });
        }

        if let Some(cmd) = pending_cmd {
            let _ = self.cmd_tx.send(cmd);
        }
    }

    fn ensure_normal_cover_texture(&mut self, ctx: &egui::Context) -> Option<egui::TextureHandle> {
        let key = self.now_playing_cover_key.as_ref()?;
        if let Some((ref cached_key, ref tex)) = self.now_playing_normal_tex
            && cached_key == key
        {
            return Some(tex.clone());
        }
        let (w, h, ref rgba) = *self.now_playing_cover_rgba.as_ref()?;
        let image = egui::ColorImage::from_rgba_unmultiplied([w, h], rgba);
        let tex = ctx.load_texture(
            format!("moemusic_cover_normal_{key}"),
            image,
            egui::TextureOptions::LINEAR,
        );
        self.now_playing_normal_tex = Some((key.clone(), tex.clone()));
        Some(tex)
    }

    fn ensure_tinted_cover_texture(&mut self, ctx: &egui::Context) -> Option<egui::TextureHandle> {
        let key = self.now_playing_cover_key.as_ref()?;
        let preset = self.theme_preset;
        let strength = self.config.player_cover_tint_strength.clamp(0.0, 1.0);
        let quant = (strength * 100.0).round() as u8;
        if let Some((ref cached_key, cached_preset, cached_q, ref tex)) =
            self.now_playing_tinted_tex
            && cached_key == key
            && cached_preset == preset
            && cached_q == quant
        {
            return Some(tex.clone());
        }
        let (w, h, ref rgba) = *self.now_playing_cover_rgba.as_ref()?;
        let tinted = apply_theme_tint(rgba, &self.palette, preset, strength);
        let image = egui::ColorImage::from_rgba_unmultiplied([w, h], &tinted);
        let tex = ctx.load_texture(
            format!("moemusic_cover_tint_{key}_{}_{quant}", preset.id()),
            image,
            egui::TextureOptions::LINEAR,
        );
        self.now_playing_tinted_tex = Some((key.clone(), preset, quant, tex.clone()));
        Some(tex)
    }

    fn ensure_braille_cover_texture(
        &mut self,
        ctx: &egui::Context,
    ) -> Option<(egui::TextureHandle, Vec2)> {
        let key = self.now_playing_cover_key.as_ref()?;
        if let Some((ref cached_key, ref tex, size)) = self.now_playing_braille_tex
            && cached_key == key
        {
            return Some((tex.clone(), size));
        }
        let braille = self.now_playing_cover_braille.as_ref()?;
        let (tex, size) =
            Self::build_braille_texture(ctx, &format!("moemusic_cover_braille_{key}"), braille)?;
        self.now_playing_braille_tex = Some((key.clone(), tex.clone(), size));
        Some((tex, size))
    }

    fn render_missing_tools_banner(&mut self, ui: &mut egui::Ui) {
        let palette = self.palette;
        let t = self.texts();
        let missing_ytdlp = !self.ytdlp_found;
        let missing_ffmpeg = !self.ffmpeg_found;

        if self.tool_installing.is_none()
            && ((!missing_ytdlp && !missing_ffmpeg) || self.config.dismiss_missing_tools_notice)
        {
            return;
        }

        ui.add_space(3.0);
        egui::Frame::new()
            .fill(palette.bg_recessed)
            .stroke(border_stroke(palette.accent_amber))
            .corner_radius(CornerRadius::ZERO)
            .inner_margin(egui::Margin::symmetric(6, 4))
            .show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = Vec2::new(6.0, 4.0);
                    if let Some((ref tool, pct, ref msg)) = self.tool_installing {
                        ui.label(
                            RichText::new(format!(
                                "[...] {tool}: {pct:.0}% — {}",
                                truncate_chars(msg, 38)
                            ))
                            .color(palette.accent_cyan)
                            .small()
                            .strong(),
                        );
                    } else {
                        let mut missing_list = Vec::new();
                        if missing_ytdlp {
                            missing_list.push("yt-dlp");
                        }
                        if missing_ffmpeg {
                            missing_list.push("ffmpeg");
                        }
                        ui.label(
                            RichText::new(format!(
                                "[!] {}: {}",
                                t.notice_missing_tools,
                                missing_list.join(", ")
                            ))
                            .color(palette.accent_amber)
                            .small(),
                        );
                        if missing_ytdlp
                            && dock_btn(
                                ui,
                                &palette,
                                t.btn_install_ytdlp,
                                palette.accent_cyan,
                                palette.accent_cyan,
                                98.0,
                            )
                            .clicked()
                        {
                            self.tool_installing =
                                Some(("yt-dlp".to_owned(), 0.0, "Starting download...".to_owned()));
                            let _ = self
                                .cmd_tx
                                .send(BackendCommand::InstallTool("yt-dlp".to_owned()));
                        }
                        if missing_ffmpeg
                            && dock_btn(
                                ui,
                                &palette,
                                t.btn_install_ffmpeg,
                                palette.accent_amber,
                                palette.accent_amber,
                                100.0,
                            )
                            .clicked()
                        {
                            self.tool_installing =
                                Some(("ffmpeg".to_owned(), 0.0, "Starting install...".to_owned()));
                            let _ = self
                                .cmd_tx
                                .send(BackendCommand::InstallTool("ffmpeg".to_owned()));
                        }
                        if dock_btn(ui, &palette, "×", palette.text_muted, palette.border, 20.0)
                            .clicked()
                        {
                            self.config.dismiss_missing_tools_notice = true;
                            self.draft_config.dismiss_missing_tools_notice = true;
                            let _ = self
                                .cmd_tx
                                .send(BackendCommand::SaveConfig(Box::new(self.config.clone())));
                        }
                    }
                });
            });
    }

    fn render_player_body(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        let now = Instant::now();
        let dt = self
            .lyrics_last_frame
            .map(|prev| now.duration_since(prev).as_secs_f32().clamp(0.0, 0.1))
            .unwrap_or(0.016);
        self.lyrics_last_frame = Some(now);
        let focused = ctx.input(|i| i.focused);
        let animate_visuals = focused || self.config.unfocused_fps != UnfocusedFpsMode::Eco;
        let lctx = LyricVisualizerContext {
            synced: &self.lyrics_result.data.synced,
            position_secs: self.telemetry.position_secs,
            offset_secs: self.lyrics_offset_secs,
        };
        if animate_visuals {
            self.visualizer_animating =
                self.visualizer_state.step(&self.telemetry, Some(&lctx), dt);
            self.lyrics_backdrop_animating = self.lyrics_backdrop_state.step(
                &self.telemetry,
                Some(&lctx),
                self.config.lyrics_backdrop,
                dt,
            );
        } else {
            self.visualizer_animating = false;
            self.lyrics_backdrop_animating = false;
        }

        let wide = ui.available_width() >= 760.0;
        if wide {
            let total_h = ui.available_height().max(240.0);
            ui.horizontal_top(|ui| {
                ui.allocate_ui_with_layout(
                    Vec2::new(310.0, total_h),
                    Layout::top_down(Align::LEFT),
                    |ui| {
                        self.render_player_left_column(ctx, ui, 286.0);
                    },
                );
                ui.separator();
                let rem_w = ui.available_width().max(220.0);
                ui.allocate_ui_with_layout(
                    Vec2::new(rem_w, total_h),
                    Layout::top_down(Align::LEFT),
                    |ui| {
                        self.render_lyrics_column(ui, dt);
                    },
                );
            });
        } else {
            let col_w = ui.available_width().min(340.0);
            self.render_player_left_column(ctx, ui, col_w);
            ui.add_space(6.0);
            draw_hline(ui, self.palette.border);
            ui.add_space(6.0);
            self.render_lyrics_column(ui, dt);
        }
    }

    fn render_player_left_column(&mut self, ctx: &egui::Context, ui: &mut egui::Ui, max_w: f32) {
        let palette = self.palette;
        let t = self.texts();
        let current_track = self.telemetry.current_track.clone();
        let mut config_changed = false;

        // 1. Cover Mode Strip
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = Vec2::new(4.0, 4.0);
            for (mode, label) in [
                (PlayerCoverMode::Normal, t.cover_style_normal),
                (PlayerCoverMode::ThemeTinted, t.cover_style_tint),
                (PlayerCoverMode::Braille, t.cover_style_braille),
                (PlayerCoverMode::Ascii, t.cover_style_ascii),
            ] {
                if option_pill(ui, &palette, label, self.config.player_cover_mode == mode).clicked()
                    && self.config.player_cover_mode != mode
                {
                    self.config.player_cover_mode = mode;
                    self.draft_config.player_cover_mode = mode;
                    config_changed = true;
                }
            }
        });

        if self.config.player_cover_mode == PlayerCoverMode::ThemeTinted {
            ui.add_space(3.0);
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(t.lbl_cover_tint_strength)
                        .color(palette.text_muted)
                        .small(),
                );
                let resp = ui.add(
                    egui::Slider::new(&mut self.config.player_cover_tint_strength, 0.0..=1.0)
                        .show_value(true)
                        .fixed_decimals(2),
                );
                if resp.changed() {
                    self.draft_config.player_cover_tint_strength =
                        self.config.player_cover_tint_strength;
                }
                if resp.drag_stopped() {
                    config_changed = true;
                }
            });
        }

        ui.add_space(6.0);

        // 2. Square Album Cover Frame (horizontally centered inside the left column)
        let cover_side = max_w.clamp(160.0, 276.0);
        let side_pad = ((ui.available_width() - cover_side) * 0.5).max(0.0);
        let cover_rect = ui
            .horizontal(|ui| {
                ui.add_space(side_pad);
                let (rect, _) = ui.allocate_exact_size(Vec2::splat(cover_side), Sense::hover());
                rect
            })
            .inner;
        let painter = ui.painter_at(cover_rect);
        painter.rect_filled(cover_rect, CornerRadius::ZERO, palette.bg_recessed);

        let cover_mode = self.config.player_cover_mode;
        match cover_mode {
            PlayerCoverMode::Normal => {
                if let Some(tex) = self.ensure_normal_cover_texture(ctx) {
                    let uv = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
                    painter.image(tex.id(), cover_rect.shrink(1.0), uv, Color32::WHITE);
                } else {
                    paint_no_cover_placeholder(&painter, cover_rect, &palette, t.no_cover_art);
                }
            }
            PlayerCoverMode::ThemeTinted => {
                if let Some(tex) = self.ensure_tinted_cover_texture(ctx) {
                    let uv = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
                    painter.image(tex.id(), cover_rect.shrink(1.0), uv, Color32::WHITE);
                } else {
                    paint_no_cover_placeholder(&painter, cover_rect, &palette, t.no_cover_art);
                }
            }
            PlayerCoverMode::Braille => {
                if let Some((tex, base_size)) = self.ensure_braille_cover_texture(ctx) {
                    painter.rect_filled(
                        cover_rect.shrink(1.0),
                        CornerRadius::ZERO,
                        palette.bg_deep,
                    );
                    let inner = cover_rect.shrink(6.0);
                    let scale = (inner.width() / base_size.x.max(1.0))
                        .min(inner.height() / base_size.y.max(1.0));
                    let draw_size = base_size * scale;
                    let draw_rect = egui::Rect::from_center_size(inner.center(), draw_size);
                    let uv = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
                    painter.image(tex.id(), draw_rect, uv, palette.accent_cyan);
                } else {
                    paint_no_cover_placeholder(&painter, cover_rect, &palette, t.no_cover_art);
                }
            }
            PlayerCoverMode::Ascii => {
                if let Some(ref art) = self.now_playing_cover_ascii {
                    paint_text_cover_art(&painter, cover_rect, &palette, art, palette.accent_amber);
                } else {
                    paint_no_cover_placeholder(&painter, cover_rect, &palette, t.no_cover_art);
                }
            }
        }
        painter.rect_stroke(
            cover_rect,
            CornerRadius::ZERO,
            border_stroke(palette.border_active),
            egui::StrokeKind::Inside,
        );

        ui.add_space(8.0);

        // 3. Track Metadata Block
        let mut nav_target: Option<(TrackMeta, Option<String>)> = None;
        if let Some(ref tr) = current_track {
            ui.add(
                egui::Label::new(
                    RichText::new(&tr.title)
                        .color(palette.text_primary)
                        .strong()
                        .size(14.5),
                )
                .truncate(),
            );
            let artist_id = ui.make_persistent_id("player_artist_link");
            let artist_hovered = ui
                .ctx()
                .memory(|m| m.data.get_temp::<bool>(artist_id).unwrap_or(false));
            let mut artist_rt = RichText::new(&tr.artist)
                .color(palette.accent_cyan)
                .size(12.5);
            if artist_hovered {
                artist_rt = artist_rt.underline();
            }
            let artist_resp = ui
                .add(egui::Label::new(artist_rt).truncate().sense(Sense::click()))
                .on_hover_text(t.tip_open_artist_lib);
            ui.ctx()
                .memory_mut(|m| m.data.insert_temp(artist_id, artist_resp.hovered()));
            if artist_resp.hovered() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            }
            if artist_resp.clicked() {
                nav_target = Some((tr.clone(), None));
            }

            let album_line = match (&tr.album, tr.year) {
                (Some(alb), Some(yr)) if !alb.is_empty() => format!("{alb} ({yr})"),
                (Some(alb), None) if !alb.is_empty() => alb.clone(),
                (None, Some(yr)) => format!("{yr}"),
                _ => String::new(),
            };
            if !album_line.is_empty() {
                if let Some(ref alb_name) = tr.album
                    && !alb_name.trim().is_empty()
                {
                    let album_id = ui.make_persistent_id("player_album_link");
                    let album_hovered = ui
                        .ctx()
                        .memory(|m| m.data.get_temp::<bool>(album_id).unwrap_or(false));
                    let mut album_rt = RichText::new(album_line)
                        .color(if album_hovered {
                            palette.accent_amber
                        } else {
                            palette.text_muted
                        })
                        .small();
                    if album_hovered {
                        album_rt = album_rt.underline();
                    }
                    let album_resp = ui
                        .add(egui::Label::new(album_rt).truncate().sense(Sense::click()))
                        .on_hover_text(t.tip_open_album_lib);
                    ui.ctx()
                        .memory_mut(|m| m.data.insert_temp(album_id, album_resp.hovered()));
                    if album_resp.hovered() {
                        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                    }
                    if album_resp.clicked() {
                        nav_target = Some((tr.clone(), Some(alb_name.clone())));
                    }
                } else {
                    ui.add(
                        egui::Label::new(
                            RichText::new(album_line).color(palette.text_muted).small(),
                        )
                        .truncate(),
                    );
                }
            }
            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = Vec2::new(4.0, 4.0);
                spec_pill(ui, &palette, tr.format.badge(), palette.accent_green);
                if let Some(sr) = tr.sample_rate_hz {
                    spec_pill(
                        ui,
                        &palette,
                        &format!("{:.1}kHz", sr as f64 / 1000.0),
                        palette.accent_cyan,
                    );
                }
                if let Some(br) = tr.bitrate_kbps {
                    spec_pill(ui, &palette, &format!("{br}kbps"), palette.text_muted);
                }
            });
        } else {
            ui.label(RichText::new(t.dock_ready).color(palette.text_muted));
        }
        if let Some((tr, alb)) = nav_target {
            self.navigate_to_library_artist(&tr, alb.as_deref());
        }

        ui.add_space(10.0);
        draw_hline(ui, palette.border);
        ui.add_space(6.0);

        // 4. Visualizer Header Strip + Visualizer Deck
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = Vec2::new(4.0, 4.0);
            for (vmode, label) in [
                (VisualizerMode::Scope, t.vis_scope),
                (VisualizerMode::Lissajous, t.vis_lissajous),
                (VisualizerMode::BrailleMatrix, t.vis_matrix),
                (VisualizerMode::Radial, t.vis_radial),
                (VisualizerMode::LyricPulse, t.vis_lyric),
                (VisualizerMode::TapeDeck, t.vis_tape),
                (VisualizerMode::Off, t.vis_off),
            ] {
                if option_pill(ui, &palette, label, self.config.player_visualizer == vmode)
                    .clicked()
                    && self.config.player_visualizer != vmode
                {
                    self.config.player_visualizer = vmode;
                    self.draft_config.player_visualizer = vmode;
                    config_changed = true;
                }
            }
        });

        if self.config.player_visualizer != VisualizerMode::Off {
            ui.add_space(6.0);
            let lctx = LyricVisualizerContext {
                synced: &self.lyrics_result.data.synced,
                position_secs: self.telemetry.position_secs,
                offset_secs: self.lyrics_offset_secs,
            };
            self.visualizer_state.render(
                ui,
                &palette,
                self.config.player_visualizer,
                &self.telemetry,
                Some(&lctx),
                140.0,
            );
        }

        if config_changed {
            let _ = self
                .cmd_tx
                .send(BackendCommand::SaveConfig(Box::new(self.config.clone())));
        }
    }

    fn render_lyrics_column(&mut self, ui: &mut egui::Ui, dt: f32) {
        let palette = self.palette;
        let t = self.texts();
        let current_track = self.telemetry.current_track.clone();
        let position_secs = self.telemetry.position_secs;

        let hdr_w = ui.available_width().max(120.0);
        ui.allocate_ui_with_layout(
            Vec2::new(hdr_w, 24.0),
            Layout::right_to_left(Align::Center),
            |ui| {
                ui.spacing_mut().item_spacing.x = 4.0;

                // Right-side action controls allocated FIRST so nothing ever overlaps.
                let btn_style = self.config.button_style;
                let (sync_lbl, sync_icon, sync_accent) = if self.lyrics_auto_follow {
                    (t.btn_follow, UiIcon::Follow, palette.accent_green)
                } else {
                    (t.btn_resync, UiIcon::Resync, palette.accent_amber)
                };
                if action_button(
                    ui,
                    &palette,
                    btn_style,
                    sync_icon,
                    sync_lbl,
                    sync_lbl,
                    self.lyrics_auto_follow,
                    sync_accent,
                )
                .clicked()
                {
                    self.lyrics_auto_follow = true;
                }

                if action_button_ext(
                    ui,
                    &palette,
                    btn_style,
                    UiIcon::Share,
                    t.btn_share,
                    None,
                    t.btn_share,
                    false,
                    palette.accent_amber,
                    current_track.is_some(),
                )
                .clicked()
                    && let Some(ref tr) = current_track
                {
                    self.open_share_card_modal(tr);
                }

                let can_save = current_track
                    .as_ref()
                    .is_some_and(|tr| std::path::Path::new(&tr.path_or_uri).is_file())
                    && self.lyrics_result.has_content();
                if action_button_ext(
                    ui,
                    &palette,
                    btn_style,
                    UiIcon::Save,
                    t.btn_save_lrc,
                    None,
                    t.btn_save_lrc,
                    false,
                    palette.accent_cyan,
                    can_save,
                )
                .clicked()
                    && let Some(ref tr) = current_track
                {
                    let _ = self.cmd_tx.send(BackendCommand::SaveSidecarLrc {
                        track_path: PathBuf::from(&tr.path_or_uri),
                        lyrics: self.lyrics_result.data.clone(),
                    });
                }

                let can_fetch = current_track.is_some() && !self.lyrics_loading;
                if action_button_ext(
                    ui,
                    &palette,
                    btn_style,
                    UiIcon::Fetch,
                    t.btn_fetch_lyrics,
                    None,
                    t.btn_fetch_lyrics,
                    false,
                    palette.accent_amber,
                    can_fetch,
                )
                .clicked()
                    && let Some(tr) = current_track.clone()
                {
                    self.lyrics_loading = true;
                    let _ = self.cmd_tx.send(BackendCommand::FetchLyrics {
                        track: tr,
                        force_online: true,
                    });
                }

                // Auto-translate toggle pill (left-click toggles, right-click switches target language).
                let can_tr = current_track.is_some() && self.lyrics_result.has_content();
                let tr_lbl = if self.lyrics_translating {
                    t.btn_translating
                } else {
                    t.btn_translate
                };
                let resolved_tr = self.effective_translate_lang();
                let tr_tooltip = format!(
                    "{} (-> {})",
                    t.tip_translate_lyrics,
                    resolved_tr.to_ascii_uppercase()
                );
                let tr_resp = action_button_ext(
                    ui,
                    &palette,
                    btn_style,
                    UiIcon::Translate,
                    tr_lbl,
                    None,
                    &tr_tooltip,
                    self.lyrics_translate_enabled,
                    palette.accent_cyan,
                    can_tr,
                );
                if tr_resp.clicked() {
                    self.lyrics_translate_enabled = !self.lyrics_translate_enabled;
                    if self.lyrics_translate_enabled
                        && self.lyrics_translated.is_none()
                        && !self.lyrics_translating
                        && let Some(ref path) = self.lyrics_track_path
                    {
                        self.lyrics_translating = true;
                        let _ = self.cmd_tx.send(BackendCommand::TranslateLyrics {
                            track_path: path.clone(),
                            lyrics: self.lyrics_result.data.clone(),
                            target_lang: self.effective_translate_lang(),
                            is_auto: false,
                        });
                    }
                }
                let mut picked_tr_target: Option<&'static str> = None;
                tr_resp.context_menu(|ui| {
                    ui.label(
                        RichText::new(t.lbl_translate_target)
                            .color(palette.text_muted)
                            .small(),
                    );
                    ui.separator();
                    let cur_raw = self
                        .config
                        .lyrics_translate_target
                        .trim()
                        .to_ascii_lowercase();
                    for (code, lbl) in [
                        ("auto", "AUTO"),
                        ("ru", "RU"),
                        ("en", "EN"),
                        ("uk", "UK"),
                        ("ja", "JA"),
                        ("es", "ES"),
                        ("de", "DE"),
                        ("fr", "FR"),
                    ] {
                        let selected = cur_raw == code || (code == "auto" && cur_raw.is_empty());
                        let text = if selected {
                            format!("> {lbl}")
                        } else {
                            format!("  {lbl}")
                        };
                        let color = if selected {
                            palette.accent_amber
                        } else {
                            palette.text_primary
                        };
                        if ui
                            .add(
                                egui::Button::new(RichText::new(text).color(color).small())
                                    .fill(Color32::TRANSPARENT)
                                    .stroke(egui::Stroke::NONE)
                                    .corner_radius(CornerRadius::ZERO),
                            )
                            .clicked()
                        {
                            picked_tr_target = Some(code);
                            ui.close();
                        }
                    }
                });
                if let Some(new_code) = picked_tr_target {
                    self.config.lyrics_translate_target = new_code.to_owned();
                    self.draft_config.lyrics_translate_target = new_code.to_owned();
                    let next_lang = self.effective_translate_lang();
                    let _ = self
                        .cmd_tx
                        .send(BackendCommand::SaveConfig(Box::new(self.config.clone())));
                    if self.lyrics_result.has_content()
                        && let Some(ref path) = self.lyrics_track_path
                    {
                        self.lyrics_translate_enabled = true;
                        self.lyrics_translated = None;
                        self.lyrics_translating = true;
                        let _ = self.cmd_tx.send(BackendCommand::TranslateLyrics {
                            track_path: path.clone(),
                            lyrics: self.lyrics_result.data.clone(),
                            target_lang: next_lang,
                            is_auto: false,
                        });
                    }
                }

                // Lyrics backdrop cycle pill (`BG: NODES` / `BG: SCAN` / `BG: RAIN` / `BG: OFF`).
                let bg_mode = self.config.lyrics_backdrop;
                let bg_mode_lbl = match bg_mode {
                    LyricsBackdropMode::Constellation => t.backdrop_nodes,
                    LyricsBackdropMode::Scanline => t.backdrop_scan,
                    LyricsBackdropMode::RhythmRain => t.backdrop_rain,
                    LyricsBackdropMode::Off => t.backdrop_off,
                };
                let bg_active = bg_mode != LyricsBackdropMode::Off;
                let bg_accent = if bg_active {
                    palette.accent_cyan
                } else {
                    palette.text_muted
                };
                if action_button_ext(
                    ui,
                    &palette,
                    btn_style,
                    UiIcon::Backdrop,
                    &format!("BG:{bg_mode_lbl}"),
                    None,
                    t.lbl_lyrics_backdrop,
                    bg_active,
                    bg_accent,
                    true,
                )
                .clicked()
                {
                    let next = bg_mode.next();
                    self.config.lyrics_backdrop = next;
                    self.draft_config.lyrics_backdrop = next;
                    let _ = self
                        .cmd_tx
                        .send(BackendCommand::SaveConfig(Box::new(self.config.clone())));
                }

                if dock_btn(
                    ui,
                    &palette,
                    "+0.2s",
                    palette.text_muted,
                    palette.border,
                    38.0,
                )
                .clicked()
                {
                    self.lyrics_offset_secs = (self.lyrics_offset_secs + 0.2).clamp(-10.0, 10.0);
                }
                let off_lbl = format!("{:+.1}s", self.lyrics_offset_secs);
                if dock_btn(
                    ui,
                    &palette,
                    &off_lbl,
                    palette.accent_cyan,
                    palette.border,
                    40.0,
                )
                .clicked()
                {
                    self.lyrics_offset_secs = 0.0;
                }
                if dock_btn(
                    ui,
                    &palette,
                    "-0.2s",
                    palette.text_muted,
                    palette.border,
                    38.0,
                )
                .clicked()
                {
                    self.lyrics_offset_secs = (self.lyrics_offset_secs - 0.2).clamp(-10.0, 10.0);
                }

                if current_track.is_some() {
                    let is_synced = !self.lyrics_result.data.synced.is_empty();
                    let badge_text = match self.lyrics_result.source {
                        LyricsSource::Sidecar => {
                            if is_synced {
                                "[SYNC .LRC]"
                            } else {
                                "[PLAIN]"
                            }
                        }
                        LyricsSource::Embedded => {
                            if is_synced {
                                "[EMBEDDED]"
                            } else {
                                "[PLAIN]"
                            }
                        }
                        LyricsSource::Cache => {
                            if is_synced {
                                "[CACHED]"
                            } else {
                                "[PLAIN]"
                            }
                        }
                        other => other.badge(),
                    };
                    let badge_color = match self.lyrics_result.source {
                        LyricsSource::Sidecar
                        | LyricsSource::Embedded
                        | LyricsSource::LrcLibSync
                            if is_synced =>
                        {
                            palette.accent_green
                        }
                        LyricsSource::Sidecar
                        | LyricsSource::Embedded
                        | LyricsSource::Cache
                        | LyricsSource::LrcLibPlain
                        | LyricsSource::LrcLibSync => palette.accent_cyan,
                        LyricsSource::Instrumental => palette.accent_amber,
                        LyricsSource::NotFound => palette.text_muted,
                    };
                    ui.add(
                        egui::Button::new(RichText::new(badge_text).color(badge_color).small())
                            .fill(palette.bg_recessed)
                            .stroke(border_stroke(badge_color))
                            .corner_radius(CornerRadius::ZERO)
                            .sense(Sense::hover()),
                    );
                }

                // Left-side title takes strictly the remaining width and truncates cleanly.
                let left_w = ui.available_width().max(40.0);
                ui.allocate_ui_with_layout(
                    Vec2::new(left_w, 22.0),
                    Layout::left_to_right(Align::Center),
                    |ui| {
                        ui.label(
                            RichText::new(t.hdr_lyrics)
                                .color(palette.accent_amber)
                                .strong(),
                        );
                        if let Some(ref tr) = current_track {
                            ui.separator();
                            let full_title = format!("{} — {}", tr.artist, tr.title);
                            ui.add(
                                egui::Label::new(
                                    RichText::new(&full_title)
                                        .color(palette.text_primary)
                                        .strong(),
                                )
                                .truncate(),
                            )
                            .on_hover_text(full_title);
                        }
                    },
                );
            },
        );
        draw_hline(ui, palette.border);

        if current_track.is_none() {
            ui.centered_and_justified(|ui| {
                ui.label(RichText::new(t.empty_lyrics).color(palette.text_muted));
            });
            return;
        }

        if self.lyrics_loading {
            ui.centered_and_justified(|ui| {
                ui.label(RichText::new(t.lyrics_loading).color(palette.accent_cyan));
            });
            return;
        }

        // Paint the subtle lyric-synced kinetic backdrop strictly inside the lyrics body area.
        let lyrics_body_rect = ui.available_rect_before_wrap();
        if self.config.lyrics_backdrop != LyricsBackdropMode::Off {
            let lctx = LyricVisualizerContext {
                synced: &self.lyrics_result.data.synced,
                position_secs,
                offset_secs: self.lyrics_offset_secs,
            };
            self.lyrics_backdrop_state.paint(
                &ui.painter_at(lyrics_body_rect),
                lyrics_body_rect,
                &palette,
                self.config.lyrics_backdrop,
                &self.telemetry,
                Some(&lctx),
                self.lyrics_active_screen_y,
            );
        }

        if self.lyrics_result.is_instrumental {
            ui.centered_and_justified(|ui| {
                ui.label(
                    RichText::new(t.lyrics_instrumental)
                        .color(palette.accent_amber)
                        .strong(),
                );
            });
            return;
        }

        if !self.lyrics_result.has_content() {
            ui.centered_and_justified(|ui| {
                ui.label(RichText::new(t.lyrics_not_found).color(palette.text_muted));
            });
            return;
        }

        let synced = self.lyrics_result.data.synced.clone();
        if synced.is_empty() {
            let plain_text = self.lyrics_result.data.plain.clone().unwrap_or_default();
            let tr_plain_lines: Vec<String> = self
                .lyrics_translated
                .as_ref()
                .and_then(|tr| tr.plain.as_ref())
                .map(|p| p.lines().map(str::to_owned).collect())
                .unwrap_or_default();
            egui::ScrollArea::vertical()
                .id_salt("plain_lyrics_scroll")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    ui.add_space(16.0);
                    let col_w = ui.available_width().min(760.0);
                    let side_pad = ((ui.available_width() - col_w) * 0.5).max(8.0);
                    ui.horizontal(|ui| {
                        ui.add_space(side_pad);
                        ui.vertical(|ui| {
                            ui.set_max_width(col_w);
                            for (idx, line) in plain_text.lines().enumerate() {
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(line)
                                            .font(egui::FontId::new(
                                                14.0,
                                                egui::FontFamily::Monospace,
                                            ))
                                            .color(palette.text_primary),
                                    )
                                    .wrap(),
                                );
                                if self.lyrics_translate_enabled
                                    && let Some(tr_line) = tr_plain_lines
                                        .get(idx)
                                        .map(|s| s.trim())
                                        .filter(|s| !s.is_empty())
                                {
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(tr_line)
                                                .font(egui::FontId::new(
                                                    12.0,
                                                    egui::FontFamily::Monospace,
                                                ))
                                                .color(palette.accent_cyan),
                                        )
                                        .wrap(),
                                    );
                                }
                                ui.add_space(4.0);
                            }
                        });
                    });
                    ui.add_space(24.0);
                });
            return;
        }

        let active_idx = active_line_index(&synced, position_secs, self.lyrics_offset_secs);
        let viewport_h = ui.available_height().max(120.0);
        let top_spacer = (viewport_h * 0.36).max(60.0);

        let area_rect = ui.available_rect_before_wrap();
        let manual_scroll = ui.input(|i| {
            let over = i.pointer.hover_pos().is_some_and(|p| area_rect.contains(p));
            over && (i.smooth_scroll_delta.y.abs() > 0.5 || i.raw_scroll_delta.y.abs() > 0.5)
        });
        if manual_scroll {
            self.lyrics_auto_follow = false;
        }

        if self.lyrics_auto_follow {
            let alpha = 1.0 - (-dt * 9.0).exp();
            self.lyrics_scroll_y += (self.lyrics_target_y - self.lyrics_scroll_y) * alpha;
            if (self.lyrics_target_y - self.lyrics_scroll_y).abs() < 0.25 {
                self.lyrics_scroll_y = self.lyrics_target_y;
            }
        }

        let mut scroll_area = egui::ScrollArea::vertical()
            .id_salt("synced_lyrics_scroll")
            .auto_shrink([false, false]);
        if self.lyrics_auto_follow {
            scroll_area = scroll_area.vertical_scroll_offset(self.lyrics_scroll_y.max(0.0));
        }

        let mut active_line_local_center_y: Option<f32> = None;
        let mut active_line_screen_y: Option<f32> = None;
        let mut clicked_seek: Option<f64> = None;
        let mut re_enable_follow = false;
        let tr_synced_lines = if self.lyrics_translate_enabled {
            self.lyrics_translated
                .as_ref()
                .map(|tr| tr.synced_lines.as_slice())
        } else {
            None
        };

        let show_gap_dots = match active_idx {
            None => synced.first().is_some_and(|l| l.time_secs > 2.0),
            Some(idx) => {
                if let Some(next_line) = synced.get(idx + 1) {
                    let cur_t = synced[idx].time_secs;
                    let eff = position_secs + self.lyrics_offset_secs;
                    (next_line.time_secs - cur_t) > 6.0 && (eff - cur_t) > 2.0
                } else {
                    false
                }
            }
        };

        let scroll_out = scroll_area.show(ui, |ui| {
            let content_top = ui.cursor().top();
            ui.add_space(top_spacer);

            let col_w = ui.available_width().min(760.0);
            let side_pad = ((ui.available_width() - col_w) * 0.5).max(8.0);

            if show_gap_dots && active_idx.is_none() {
                render_gap_dots(ui, &palette, side_pad, position_secs);
                ui.add_space(10.0);
            }

            for (idx, line) in synced.iter().enumerate() {
                let is_active = active_idx == Some(idx);
                let is_past = active_idx.is_some_and(|a| idx < a);
                let dist_ahead = active_idx.map(|a| idx.saturating_sub(a)).unwrap_or(idx + 1);

                let (font_size, text_color) = if is_active {
                    (17.0_f32, palette.accent_amber)
                } else if is_past {
                    (13.5_f32, palette.text_muted)
                } else if dist_ahead <= 2 {
                    (13.5_f32, palette.text_primary)
                } else {
                    (13.5_f32, palette.text_muted)
                };

                let line_text = if line.text.trim().is_empty() {
                    "· · ·"
                } else {
                    line.text.as_str()
                };
                let tr_text = tr_synced_lines
                    .and_then(|lines| lines.get(idx))
                    .map(|s| s.trim())
                    .filter(|s| !s.is_empty());

                let row_resp = ui.horizontal(|ui| {
                    ui.add_space(side_pad);
                    let row_frame = egui::Frame::new()
                        .fill(if is_active {
                            Color32::from_rgba_unmultiplied(
                                palette.bg_row_selected.r(),
                                palette.bg_row_selected.g(),
                                palette.bg_row_selected.b(),
                                185,
                            )
                        } else {
                            Color32::TRANSPARENT
                        })
                        .corner_radius(CornerRadius::ZERO)
                        .inner_margin(egui::Margin::symmetric(12, if is_active { 7 } else { 4 }));

                    let inner = row_frame.show(ui, |ui| {
                        ui.set_min_width(col_w);
                        ui.set_max_width(col_w);
                        ui.vertical(|ui| {
                            ui.add(
                                egui::Label::new(
                                    RichText::new(line_text)
                                        .font(egui::FontId::new(
                                            font_size,
                                            egui::FontFamily::Monospace,
                                        ))
                                        .color(text_color),
                                )
                                .wrap()
                                .selectable(false),
                            );
                            if let Some(tr_line) = tr_text {
                                let (tr_size, tr_color) = if is_active {
                                    (13.0_f32, palette.accent_cyan)
                                } else {
                                    (11.5_f32, palette.text_muted)
                                };
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(tr_line)
                                            .font(egui::FontId::new(
                                                tr_size,
                                                egui::FontFamily::Monospace,
                                            ))
                                            .color(tr_color),
                                    )
                                    .wrap()
                                    .selectable(false),
                                );
                            }
                        });
                    });

                    let rect = inner.response.rect;
                    let visible = ui.is_rect_visible(rect);
                    if is_active {
                        if visible {
                            let bar = egui::Rect::from_min_max(
                                rect.left_top(),
                                egui::pos2(rect.left() + 2.0, rect.bottom()),
                            );
                            ui.painter()
                                .rect_filled(bar, CornerRadius::ZERO, palette.accent_cyan);
                        }
                        active_line_local_center_y = Some(rect.center().y - content_top);
                        active_line_screen_y = Some(rect.center().y);
                    }

                    let click_resp = inner.response.interact(Sense::click());
                    if visible && click_resp.hovered() {
                        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                        if !is_active {
                            ui.painter().rect_stroke(
                                rect,
                                CornerRadius::ZERO,
                                border_stroke(palette.border_active),
                                egui::StrokeKind::Inside,
                            );
                        }
                    }
                    click_resp
                });

                if row_resp.inner.clicked() {
                    clicked_seek = Some(line.time_secs);
                }
                if row_resp.inner.double_clicked() {
                    re_enable_follow = true;
                }

                if is_active && show_gap_dots {
                    ui.add_space(6.0);
                    render_gap_dots(ui, &palette, side_pad, position_secs);
                }
                ui.add_space(4.0);
            }

            ui.add_space(top_spacer);
        });

        self.lyrics_active_screen_y = active_line_screen_y;
        if !self.lyrics_auto_follow {
            self.lyrics_scroll_y = scroll_out.state.offset.y;
        }
        if let Some(center_y) = active_line_local_center_y {
            self.lyrics_target_y = (center_y - viewport_h * 0.42).max(0.0);
        }
        if re_enable_follow {
            self.lyrics_auto_follow = true;
        }
        if let Some(target_secs) = clicked_seek {
            let _ = self.cmd_tx.send(BackendCommand::Seek(target_secs));
        }
    }

    fn render_debug_body(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        let palette = self.palette;
        let t = self.texts();

        let (total_warns, total_errs) = global_warn_err_counts();
        self.debug_seen_warns = total_warns;
        self.debug_seen_errors = total_errs;

        let (only_warn_err, cat_filter) = match self.debug_filter {
            DebugLogFilter::All => (false, None),
            DebugLogFilter::WarnErr => (true, None),
            DebugLogFilter::Audio => (false, Some(LogCategory::Audio)),
            DebugLogFilter::Library => (false, Some(LogCategory::Library)),
            DebugLogFilter::Search => (false, Some(LogCategory::Search)),
            DebugLogFilter::Download => (false, Some(LogCategory::Download)),
            DebugLogFilter::Torrent => (false, Some(LogCategory::Torrent)),
            DebugLogFilter::Lyrics => (false, Some(LogCategory::Lyrics)),
            DebugLogFilter::Net => (false, Some(LogCategory::Net)),
            DebugLogFilter::System => (false, Some(LogCategory::System)),
        };
        let entries = global_logs_filtered(only_warn_err, cat_filter, &self.debug_search_text);

        ui.horizontal(|ui| {
            ui.label(
                RichText::new(format!("{} [{}]", t.hdr_debug, entries.len()))
                    .color(palette.accent_amber)
                    .strong(),
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let clear_btn = egui::Button::new(
                    RichText::new(t.btn_clear_logs)
                        .color(palette.accent_red)
                        .small(),
                )
                .fill(palette.bg_recessed)
                .stroke(border_stroke(palette.accent_red))
                .corner_radius(CornerRadius::ZERO);
                if ui.add(clear_btn).clicked() {
                    clear_global_logs();
                    self.status_is_error = false;
                    self.status_message = t.msg_logs_cleared.to_owned();
                }

                let copy_btn = egui::Button::new(
                    RichText::new(t.btn_copy_logs)
                        .color(palette.accent_cyan)
                        .small()
                        .strong(),
                )
                .fill(palette.bg_recessed)
                .stroke(border_stroke(palette.accent_cyan))
                .corner_radius(CornerRadius::ZERO);
                if ui.add(copy_btn).clicked() {
                    ctx.copy_text(format_global_logs());
                    self.status_is_error = false;
                    self.status_message = t.msg_logs_copied.to_owned();
                }

                let close_btn = egui::Button::new(
                    RichText::new(t.btn_close_debug)
                        .color(palette.text_muted)
                        .small(),
                )
                .fill(palette.bg_recessed)
                .stroke(border_stroke(palette.border))
                .corner_radius(CornerRadius::ZERO);
                if ui.add(close_btn).clicked() {
                    self.mode = self.previous_mode;
                    self.active_pane = self.default_pane_for_mode(self.mode);
                }
            });
        });

        ui.add_space(4.0);

        ui.horizontal_wrapped(|ui| {
            for (kind, label) in [
                (DebugLogFilter::All, "ALL"),
                (DebugLogFilter::WarnErr, "WARN/ERR"),
                (DebugLogFilter::Audio, "AUDIO"),
                (DebugLogFilter::Library, "LIB"),
                (DebugLogFilter::Search, "SEARCH"),
                (DebugLogFilter::Download, "DL"),
                (DebugLogFilter::Torrent, "TORRENT"),
                (DebugLogFilter::Lyrics, "LYRICS"),
                (DebugLogFilter::Net, "NET"),
                (DebugLogFilter::System, "SYS"),
            ] {
                if option_pill(ui, &palette, label, self.debug_filter == kind).clicked() {
                    self.debug_filter = kind;
                }
            }
            ui.separator();
            let filter_w = (ui.available_width() - 8.0).clamp(100.0, 260.0);
            ui.add(
                egui::TextEdit::singleline(&mut self.debug_search_text)
                    .hint_text(t.hint_filter_logs)
                    .desired_width(filter_w),
            );
        });

        draw_hline(ui, palette.border);
        ui.add_space(2.0);

        if entries.is_empty() {
            ui.centered_and_justified(|ui| {
                ui.label(RichText::new(t.empty_logs).color(palette.text_muted));
            });
            return;
        }

        egui::ScrollArea::vertical()
            .id_salt("debug_log_scroll")
            .auto_shrink([false, false])
            .stick_to_bottom(true)
            .show(ui, |ui| {
                let mono = egui::FontId::new(11.5, egui::FontFamily::Monospace);
                for (idx, entry) in entries.iter().enumerate() {
                    let level_color = match entry.level {
                        LogLevel::Error => palette.accent_red,
                        LogLevel::Warn => palette.accent_amber,
                        LogLevel::Info => palette.text_primary,
                    };
                    let row_fill = if idx % 2 == 1 {
                        palette.bg_row_alt
                    } else {
                        palette.bg_panel
                    };
                    egui::Frame::new()
                        .fill(row_fill)
                        .corner_radius(CornerRadius::ZERO)
                        .inner_margin(egui::Margin::symmetric(6, 3))
                        .show(ui, |ui| {
                            ui.set_min_width(ui.available_width());
                            ui.add(
                                egui::Label::new(
                                    RichText::new(entry.format_line())
                                        .font(mono.clone())
                                        .color(level_color),
                                )
                                .wrap(),
                            );
                        });
                }
            });
    }

    fn render_settings_body(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        let palette = self.palette;
        let t = self.texts();

        ui.horizontal(|ui| {
            ui.label(
                RichText::new(t.hdr_settings)
                    .color(palette.accent_amber)
                    .strong(),
            );
            ui.label(
                RichText::new(format!(" [{}]", AppConfig::default_path().display()))
                    .color(palette.text_muted)
                    .small(),
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui
                    .add(
                        egui::Button::new(RichText::new(t.btn_close_settings).small())
                            .fill(palette.bg_recessed)
                            .stroke(border_stroke(palette.border))
                            .corner_radius(CornerRadius::ZERO),
                    )
                    .clicked()
                {
                    self.mode = self.previous_mode;
                    self.active_pane = self.default_pane_for_mode(self.mode);
                }
            });
        });
        draw_hline(ui, palette.border);

        let mut selected_theme_preview: Option<ThemePreset> = None;
        let mut trigger_save_now = false;
        let mut trigger_reset = false;
        let prev_draft = self.draft_config.clone();
        let prev_dir = self.draft_library_dir.clone();

        egui::TopBottomPanel::bottom("settings_actions_footer")
            .frame(
                egui::Frame::new()
                    .fill(palette.bg_recessed)
                    .stroke(border_stroke(palette.border))
                    .corner_radius(CornerRadius::ZERO)
                    .inner_margin(egui::Margin::same(8)),
            )
            .show_inside(ui, |ui| {
                ui.horizontal(|ui| {
                    if self.settings_saving || self.config_dirty {
                        ui.label(
                            RichText::new(t.btn_saving)
                                .color(palette.accent_amber)
                                .strong(),
                        );
                    } else if self.last_auto_saved_at.is_some() {
                        ui.label(
                            RichText::new(t.badge_auto_saved)
                                .color(palette.accent_green)
                                .strong(),
                        );
                    }

                    if self.config_dirty && !self.settings_saving {
                        let save_btn = egui::Button::new(
                            RichText::new(t.btn_save_now)
                                .color(palette.accent_cyan)
                                .small()
                                .strong(),
                        )
                        .fill(palette.bg_panel)
                        .stroke(border_stroke(palette.accent_cyan))
                        .corner_radius(CornerRadius::ZERO)
                        .min_size(Vec2::new(88.0, 24.0));
                        if ui.add(save_btn).clicked() {
                            trigger_save_now = true;
                        }
                    }

                    let reset_btn = egui::Button::new(
                        RichText::new(t.btn_reset_defaults).color(palette.text_primary),
                    )
                    .fill(palette.bg_panel)
                    .stroke(border_stroke(palette.border_active))
                    .corner_radius(CornerRadius::ZERO)
                    .min_size(Vec2::new(140.0, 24.0));
                    if ui.add(reset_btn).clicked() {
                        trigger_reset = true;
                    }

                    if let Some((ref msg, is_err)) = self.settings_status {
                        ui.add_space(10.0);
                        let color = if is_err {
                            palette.accent_red
                        } else {
                            palette.accent_green
                        };
                        ui.label(RichText::new(msg).color(color).strong());
                    }

                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.label(
                            RichText::new(format!("v{} // dev: 7angel", env!("CARGO_PKG_VERSION")))
                                .color(palette.text_muted)
                                .small(),
                        );
                    });
                });
            });

        egui::ScrollArea::vertical()
            .id_salt("settings_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.add_space(4.0);

                // Section 1: APPEARANCE & BACKGROUND ART
                settings_section_frame(&palette).show(ui, |ui| {
                    ui.label(
                        RichText::new(t.sec_appearance)
                            .color(palette.accent_cyan)
                            .strong(),
                    );
                    draw_hline(ui, palette.border);
                    ui.add_space(4.0);

                    ui.horizontal(|ui| {
                        ui.label(RichText::new(t.lbl_language).color(palette.text_muted));
                        for lang in [AppLanguage::Ru, AppLanguage::En] {
                            let active = self.draft_config.language == lang;
                            if option_pill(ui, &palette, lang.pill_label(), active).clicked()
                                && !active
                            {
                                self.draft_config.language = lang;
                            }
                        }
                    });

                    ui.add_space(6.0);

                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing = Vec2::new(8.0, 8.0);
                        ui.label(RichText::new(t.lbl_theme).color(palette.text_muted));
                        let font_id = egui::FontId::new(12.5, egui::FontFamily::Monospace);

                        for preset in ThemePreset::all() {
                            let active = self.draft_config.theme.eq_ignore_ascii_case(preset.id());
                            let p = preset.palette();
                            let border_c = if active {
                                palette.accent_amber
                            } else {
                                palette.border
                            };
                            let bg_c = if active {
                                palette.bg_row_selected
                            } else {
                                palette.bg_panel
                            };
                            let text_c = if active {
                                palette.accent_amber
                            } else {
                                palette.text_primary
                            };

                            let galley = ui.painter().layout_no_wrap(
                                preset.display_name().to_owned(),
                                font_id.clone(),
                                text_c,
                            );
                            let card_width = (galley.size().x + 50.0).max(176.0);
                            let (rect, resp) =
                                ui.allocate_exact_size(Vec2::new(card_width, 28.0), Sense::click());

                            let effective_border = if resp.hovered() && !active {
                                palette.border_active
                            } else {
                                border_c
                            };
                            let painter = ui.painter();
                            painter.rect_filled(rect, CornerRadius::ZERO, bg_c);
                            painter.rect_stroke(
                                rect,
                                CornerRadius::ZERO,
                                border_stroke(effective_border),
                                egui::StrokeKind::Inside,
                            );

                            let left_swatch = egui::Rect::from_min_size(
                                egui::pos2(rect.left() + 8.0, rect.center().y - 5.0),
                                Vec2::new(10.0, 10.0),
                            );
                            painter.rect_filled(left_swatch, CornerRadius::ZERO, p.accent_cyan);

                            let text_pos = egui::pos2(
                                rect.left() + 24.0,
                                rect.center().y - galley.size().y * 0.5,
                            );
                            painter.galley(text_pos, galley, text_c);

                            let right_swatch = egui::Rect::from_min_size(
                                egui::pos2(rect.right() - 18.0, rect.center().y - 5.0),
                                Vec2::new(10.0, 10.0),
                            );
                            painter.rect_filled(right_swatch, CornerRadius::ZERO, p.accent_amber);
                            painter.rect_stroke(
                                right_swatch,
                                CornerRadius::ZERO,
                                border_stroke(p.border_active),
                                egui::StrokeKind::Inside,
                            );

                            if resp.clicked() {
                                self.draft_config.theme = preset.id().to_owned();
                                selected_theme_preview = Some(preset);
                            }
                        }
                    });

                    ui.add_space(6.0);
                    draw_hline(ui, palette.border);
                    ui.add_space(6.0);

                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new(t.lbl_cover_bg_mode).color(palette.text_muted));
                        for (mode, label) in [
                            (CoverArtBgMode::CustomArt, t.cover_mode_custom),
                            (CoverArtBgMode::CoverBraille, t.cover_mode_braille),
                            (CoverArtBgMode::CoverAscii, t.cover_mode_ascii),
                            (CoverArtBgMode::Off, t.cover_mode_off),
                        ] {
                            if option_pill(
                                ui,
                                &palette,
                                label,
                                self.draft_config.cover_art_bg_mode == mode,
                            )
                            .clicked()
                            {
                                self.draft_config.cover_art_bg_mode = mode;
                                let _ =
                                    self.cmd_tx.send(BackendCommand::RefreshCoverBgArt { mode });
                            }
                        }
                    });

                    ui.add_space(4.0);
                    self.render_settings_bg_art_block(ui, &palette, t);

                    ui.add_space(6.0);
                    draw_hline(ui, palette.border);
                    ui.add_space(6.0);

                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new(t.lbl_player_cover_mode).color(palette.text_muted));
                        for (mode, label) in [
                            (PlayerCoverMode::Normal, t.cover_style_normal),
                            (PlayerCoverMode::ThemeTinted, t.cover_style_tint),
                            (PlayerCoverMode::Braille, t.cover_style_braille),
                            (PlayerCoverMode::Ascii, t.cover_style_ascii),
                        ] {
                            if option_pill(
                                ui,
                                &palette,
                                label,
                                self.draft_config.player_cover_mode == mode,
                            )
                            .clicked()
                            {
                                self.draft_config.player_cover_mode = mode;
                            }
                        }
                    });

                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(t.lbl_cover_tint_strength).color(palette.text_muted),
                        );
                        ui.add(
                            egui::Slider::new(
                                &mut self.draft_config.player_cover_tint_strength,
                                0.0..=1.0,
                            )
                            .show_value(true)
                            .fixed_decimals(2),
                        );
                    });

                    ui.add_space(4.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new(t.lbl_player_visualizer).color(palette.text_muted));
                        for (vmode, label) in [
                            (VisualizerMode::Scope, t.vis_scope),
                            (VisualizerMode::Lissajous, t.vis_lissajous),
                            (VisualizerMode::BrailleMatrix, t.vis_matrix),
                            (VisualizerMode::Radial, t.vis_radial),
                            (VisualizerMode::LyricPulse, t.vis_lyric),
                            (VisualizerMode::TapeDeck, t.vis_tape),
                            (VisualizerMode::Off, t.vis_off),
                        ] {
                            if option_pill(
                                ui,
                                &palette,
                                label,
                                self.draft_config.player_visualizer == vmode,
                            )
                            .clicked()
                            {
                                self.draft_config.player_visualizer = vmode;
                            }
                        }
                    });

                    ui.add_space(4.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new(t.lbl_visualizer_fps).color(palette.text_muted));
                        for (fps, label) in [(30u8, "30 FPS"), (60u8, "60 FPS")] {
                            if option_pill(
                                ui,
                                &palette,
                                label,
                                self.draft_config.visualizer_fps == fps,
                            )
                            .clicked()
                            {
                                self.draft_config.visualizer_fps = fps;
                            }
                        }
                    });

                    ui.add_space(4.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new(t.lbl_unfocused_fps).color(palette.text_muted))
                            .on_hover_text(t.tip_unfocused_fps);
                        for (umode, label) in [
                            (UnfocusedFpsMode::Eco, t.unfocused_fps_eco),
                            (UnfocusedFpsMode::Smooth15, t.unfocused_fps_15),
                            (UnfocusedFpsMode::Full, t.unfocused_fps_full),
                        ] {
                            if option_pill(
                                ui,
                                &palette,
                                label,
                                self.draft_config.unfocused_fps == umode,
                            )
                            .on_hover_text(t.tip_unfocused_fps)
                            .clicked()
                            {
                                self.draft_config.unfocused_fps = umode;
                            }
                        }
                    });

                    ui.add_space(4.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new(t.lbl_button_style).color(palette.text_muted));
                        for (bstyle, label) in [
                            (ButtonStyle::Text, t.btn_style_text),
                            (ButtonStyle::Ascii, t.btn_style_ascii),
                            (ButtonStyle::Pixel, t.btn_style_pixel),
                        ] {
                            if option_pill(
                                ui,
                                &palette,
                                label,
                                self.draft_config.button_style == bstyle,
                            )
                            .clicked()
                            {
                                self.draft_config.button_style = bstyle;
                            }
                        }
                    });

                    ui.add_space(4.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new(t.lbl_lyrics_backdrop).color(palette.text_muted));
                        for (bmode, label) in [
                            (LyricsBackdropMode::Constellation, t.backdrop_nodes),
                            (LyricsBackdropMode::Scanline, t.backdrop_scan),
                            (LyricsBackdropMode::RhythmRain, t.backdrop_rain),
                            (LyricsBackdropMode::Off, t.backdrop_off),
                        ] {
                            if option_pill(
                                ui,
                                &palette,
                                label,
                                self.draft_config.lyrics_backdrop == bmode,
                            )
                            .clicked()
                            {
                                self.draft_config.lyrics_backdrop = bmode;
                            }
                        }
                    });

                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(t.lbl_smooth_pause).color(palette.text_muted));
                        ui.add(egui::Slider::new(
                            &mut self.draft_config.smooth_pause_ms,
                            0..=400,
                        ));
                    });
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(t.lbl_crossfade).color(palette.text_muted));
                        ui.add(
                            egui::Slider::new(&mut self.draft_config.crossfade_secs, 0.0..=8.0)
                                .fixed_decimals(1),
                        );
                    });
                    ui.checkbox(
                        &mut self.draft_config.restore_session,
                        t.chk_restore_session,
                    );
                });

                ui.add_space(6.0);

                // Section 2: LIBRARY, TAGS & LYRICS
                settings_section_frame(&palette).show(ui, |ui| {
                    ui.label(
                        RichText::new(t.sec_library_tags)
                            .color(palette.accent_cyan)
                            .strong(),
                    );
                    draw_hline(ui, palette.border);
                    ui.add_space(4.0);

                    ui.horizontal(|ui| {
                        ui.label(RichText::new(t.lbl_library_dir).color(palette.text_muted));
                        let width = (ui.available_width() - 92.0).max(200.0);
                        ui.add(
                            egui::TextEdit::singleline(&mut self.draft_library_dir)
                                .desired_width(width),
                        );
                        if ui
                            .add(
                                egui::Button::new(RichText::new(t.btn_default).small())
                                    .fill(palette.bg_panel)
                                    .stroke(border_stroke(palette.border))
                                    .corner_radius(CornerRadius::ZERO),
                            )
                            .clicked()
                        {
                            self.draft_library_dir = default_library_dir().display().to_string();
                        }
                    });

                    ui.add_space(4.0);

                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new(t.lbl_feat_policy).color(palette.text_muted));
                        if option_pill(
                            ui,
                            &palette,
                            t.feat_policy_primary,
                            self.draft_config.feat_policy == FeatPolicy::PrimaryArtist,
                        )
                        .clicked()
                        {
                            self.draft_config.feat_policy = FeatPolicy::PrimaryArtist;
                        }
                        if option_pill(
                            ui,
                            &palette,
                            t.feat_policy_separate,
                            self.draft_config.feat_policy == FeatPolicy::SeparateFeat,
                        )
                        .clicked()
                        {
                            self.draft_config.feat_policy = FeatPolicy::SeparateFeat;
                        }
                    });
                    ui.label(
                        RichText::new(t.feat_policy_hint)
                            .color(palette.text_muted)
                            .small(),
                    );

                    ui.add_space(4.0);
                    ui.checkbox(
                        &mut self.draft_config.auto_clean_tags,
                        t.chk_auto_clean_tags,
                    );
                    ui.checkbox(
                        &mut self.draft_config.auto_fetch_lyrics,
                        t.chk_auto_fetch_lyrics,
                    );
                    ui.checkbox(
                        &mut self.draft_config.auto_translate_lyrics,
                        t.chk_auto_translate_lyrics,
                    );
                    ui.add_space(4.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing = Vec2::new(4.0, 4.0);
                        ui.label(
                            RichText::new(t.lbl_translate_target).color(palette.text_muted),
                        );
                        let cur_tr = self
                            .draft_config
                            .lyrics_translate_target
                            .trim()
                            .to_ascii_lowercase();
                        for (code, lbl) in [
                            ("auto", "AUTO"),
                            ("ru", "RU"),
                            ("en", "EN"),
                            ("uk", "UK"),
                            ("ja", "JA"),
                            ("es", "ES"),
                            ("de", "DE"),
                            ("fr", "FR"),
                        ] {
                            let active =
                                cur_tr == code || (code == "auto" && cur_tr.is_empty());
                            if option_pill(ui, &palette, lbl, active).clicked() {
                                self.draft_config.lyrics_translate_target = code.to_owned();
                            }
                        }
                        ui.add(
                            egui::TextEdit::singleline(
                                &mut self.draft_config.lyrics_translate_target,
                            )
                            .hint_text("iso")
                            .desired_width(64.0),
                        );
                    });
                });

                ui.add_space(6.0);

                // Section 3: SOURCES & DOWNLOADER
                settings_section_frame(&palette).show(ui, |ui| {
                    ui.label(
                        RichText::new(t.sec_sources_dl)
                            .color(palette.accent_cyan)
                            .strong(),
                    );
                    draw_hline(ui, palette.border);
                    ui.add_space(4.0);

                    ui.checkbox(
                        &mut self.draft_config.enable_torrent_search,
                        t.chk_enable_torrent_search,
                    );
                    ui.checkbox(&mut self.draft_config.enable_knaben, t.chk_enable_knaben);
                    ui.checkbox(
                        &mut self.draft_config.enable_torrents_csv,
                        t.chk_enable_torrents_csv,
                    );
                    ui.checkbox(&mut self.draft_config.enable_apibay, t.chk_enable_apibay);
                    ui.checkbox(&mut self.draft_config.enable_jacred, t.chk_enable_jacred);
                    ui.checkbox(
                        &mut self.draft_config.enable_online_search,
                        t.chk_enable_online_search,
                    );
                    ui.checkbox(
                        &mut self.draft_config.enable_soundcloud_search,
                        t.chk_enable_soundcloud,
                    );
                    ui.add_space(4.0);
                    ui.add(
                        egui::Button::new(
                            RichText::new(t.badge_bt_upload_disabled)
                                .color(palette.accent_green)
                                .small()
                                .strong(),
                        )
                        .fill(palette.bg_recessed)
                        .stroke(border_stroke(palette.accent_green))
                        .corner_radius(CornerRadius::ZERO)
                        .sense(Sense::hover()),
                    )
                    .on_hover_text(t.tip_no_upload);

                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(t.lbl_nyaa_url).color(palette.text_muted));
                        ui.add(
                            egui::TextEdit::singleline(&mut self.draft_config.nyaa_url)
                                .hint_text("https://nyaa.si")
                                .desired_width((ui.available_width() - 12.0).max(200.0)),
                        );
                    });

                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(t.lbl_jacred_url).color(palette.text_muted));
                        ui.add(
                            egui::TextEdit::singleline(&mut self.draft_config.jacred_url)
                                .hint_text("https://jacred.xyz")
                                .desired_width((ui.available_width() - 12.0).max(200.0)),
                        );
                    });

                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(t.lbl_jacred_api_key).color(palette.text_muted));
                        ui.add(
                            egui::TextEdit::singleline(&mut self.draft_config.jacred_api_key)
                                .password(true)
                                .hint_text("(optional)")
                                .desired_width((ui.available_width() - 12.0).max(200.0)),
                        );
                    });

                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(t.lbl_torznab_url).color(palette.text_muted));
                        ui.add(
                            egui::TextEdit::singleline(&mut self.draft_config.torznab_url)
                                .hint_text(
                                    "http://127.0.0.1:9117/api/v2.0/indexers/rutracker/results/torznab",
                                )
                                .desired_width((ui.available_width() - 12.0).max(200.0)),
                        );
                    });
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(t.lbl_torznab_api_key).color(palette.text_muted));
                        ui.add(
                            egui::TextEdit::singleline(&mut self.draft_config.torznab_api_key)
                                .password(true)
                                .hint_text("(optional Jackett / Prowlarr API key)")
                                .desired_width((ui.available_width() - 12.0).max(200.0)),
                        );
                    });
                    ui.label(
                        RichText::new(t.hint_torznab)
                            .color(palette.text_muted)
                            .small(),
                    );

                    ui.add_space(4.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.label(
                            RichText::new(t.lbl_ytdlp_cookies_browser).color(palette.text_muted),
                        );
                        for (id, label) in [
                            ("", "NONE"),
                            ("zen", "ZEN"),
                            ("firefox", "FIREFOX"),
                            ("orion", "ORION"),
                            ("safari", "SAFARI"),
                            ("chrome", "CHROME"),
                            ("brave", "BRAVE"),
                            ("edge", "EDGE"),
                            ("arc", "ARC"),
                        ] {
                            let active = self
                                .draft_config
                                .ytdlp_cookies_browser
                                .trim()
                                .eq_ignore_ascii_case(id);
                            if option_pill(ui, &palette, label, active).clicked() {
                                self.draft_config.ytdlp_cookies_browser = id.to_owned();
                            }
                        }
                    });
                    ui.label(
                        RichText::new(t.hint_ytdlp_cookies)
                            .color(palette.text_muted)
                            .small(),
                    );

                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(t.lbl_ytdlp_cookies_file).color(palette.text_muted));
                        ui.add(
                            egui::TextEdit::singleline(&mut self.draft_config.ytdlp_cookies_file)
                                .hint_text("/path/to/cookies.txt (optional)")
                                .desired_width((ui.available_width() - 12.0).max(200.0)),
                        );
                    });

                    ui.add_space(4.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new(t.lbl_preferred_format).color(palette.text_muted));
                        for (id, label) in [
                            ("best", "BEST"),
                            ("m4a", "M4A"),
                            ("mp3", "MP3"),
                            ("flac", "FLAC"),
                        ] {
                            let active = self
                                .draft_config
                                .preferred_download_format
                                .eq_ignore_ascii_case(id);
                            if option_pill(ui, &palette, label, active).clicked() {
                                self.draft_config.preferred_download_format = id.to_owned();
                            }
                        }
                    });

                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(t.lbl_proxy_url).color(palette.text_muted));
                        ui.add(
                            egui::TextEdit::singleline(&mut self.draft_config.proxy_url)
                                .hint_text("http://127.0.0.1:8080 or socks5://127.0.0.1:1080")
                                .desired_width((ui.available_width() - 12.0).max(200.0)),
                        );
                    });

                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(t.lbl_ytdlp_path).color(palette.text_muted));
                        ui.add(
                            egui::TextEdit::singleline(&mut self.draft_config.ytdlp_path)
                                .hint_text(t.hint_ytdlp_auto)
                                .desired_width((ui.available_width() - 12.0).max(160.0)),
                        );
                    });

                    ui.add_space(4.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing = Vec2::new(6.0, 4.0);
                        let busy = self.tool_installing.is_some();

                        // YT-DLP status + UPDATE (managed) / INSTALL (missing)
                        let (yt_lbl, yt_c) = if self.ytdlp_found {
                            ("[YT-DLP: OK]", palette.accent_green)
                        } else {
                            ("[YT-DLP: MISSING]", palette.accent_amber)
                        };
                        ui.label(RichText::new(yt_lbl).color(yt_c).small().strong());
                        if self.ytdlp_found && self.ytdlp_managed {
                            let upd_btn = egui::Button::new(
                                RichText::new(t.btn_update_ytdlp)
                                    .color(palette.accent_cyan)
                                    .small()
                                    .strong(),
                            )
                            .fill(palette.bg_recessed)
                            .stroke(border_stroke(palette.accent_cyan))
                            .corner_radius(CornerRadius::ZERO);
                            if ui.add_enabled(!busy, upd_btn).clicked() {
                                self.tool_installing = Some((
                                    "yt-dlp".to_owned(),
                                    0.0,
                                    "Updating yt-dlp...".to_owned(),
                                ));
                                let _ = self.cmd_tx.send(BackendCommand::UpdateYtDlp);
                            }
                        } else if !self.ytdlp_found {
                            let inst_btn = egui::Button::new(
                                RichText::new(t.btn_install_ytdlp)
                                    .color(palette.accent_cyan)
                                    .small()
                                    .strong(),
                            )
                            .fill(palette.bg_recessed)
                            .stroke(border_stroke(palette.accent_cyan))
                            .corner_radius(CornerRadius::ZERO);
                            if ui.add_enabled(!busy, inst_btn).clicked() {
                                self.tool_installing = Some((
                                    "yt-dlp".to_owned(),
                                    0.0,
                                    "Starting download...".to_owned(),
                                ));
                                let _ = self
                                    .cmd_tx
                                    .send(BackendCommand::InstallTool("yt-dlp".to_owned()));
                            }
                        }

                        ui.separator();

                        // FFMPEG status + INSTALL (missing)
                        let (ff_lbl, ff_c) = if self.ffmpeg_found {
                            ("[FFMPEG: OK]", palette.accent_green)
                        } else {
                            ("[FFMPEG: MISSING]", palette.text_muted)
                        };
                        ui.label(RichText::new(ff_lbl).color(ff_c).small().strong());
                        if !self.ffmpeg_found {
                            let inst_btn = egui::Button::new(
                                RichText::new(t.btn_install_ffmpeg)
                                    .color(palette.accent_amber)
                                    .small()
                                    .strong(),
                            )
                            .fill(palette.bg_recessed)
                            .stroke(border_stroke(palette.accent_amber))
                            .corner_radius(CornerRadius::ZERO);
                            if ui.add_enabled(!busy, inst_btn).clicked() {
                                self.tool_installing = Some((
                                    "ffmpeg".to_owned(),
                                    0.0,
                                    "Starting install...".to_owned(),
                                ));
                                let _ = self
                                    .cmd_tx
                                    .send(BackendCommand::InstallTool("ffmpeg".to_owned()));
                            }
                        }

                        ui.separator();

                        // DENO JS runtime status + INSTALL (missing)
                        let (deno_lbl, deno_c) = if self.deno_found {
                            ("[DENO: OK]", palette.accent_green)
                        } else {
                            ("[DENO: MISSING]", palette.accent_amber)
                        };
                        let deno_tip = match self.deno_path.as_deref() {
                            Some(p) => format!("{}\n{p}", t.tip_deno_tool),
                            None => t.tip_deno_tool.to_owned(),
                        };
                        ui.label(RichText::new(deno_lbl).color(deno_c).small().strong())
                            .on_hover_text(deno_tip.clone());
                        if !self.deno_found {
                            let inst_btn = egui::Button::new(
                                RichText::new(t.btn_install_deno)
                                    .color(palette.accent_cyan)
                                    .small()
                                    .strong(),
                            )
                            .fill(palette.bg_recessed)
                            .stroke(border_stroke(palette.accent_cyan))
                            .corner_radius(CornerRadius::ZERO);
                            if ui
                                .add_enabled(!busy, inst_btn)
                                .on_hover_text(deno_tip)
                                .clicked()
                            {
                                self.tool_installing = Some((
                                    "deno".to_owned(),
                                    0.0,
                                    "Starting deno download...".to_owned(),
                                ));
                                let _ = self
                                    .cmd_tx
                                    .send(BackendCommand::InstallTool("deno".to_owned()));
                            }
                        }
                    });

                    if !self.ytdlp_found || !self.ffmpeg_found || self.tool_installing.is_some() {
                        self.render_missing_tools_banner(ui);
                    }
                });

                ui.add_space(6.0);

                // Section 4: SYSTEM INTEGRATION (OS Media Controls & CLI IPC)
                settings_section_frame(&palette).show(ui, |ui| {
                    ui.label(
                        RichText::new(t.sec_system_integration)
                            .color(palette.accent_cyan)
                            .strong(),
                    );
                    draw_hline(ui, palette.border);
                    ui.add_space(4.0);

                    ui.horizontal(|ui| {
                        ui.checkbox(
                            &mut self.draft_config.enable_media_controls,
                            t.chk_enable_media_controls,
                        );
                        let (badge, color) = if self.media_controls_active {
                            ("[ACTIVE]", palette.accent_green)
                        } else {
                            ("[OFF]", palette.text_muted)
                        };
                        ui.label(RichText::new(badge).color(color).small().strong());
                    });

                    ui.horizontal(|ui| {
                        ui.checkbox(&mut self.draft_config.enable_ipc, t.chk_enable_ipc);
                        let (badge, color) = if self.ipc_active {
                            ("[ACTIVE]", palette.accent_green)
                        } else {
                            ("[OFF]", palette.text_muted)
                        };
                        ui.label(RichText::new(badge).color(color).small().strong());
                    });

                    ui.horizontal(|ui| {
                        ui.checkbox(
                            &mut self.draft_config.enable_discord_rpc,
                            t.chk_enable_discord_rpc,
                        );
                        let (badge, color) = match self.discord_status {
                            DiscordRpcStatus::Connected => {
                                (t.badge_connected, palette.accent_green)
                            }
                            DiscordRpcStatus::Waiting => (t.badge_waiting, palette.accent_amber),
                            DiscordRpcStatus::Off => ("[OFF]", palette.text_muted),
                        };
                        ui.label(RichText::new(badge).color(color).small().strong());
                    });
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(t.lbl_discord_client_id)
                                .color(palette.text_muted)
                                .small(),
                        );
                        ui.add(
                            egui::TextEdit::singleline(&mut self.draft_config.discord_client_id)
                                .hint_text("1234567890123456789")
                                .desired_width((ui.available_width() - 12.0).max(180.0)),
                        );
                    });
                    ui.label(
                        RichText::new(t.hint_discord_rpc)
                            .color(palette.text_muted)
                            .small(),
                    );

                    ui.add_space(2.0);
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(t.lbl_ipc_endpoint)
                                .color(palette.text_muted)
                                .small(),
                        );
                        ui.label(
                            RichText::new(truncate_chars(&self.ipc_endpoint, 64))
                                .color(palette.text_primary)
                                .small(),
                        );
                        let copy_btn = egui::Button::new(
                            RichText::new(t.btn_copy).color(palette.accent_cyan).small(),
                        )
                        .fill(palette.bg_panel)
                        .stroke(border_stroke(palette.accent_cyan))
                        .corner_radius(CornerRadius::ZERO);
                        if ui.add(copy_btn).clicked() {
                            ctx.copy_text(self.ipc_endpoint.clone());
                            self.settings_status = Some((t.msg_ipc_copied.to_owned(), false));
                        }
                    });
                });
            });

        if let Some(preset) = selected_theme_preview {
            self.apply_theme_preset(ctx, preset);
        }

        if trigger_reset {
            self.draft_config = AppConfig::default();
            self.draft_library_dir = self.draft_config.library_dir.display().to_string();
            let preset = ThemePreset::from_id(&self.draft_config.theme);
            self.apply_theme_preset(ctx, preset);
            self.config_dirty = true;
            self.config_dirty_since = Some(Instant::now());
            self.config_dirty_delay_ms = 100;
        } else if self.draft_config != prev_draft || self.draft_library_dir != prev_dir {
            // Apply instant visual previews.
            self.config.language = self.draft_config.language;
            self.config.theme = self.draft_config.theme.clone();
            self.config.player_cover_mode = self.draft_config.player_cover_mode;
            self.config.player_cover_tint_strength = self.draft_config.player_cover_tint_strength;
            self.config.player_visualizer = self.draft_config.player_visualizer;
            self.config.visualizer_fps = self.draft_config.visualizer_fps;
            self.config.unfocused_fps = self.draft_config.unfocused_fps;
            self.config.lyrics_backdrop = self.draft_config.lyrics_backdrop;
            self.config.button_style = self.draft_config.button_style;
            self.config.cover_art_bg_mode = self.draft_config.cover_art_bg_mode;
            self.config.bg_art_enabled = self.draft_config.bg_art_enabled;
            self.config.bg_art_selected = self.draft_config.bg_art_selected.clone();
            self.config.bg_art_strength = self.draft_config.bg_art_strength;
            self.config.bg_art_scale = self.draft_config.bg_art_scale;
            self.config.bg_art_tone = self.draft_config.bg_art_tone;

            let is_text_or_slider = self.draft_library_dir != prev_dir
                || self.draft_config.proxy_url != prev_draft.proxy_url
                || self.draft_config.ytdlp_path != prev_draft.ytdlp_path
                || self.draft_config.ytdlp_cookies_file != prev_draft.ytdlp_cookies_file
                || self.draft_config.nyaa_url != prev_draft.nyaa_url
                || self.draft_config.jacred_url != prev_draft.jacred_url
                || self.draft_config.jacred_api_key != prev_draft.jacred_api_key
                || self.draft_config.torznab_url != prev_draft.torznab_url
                || self.draft_config.torznab_api_key != prev_draft.torznab_api_key
                || self.draft_config.discord_client_id != prev_draft.discord_client_id
                || self.draft_config.lyrics_translate_target != prev_draft.lyrics_translate_target
                || (self.draft_config.bg_art_strength - prev_draft.bg_art_strength).abs() > 1e-4
                || (self.draft_config.bg_art_scale - prev_draft.bg_art_scale).abs() > 1e-4
                || (self.draft_config.player_cover_tint_strength
                    - prev_draft.player_cover_tint_strength)
                    .abs()
                    > 1e-4
                || self.draft_config.smooth_pause_ms != prev_draft.smooth_pause_ms
                || (self.draft_config.crossfade_secs - prev_draft.crossfade_secs).abs() > 1e-4;

            self.config_dirty = true;
            self.config_dirty_since = Some(Instant::now());
            self.config_dirty_delay_ms = if is_text_or_slider { 350 } else { 100 };
        }

        if trigger_save_now {
            self.dispatch_save_draft_config();
        }
    }

    fn render_settings_bg_art_block(
        &mut self,
        ui: &mut egui::Ui,
        palette: &AppPalette,
        t: &'static Texts,
    ) {
        let mut delete_target: Option<String> = None;

        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new(t.lbl_bg_art).color(palette.text_muted));
            if option_pill(ui, palette, "OFF", !self.draft_config.bg_art_enabled).clicked() {
                self.draft_config.bg_art_enabled = false;
            }
            if option_pill(ui, palette, "ON", self.draft_config.bg_art_enabled).clicked() {
                self.draft_config.bg_art_enabled = true;
                if self.draft_config.bg_art_selected.is_none()
                    && let Some(first) = self.bg_art_list.first().cloned()
                {
                    self.draft_config.bg_art_selected = Some(first);
                }
            }

            let selected_label = self
                .draft_config
                .bg_art_selected
                .as_deref()
                .unwrap_or(t.lbl_bg_art_none)
                .to_owned();
            let mut chosen = self.draft_config.bg_art_selected.clone();
            egui::ComboBox::from_id_salt("bg_art_selector")
                .selected_text(selected_label)
                .width(160.0)
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut chosen, None, t.lbl_bg_art_none);
                    for name in &self.bg_art_list {
                        ui.selectable_value(&mut chosen, Some(name.clone()), name);
                    }
                });
            if chosen != self.draft_config.bg_art_selected {
                self.draft_config.bg_art_selected = chosen;
                self.bg_art_cache = None;
            }

            let has_selected = self
                .draft_config
                .bg_art_selected
                .as_ref()
                .is_some_and(|s| !s.trim().is_empty());
            let del_btn = egui::Button::new(
                RichText::new(t.btn_delete)
                    .color(if has_selected {
                        palette.accent_red
                    } else {
                        palette.text_muted
                    })
                    .small(),
            )
            .fill(palette.bg_panel)
            .stroke(border_stroke(if has_selected {
                palette.accent_red
            } else {
                palette.border
            }))
            .corner_radius(CornerRadius::ZERO);
            if ui.add_enabled(has_selected, del_btn).clicked() {
                delete_target = self.draft_config.bg_art_selected.clone();
            }

            let folder_btn = egui::Button::new(
                RichText::new(t.btn_open_folder)
                    .color(palette.accent_cyan)
                    .small(),
            )
            .fill(palette.bg_panel)
            .stroke(border_stroke(palette.accent_cyan))
            .corner_radius(CornerRadius::ZERO);
            if ui.add(folder_btn).clicked() {
                Self::open_directory_in_file_manager(&arts_dir());
                self.refresh_bg_art_list();
            }
        });

        if let Some(name) = delete_target {
            match delete_bg_art(&arts_dir(), &name) {
                Ok(()) => {
                    moemusic_core::log_info!(
                        LogCategory::System,
                        "UI/ART",
                        "Deleted background art \"{name}\""
                    );
                    self.refresh_bg_art_list();
                    self.bg_art_cache = None;
                    self.draft_config.bg_art_selected = None;
                    self.draft_config.bg_art_enabled = false;
                    self.config.bg_art_selected = None;
                    self.config.bg_art_enabled = false;
                    let _ = self.cmd_tx.send(BackendCommand::SaveConfig(Box::new(
                        self.draft_config.clone(),
                    )));
                }
                Err(err) => {
                    moemusic_core::log_warn!(
                        LogCategory::System,
                        "UI/ART",
                        "Failed to delete background art \"{name}\": {err}"
                    );
                    self.settings_status = Some((err.to_string(), true));
                }
            }
        }

        ui.add_space(4.0);

        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new(t.lbl_bg_art_tone).color(palette.text_muted));
            if option_pill(
                ui,
                palette,
                t.lbl_bg_art_darker,
                self.draft_config.bg_art_tone == BgArtTone::Darker,
            )
            .clicked()
            {
                self.draft_config.bg_art_tone = BgArtTone::Darker;
            }
            if option_pill(
                ui,
                palette,
                t.lbl_bg_art_lighter,
                self.draft_config.bg_art_tone == BgArtTone::Lighter,
            )
            .clicked()
            {
                self.draft_config.bg_art_tone = BgArtTone::Lighter;
            }

            ui.add_space(8.0);
            ui.label(
                RichText::new(t.lbl_bg_art_strength)
                    .color(palette.text_muted)
                    .small(),
            );
            ui.add(
                egui::Slider::new(&mut self.draft_config.bg_art_strength, 0.03..=0.45)
                    .fixed_decimals(2),
            );

            ui.add_space(8.0);
            ui.label(
                RichText::new(t.lbl_bg_art_scale)
                    .color(palette.text_muted)
                    .small(),
            );
            ui.add(
                egui::Slider::new(&mut self.draft_config.bg_art_scale, 0.5..=2.5).fixed_decimals(2),
            );
        });

        ui.add_space(4.0);

        ui.horizontal(|ui| {
            if option_pill(ui, palette, t.hdr_add_art, self.bg_art_add_open).clicked() {
                self.bg_art_add_open = !self.bg_art_add_open;
            }
        });

        if self.bg_art_add_open {
            ui.add_space(4.0);
            egui::Frame::new()
                .fill(palette.bg_panel)
                .stroke(border_stroke(palette.border))
                .corner_radius(CornerRadius::ZERO)
                .inner_margin(egui::Margin::same(6))
                .show(ui, |ui| {
                    let mut trigger_save_art = false;
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(t.lbl_art_name).color(palette.text_muted));
                        ui.add(
                            egui::TextEdit::singleline(&mut self.bg_art_new_name)
                                .hint_text("vinyl")
                                .desired_width(180.0),
                        );
                        let save_btn = egui::Button::new(
                            RichText::new(t.btn_save_art)
                                .color(palette.text_on_accent)
                                .small()
                                .strong(),
                        )
                        .fill(palette.accent_green)
                        .stroke(border_stroke(palette.accent_green))
                        .corner_radius(CornerRadius::ZERO);
                        if ui.add(save_btn).clicked() {
                            trigger_save_art = true;
                        }
                    });

                    ui.add_space(4.0);
                    egui::ScrollArea::vertical()
                        .id_salt("bg_art_add_scroll")
                        .max_height(100.0)
                        .show(ui, |ui| {
                            ui.add(
                                egui::TextEdit::multiline(&mut self.bg_art_new_content)
                                    .font(egui::FontId::new(11.0, egui::FontFamily::Monospace))
                                    .hint_text(t.hint_art_paste)
                                    .desired_rows(5)
                                    .desired_width(f32::INFINITY),
                            );
                        });

                    if trigger_save_art {
                        if self.bg_art_new_content.trim().is_empty() {
                            self.settings_status = Some((t.msg_art_empty.to_owned(), true));
                        } else {
                            let raw_name = if self.bg_art_new_name.trim().is_empty() {
                                "custom_art"
                            } else {
                                self.bg_art_new_name.trim()
                            };
                            match save_bg_art(&arts_dir(), raw_name, &self.bg_art_new_content) {
                                Ok(saved_name) => {
                                    moemusic_core::log_info!(
                                        LogCategory::System,
                                        "UI/ART",
                                        "Saved background art \"{saved_name}\""
                                    );
                                    self.refresh_bg_art_list();
                                    self.bg_art_cache = None;
                                    self.draft_config.bg_art_selected = Some(saved_name.clone());
                                    self.draft_config.bg_art_enabled = true;
                                    self.config.bg_art_selected = Some(saved_name.clone());
                                    self.config.bg_art_enabled = true;
                                    self.bg_art_new_name.clear();
                                    self.bg_art_new_content.clear();
                                    self.bg_art_add_open = false;
                                    self.settings_status =
                                        Some((format!("{}: {saved_name}", t.msg_art_saved), false));
                                    let _ = self.cmd_tx.send(BackendCommand::SaveConfig(Box::new(
                                        self.draft_config.clone(),
                                    )));
                                }
                                Err(err) => {
                                    moemusic_core::log_warn!(
                                        LogCategory::System,
                                        "UI/ART",
                                        "Failed to save background art: {err}"
                                    );
                                    self.settings_status = Some((err.to_string(), true));
                                }
                            }
                        }
                    }
                });
        }
    }

    fn toggle_mini_mode(&mut self, ctx: &egui::Context) {
        self.mini_mode = !self.mini_mode;
        if self.mini_mode {
            let cur = ctx.content_rect().size();
            if cur.x >= 600.0 && cur.y >= 400.0 {
                self.saved_full_window_size = cur;
            }
            ctx.send_viewport_cmd(egui::ViewportCommand::MinInnerSize(Vec2::new(340.0, 148.0)));
            ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(Vec2::new(400.0, 168.0)));
            if self.mini_always_on_top {
                ctx.send_viewport_cmd(egui::ViewportCommand::WindowLevel(
                    egui::WindowLevel::AlwaysOnTop,
                ));
            }
        } else {
            ctx.send_viewport_cmd(egui::ViewportCommand::WindowLevel(
                egui::WindowLevel::Normal,
            ));
            ctx.send_viewport_cmd(egui::ViewportCommand::MinInnerSize(Vec2::new(860.0, 540.0)));
            ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(
                self.saved_full_window_size,
            ));
        }
    }

    fn open_tag_editor_modal(&mut self, track: &TrackMeta) {
        let path = PathBuf::from(&track.path_or_uri);
        let existing_cover = extract_cover_bytes(&path);
        self.tag_editor_modal = Some(TagEditorModalState {
            path,
            title: track.title.clone(),
            artist: track.artist.clone(),
            album_artist: track.album_artist.clone().unwrap_or_default(),
            album: track.album.clone().unwrap_or_default(),
            track_number: track
                .track_number
                .map(|n| n.to_string())
                .unwrap_or_default(),
            disc_number: track.disc_number.map(|n| n.to_string()).unwrap_or_default(),
            year: track.year.map(|y| y.to_string()).unwrap_or_default(),
            genre: String::new(),
            cover_path_input: String::new(),
            cover_bytes: existing_cover,
            cover_preview_tex: None,
            remove_cover: false,
            reorganize: false,
            finding_cover: false,
            saving: false,
            notice: None,
        });
    }

    fn open_share_card_modal(&mut self, track: &TrackMeta) {
        let mut lines: Vec<(String, Option<String>)> = Vec::new();
        let mut selected_indices = BTreeSet::new();

        let tr_synced = self
            .lyrics_translated
            .as_ref()
            .map(|tr| tr.synced_lines.as_slice());

        if !self.lyrics_result.data.synced.is_empty() {
            let active_idx = active_line_index(
                &self.lyrics_result.data.synced,
                self.telemetry.position_secs,
                self.lyrics_offset_secs,
            )
            .unwrap_or(0);
            for (idx, line) in self.lyrics_result.data.synced.iter().enumerate() {
                let txt = line.text.trim();
                if txt.is_empty() {
                    continue;
                }
                let tr = tr_synced
                    .and_then(|s| s.get(idx))
                    .map(|s| s.trim().to_owned())
                    .filter(|s| !s.is_empty());
                let pushed_idx = lines.len();
                lines.push((txt.to_owned(), tr));
                if idx == active_idx || idx == active_idx + 1 {
                    selected_indices.insert(pushed_idx);
                }
            }
        } else if let Some(ref plain) = self.lyrics_result.data.plain {
            let tr_plain: Vec<String> = self
                .lyrics_translated
                .as_ref()
                .and_then(|tr| tr.plain.as_ref())
                .map(|p| p.lines().map(str::to_owned).collect())
                .unwrap_or_default();
            for (idx, line) in plain.lines().enumerate() {
                let txt = line.trim();
                if txt.is_empty() {
                    continue;
                }
                let tr = tr_plain
                    .get(idx)
                    .map(|s| s.trim().to_owned())
                    .filter(|s| !s.is_empty());
                let pushed_idx = lines.len();
                lines.push((txt.to_owned(), tr));
                if pushed_idx < 2 {
                    selected_indices.insert(pushed_idx);
                }
            }
        }

        self.share_card_modal = Some(ShareCardModalState {
            track: track.clone(),
            lines,
            selected_indices,
            include_translation: self.lyrics_translate_enabled && self.lyrics_translated.is_some(),
            preview_dirty: true,
            preview_tex: None,
            saved_dir: None,
            status_msg: None,
        });
    }

    fn render_mini_player(&mut self, ctx: &egui::Context) {
        let palette = self.palette;
        let t = self.texts();
        let tel = self.telemetry.clone();
        let btn_style = self.config.button_style;
        let mut pending_cmd: Option<BackendCommand> = None;
        let mut exit_mini = false;
        let mut toggle_pin = false;

        egui::CentralPanel::default()
            .frame(module_frame(&palette).fill(palette.bg_deep))
            .show(ctx, |ui| {
                ui.allocate_ui_with_layout(
                    Vec2::new(ui.available_width(), 22.0),
                    Layout::right_to_left(Align::Center),
                    |ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        if action_button(
                            ui,
                            &palette,
                            btn_style,
                            UiIcon::ExpandWindow,
                            t.btn_expand_window,
                            "Full Window [Ctrl/Cmd+M]",
                            false,
                            palette.accent_cyan,
                        )
                        .clicked()
                        {
                            exit_mini = true;
                        }
                        if action_button(
                            ui,
                            &palette,
                            btn_style,
                            UiIcon::Pin,
                            t.btn_pin_ontop,
                            "Always On Top",
                            self.mini_always_on_top,
                            if self.mini_always_on_top {
                                palette.accent_amber
                            } else {
                                palette.text_muted
                            },
                        )
                        .clicked()
                        {
                            toggle_pin = true;
                        }

                        let left_w = ui.available_width().max(40.0);
                        ui.allocate_ui_with_layout(
                            Vec2::new(left_w, 20.0),
                            Layout::left_to_right(Align::Center),
                            |ui| {
                                let (st_txt, st_col) = match tel.status {
                                    PlaybackStatus::Playing => ("[PLAY]", palette.accent_green),
                                    PlaybackStatus::Paused => ("[PAUSE]", palette.accent_amber),
                                    PlaybackStatus::Buffering => ("[BUFF]", palette.accent_cyan),
                                    PlaybackStatus::Stopped => ("[STOP]", palette.text_muted),
                                };
                                ui.label(RichText::new(st_txt).color(st_col).small().strong());
                                if let Some(ref tr) = tel.current_track {
                                    let sr = tr.sample_rate_hz.unwrap_or(tel.sample_rate_hz) as f64
                                        / 1000.0;
                                    ui.label(
                                        RichText::new(format!("{} {sr:.1}kHz", tr.format.badge()))
                                            .color(palette.accent_cyan)
                                            .small(),
                                    );
                                }
                            },
                        );
                    },
                );
                draw_hline(ui, palette.border);
                ui.add_space(4.0);

                ui.horizontal_top(|ui| {
                    let cover_side = 92.0;
                    let (cover_rect, _) =
                        ui.allocate_exact_size(Vec2::splat(cover_side), Sense::hover());
                    let painter = ui.painter_at(cover_rect);
                    painter.rect_filled(cover_rect, CornerRadius::ZERO, palette.bg_recessed);
                    match self.config.player_cover_mode {
                        PlayerCoverMode::Normal => {
                            if let Some(tex) = self.ensure_normal_cover_texture(ctx) {
                                let uv = egui::Rect::from_min_max(
                                    egui::pos2(0.0, 0.0),
                                    egui::pos2(1.0, 1.0),
                                );
                                painter.image(tex.id(), cover_rect.shrink(1.0), uv, Color32::WHITE);
                            } else {
                                paint_no_cover_placeholder(
                                    &painter,
                                    cover_rect,
                                    &palette,
                                    t.no_cover_art,
                                );
                            }
                        }
                        PlayerCoverMode::ThemeTinted => {
                            if let Some(tex) = self.ensure_tinted_cover_texture(ctx) {
                                let uv = egui::Rect::from_min_max(
                                    egui::pos2(0.0, 0.0),
                                    egui::pos2(1.0, 1.0),
                                );
                                painter.image(tex.id(), cover_rect.shrink(1.0), uv, Color32::WHITE);
                            } else {
                                paint_no_cover_placeholder(
                                    &painter,
                                    cover_rect,
                                    &palette,
                                    t.no_cover_art,
                                );
                            }
                        }
                        PlayerCoverMode::Braille => {
                            if let Some((tex, base_size)) = self.ensure_braille_cover_texture(ctx) {
                                painter.rect_filled(
                                    cover_rect.shrink(1.0),
                                    CornerRadius::ZERO,
                                    palette.bg_deep,
                                );
                                let inner = cover_rect.shrink(4.0);
                                let scale = (inner.width() / base_size.x.max(1.0))
                                    .min(inner.height() / base_size.y.max(1.0));
                                let draw_rect =
                                    egui::Rect::from_center_size(inner.center(), base_size * scale);
                                let uv = egui::Rect::from_min_max(
                                    egui::pos2(0.0, 0.0),
                                    egui::pos2(1.0, 1.0),
                                );
                                painter.image(tex.id(), draw_rect, uv, palette.accent_cyan);
                            } else {
                                paint_no_cover_placeholder(
                                    &painter,
                                    cover_rect,
                                    &palette,
                                    t.no_cover_art,
                                );
                            }
                        }
                        PlayerCoverMode::Ascii => {
                            if let Some(ref art) = self.now_playing_cover_ascii {
                                paint_text_cover_art(
                                    &painter,
                                    cover_rect,
                                    &palette,
                                    art,
                                    palette.accent_amber,
                                );
                            } else {
                                paint_no_cover_placeholder(
                                    &painter,
                                    cover_rect,
                                    &palette,
                                    t.no_cover_art,
                                );
                            }
                        }
                    }
                    painter.rect_stroke(
                        cover_rect,
                        CornerRadius::ZERO,
                        border_stroke(palette.border_active),
                        egui::StrokeKind::Inside,
                    );

                    ui.add_space(6.0);

                    ui.vertical(|ui| {
                        if let Some(ref tr) = tel.current_track {
                            ui.add(
                                egui::Label::new(
                                    RichText::new(&tr.title)
                                        .color(palette.text_primary)
                                        .strong(),
                                )
                                .truncate(),
                            );
                            ui.add(
                                egui::Label::new(
                                    RichText::new(&tr.artist).color(palette.accent_cyan).small(),
                                )
                                .truncate(),
                            );
                        } else {
                            ui.label(RichText::new(t.dock_ready).color(palette.text_muted));
                        }

                        if !self.lyrics_result.data.synced.is_empty()
                            && let Some(idx) = active_line_index(
                                &self.lyrics_result.data.synced,
                                tel.position_secs,
                                self.lyrics_offset_secs,
                            )
                            && let Some(line) = self.lyrics_result.data.synced.get(idx)
                        {
                            let txt = line.text.trim();
                            if !txt.is_empty() {
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(txt).color(palette.accent_amber).small(),
                                    )
                                    .truncate(),
                                );
                            }
                            if self.lyrics_translate_enabled
                                && let Some(tr_line) = self
                                    .lyrics_translated
                                    .as_ref()
                                    .and_then(|tr| tr.synced_lines.get(idx))
                                    .map(|s| s.trim())
                                    .filter(|s| !s.is_empty())
                            {
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(tr_line).color(palette.text_muted).small(),
                                    )
                                    .truncate(),
                                );
                            }
                        }

                        ui.add_space(3.0);

                        ui.horizontal(|ui| {
                            let viz_w = 56.0;
                            let seek_w = (ui.available_width() - viz_w - 6.0).max(80.0);
                            let ratio = if tel.duration_secs > 0.0 {
                                (tel.position_secs / tel.duration_secs).clamp(0.0, 1.0) as f32
                            } else {
                                0.0
                            };
                            let lbl = format!(
                                "{} / {}",
                                format_duration(tel.position_secs),
                                format_duration(tel.duration_secs)
                            );
                            if let Some(new_r) = draw_interactive_bar(
                                ui,
                                &palette,
                                seek_w,
                                14.0,
                                ratio,
                                &lbl,
                                palette.progress_fill,
                            ) && tel.duration_secs > 0.0
                            {
                                pending_cmd = Some(BackendCommand::Seek(
                                    f64::from(new_r) * tel.duration_secs,
                                ));
                            }
                            draw_level_visualizer(ui, &palette, viz_w, 14.0, &tel.levels);
                        });

                        ui.add_space(4.0);

                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 4.0;
                            if action_button(
                                ui,
                                &palette,
                                btn_style,
                                UiIcon::Prev,
                                "|<",
                                "Previous [P]",
                                false,
                                palette.text_primary,
                            )
                            .clicked()
                            {
                                pending_cmd = Some(BackendCommand::PrevTrack);
                            }
                            let (pp_lbl, pp_icon, pp_acc) = if tel.status == PlaybackStatus::Playing
                            {
                                (t.dock_pause, UiIcon::Pause, palette.accent_amber)
                            } else {
                                (t.dock_play, UiIcon::Play, palette.accent_green)
                            };
                            if action_button(
                                ui,
                                &palette,
                                btn_style,
                                pp_icon,
                                pp_lbl,
                                "Play / Pause [Space]",
                                true,
                                pp_acc,
                            )
                            .clicked()
                            {
                                pending_cmd = Some(BackendCommand::TogglePlayPause);
                            }
                            if action_button(
                                ui,
                                &palette,
                                btn_style,
                                UiIcon::Next,
                                ">|",
                                "Next [N]",
                                false,
                                palette.text_primary,
                            )
                            .clicked()
                            {
                                pending_cmd = Some(BackendCommand::NextTrack);
                            }
                            if action_button(
                                ui,
                                &palette,
                                btn_style,
                                if tel.muted {
                                    UiIcon::Muted
                                } else {
                                    UiIcon::VolumeOn
                                },
                                if tel.muted {
                                    t.dock_unmute
                                } else {
                                    t.dock_mute
                                },
                                "Mute [M]",
                                tel.muted,
                                if tel.muted {
                                    palette.accent_red
                                } else {
                                    palette.text_muted
                                },
                            )
                            .clicked()
                            {
                                pending_cmd = Some(BackendCommand::ToggleMute);
                            }
                            let (slp_sfx, slp_act) = match self.sleep_timer.mode {
                                SleepTimerMode::Off => (None, false),
                                SleepTimerMode::EndOfTrack => (Some("EOT".to_owned()), true),
                                SleepTimerMode::Minutes(_) => {
                                    let r = self.sleep_timer.remaining_secs.unwrap_or(0.0);
                                    (Some(format_duration(r)), true)
                                }
                            };
                            let slp_resp = action_button_ext(
                                ui,
                                &palette,
                                btn_style,
                                UiIcon::Sleep,
                                t.dock_sleep,
                                slp_sfx.as_deref(),
                                "Sleep Timer",
                                slp_act,
                                if slp_act {
                                    palette.accent_amber
                                } else {
                                    palette.text_muted
                                },
                                true,
                            );
                            egui::Popup::menu(&slp_resp)
                                .frame(
                                    egui::Frame::new()
                                        .fill(palette.bg_panel)
                                        .stroke(border_stroke(palette.accent_amber))
                                        .corner_radius(CornerRadius::ZERO)
                                        .inner_margin(egui::Margin::same(6)),
                                )
                                .show(|ui| {
                                    for (mode, label) in [
                                        (SleepTimerMode::Off, t.sleep_off),
                                        (SleepTimerMode::Minutes(15), t.sleep_15m),
                                        (SleepTimerMode::Minutes(30), t.sleep_30m),
                                        (SleepTimerMode::Minutes(45), t.sleep_45m),
                                        (SleepTimerMode::Minutes(60), t.sleep_60m),
                                        (SleepTimerMode::EndOfTrack, t.sleep_eot),
                                    ] {
                                        if ui
                                            .add(
                                                egui::Button::new(
                                                    RichText::new(label)
                                                        .color(if self.sleep_timer.mode == mode {
                                                            palette.accent_amber
                                                        } else {
                                                            palette.text_primary
                                                        })
                                                        .small(),
                                                )
                                                .fill(Color32::TRANSPARENT)
                                                .stroke(egui::Stroke::NONE)
                                                .corner_radius(CornerRadius::ZERO),
                                            )
                                            .clicked()
                                        {
                                            pending_cmd = Some(BackendCommand::SetSleepTimer(mode));
                                            ui.close();
                                        }
                                    }
                                });
                        });
                    });
                });
            });

        if let Some(cmd) = pending_cmd {
            let _ = self.cmd_tx.send(cmd);
        }
        if toggle_pin {
            self.mini_always_on_top = !self.mini_always_on_top;
            ctx.send_viewport_cmd(egui::ViewportCommand::WindowLevel(
                if self.mini_always_on_top {
                    egui::WindowLevel::AlwaysOnTop
                } else {
                    egui::WindowLevel::Normal
                },
            ));
        }
        if exit_mini {
            self.toggle_mini_mode(ctx);
        }
    }

    fn render_tag_editor_modal(&mut self, ctx: &egui::Context) {
        if self.tag_editor_modal.is_none() {
            return;
        }
        let palette = self.palette;
        let t = self.texts();
        let mut close_modal = false;
        let mut trigger_save: Option<(PathBuf, TrackTagEdit, bool)> = None;
        let mut trigger_find: Option<(String, String, String)> = None;

        egui::Window::new(t.modal_edit_tags_title)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
            .fixed_size(Vec2::new(580.0, 420.0))
            .frame(
                egui::Frame::new()
                    .fill(palette.bg_panel)
                    .stroke(border_stroke(palette.accent_amber))
                    .corner_radius(CornerRadius::ZERO)
                    .inner_margin(egui::Margin::same(10)),
            )
            .show(ctx, |ui| {
                let Some(ref mut modal) = self.tag_editor_modal else {
                    return;
                };

                ui.label(
                    RichText::new(truncate_chars(&modal.path.display().to_string(), 76))
                        .color(palette.text_muted)
                        .small(),
                );
                draw_hline(ui, palette.border);
                ui.add_space(6.0);

                ui.horizontal_top(|ui| {
                    ui.vertical(|ui| {
                        let side = 128.0;
                        let (rect, _) = ui.allocate_exact_size(Vec2::splat(side), Sense::hover());
                        let painter = ui.painter_at(rect);
                        painter.rect_filled(rect, CornerRadius::ZERO, palette.bg_recessed);

                        if !modal.remove_cover {
                            if modal.cover_preview_tex.is_none()
                                && let Some(ref bytes) = modal.cover_bytes
                                && let Ok((w, h, rgba)) = decode_cover_rgba_resized(bytes, 256)
                            {
                                let img = egui::ColorImage::from_rgba_unmultiplied([w, h], &rgba);
                                modal.cover_preview_tex = Some(ctx.load_texture(
                                    "tag_editor_cover_preview",
                                    img,
                                    egui::TextureOptions::LINEAR,
                                ));
                            }
                            if let Some(ref tex) = modal.cover_preview_tex {
                                let uv = egui::Rect::from_min_max(
                                    egui::pos2(0.0, 0.0),
                                    egui::pos2(1.0, 1.0),
                                );
                                painter.image(tex.id(), rect.shrink(1.0), uv, Color32::WHITE);
                            } else {
                                paint_no_cover_placeholder(
                                    &painter,
                                    rect,
                                    &palette,
                                    t.no_cover_art,
                                );
                            }
                        } else {
                            paint_no_cover_placeholder(&painter, rect, &palette, t.no_cover_art);
                        }
                        painter.rect_stroke(
                            rect,
                            CornerRadius::ZERO,
                            border_stroke(palette.border_active),
                            egui::StrokeKind::Inside,
                        );

                        ui.add_space(4.0);
                        ui.add(
                            egui::TextEdit::singleline(&mut modal.cover_path_input)
                                .hint_text("/path/to/cover.jpg")
                                .desired_width(side),
                        );
                        ui.add_space(3.0);
                        if ui
                            .add(
                                egui::Button::new(
                                    RichText::new(t.btn_load_cover)
                                        .color(palette.accent_cyan)
                                        .small(),
                                )
                                .fill(palette.bg_recessed)
                                .stroke(border_stroke(palette.accent_cyan))
                                .corner_radius(CornerRadius::ZERO)
                                .min_size(Vec2::new(side, 22.0)),
                            )
                            .clicked()
                        {
                            let p = modal
                                .cover_path_input
                                .trim()
                                .trim_matches('"')
                                .trim_matches('\'');
                            match std::fs::read(p) {
                                Ok(bytes) => {
                                    modal.cover_bytes = Some(bytes);
                                    modal.cover_preview_tex = None;
                                    modal.remove_cover = false;
                                    modal.notice = Some(("Loaded cover image.".to_owned(), false));
                                }
                                Err(err) => {
                                    modal.notice = Some((format!("Cover read error: {err}"), true));
                                }
                            }
                        }

                        ui.add_space(3.0);
                        let find_lbl = if modal.finding_cover {
                            "..."
                        } else {
                            t.btn_find_cover
                        };
                        if ui
                            .add_enabled(
                                !modal.finding_cover,
                                egui::Button::new(
                                    RichText::new(find_lbl)
                                        .color(palette.accent_amber)
                                        .small()
                                        .strong(),
                                )
                                .fill(palette.bg_recessed)
                                .stroke(border_stroke(palette.accent_amber))
                                .corner_radius(CornerRadius::ZERO)
                                .min_size(Vec2::new(side, 22.0)),
                            )
                            .clicked()
                        {
                            modal.finding_cover = true;
                            modal.notice = None;
                            trigger_find = Some((
                                modal.artist.clone(),
                                modal.album.clone(),
                                modal.title.clone(),
                            ));
                        }

                        ui.add_space(3.0);
                        if ui
                            .add(
                                egui::Button::new(
                                    RichText::new(t.btn_remove_cover)
                                        .color(palette.accent_red)
                                        .small(),
                                )
                                .fill(palette.bg_recessed)
                                .stroke(border_stroke(palette.accent_red))
                                .corner_radius(CornerRadius::ZERO)
                                .min_size(Vec2::new(side, 22.0)),
                            )
                            .clicked()
                        {
                            modal.remove_cover = true;
                            modal.cover_bytes = None;
                            modal.cover_preview_tex = None;
                        }
                    });

                    ui.add_space(10.0);

                    ui.vertical(|ui| {
                        let field_w = 290.0;
                        for (lbl, val) in [
                            (t.detail_title, &mut modal.title),
                            (t.detail_artist, &mut modal.artist),
                            (t.lbl_album_artist, &mut modal.album_artist),
                            (t.detail_album, &mut modal.album),
                            (t.lbl_genre, &mut modal.genre),
                        ] {
                            ui.horizontal(|ui| {
                                ui.add_sized(
                                    [96.0, 20.0],
                                    egui::Label::new(
                                        RichText::new(lbl).color(palette.text_muted).small(),
                                    ),
                                );
                                ui.add(egui::TextEdit::singleline(val).desired_width(field_w));
                            });
                            ui.add_space(3.0);
                        }

                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new(t.lbl_track_num)
                                    .color(palette.text_muted)
                                    .small(),
                            );
                            ui.add(
                                egui::TextEdit::singleline(&mut modal.track_number)
                                    .desired_width(54.0),
                            );
                            ui.add_space(8.0);
                            ui.label(
                                RichText::new(t.lbl_disc_num)
                                    .color(palette.text_muted)
                                    .small(),
                            );
                            ui.add(
                                egui::TextEdit::singleline(&mut modal.disc_number)
                                    .desired_width(54.0),
                            );
                            ui.add_space(8.0);
                            ui.label(RichText::new(t.lbl_year).color(palette.text_muted).small());
                            ui.add(egui::TextEdit::singleline(&mut modal.year).desired_width(68.0));
                        });

                        ui.add_space(8.0);
                        ui.checkbox(&mut modal.reorganize, t.chk_reorganize_after_save);

                        if let Some((ref msg, is_err)) = modal.notice {
                            ui.add_space(4.0);
                            ui.label(
                                RichText::new(msg)
                                    .color(if is_err {
                                        palette.accent_red
                                    } else {
                                        palette.accent_green
                                    })
                                    .small(),
                            );
                        }
                    });
                });

                ui.add_space(8.0);
                draw_hline(ui, palette.border);
                ui.add_space(6.0);

                ui.horizontal(|ui| {
                    let save_btn = egui::Button::new(
                        RichText::new(if modal.saving {
                            t.btn_saving
                        } else {
                            t.btn_save_now
                        })
                        .color(palette.text_on_accent)
                        .strong(),
                    )
                    .fill(palette.accent_green)
                    .stroke(border_stroke(palette.accent_green))
                    .corner_radius(CornerRadius::ZERO)
                    .min_size(Vec2::new(110.0, 24.0));
                    if ui.add_enabled(!modal.saving, save_btn).clicked() {
                        modal.saving = true;
                        let edit = TrackTagEdit {
                            title: modal.title.clone(),
                            artist: modal.artist.clone(),
                            album_artist: modal.album_artist.clone(),
                            album: modal.album.clone(),
                            track_number: modal.track_number.trim().parse().ok(),
                            disc_number: modal.disc_number.trim().parse().ok(),
                            year: modal.year.trim().parse().ok(),
                            genre: modal.genre.clone(),
                            new_cover_bytes: if modal.remove_cover {
                                None
                            } else {
                                modal.cover_bytes.clone()
                            },
                            remove_cover: modal.remove_cover,
                        };
                        trigger_save = Some((modal.path.clone(), edit, modal.reorganize));
                    }

                    let cancel_btn =
                        egui::Button::new(RichText::new(t.btn_cancel).color(palette.text_primary))
                            .fill(palette.bg_recessed)
                            .stroke(border_stroke(palette.border))
                            .corner_radius(CornerRadius::ZERO)
                            .min_size(Vec2::new(96.0, 24.0));
                    if ui.add(cancel_btn).clicked() {
                        close_modal = true;
                    }
                });
            });

        if close_modal {
            self.tag_editor_modal = None;
        } else if let Some((artist, album, title)) = trigger_find {
            let _ = self.cmd_tx.send(BackendCommand::FindTrackCover {
                artist,
                album,
                title,
            });
        } else if let Some((path, edit, reorganize)) = trigger_save {
            let _ = self.cmd_tx.send(BackendCommand::SaveTrackTags {
                path,
                edit,
                reorganize,
            });
        }
    }

    fn render_share_card_modal(&mut self, ctx: &egui::Context) {
        if self.share_card_modal.is_none() {
            return;
        }
        let palette = self.palette;
        let t = self.texts();
        let theme_preset = self.theme_preset;
        let cover_mode = self.config.player_cover_mode;
        let cover_tint = self.config.player_cover_tint_strength;
        let cover_rgba = self.now_playing_cover_rgba.clone();
        let cover_braille = self.now_playing_cover_braille.clone();
        let levels = self.telemetry.levels;
        let library_dir = self.config.library_dir.clone();

        let mut close_modal = false;

        egui::Window::new(t.modal_share_title)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
            .fixed_size(Vec2::new(720.0, 470.0))
            .frame(
                egui::Frame::new()
                    .fill(palette.bg_panel)
                    .stroke(border_stroke(palette.accent_amber))
                    .corner_radius(CornerRadius::ZERO)
                    .inner_margin(egui::Margin::same(10)),
            )
            .show(ctx, |ui| {
                let Some(ref mut modal) = self.share_card_modal else {
                    return;
                };

                let build_input = |m: &ShareCardModalState| -> ShareCardInput {
                    let quote_lines: Vec<(String, Option<String>)> = m
                        .selected_indices
                        .iter()
                        .take(4)
                        .filter_map(|&idx| m.lines.get(idx))
                        .map(|(orig, tr)| {
                            (
                                orig.clone(),
                                if m.include_translation {
                                    tr.clone()
                                } else {
                                    None
                                },
                            )
                        })
                        .collect();
                    ShareCardInput {
                        track: m.track.clone(),
                        palette,
                        theme_preset,
                        cover_mode,
                        cover_tint_strength: cover_tint,
                        cover_rgba: cover_rgba.clone(),
                        cover_braille: cover_braille.clone(),
                        quote_lines,
                        levels,
                    }
                };

                if modal.preview_dirty || modal.preview_tex.is_none() {
                    let input = build_input(modal);
                    let (w, h, rgba) = render_share_card_rgba(&input);
                    let img = egui::ColorImage::from_rgba_unmultiplied([w, h], &rgba);
                    let tex = ctx.load_texture(
                        "moemusic_share_card_preview",
                        img,
                        egui::TextureOptions::LINEAR,
                    );
                    modal.preview_tex = Some((tex, Vec2::new(w as f32, h as f32)));
                    modal.preview_dirty = false;
                }

                ui.horizontal_top(|ui| {
                    ui.vertical(|ui| {
                        ui.set_width(248.0);
                        ui.label(
                            RichText::new("QUOTE LINES (MAX 4)")
                                .color(palette.accent_cyan)
                                .small()
                                .strong(),
                        );
                        if modal.lines.iter().any(|(_, tr)| tr.is_some())
                            && ui
                                .checkbox(&mut modal.include_translation, t.chk_include_translation)
                                .changed()
                        {
                            modal.preview_dirty = true;
                        }
                        draw_hline(ui, palette.border);
                        ui.add_space(4.0);

                        if modal.lines.is_empty() {
                            ui.label(
                                RichText::new("Track info only (no lyrics loaded)")
                                    .color(palette.text_muted)
                                    .small(),
                            );
                        } else {
                            egui::ScrollArea::vertical()
                                .id_salt("share_quote_scroll")
                                .max_height(310.0)
                                .auto_shrink([false, false])
                                .show(ui, |ui| {
                                    for (idx, (orig, _)) in modal.lines.iter().enumerate() {
                                        let mut checked = modal.selected_indices.contains(&idx);
                                        let can_toggle =
                                            checked || modal.selected_indices.len() < 4;
                                        let label = truncate_chars(orig, 32);
                                        if ui
                                            .add_enabled(
                                                can_toggle,
                                                egui::Checkbox::new(&mut checked, label),
                                            )
                                            .changed()
                                        {
                                            if checked {
                                                modal.selected_indices.insert(idx);
                                            } else {
                                                modal.selected_indices.remove(&idx);
                                            }
                                            modal.preview_dirty = true;
                                        }
                                    }
                                });
                        }
                    });

                    ui.separator();

                    ui.vertical(|ui| {
                        ui.label(
                            RichText::new("LIVE PREVIEW")
                                .color(palette.accent_amber)
                                .small()
                                .strong(),
                        );
                        ui.add_space(4.0);
                        if let Some((ref tex, base_sz)) = modal.preview_tex {
                            let max_w = ui.available_width().clamp(260.0, 430.0);
                            let max_h = 330.0;
                            let scale = (max_w / base_sz.x.max(1.0))
                                .min(max_h / base_sz.y.max(1.0))
                                .min(1.0);
                            let draw_sz = base_sz * scale;
                            let (rect, _) = ui.allocate_exact_size(draw_sz, Sense::hover());
                            let uv = egui::Rect::from_min_max(
                                egui::pos2(0.0, 0.0),
                                egui::pos2(1.0, 1.0),
                            );
                            ui.painter().image(tex.id(), rect, uv, Color32::WHITE);
                            ui.painter().rect_stroke(
                                rect,
                                CornerRadius::ZERO,
                                border_stroke(palette.border_active),
                                egui::StrokeKind::Inside,
                            );
                        }
                    });
                });

                ui.add_space(6.0);
                draw_hline(ui, palette.border);
                ui.add_space(6.0);

                ui.horizontal(|ui| {
                    let copy_btn = egui::Button::new(
                        RichText::new(t.btn_copy_image)
                            .color(palette.text_on_accent)
                            .strong(),
                    )
                    .fill(palette.accent_amber)
                    .stroke(border_stroke(palette.accent_amber))
                    .corner_radius(CornerRadius::ZERO)
                    .min_size(Vec2::new(118.0, 24.0));
                    if ui.add(copy_btn).clicked() {
                        let input = build_input(modal);
                        match render_share_card_png(&input)
                            .and_then(|png| copy_png_to_clipboard(&png))
                        {
                            Ok(()) => {
                                modal.status_msg = Some((t.msg_share_copied.to_owned(), false));
                            }
                            Err(err) => {
                                modal.status_msg = Some((err, true));
                            }
                        }
                    }

                    let save_btn = egui::Button::new(
                        RichText::new(t.btn_save_png)
                            .color(palette.accent_cyan)
                            .strong(),
                    )
                    .fill(palette.bg_recessed)
                    .stroke(border_stroke(palette.accent_cyan))
                    .corner_radius(CornerRadius::ZERO)
                    .min_size(Vec2::new(104.0, 24.0));
                    if ui.add(save_btn).clicked() {
                        let input = build_input(modal);
                        match render_share_card_png(&input)
                            .and_then(|png| save_share_card_png(&png, &modal.track, &library_dir))
                        {
                            Ok(saved_path) => {
                                moemusic_core::log_info!(
                                    LogCategory::System,
                                    "SHARE",
                                    "saved share card PNG to {}",
                                    saved_path.display()
                                );
                                modal.saved_dir = saved_path.parent().map(PathBuf::from);
                                modal.status_msg = Some((
                                    format!("{}: {}", t.msg_share_saved, saved_path.display()),
                                    false,
                                ));
                            }
                            Err(err) => {
                                modal.status_msg = Some((err, true));
                            }
                        }
                    }

                    if let Some(ref dir) = modal.saved_dir {
                        let open_btn = egui::Button::new(
                            RichText::new(t.btn_open_folder)
                                .color(palette.accent_green)
                                .small(),
                        )
                        .fill(palette.bg_recessed)
                        .stroke(border_stroke(palette.accent_green))
                        .corner_radius(CornerRadius::ZERO);
                        if ui.add(open_btn).clicked() {
                            Self::open_directory_in_file_manager(dir);
                        }
                    }

                    let close_btn =
                        egui::Button::new(RichText::new(t.btn_cancel).color(palette.text_primary))
                            .fill(palette.bg_recessed)
                            .stroke(border_stroke(palette.border))
                            .corner_radius(CornerRadius::ZERO)
                            .min_size(Vec2::new(88.0, 24.0));
                    if ui.add(close_btn).clicked() {
                        close_modal = true;
                    }
                });

                if let Some((ref msg, is_err)) = modal.status_msg {
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new(truncate_chars(msg, 96))
                            .color(if is_err {
                                palette.accent_red
                            } else {
                                palette.accent_green
                            })
                            .small(),
                    );
                }
            });

        if close_modal {
            self.share_card_modal = None;
        }
    }
}

impl eframe::App for MoeMusicGuiApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll_backend_events(ctx);
        // Sample lock-free 60–120 fps live audio levels & 192-point stereo waveform directly!
        if let Some(ref meter) = self.live_meter {
            self.telemetry.levels = meter.read_levels();
            let (wl, wr) = meter.read_waveform();
            self.telemetry.waveform_l = wl;
            self.telemetry.waveform_r = wr;
        }
        self.handle_dropped_files(ctx);
        self.handle_keyboard_shortcuts(ctx);

        if self.mini_mode {
            self.render_mini_player(ctx);
        } else {
            self.render_top_bar(ctx);
            self.render_bottom_player_dock(ctx);
            self.render_right_panel(ctx);
            self.render_central_panel(ctx);
            self.render_organize_modal(ctx);
            self.render_tag_editor_modal(ctx);
            self.render_share_card_modal(ctx);
        }
        self.render_drop_overlay(ctx);

        // Debounced auto-save for settings changes.
        if self.config_dirty
            && !self.settings_saving
            && self
                .config_dirty_since
                .is_some_and(|t| t.elapsed() >= Duration::from_millis(self.config_dirty_delay_ms))
        {
            self.dispatch_save_draft_config();
        }

        // Focus-aware & minimized-aware adaptive frame pacing:
        // - Minimized: 0 Hz GPU (audio keeps playing cleanly in background).
        // - Paused/Stopped & settled: 0 Hz CPU/GPU.
        // - Unfocused while playing: respects `config.unfocused_fps` (`Eco` = 250ms/4Hz,
        //   `Smooth15` = 66ms/15Hz on PLAYER, `Full` = identical to focused pacing).
        // - Focused on PLAYER / Mini-Player while playing:
        //     * 16 ms (60 Hz) ONLY during active lyric scroll glide (~0.4s)
        //     * 33 ms (30 Hz default) or 16 ms (60 Hz opt-in) when visualizer/backdrop active
        //     * 200 ms (5 Hz) when visualizer & backdrop are Off and scroll is settled
        // - Focused on other tabs while playing: 125 ms (8 Hz) for bottom seek/meter.
        // - DEBUG tab idle: 500 ms (2 Hz).
        let minimized = ctx.input(|i| i.viewport().minimized == Some(true));
        let focused = ctx.input(|i| i.focused);
        let unfocused_mode = self.config.unfocused_fps;
        let animate_visuals = focused || unfocused_mode != UnfocusedFpsMode::Eco;
        let is_playing = matches!(
            self.telemetry.status,
            PlaybackStatus::Playing | PlaybackStatus::Buffering
        );
        let has_active_dl = self.downloads.iter().any(|j| j.status.is_active());

        if !minimized {
            if self.config_dirty {
                ctx.request_repaint_after(Duration::from_millis(120));
            } else if is_playing {
                let on_player = self.mode == ViewMode::Player || self.mini_mode;
                if !focused && unfocused_mode == UnfocusedFpsMode::Eco {
                    ctx.request_repaint_after(Duration::from_millis(
                        unfocused_mode.repaint_interval_ms(self.config.visualizer_fps),
                    ));
                } else if !focused && unfocused_mode == UnfocusedFpsMode::Smooth15 {
                    let ms = if on_player {
                        unfocused_mode.repaint_interval_ms(self.config.visualizer_fps)
                    } else {
                        125
                    };
                    ctx.request_repaint_after(Duration::from_millis(ms));
                } else if on_player {
                    let lyrics_gliding = self.mode == ViewMode::Player
                        && self.lyrics_auto_follow
                        && (self.lyrics_target_y - self.lyrics_scroll_y).abs() > 0.75;
                    let has_active_fx = self.config.player_visualizer != VisualizerMode::Off
                        || self.config.lyrics_backdrop != LyricsBackdropMode::Off;
                    if lyrics_gliding {
                        ctx.request_repaint_after(Duration::from_millis(16));
                    } else if has_active_fx {
                        let frame_ms =
                            UnfocusedFpsMode::Full.repaint_interval_ms(self.config.visualizer_fps);
                        ctx.request_repaint_after(Duration::from_millis(frame_ms));
                    } else {
                        ctx.request_repaint_after(Duration::from_millis(200));
                    }
                } else {
                    ctx.request_repaint_after(Duration::from_millis(125));
                }
            } else if animate_visuals
                && self.mode == ViewMode::Player
                && (self.visualizer_animating
                    || self.lyrics_backdrop_animating
                    || (self.lyrics_auto_follow
                        && (self.lyrics_target_y - self.lyrics_scroll_y).abs() > 0.75))
            {
                let settle_ms = if !focused && unfocused_mode == UnfocusedFpsMode::Smooth15 {
                    66
                } else {
                    33
                };
                ctx.request_repaint_after(Duration::from_millis(settle_ms));
            } else if self.settings_saving
                || self.library_scanning
                || self.lyrics_loading
                || self.lyrics_translating
                || self.searching
                || self.opening_torrent
                || self.tool_installing.is_some()
                || has_active_dl
            {
                ctx.request_repaint_after(Duration::from_millis(250));
            } else if self.mode == ViewMode::Debug {
                ctx.request_repaint_after(Duration::from_millis(500));
            }
        }
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        if self.config_dirty {
            let cfg = self.build_sanitized_draft_config();
            self.config_dirty = false;
            self.config_dirty_since = None;
            let _ = self.cmd_tx.send(BackendCommand::SaveConfig(Box::new(cfg)));
        }
        let (ack_tx, ack_rx) = tokio::sync::oneshot::channel();
        let sent = self.cmd_tx.send(BackendCommand::Shutdown(ack_tx)).is_ok();
        self.rt_handle.block_on(async move {
            let _ = tokio::time::timeout(Duration::from_secs(2), async {
                if sent {
                    let _ = ack_rx.await;
                }
            })
            .await;
        });
    }
}

fn settings_section_frame(palette: &AppPalette) -> egui::Frame {
    let r = palette.bg_recessed;
    egui::Frame::new()
        .fill(Color32::from_rgba_unmultiplied(r.r(), r.g(), r.b(), 195))
        .stroke(border_stroke(palette.border))
        .corner_radius(CornerRadius::ZERO)
        .inner_margin(egui::Margin::same(8))
}

fn option_pill(
    ui: &mut egui::Ui,
    palette: &AppPalette,
    label: &str,
    active: bool,
) -> egui::Response {
    let (bg, fg, border) = if active {
        (
            palette.bg_row_selected,
            palette.accent_amber,
            palette.accent_amber,
        )
    } else {
        (palette.bg_panel, palette.text_muted, palette.border)
    };
    ui.add(
        egui::Button::new(RichText::new(label).color(fg).small())
            .fill(bg)
            .stroke(border_stroke(border))
            .corner_radius(CornerRadius::ZERO)
            .min_size(Vec2::new(56.0, 22.0)),
    )
}

fn mode_button(
    ui: &mut egui::Ui,
    palette: &AppPalette,
    label: &str,
    active: bool,
) -> egui::Response {
    let (bg, fg, border) = if active {
        (
            palette.bg_row_selected,
            palette.accent_amber,
            palette.accent_amber,
        )
    } else {
        (palette.bg_recessed, palette.text_muted, palette.border)
    };
    ui.add(
        egui::Button::new(RichText::new(label).color(fg).strong())
            .fill(bg)
            .stroke(border_stroke(border))
            .corner_radius(CornerRadius::ZERO)
            .min_size(Vec2::new(78.0, 22.0)),
    )
}

fn source_pill(
    ui: &mut egui::Ui,
    palette: &AppPalette,
    label: &str,
    active: bool,
) -> egui::Response {
    let (bg, fg, border) = if active {
        (
            palette.bg_row_selected,
            palette.accent_cyan,
            palette.accent_cyan,
        )
    } else {
        (palette.bg_recessed, palette.text_muted, palette.border)
    };
    ui.add(
        egui::Button::new(RichText::new(label).color(fg).small())
            .fill(bg)
            .stroke(border_stroke(border))
            .corner_radius(CornerRadius::ZERO)
            .min_size(Vec2::new(42.0, 22.0)),
    )
}

fn dock_btn(
    ui: &mut egui::Ui,
    palette: &AppPalette,
    label: &str,
    fg: Color32,
    border: Color32,
    min_w: f32,
) -> egui::Response {
    ui.add(
        egui::Button::new(RichText::new(label).color(fg).small().strong())
            .fill(palette.bg_recessed)
            .stroke(border_stroke(border))
            .corner_radius(CornerRadius::ZERO)
            .min_size(Vec2::new(min_w, 20.0)),
    )
}

fn detail_row(
    ui: &mut egui::Ui,
    palette: &AppPalette,
    label: &str,
    value: &str,
    value_color: Color32,
) {
    ui.horizontal(|ui| {
        ui.label(
            RichText::new(format!("{label:<12}"))
                .color(palette.text_muted)
                .small(),
        );
        ui.add(egui::Label::new(RichText::new(value).color(value_color).small()).wrap());
    });
}

fn draw_hline(ui: &mut egui::Ui, color: Color32) {
    let width = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, 2.0), Sense::hover());
    ui.painter()
        .hline(rect.x_range(), rect.center().y, border_stroke(color));
}

fn draw_interactive_bar(
    ui: &mut egui::Ui,
    palette: &AppPalette,
    width: f32,
    height: f32,
    fraction: f32,
    label: &str,
    fill_color: Color32,
) -> Option<f32> {
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(width, height), Sense::click_and_drag());
    let mut updated: Option<f32> = None;

    if (resp.clicked() || resp.dragged())
        && let Some(pos) = resp.interact_pointer_pos()
    {
        let ratio = ((pos.x - rect.left()) / rect.width().max(1.0)).clamp(0.0, 1.0);
        updated = Some(ratio);
    }

    let display_frac = updated.unwrap_or(fraction).clamp(0.0, 1.0);
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::ZERO, palette.bg_recessed);
    if display_frac > 0.0 {
        let fill_rect = egui::Rect::from_min_size(
            rect.min,
            Vec2::new(rect.width() * display_frac, rect.height()),
        );
        painter.rect_filled(fill_rect, CornerRadius::ZERO, fill_color);
    }
    let border_c = if resp.hovered() || resp.dragged() {
        palette.accent_amber
    } else {
        palette.border
    };
    painter.rect_stroke(
        rect,
        CornerRadius::ZERO,
        border_stroke(border_c),
        egui::StrokeKind::Inside,
    );

    let font = egui::FontId::new(11.0, egui::FontFamily::Monospace);
    let galley = painter.layout_no_wrap(label.to_owned(), font, palette.text_primary);
    let text_pos = rect.center() - galley.size() * 0.5;
    painter.galley(text_pos, galley, palette.text_primary);

    updated
}

fn draw_level_visualizer(
    ui: &mut egui::Ui,
    palette: &AppPalette,
    width: f32,
    height: f32,
    levels: &[f32; LEVEL_BARS],
) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, height), Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::ZERO, palette.bg_recessed);

    let inner = rect.shrink2(Vec2::new(3.0, 2.0));
    let gap = 2.0;
    let total_gap = gap * (LEVEL_BARS.saturating_sub(1) as f32);
    let bar_w = ((inner.width() - total_gap) / LEVEL_BARS as f32).max(2.0);

    for (i, &raw_level) in levels.iter().enumerate() {
        let level = raw_level.clamp(0.0, 1.0);
        let x = inner.left() + i as f32 * (bar_w + gap);
        let bar_h = (inner.height() * level).max(1.0);
        let bar_rect = egui::Rect::from_min_max(
            egui::pos2(x, inner.bottom() - bar_h),
            egui::pos2(x + bar_w, inner.bottom()),
        );
        let color = if level > 0.78 {
            palette.accent_amber
        } else if level > 0.42 {
            palette.accent_green
        } else if level > 0.02 {
            palette.accent_cyan
        } else {
            palette.border
        };
        painter.rect_filled(bar_rect, CornerRadius::ZERO, color);
    }

    painter.rect_stroke(
        rect,
        CornerRadius::ZERO,
        border_stroke(palette.border),
        egui::StrokeKind::Inside,
    );
}

fn render_gap_dots(ui: &mut egui::Ui, palette: &AppPalette, side_pad: f32, pos_secs: f64) {
    let phase = ((pos_secs * 1.5) as usize) % 3;
    ui.horizontal(|ui| {
        ui.add_space(side_pad + 12.0);
        ui.label(RichText::new("[").color(palette.text_muted).small());
        for i in 0..3 {
            let color = if i == phase {
                palette.accent_cyan
            } else {
                palette.text_muted
            };
            ui.label(RichText::new("·").color(color).strong());
        }
        ui.label(RichText::new("]").color(palette.text_muted).small());
    });
}

fn step_index(current: Option<usize>, len: usize, delta: isize) -> Option<usize> {
    if len == 0 {
        return None;
    }
    let cur = current.unwrap_or(0) as isize;
    let next = (cur + delta).clamp(0, (len - 1) as isize) as usize;
    Some(next)
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        return s.to_owned();
    }
    let head: String = s.chars().take(max_chars.saturating_sub(1)).collect();
    format!("{head}…")
}

fn torrent_parent_folder(name: &str) -> String {
    let normalized = name.replace('\\', "/");
    if let Some((parent, _)) = normalized.rsplit_once('/') {
        let trimmed = parent.trim_matches('/');
        if !trimmed.is_empty() {
            return trimmed.to_owned();
        }
    }
    "(Root)".to_owned()
}

fn spec_pill(ui: &mut egui::Ui, palette: &AppPalette, label: &str, color: Color32) {
    ui.add(
        egui::Button::new(RichText::new(label).color(color).small())
            .fill(palette.bg_recessed)
            .stroke(border_stroke(palette.border))
            .corner_radius(CornerRadius::ZERO)
            .sense(Sense::hover()),
    );
}

fn paint_no_cover_placeholder(
    painter: &egui::Painter,
    rect: egui::Rect,
    palette: &AppPalette,
    label: &str,
) {
    // Draw the canonical 9x9 pixel music glyph centered above the muted label.
    let grid = crate::icon::GLYPH_GRID_SIZE;
    let cell = ((rect.width() * 0.28) / grid as f32).floor().max(4.0);
    let glyph_w = cell * grid as f32;
    let x0 = rect.center().x - glyph_w * 0.5;
    let y0 = rect.center().y - glyph_w * 0.5 - 12.0;

    for (gy, row) in crate::icon::GLYPH_MATRIX.iter().enumerate() {
        for (gx, ch) in row.bytes().enumerate() {
            if ch == b'#' {
                let px = egui::Rect::from_min_size(
                    egui::pos2(x0 + gx as f32 * cell, y0 + gy as f32 * cell),
                    Vec2::splat((cell - 1.0).max(1.0)),
                );
                painter.rect_filled(px, CornerRadius::ZERO, palette.border_active);
            }
        }
    }

    painter.text(
        egui::pos2(rect.center().x, y0 + glyph_w + 18.0),
        egui::Align2::CENTER_CENTER,
        format!("[ {label} ]"),
        egui::FontId::new(11.0, egui::FontFamily::Monospace),
        palette.text_muted,
    );
}

fn paint_text_cover_art(
    painter: &egui::Painter,
    rect: egui::Rect,
    _palette: &AppPalette,
    art: &str,
    color: Color32,
) {
    let lines: Vec<&str> = art.lines().collect();
    if lines.is_empty() {
        return;
    }
    let max_cols = lines
        .iter()
        .map(|l| l.chars().count())
        .max()
        .unwrap_or(1)
        .max(1) as f32;
    let inner = rect.shrink(6.0);
    let font_by_w = (inner.width() / (max_cols * 0.62)).clamp(5.0, 12.0);
    let font_by_h = (inner.height() / (lines.len() as f32 * 1.08)).clamp(5.0, 12.0);
    let font_size = font_by_w.min(font_by_h);

    let galley = painter.layout_no_wrap(
        art.to_owned(),
        egui::FontId::new(font_size, egui::FontFamily::Monospace),
        color,
    );
    let pos = egui::pos2(
        rect.center().x - galley.size().x * 0.5,
        rect.center().y - galley.size().y * 0.5,
    );
    painter.galley(pos, galley, color);
}

fn read_os_clipboard_text() -> Option<String> {
    #[cfg(target_os = "macos")]
    {
        let out = moemusic_core::hidden_std_command("pbpaste")
            .stdin(std::process::Stdio::null())
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        String::from_utf8(out.stdout).ok()
    }
    #[cfg(target_os = "linux")]
    {
        for (cmd, args) in [
            ("wl-paste", &["--no-newline"][..]),
            ("xclip", &["-o", "-selection", "clipboard"][..]),
            ("xsel", &["--clipboard", "--output"][..]),
        ] {
            if let Ok(out) = moemusic_core::hidden_std_command(cmd)
                .args(args)
                .stdin(std::process::Stdio::null())
                .output()
                && out.status.success()
                && let Ok(text) = String::from_utf8(out.stdout)
                && !text.trim().is_empty()
            {
                return Some(text);
            }
        }
        None
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        None
    }
}

fn derive_torrent_title(uri: &str) -> String {
    let trimmed = uri.trim();
    if is_magnet_uri(trimmed) {
        if let Some(query) = trimmed.get(8..) {
            for (k, v) in query.split('&').filter_map(|p| p.split_once('=')) {
                if k.eq_ignore_ascii_case("dn") && !v.trim().is_empty() {
                    let decoded = v.replace('+', " ");
                    return percent_decode_lossy(&decoded);
                }
            }
        }
        return "Magnet Release".to_owned();
    }
    if let Some(name) = std::path::Path::new(trimmed)
        .file_stem()
        .and_then(|s| s.to_str())
        && !name.trim().is_empty()
    {
        return name.to_owned();
    }
    "Torrent Release".to_owned()
}

fn percent_decode_lossy(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_nibble(bytes[i + 1]), hex_nibble(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}
