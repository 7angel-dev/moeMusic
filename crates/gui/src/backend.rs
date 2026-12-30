use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc as std_mpsc;
use std::time::{Duration, Instant};

use eframe::egui;
use moemusic_core::{
    AppConfig, AudioCommand, AudioEngine, AudioEvent, AudioLiveMeter, AudioTelemetry,
    CoverArtBgMode, DiscordRpcClient, DiscordRpcStatus, DownloadJobSnapshot, DownloadJobStatus,
    DownloadProgress, FeatPolicy, HttpClient, IpcIncoming, IpcRequest, IpcResponse, IpcServer,
    LibraryIndex, LibraryScanReport, LibrarySnapshot, LogCategory, LyricsData, LyricsResolver,
    LyricsResult, MediaAction, MusicSearchClient, OpenedMusicTorrent, OrganizeMode,
    OrganizeSummary, OsMediaControls, PlaybackQueue, PlaybackSessionState, PlaybackStatus,
    PlayerStatusSnapshot, PostDownloadOptions, QueueSnapshot, SearchReport, SearchResultItem,
    SearchSourceFilter, SleepTimerMode, SleepTimerSnapshot, SourceKind, ToolInstallProgress,
    TorrentAudioFile, TrackMeta, TrackTagEdit, TranslatedLyrics, YtDlpCookies,
    apply_track_tag_edit, build_http_client, clean_track_tags, cleanup_pid_staging_caches,
    collect_audio_paths, cover_bytes_to_ascii, cover_bytes_to_braille, decode_cover_rgba_resized,
    default_ipc_socket_path, detect_ffmpeg, detect_ytdlp, download_direct_audio,
    download_online_audio, extract_cover_bytes, fetch_cover_from_coverartarchive,
    finalize_downloaded_files, format_duration, hash_bytes_fnv1a, import_and_organize_file,
    install_deno, install_ffmpeg, install_ytdlp, is_direct_audio_url, is_magnet_uri,
    is_managed_ytdlp, is_torrent_url_or_file, organize_directory, probe_audio_file,
    read_track_metadata, resolve_deno_binary, save_sidecar_lrc, translate_lyrics, update_ytdlp,
};
use tokio::sync::{Mutex as AsyncMutex, mpsc, oneshot, watch};

const TELEMETRY_INTERVAL: Duration = Duration::from_millis(200);
const VOLUME_SAVE_DEBOUNCE: Duration = Duration::from_millis(1200);
const COVER_ART_WIDTH_CHARS: usize = 56;

static NEXT_DOWNLOAD_ID: AtomicU64 = AtomicU64::new(1);
static NEXT_LYRICS_REQ_ID: AtomicU64 = AtomicU64::new(1);

/// Commands sent from the GUI thread to the async `tokio` backend actor.
pub enum BackendCommand {
    Init,
    SaveConfig(Box<AppConfig>),
    ScanLibrary,
    OrganizeLibrary {
        input_dir: Option<PathBuf>,
        feat_policy: FeatPolicy,
        clean_tags: bool,
        copy_mode: bool,
        dry_run: bool,
    },
    CleanTrackTags {
        paths: Vec<PathBuf>,
    },
    SaveTrackTags {
        path: PathBuf,
        edit: TrackTagEdit,
        reorganize: bool,
    },
    FindTrackCover {
        artist: String,
        album: String,
        title: String,
    },
    Search {
        query: String,
        filter: SearchSourceFilter,
    },
    OpenTorrent {
        title: String,
        uri: String,
    },
    CancelOpenTorrent,
    DownloadSearchItem {
        item: SearchResultItem,
    },
    DownloadTorrentFiles {
        title: String,
        uri: String,
        file_ids: Vec<usize>,
    },
    CancelDownload(u64),
    ClearFinishedDownloads,
    InstallTool(String),
    UpdateYtDlp,
    FetchLyrics {
        track: TrackMeta,
        force_online: bool,
    },
    TranslateLyrics {
        track_path: String,
        lyrics: LyricsData,
        target_lang: String,
        is_auto: bool,
    },
    SaveSidecarLrc {
        track_path: PathBuf,
        lyrics: LyricsData,
    },
    RefreshCoverBgArt {
        mode: CoverArtBgMode,
    },
    PlayTracks {
        tracks: Vec<TrackMeta>,
        start_index: usize,
    },
    EnqueueTracks(Vec<TrackMeta>),
    PlayPaths(Vec<PathBuf>),
    EnqueuePaths(Vec<PathBuf>),
    PlayQueueIndex(usize),
    TogglePlayPause,
    StopPlayback,
    NextTrack,
    PrevTrack,
    Seek(f64),
    SetVolume(f32),
    ToggleMute,
    CycleRepeat,
    ToggleShuffle,
    RemoveQueueItem(usize),
    ClearQueue,
    SetSleepTimer(SleepTimerMode),
    Shutdown(oneshot::Sender<()>),
}

/// Events emitted from the async `tokio` backend actor to the GUI thread.
pub enum BackendEvent {
    Initialized {
        config: Box<AppConfig>,
        live_meter: Option<AudioLiveMeter>,
    },
    ConfigSaved {
        config: Box<AppConfig>,
    },
    ConfigSaveFailed(String),
    LibraryLoaded(Box<LibrarySnapshot>),
    LibraryScanCompleted(LibraryScanReport),
    LibraryOrganizePreview(Box<OrganizeSummary>),
    LibraryOrganizeCompleted(Box<OrganizeSummary>),
    TagsCleaned {
        count: usize,
        modified: usize,
    },
    TrackTagsSaved {
        old_path: PathBuf,
        updated: Box<TrackMeta>,
    },
    TrackTagsSaveFailed(String),
    TrackCoverFound {
        bytes: Option<Vec<u8>>,
        error: Option<String>,
    },
    SearchCompleted(Box<SearchReport>),
    TorrentOpened {
        title: String,
        uri: String,
        files: Vec<TorrentAudioFile>,
    },
    TorrentOpenFailed(String),
    TorrentOpenCancelled,
    DownloadsUpdated(Vec<DownloadJobSnapshot>),
    LyricsLoaded {
        request_id: u64,
        track_path: String,
        result: Box<LyricsResult>,
    },
    LyricsTranslated {
        track_path: String,
        result: std::result::Result<Box<TranslatedLyrics>, String>,
    },
    CoverBgArtReady {
        track_key: String,
        art_text: Option<String>,
    },
    NowPlayingCoverReady {
        track_key: String,
        rgba: Option<(usize, usize, Vec<u8>)>,
        braille: Option<String>,
        ascii: Option<String>,
    },
    SidecarLrcSaved {
        path: PathBuf,
    },
    PlaybackTelemetry(Box<AudioTelemetry>),
    QueueUpdated(QueueSnapshot),
    SleepTimerUpdated(SleepTimerSnapshot),
    SystemIntegrationStatus {
        media_controls_active: bool,
        ipc_active: bool,
        ipc_endpoint: String,
        discord_status: DiscordRpcStatus,
    },
    ToolsStatus {
        ytdlp_found: bool,
        ytdlp_managed: bool,
        ffmpeg_found: bool,
        deno_found: bool,
        deno_path: Option<String>,
    },
    ToolInstallProgress(ToolInstallProgress),
    ToolInstallFinished {
        tool: String,
        ok: bool,
        message: String,
    },
    Notice {
        message: String,
        is_error: bool,
    },
}

/// Spawns the async `tokio` backend actor.
pub fn spawn_backend(
    handle: &tokio::runtime::Handle,
    egui_ctx: egui::Context,
    native_hwnd: Option<usize>,
) -> (
    mpsc::UnboundedSender<BackendCommand>,
    std_mpsc::Receiver<BackendEvent>,
) {
    let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
    let (evt_tx, evt_rx) = std_mpsc::channel();

    handle.spawn(run_backend(cmd_rx, evt_tx, egui_ctx, native_hwnd));
    (cmd_tx, evt_rx)
}

fn emit(evt_tx: &std_mpsc::Sender<BackendEvent>, ctx: &egui::Context, event: BackendEvent) {
    let _ = evt_tx.send(event);
    ctx.request_repaint();
}

/// Emits periodic telemetry without forcing an immediate GUI wakeup (respects focus/minimized throttling).
fn emit_quiet(evt_tx: &std_mpsc::Sender<BackendEvent>, event: BackendEvent) {
    let _ = evt_tx.send(event);
}

type CoverArtCache = Arc<AsyncMutex<HashMap<(u64, u8), String>>>;
type DownloadJobsMap = Arc<AsyncMutex<Vec<DownloadJobSnapshot>>>;

fn cover_mode_tag(mode: CoverArtBgMode) -> u8 {
    match mode {
        CoverArtBgMode::CustomArt => 0,
        CoverArtBgMode::CoverBraille => 1,
        CoverArtBgMode::CoverAscii => 2,
        CoverArtBgMode::Off => 3,
    }
}

type CachedTorrentMeta = Arc<AsyncMutex<Option<(String, Vec<u8>)>>>;
type SharedDiscordRpc = Arc<std::sync::Mutex<DiscordRpcClient>>;

struct BackendState {
    config: AppConfig,
    http_client: HttpClient,
    engine: Option<AudioEngine>,
    audio_evt_rx: Option<std_mpsc::Receiver<AudioEvent>>,
    queue: PlaybackQueue,
    volume_dirty_since: Option<Instant>,
    cover_cache: CoverArtCache,
    active_search_abort: Option<tokio::task::AbortHandle>,
    active_open_torrent_abort: Option<tokio::task::AbortHandle>,
    active_translate_abort: Option<tokio::task::AbortHandle>,
    cached_torrent_meta: CachedTorrentMeta,
    download_jobs: DownloadJobsMap,
    download_cancels: HashMap<u64, watch::Sender<bool>>,
    native_hwnd: Option<usize>,
    media_controls: Option<OsMediaControls>,
    ipc_server: Option<IpcServer>,
    discord_rpc: Option<SharedDiscordRpc>,
    crossfaded_track_id: Option<String>,
    sleep_mode: SleepTimerMode,
    sleep_deadline: Option<Instant>,
    last_session_save: Instant,
    last_emitted_status: PlaybackStatus,
    pending_audio_transition_until: Option<Instant>,
}

impl BackendState {
    fn new(native_hwnd: Option<usize>) -> Self {
        let http_client = build_http_client(None).unwrap_or_else(|_| HttpClient::new());
        Self {
            config: AppConfig::default(),
            http_client,
            engine: None,
            audio_evt_rx: None,
            queue: PlaybackQueue::new(),
            volume_dirty_since: None,
            cover_cache: Arc::new(AsyncMutex::new(HashMap::new())),
            active_search_abort: None,
            active_open_torrent_abort: None,
            active_translate_abort: None,
            cached_torrent_meta: Arc::new(AsyncMutex::new(None)),
            download_jobs: Arc::new(AsyncMutex::new(Vec::new())),
            download_cancels: HashMap::new(),
            native_hwnd,
            media_controls: None,
            ipc_server: None,
            discord_rpc: None,
            crossfaded_track_id: None,
            sleep_mode: SleepTimerMode::Off,
            sleep_deadline: None,
            last_session_save: Instant::now(),
            last_emitted_status: PlaybackStatus::Stopped,
            pending_audio_transition_until: None,
        }
    }

    fn mark_audio_transition(&mut self) {
        self.pending_audio_transition_until = Some(Instant::now() + Duration::from_millis(1200));
    }

    fn dispatch_discord_presence(
        &self,
        track: Option<TrackMeta>,
        status: PlaybackStatus,
        position_secs: f64,
    ) {
        let Some(rpc) = self.discord_rpc.clone() else {
            return;
        };
        tokio::task::spawn_blocking(move || {
            if let Ok(mut guard) = rpc.lock() {
                guard.update_presence(track.as_ref(), status, position_secs);
            }
        });
    }

    fn sleep_snapshot(&self) -> SleepTimerSnapshot {
        let remaining_secs = match (self.sleep_mode, self.sleep_deadline) {
            (SleepTimerMode::Minutes(_), Some(deadline)) => Some(
                deadline
                    .saturating_duration_since(Instant::now())
                    .as_secs_f64(),
            ),
            _ => None,
        };
        SleepTimerSnapshot {
            mode: self.sleep_mode,
            remaining_secs,
        }
    }

    fn set_sleep_timer(
        &mut self,
        mode: SleepTimerMode,
        evt_tx: &std_mpsc::Sender<BackendEvent>,
        ctx: &egui::Context,
    ) {
        self.sleep_mode = mode;
        self.sleep_deadline = match mode {
            SleepTimerMode::Minutes(mins) if mins > 0 => {
                Some(Instant::now() + Duration::from_secs(u64::from(mins) * 60))
            }
            _ => None,
        };
        if let Some(ref engine) = self.engine {
            engine.send(AudioCommand::SetSleepFadeGain(1.0));
        }
        moemusic_core::log_info!(LogCategory::Audio, "SLEEP", "sleep timer set to {:?}", mode);
        emit(
            evt_tx,
            ctx,
            BackendEvent::SleepTimerUpdated(self.sleep_snapshot()),
        );
    }

    fn tick_sleep_timer(&mut self, evt_tx: &std_mpsc::Sender<BackendEvent>, ctx: &egui::Context) {
        let SleepTimerMode::Minutes(_) = self.sleep_mode else {
            return;
        };
        let Some(deadline) = self.sleep_deadline else {
            return;
        };
        let remaining = deadline
            .saturating_duration_since(Instant::now())
            .as_secs_f64();

        if remaining <= 0.0 {
            self.sleep_mode = SleepTimerMode::Off;
            self.sleep_deadline = None;
            if let Some(ref engine) = self.engine {
                engine.send(AudioCommand::Pause);
                engine.send(AudioCommand::SetSleepFadeGain(1.0));
            }
            let tel = self.telemetry();
            self.sync_media_playback(PlaybackStatus::Paused, tel.position_secs);
            self.save_session_now();
            moemusic_core::log_info!(
                LogCategory::Audio,
                "SLEEP",
                "sleep timer expired — playback paused"
            );
            emit(
                evt_tx,
                ctx,
                BackendEvent::SleepTimerUpdated(self.sleep_snapshot()),
            );
            emit(
                evt_tx,
                ctx,
                BackendEvent::PlaybackTelemetry(Box::new(self.telemetry())),
            );
            emit(
                evt_tx,
                ctx,
                BackendEvent::Notice {
                    message: self.config.texts().msg_sleep_finished.to_owned(),
                    is_error: false,
                },
            );
            return;
        }

        if remaining <= 30.0 {
            let t = (remaining / 30.0).clamp(0.0, 1.0) as f32;
            // Smooth cosine fade curve from 1.0 (30s left) down to 0.0 (0s left).
            let gain = 0.5 * (1.0 - (t * std::f32::consts::PI).cos());
            if let Some(ref engine) = self.engine {
                engine.send(AudioCommand::SetSleepFadeGain(gain));
            }
        }
        emit(
            evt_tx,
            ctx,
            BackendEvent::SleepTimerUpdated(self.sleep_snapshot()),
        );
    }

    fn build_session_snapshot(&self) -> Option<PlaybackSessionState> {
        if !self.config.restore_session {
            return None;
        }
        let tel = self.telemetry();
        let q = self.queue.snapshot();
        Some(PlaybackSessionState {
            queue_paths: q
                .items
                .iter()
                .map(|tr| PathBuf::from(&tr.path_or_uri))
                .collect(),
            current_index: q.current_index,
            position_secs: if tel.status == PlaybackStatus::Stopped {
                0.0
            } else {
                tel.position_secs
            },
            repeat: q.repeat,
            shuffle: q.shuffle,
            volume: self.config.volume,
            muted: tel.muted,
        })
    }

    fn save_session_now(&mut self) {
        self.last_session_save = Instant::now();
        let Some(session) = self.build_session_snapshot() else {
            return;
        };
        tokio::task::spawn_blocking(move || {
            if let Err(err) = session.save_default() {
                moemusic_core::log_warn!(
                    LogCategory::System,
                    "SESSION",
                    "failed to save playback session: {err}"
                );
            }
        });
    }

    fn save_session_sync(&mut self) {
        self.last_session_save = Instant::now();
        if let Some(session) = self.build_session_snapshot()
            && let Err(err) = session.save_default()
        {
            moemusic_core::log_warn!(
                LogCategory::System,
                "SESSION",
                "failed to save playback session: {err}"
            );
        }
    }

    async fn sync_system_integrations(
        &mut self,
        media_tx: &mpsc::UnboundedSender<MediaAction>,
        ipc_tx: &mpsc::UnboundedSender<IpcIncoming>,
        evt_tx: &std_mpsc::Sender<BackendEvent>,
        ctx: &egui::Context,
    ) {
        if self.config.enable_media_controls {
            if self.media_controls.is_none() {
                match OsMediaControls::new_with_hwnd(media_tx.clone(), self.native_hwnd) {
                    Ok(mut mc) => {
                        let tel = self.telemetry();
                        if let Some(track) = tel.current_track.as_ref() {
                            mc.update_track(Some(track));
                        }
                        mc.update_playback(tel.status, tel.position_secs);
                        self.media_controls = Some(mc);
                    }
                    Err(err) => {
                        moemusic_core::log_warn!(
                            LogCategory::Media,
                            "BACKEND",
                            "OS media controls unavailable: {err}"
                        );
                    }
                }
            }
        } else if let Some(mut mc) = self.media_controls.take() {
            mc.clear_and_cleanup();
        }

        if self.config.enable_ipc {
            if self.ipc_server.is_none() {
                match IpcServer::bind_default(ipc_tx.clone()).await {
                    Ok(server) => self.ipc_server = server,
                    Err(err) => {
                        moemusic_core::log_warn!(
                            LogCategory::System,
                            "IPC",
                            "IPC server unavailable: {err}"
                        );
                    }
                }
            }
        } else if let Some(srv) = self.ipc_server.take() {
            srv.shutdown();
        }

        if self.config.enable_discord_rpc && !self.config.discord_client_id.trim().is_empty() {
            let desired_id = self.config.discord_client_id.trim();
            let need_new = self
                .discord_rpc
                .as_ref()
                .and_then(|c| c.lock().ok().map(|g| g.client_id() != desired_id))
                .unwrap_or(true);
            if need_new {
                if let Some(old) = self.discord_rpc.take() {
                    tokio::task::spawn_blocking(move || {
                        if let Ok(mut g) = old.lock() {
                            g.disconnect();
                        }
                    });
                }
                let rpc = Arc::new(std::sync::Mutex::new(DiscordRpcClient::new(
                    desired_id.to_owned(),
                )));
                self.discord_rpc = Some(rpc);
                let tel = self.telemetry();
                self.dispatch_discord_presence(tel.current_track, tel.status, tel.position_secs);
            }
        } else if let Some(old) = self.discord_rpc.take() {
            tokio::task::spawn_blocking(move || {
                if let Ok(mut g) = old.lock() {
                    g.disconnect();
                }
            });
        }

        let discord_status = self
            .discord_rpc
            .as_ref()
            .and_then(|c| c.lock().ok().map(|g| g.status()))
            .unwrap_or(DiscordRpcStatus::Off);

        let ipc_endpoint = self
            .ipc_server
            .as_ref()
            .map(|s| s.endpoint().display().to_string())
            .unwrap_or_else(|| default_ipc_socket_path().display().to_string());

        emit(
            evt_tx,
            ctx,
            BackendEvent::SystemIntegrationStatus {
                media_controls_active: self.media_controls.is_some(),
                ipc_active: self.ipc_server.is_some(),
                ipc_endpoint,
                discord_status,
            },
        );
    }

    fn sync_media_playback(&mut self, status: PlaybackStatus, position_secs: f64) {
        if let Some(ref mut mc) = self.media_controls {
            mc.update_playback(status, position_secs);
        }
        let tel = self.telemetry();
        self.dispatch_discord_presence(tel.current_track, status, position_secs);
    }

    fn status_snapshot(&self) -> PlayerStatusSnapshot {
        let tel = self.telemetry();
        let q = self.queue.snapshot();
        PlayerStatusSnapshot {
            status: tel.status,
            current_track: tel.current_track,
            position_secs: tel.position_secs,
            duration_secs: tel.duration_secs,
            volume: tel.volume,
            muted: tel.muted,
            repeat: q.repeat,
            shuffle: q.shuffle,
            queue_len: q.items.len(),
            queue_index: q.current_index,
        }
    }

    fn rebuild_http_client(&mut self) {
        let proxy =
            (!self.config.proxy_url.trim().is_empty()).then_some(self.config.proxy_url.as_str());
        match build_http_client(proxy) {
            Ok(client) => self.http_client = client,
            Err(err) => {
                moemusic_core::log_warn!(
                    LogCategory::Net,
                    "PROXY",
                    "invalid proxy_url '{}': {err}",
                    self.config.proxy_url
                );
            }
        }
    }

    fn ensure_engine(&mut self) -> std::result::Result<&AudioEngine, String> {
        if self.engine.is_none() {
            match AudioEngine::spawn(self.config.volume) {
                Ok((engine, rx)) => {
                    self.engine = Some(engine);
                    self.audio_evt_rx = Some(rx);
                }
                Err(err) => return Err(err.to_string()),
            }
        }
        Ok(self.engine.as_ref().expect("audio engine initialized"))
    }

    fn telemetry(&self) -> AudioTelemetry {
        self.engine
            .as_ref()
            .map(AudioEngine::telemetry)
            .unwrap_or_else(|| AudioTelemetry {
                volume: self.config.volume,
                ..Default::default()
            })
    }

    fn is_playing_or_buffering(&self) -> bool {
        matches!(
            self.telemetry().status,
            PlaybackStatus::Playing | PlaybackStatus::Buffering
        )
    }

    fn emit_telemetry_and_queue(
        &self,
        evt_tx: &std_mpsc::Sender<BackendEvent>,
        ctx: &egui::Context,
    ) {
        emit(
            evt_tx,
            ctx,
            BackendEvent::QueueUpdated(self.queue.snapshot()),
        );
        emit(
            evt_tx,
            ctx,
            BackendEvent::PlaybackTelemetry(Box::new(self.telemetry())),
        );
    }

    fn play_track(
        &mut self,
        track: TrackMeta,
        evt_tx: &std_mpsc::Sender<BackendEvent>,
        ctx: &egui::Context,
    ) {
        let use_crossfade = self.config.crossfade_secs > 0.05 && self.is_playing_or_buffering();
        match self.ensure_engine() {
            Ok(engine) => {
                if use_crossfade {
                    engine.send(AudioCommand::CrossfadeTo(track.clone()));
                } else {
                    engine.send(AudioCommand::LoadAndPlay(track.clone()));
                }
                self.crossfaded_track_id = None;
                if let Some(abort) = self.active_translate_abort.take() {
                    abort.abort();
                }
                if let Some(ref mut mc) = self.media_controls {
                    mc.update_track(Some(&track));
                    mc.update_playback(PlaybackStatus::Playing, 0.0);
                }
                self.dispatch_discord_presence(Some(track.clone()), PlaybackStatus::Playing, 0.0);
                self.mark_audio_transition();
                self.emit_telemetry_and_queue(evt_tx, ctx);
                self.save_session_now();

                spawn_lyrics_lookup(
                    self.http_client.clone(),
                    track.clone(),
                    self.config.auto_fetch_lyrics,
                    false,
                    evt_tx.clone(),
                    ctx.clone(),
                );

                spawn_now_playing_cover_load(track.clone(), evt_tx.clone(), ctx.clone());

                if matches!(
                    self.config.cover_art_bg_mode,
                    CoverArtBgMode::CoverBraille | CoverArtBgMode::CoverAscii
                ) {
                    spawn_cover_art_conversion(
                        track,
                        self.config.cover_art_bg_mode,
                        self.cover_cache.clone(),
                        evt_tx.clone(),
                        ctx.clone(),
                    );
                }
            }
            Err(err) => {
                emit(
                    evt_tx,
                    ctx,
                    BackendEvent::Notice {
                        message: err,
                        is_error: true,
                    },
                );
            }
        }
    }
}

async fn run_backend(
    mut cmd_rx: mpsc::UnboundedReceiver<BackendCommand>,
    evt_tx: std_mpsc::Sender<BackendEvent>,
    ctx: egui::Context,
    native_hwnd: Option<usize>,
) {
    let mut state = BackendState::new(native_hwnd);
    let (media_tx, mut media_rx) = mpsc::unbounded_channel::<MediaAction>();
    let (ipc_tx, mut ipc_rx) = mpsc::unbounded_channel::<IpcIncoming>();
    let mut telemetry_tick = tokio::time::interval(TELEMETRY_INTERVAL);
    telemetry_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut sleep_tick = tokio::time::interval(Duration::from_secs(1));
    sleep_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    loop {
        let in_transition = state
            .pending_audio_transition_until
            .is_some_and(|deadline| Instant::now() < deadline);
        if !in_transition {
            state.pending_audio_transition_until = None;
        }
        let active_audio =
            state.is_playing_or_buffering() || state.volume_dirty_since.is_some() || in_transition;
        let sleep_countdown_active = matches!(state.sleep_mode, SleepTimerMode::Minutes(_));
        tokio::select! {
            maybe_cmd = cmd_rx.recv() => {
                let Some(cmd) = maybe_cmd else {
                    state.save_session_sync();
                    flush_pending_volume(&mut state).await;
                    shutdown_system_integrations(&mut state);
                    shutdown_engine(&mut state);
                    cleanup_pid_staging_caches().await;
                    break;
                };

                match cmd {
                    BackendCommand::Init => {
                        let config = match AppConfig::load_or_create_default().await {
                            Ok(cfg) => {
                                moemusic_core::log_info!(
                                    LogCategory::System,
                                    "BACKEND",
                                    "loaded config from {}",
                                    AppConfig::default_path().display()
                                );
                                cfg
                            }
                            Err(err) => {
                                moemusic_core::log_warn!(
                                    LogCategory::System,
                                    "BACKEND",
                                    "failed to load config, using defaults: {err}"
                                );
                                AppConfig::default()
                            }
                        };
                        state.config = config.clone();
                        state.rebuild_http_client();
                        if let Err(err) = state.ensure_engine() {
                            moemusic_core::log_warn!(
                                LogCategory::Audio,
                                "BACKEND",
                                "audio output unavailable at startup: {err}"
                            );
                        }
                        if let Some(ref engine) = state.engine {
                            engine.send(AudioCommand::SetPlaybackTransitions {
                                smooth_pause_ms: state.config.smooth_pause_ms,
                                crossfade_secs: state.config.crossfade_secs,
                            });
                        }
                        let live_meter = state.engine.as_ref().map(AudioEngine::live_meter);
                        emit(
                            &evt_tx,
                            &ctx,
                            BackendEvent::Initialized {
                                config: Box::new(config.clone()),
                                live_meter,
                            },
                        );
                        state.emit_telemetry_and_queue(&evt_tx, &ctx);
                        state
                            .sync_system_integrations(&media_tx, &ipc_tx, &evt_tx, &ctx)
                            .await;
                        let deno = resolve_deno_binary();
                        emit(
                            &evt_tx,
                            &ctx,
                            BackendEvent::ToolsStatus {
                                ytdlp_found: detect_ytdlp(&state.config.ytdlp_path).is_some(),
                                ytdlp_managed: is_managed_ytdlp(&state.config.ytdlp_path),
                                ffmpeg_found: detect_ffmpeg(),
                                deno_found: deno.is_some(),
                                deno_path: deno.map(|p| p.display().to_string()),
                            },
                        );

                        let loaded_index =
                            match tokio::task::spawn_blocking(LibraryIndex::load_default).await {
                                Ok(Ok(index)) => {
                                    emit(
                                        &evt_tx,
                                        &ctx,
                                        BackendEvent::LibraryLoaded(Box::new(index.snapshot())),
                                    );
                                    Some(index)
                                }
                                _ => None,
                            };

                        if config.restore_session
                            && let Ok(Some(saved)) =
                                tokio::task::spawn_blocking(PlaybackSessionState::load_default)
                                    .await
                            && !saved.queue_paths.is_empty()
                        {
                            let idx_map: HashMap<String, TrackMeta> = loaded_index
                                .as_ref()
                                .map(|idx| {
                                    idx.snapshot()
                                        .tracks
                                        .into_iter()
                                        .map(|tr| (tr.path_or_uri.clone(), tr))
                                        .collect()
                                })
                                .unwrap_or_default();

                            let paths_to_restore = saved.queue_paths.clone();
                            let restored_tracks = tokio::task::spawn_blocking(move || {
                                let mut out = Vec::with_capacity(paths_to_restore.len());
                                for p in paths_to_restore {
                                    if !p.is_file() {
                                        continue;
                                    }
                                    let key = p.display().to_string();
                                    if let Some(meta) = idx_map.get(&key) {
                                        out.push(meta.clone());
                                    } else if let Ok(meta) = read_track_metadata(&p) {
                                        out.push(meta);
                                    }
                                }
                                out
                            })
                            .await
                            .unwrap_or_default();

                            if !restored_tracks.is_empty() {
                                let target_idx = saved
                                    .current_index
                                    .unwrap_or(0)
                                    .min(restored_tracks.len() - 1);
                                state.queue.set_tracks(restored_tracks);
                                while state.queue.repeat() != saved.repeat {
                                    state.queue.cycle_repeat();
                                }
                                if saved.shuffle != state.queue.shuffle() {
                                    state.queue.toggle_shuffle();
                                }
                                if let Some(track) = state.queue.select(target_idx).cloned() {
                                    if let Some(ref engine) = state.engine {
                                        engine.send(AudioCommand::SetVolume(saved.volume));
                                        engine.send(AudioCommand::SetMuted(saved.muted));
                                        engine.send(AudioCommand::LoadPausedAt {
                                            track: track.clone(),
                                            position_secs: saved.position_secs,
                                        });
                                    }
                                    if let Some(ref mut mc) = state.media_controls {
                                        mc.update_track(Some(&track));
                                        mc.update_playback(
                                            PlaybackStatus::Paused,
                                            saved.position_secs,
                                        );
                                    }
                                    spawn_lyrics_lookup(
                                        state.http_client.clone(),
                                        track.clone(),
                                        state.config.auto_fetch_lyrics,
                                        false,
                                        evt_tx.clone(),
                                        ctx.clone(),
                                    );
                                    spawn_now_playing_cover_load(
                                        track.clone(),
                                        evt_tx.clone(),
                                        ctx.clone(),
                                    );
                                    if matches!(
                                        state.config.cover_art_bg_mode,
                                        CoverArtBgMode::CoverBraille | CoverArtBgMode::CoverAscii
                                    ) {
                                        spawn_cover_art_conversion(
                                            track,
                                            state.config.cover_art_bg_mode,
                                            state.cover_cache.clone(),
                                            evt_tx.clone(),
                                            ctx.clone(),
                                        );
                                    }
                                    moemusic_core::log_info!(
                                        LogCategory::System,
                                        "SESSION",
                                        "restored {} track(s) at index {} ({:.1}s, paused)",
                                        state.queue.snapshot().items.len(),
                                        target_idx,
                                        saved.position_secs
                                    );
                                    state.emit_telemetry_and_queue(&evt_tx, &ctx);
                                }
                            }
                        }

                        if config.library_dir.is_dir() {
                            spawn_library_scan(config.library_dir.clone(), evt_tx.clone(), ctx.clone());
                        }
                    }
                    BackendCommand::SaveConfig(config) => {
                        let mut config = *config;
                        config.clamp_fields();
                        // Never let a stale settings draft overwrite the live AudioEngine volume.
                        let live_vol = state
                            .engine
                            .as_ref()
                            .map(|e| e.telemetry().volume)
                            .unwrap_or(state.config.volume)
                            .clamp(0.0, 1.0);
                        config.volume = live_vol;
                        let proxy_changed = state.config.proxy_url != config.proxy_url;
                        let bg_mode_changed = state.config.cover_art_bg_mode != config.cover_art_bg_mode;
                        match config.save().await {
                            Ok(()) => {
                                state.config = config.clone();
                                state.volume_dirty_since = None;
                                if proxy_changed {
                                    state.rebuild_http_client();
                                }
                                if let Some(ref engine) = state.engine {
                                    engine.send(AudioCommand::SetPlaybackTransitions {
                                        smooth_pause_ms: state.config.smooth_pause_ms,
                                        crossfade_secs: state.config.crossfade_secs,
                                    });
                                }
                                state
                                    .sync_system_integrations(&media_tx, &ipc_tx, &evt_tx, &ctx)
                                    .await;
                                let deno = resolve_deno_binary();
                                emit(
                                    &evt_tx,
                                    &ctx,
                                    BackendEvent::ToolsStatus {
                                        ytdlp_found: detect_ytdlp(&state.config.ytdlp_path)
                                            .is_some(),
                                        ytdlp_managed: is_managed_ytdlp(&state.config.ytdlp_path),
                                        ffmpeg_found: detect_ffmpeg(),
                                        deno_found: deno.is_some(),
                                        deno_path: deno.map(|p| p.display().to_string()),
                                    },
                                );
                                if bg_mode_changed
                                    && matches!(
                                        state.config.cover_art_bg_mode,
                                        CoverArtBgMode::CoverBraille | CoverArtBgMode::CoverAscii
                                    )
                                    && let Some(track) = state.telemetry().current_track
                                {
                                    spawn_cover_art_conversion(
                                        track,
                                        state.config.cover_art_bg_mode,
                                        state.cover_cache.clone(),
                                        evt_tx.clone(),
                                        ctx.clone(),
                                    );
                                }
                                moemusic_core::log_info!(
                                    LogCategory::System,
                                    "BACKEND",
                                    "saved config to {}",
                                    AppConfig::default_path().display()
                                );
                                emit(
                                    &evt_tx,
                                    &ctx,
                                    BackendEvent::ConfigSaved {
                                        config: Box::new(config),
                                    },
                                );
                            }
                            Err(err) => {
                                moemusic_core::log_error!(
                                    LogCategory::System,
                                    "BACKEND",
                                    "failed to save config: {err}"
                                );
                                emit(&evt_tx, &ctx, BackendEvent::ConfigSaveFailed(err.to_string()));
                            }
                        }
                    }
                    BackendCommand::Search { query, filter } => {
                        if let Some(abort) = state.active_search_abort.take() {
                            abort.abort();
                        }
                        let http = state.http_client.clone();
                        let cfg = state.config.clone();
                        let tx = evt_tx.clone();
                        let ui_ctx = ctx.clone();
                        let handle = tokio::spawn(async move {
                            let local_idx = tokio::task::spawn_blocking(LibraryIndex::load_default)
                                .await
                                .ok()
                                .and_then(|r| r.ok());
                            let client = MusicSearchClient::from_config(http, &cfg);
                            let report = client
                                .search(&query, filter, local_idx.as_ref(), 25)
                                .await;
                            emit(&tx, &ui_ctx, BackendEvent::SearchCompleted(Box::new(report)));
                        });
                        state.active_search_abort = Some(handle.abort_handle());
                    }
                    BackendCommand::OpenTorrent { title, uri } => {
                        if let Some(abort) = state.active_open_torrent_abort.take() {
                            abort.abort();
                        }
                        let disable_upload = state.config.disable_upload;
                        let tx = evt_tx.clone();
                        let ui_ctx = ctx.clone();
                        let cached_meta = state.cached_torrent_meta.clone();
                        let handle = tokio::spawn(async move {
                            match OpenedMusicTorrent::open(&uri, disable_upload).await {
                                Ok(tor) => {
                                    let files = tor.audio_files.clone();
                                    if let Some(bytes) = tor.cached_torrent_bytes() {
                                        let mut guard = cached_meta.lock().await;
                                        *guard = Some((uri.clone(), bytes.to_vec()));
                                    }
                                    tor.shutdown(true).await;
                                    emit(
                                        &tx,
                                        &ui_ctx,
                                        BackendEvent::TorrentOpened { title, uri, files },
                                    );
                                }
                                Err(err) => {
                                    emit(
                                        &tx,
                                        &ui_ctx,
                                        BackendEvent::TorrentOpenFailed(err.to_string()),
                                    );
                                }
                            }
                        });
                        state.active_open_torrent_abort = Some(handle.abort_handle());
                    }
                    BackendCommand::CancelOpenTorrent => {
                        if let Some(abort) = state.active_open_torrent_abort.take() {
                            abort.abort();
                        }
                        emit(&evt_tx, &ctx, BackendEvent::TorrentOpenCancelled);
                    }
                    BackendCommand::DownloadSearchItem { item } => {
                        let job_id = NEXT_DOWNLOAD_ID.fetch_add(1, Ordering::Relaxed);
                        let (cancel_tx, cancel_rx) = watch::channel(false);
                        state.download_cancels.insert(job_id, cancel_tx);

                        let is_torrent = item.source_kind == SourceKind::Torrent
                            || is_magnet_uri(&item.uri)
                            || is_torrent_url_or_file(&item.uri);

                        let job = DownloadJobSnapshot {
                            id: job_id,
                            title: item.title.clone(),
                            source_kind: if is_torrent {
                                SourceKind::Torrent
                            } else {
                                item.source_kind
                            },
                            status: DownloadJobStatus::Downloading,
                            progress: DownloadProgress::default(),
                            imported_paths: Vec::new(),
                        };
                        push_and_emit_job(&state.download_jobs, job, &evt_tx, &ctx).await;

                        if is_torrent {
                            let cached_bytes = {
                                let guard = state.cached_torrent_meta.lock().await;
                                guard
                                    .as_ref()
                                    .filter(|(u, _)| u == &item.uri)
                                    .map(|(_, b)| b.clone())
                            };
                            spawn_torrent_download(
                                job_id,
                                item.uri,
                                Vec::new(),
                                cached_bytes,
                                state.http_client.clone(),
                                state.config.clone(),
                                state.download_jobs.clone(),
                                cancel_rx,
                                evt_tx.clone(),
                                ctx.clone(),
                            );
                        } else {
                            spawn_item_download(
                                job_id,
                                item,
                                state.http_client.clone(),
                                state.config.clone(),
                                state.download_jobs.clone(),
                                cancel_rx,
                                evt_tx.clone(),
                                ctx.clone(),
                            );
                        }
                    }
                    BackendCommand::DownloadTorrentFiles {
                        title,
                        uri,
                        file_ids,
                    } => {
                        let job_id = NEXT_DOWNLOAD_ID.fetch_add(1, Ordering::Relaxed);
                        let (cancel_tx, cancel_rx) = watch::channel(false);
                        state.download_cancels.insert(job_id, cancel_tx);

                        let job = DownloadJobSnapshot {
                            id: job_id,
                            title: title.clone(),
                            source_kind: SourceKind::Torrent,
                            status: DownloadJobStatus::Downloading,
                            progress: DownloadProgress::default(),
                            imported_paths: Vec::new(),
                        };
                        push_and_emit_job(&state.download_jobs, job, &evt_tx, &ctx).await;

                        let cached_bytes = {
                            let guard = state.cached_torrent_meta.lock().await;
                            guard
                                .as_ref()
                                .filter(|(u, _)| u == &uri)
                                .map(|(_, b)| b.clone())
                        };
                        spawn_torrent_download(
                            job_id,
                            uri,
                            file_ids,
                            cached_bytes,
                            state.http_client.clone(),
                            state.config.clone(),
                            state.download_jobs.clone(),
                            cancel_rx,
                            evt_tx.clone(),
                            ctx.clone(),
                        );
                    }
                    BackendCommand::CancelDownload(job_id) => {
                        if let Some(tx) = state.download_cancels.remove(&job_id) {
                            let _ = tx.send(true);
                        }
                        update_job_status(
                            &state.download_jobs,
                            job_id,
                            DownloadJobStatus::Cancelled,
                            &evt_tx,
                            &ctx,
                        )
                        .await;
                    }
                    BackendCommand::ClearFinishedDownloads => {
                        let mut jobs = state.download_jobs.lock().await;
                        jobs.retain(|j| j.status.is_active());
                        let snap = jobs.clone();
                        drop(jobs);
                        emit(&evt_tx, &ctx, BackendEvent::DownloadsUpdated(snap));
                    }
                    BackendCommand::InstallTool(tool) => {
                        let http = state.http_client.clone();
                        let ytdlp_custom = state.config.ytdlp_path.clone();
                        let tx = evt_tx.clone();
                        let ui_ctx = ctx.clone();
                        tokio::spawn(async move {
                            let (ptx, mut prx) = mpsc::unbounded_channel::<ToolInstallProgress>();
                            let tx_p = tx.clone();
                            let ctx_p = ui_ctx.clone();
                            let prog_task = tokio::spawn(async move {
                                while let Some(p) = prx.recv().await {
                                    emit(&tx_p, &ctx_p, BackendEvent::ToolInstallProgress(p));
                                }
                            });

                            let res = match tool.as_str() {
                                "yt-dlp" => install_ytdlp(&http, Some(ptx)).await,
                                "deno" => install_deno(&http, Some(ptx)).await,
                                _ => install_ffmpeg(Some(ptx)).await,
                            };
                            let _ = prog_task.await;

                            match res {
                                Ok(path) => {
                                    let deno = resolve_deno_binary();
                                    emit(
                                        &tx,
                                        &ui_ctx,
                                        BackendEvent::ToolsStatus {
                                            ytdlp_found: detect_ytdlp(&ytdlp_custom).is_some(),
                                            ytdlp_managed: is_managed_ytdlp(&ytdlp_custom),
                                            ffmpeg_found: detect_ffmpeg(),
                                            deno_found: deno.is_some(),
                                            deno_path: deno.map(|p| p.display().to_string()),
                                        },
                                    );
                                    emit(
                                        &tx,
                                        &ui_ctx,
                                        BackendEvent::ToolInstallFinished {
                                            tool: tool.clone(),
                                            ok: true,
                                            message: format!("Installed {tool} ({})", path.display()),
                                        },
                                    );
                                }
                                Err(err) => {
                                    moemusic_core::log_error!(
                                        LogCategory::System,
                                        "INSTALL",
                                        "{tool} install failed: {err}"
                                    );
                                    emit(
                                        &tx,
                                        &ui_ctx,
                                        BackendEvent::ToolInstallFinished {
                                            tool,
                                            ok: false,
                                            message: err.to_string(),
                                        },
                                    );
                                }
                            }
                        });
                    }
                    BackendCommand::UpdateYtDlp => {
                        let http = state.http_client.clone();
                        let tx = evt_tx.clone();
                        let ui_ctx = ctx.clone();
                        let ytdlp_custom = state.config.ytdlp_path.clone();
                        tokio::spawn(async move {
                            let (ptx, mut prx) = mpsc::unbounded_channel::<ToolInstallProgress>();
                            let tx_p = tx.clone();
                            let ctx_p = ui_ctx.clone();
                            let prog_task = tokio::spawn(async move {
                                while let Some(p) = prx.recv().await {
                                    emit(&tx_p, &ctx_p, BackendEvent::ToolInstallProgress(p));
                                }
                            });

                            let res = update_ytdlp(&http, &ytdlp_custom, Some(ptx)).await;
                            let _ = prog_task.await;

                            match res {
                                Ok(path) => {
                                    let deno = resolve_deno_binary();
                                    emit(
                                        &tx,
                                        &ui_ctx,
                                        BackendEvent::ToolsStatus {
                                            ytdlp_found: detect_ytdlp(&ytdlp_custom).is_some(),
                                            ytdlp_managed: is_managed_ytdlp(&ytdlp_custom),
                                            ffmpeg_found: detect_ffmpeg(),
                                            deno_found: deno.is_some(),
                                            deno_path: deno.map(|p| p.display().to_string()),
                                        },
                                    );
                                    emit(
                                        &tx,
                                        &ui_ctx,
                                        BackendEvent::ToolInstallFinished {
                                            tool: "yt-dlp".to_owned(),
                                            ok: true,
                                            message: format!(
                                                "Updated yt-dlp ({})",
                                                path.display()
                                            ),
                                        },
                                    );
                                }
                                Err(err) => {
                                    moemusic_core::log_error!(
                                        LogCategory::System,
                                        "INSTALL",
                                        "yt-dlp update failed: {err}"
                                    );
                                    emit(
                                        &tx,
                                        &ui_ctx,
                                        BackendEvent::ToolInstallFinished {
                                            tool: "yt-dlp".to_owned(),
                                            ok: false,
                                            message: err.to_string(),
                                        },
                                    );
                                }
                            }
                        });
                    }
                    BackendCommand::FetchLyrics { track, force_online } => {
                        spawn_lyrics_lookup(
                            state.http_client.clone(),
                            track,
                            force_online || state.config.auto_fetch_lyrics,
                            force_online,
                            evt_tx.clone(),
                            ctx.clone(),
                        );
                    }
                    BackendCommand::TranslateLyrics {
                        track_path,
                        lyrics,
                        target_lang,
                        is_auto,
                    } => {
                        if let Some(abort) = state.active_translate_abort.take() {
                            abort.abort();
                        }
                        let http = state.http_client.clone();
                        let tx = evt_tx.clone();
                        let ui_ctx = ctx.clone();
                        let handle = tokio::spawn(async move {
                            // Serve disk cache hits instantaneously (0 ms delay) even for auto-translate.
                            if let Some(cached) = moemusic_core::load_cached_translation(
                                &lyrics,
                                &target_lang,
                                &track_path,
                            )
                            .await
                            {
                                emit(
                                    &tx,
                                    &ui_ctx,
                                    BackendEvent::LyricsTranslated {
                                        track_path,
                                        result: Ok(Box::new(cached)),
                                    },
                                );
                                return;
                            }
                            // Debounce automatic online translation by 600 ms so rapid track
                            // skipping cancels stale tasks before firing any HTTP requests.
                            if is_auto {
                                tokio::time::sleep(Duration::from_millis(600)).await;
                            }
                            let res = translate_lyrics(&http, &lyrics, &target_lang, &track_path)
                                .await
                                .map(Box::new)
                                .map_err(|e| e.to_string());
                            emit(
                                &tx,
                                &ui_ctx,
                                BackendEvent::LyricsTranslated {
                                    track_path,
                                    result: res,
                                },
                            );
                        });
                        state.active_translate_abort = Some(handle.abort_handle());
                    }
                    BackendCommand::SaveSidecarLrc { track_path, lyrics } => {
                        let tx = evt_tx.clone();
                        let ui_ctx = ctx.clone();
                        tokio::spawn(async move {
                            let res = tokio::task::spawn_blocking(move || {
                                save_sidecar_lrc(&track_path, &lyrics)
                            })
                            .await;
                            match res {
                                Ok(Ok(saved_path)) => {
                                    emit(
                                        &tx,
                                        &ui_ctx,
                                        BackendEvent::SidecarLrcSaved { path: saved_path },
                                    );
                                }
                                Ok(Err(err)) => {
                                    emit(
                                        &tx,
                                        &ui_ctx,
                                        BackendEvent::Notice {
                                            message: err.to_string(),
                                            is_error: true,
                                        },
                                    );
                                }
                                Err(err) => {
                                    emit(
                                        &tx,
                                        &ui_ctx,
                                        BackendEvent::Notice {
                                            message: format!("save .lrc failed: {err}"),
                                            is_error: true,
                                        },
                                    );
                                }
                            }
                        });
                    }
                    BackendCommand::RefreshCoverBgArt { mode } => {
                        if matches!(mode, CoverArtBgMode::CoverBraille | CoverArtBgMode::CoverAscii)
                            && let Some(track) = state.telemetry().current_track
                        {
                            spawn_cover_art_conversion(
                                track,
                                mode,
                                state.cover_cache.clone(),
                                evt_tx.clone(),
                                ctx.clone(),
                            );
                        } else {
                            emit(
                                &evt_tx,
                                &ctx,
                                BackendEvent::CoverBgArtReady {
                                    track_key: String::new(),
                                    art_text: None,
                                },
                            );
                        }
                    }
                    BackendCommand::ScanLibrary => {
                        spawn_library_scan(
                            state.config.library_dir.clone(),
                            evt_tx.clone(),
                            ctx.clone(),
                        );
                    }
                    BackendCommand::OrganizeLibrary {
                        input_dir,
                        feat_policy,
                        clean_tags,
                        copy_mode,
                        dry_run,
                    } => {
                        let library_dir = state.config.library_dir.clone();
                        let source_dir = input_dir.unwrap_or_else(|| library_dir.clone());
                        let mode = if copy_mode {
                            OrganizeMode::Copy
                        } else {
                            OrganizeMode::Move
                        };
                        let tx = evt_tx.clone();
                        let ui_ctx = ctx.clone();
                        tokio::spawn(async move {
                            let res = tokio::task::spawn_blocking(move || {
                                let summary = organize_directory(
                                    &source_dir,
                                    &library_dir,
                                    feat_policy,
                                    clean_tags,
                                    mode,
                                    dry_run,
                                )?;
                                let snapshot = if !dry_run {
                                    let mut idx = LibraryIndex::load_default().unwrap_or_default();
                                    let _ = idx.scan_library(&library_dir);
                                    let _ = idx.save_default();
                                    Some(idx.snapshot())
                                } else {
                                    None
                                };
                                Ok::<(OrganizeSummary, Option<LibrarySnapshot>), moemusic_core::CoreError>((
                                    summary, snapshot,
                                ))
                            })
                            .await;

                            match res {
                                Ok(Ok((summary, snapshot))) => {
                                    if let Some(snap) = snapshot {
                                        emit(&tx, &ui_ctx, BackendEvent::LibraryLoaded(Box::new(snap)));
                                    }
                                    if dry_run {
                                        emit(
                                            &tx,
                                            &ui_ctx,
                                            BackendEvent::LibraryOrganizePreview(Box::new(summary)),
                                        );
                                    } else {
                                        emit(
                                            &tx,
                                            &ui_ctx,
                                            BackendEvent::LibraryOrganizeCompleted(Box::new(summary)),
                                        );
                                    }
                                }
                                Ok(Err(err)) => {
                                    emit(
                                        &tx,
                                        &ui_ctx,
                                        BackendEvent::Notice {
                                            message: err.to_string(),
                                            is_error: true,
                                        },
                                    );
                                }
                                Err(err) => {
                                    emit(
                                        &tx,
                                        &ui_ctx,
                                        BackendEvent::Notice {
                                            message: format!("organize task panicked: {err}"),
                                            is_error: true,
                                        },
                                    );
                                }
                            }
                        });
                    }
                    BackendCommand::CleanTrackTags { paths } => {
                        let library_dir = state.config.library_dir.clone();
                        let tx = evt_tx.clone();
                        let ui_ctx = ctx.clone();
                        tokio::spawn(async move {
                            let res = tokio::task::spawn_blocking(move || {
                                let mut modified = 0usize;
                                let total = paths.len();
                                for p in &paths {
                                    if let Ok(rep) = clean_track_tags(p, false)
                                        && rep.modified
                                    {
                                        modified += 1;
                                    }
                                }
                                let mut idx = LibraryIndex::load_default().unwrap_or_default();
                                let _ = idx.scan_library(&library_dir);
                                let _ = idx.save_default();
                                (total, modified, idx.snapshot())
                            })
                            .await;
                            if let Ok((count, modified, snap)) = res {
                                emit(&tx, &ui_ctx, BackendEvent::LibraryLoaded(Box::new(snap)));
                                emit(&tx, &ui_ctx, BackendEvent::TagsCleaned { count, modified });
                            }
                        });
                    }
                    BackendCommand::SaveTrackTags {
                        path,
                        edit,
                        reorganize,
                    } => {
                        let library_dir = state.config.library_dir.clone();
                        let feat_policy = state.config.feat_policy;
                        let is_currently_playing = state
                            .telemetry()
                            .current_track
                            .as_ref()
                            .is_some_and(|tr| std::path::Path::new(&tr.path_or_uri) == path);
                        let tx = evt_tx.clone();
                        let ui_ctx = ctx.clone();
                        let old_path = path.clone();
                        let cover_mode = state.config.cover_art_bg_mode;
                        let cover_cache = state.cover_cache.clone();

                        let res = tokio::task::spawn_blocking(move || {
                            let mut updated = apply_track_tag_edit(&path, &edit)?;
                            if reorganize {
                                let outcome = import_and_organize_file(
                                    &path,
                                    &library_dir,
                                    feat_policy,
                                    false,
                                    OrganizeMode::Move,
                                    false,
                                )?;
                                updated = read_track_metadata(&outcome.target)?;
                            }
                            let mut idx = LibraryIndex::load_default().unwrap_or_default();
                            let _ = idx.scan_library(&library_dir);
                            let _ = idx.save_default();
                            Ok::<(TrackMeta, LibrarySnapshot), moemusic_core::CoreError>((
                                updated,
                                idx.snapshot(),
                            ))
                        })
                        .await;

                        match res {
                            Ok(Ok((updated, snap))) => {
                                emit(&tx, &ui_ctx, BackendEvent::LibraryLoaded(Box::new(snap)));
                                if is_currently_playing {
                                    if let Some(ref mut mc) = state.media_controls {
                                        mc.update_track(Some(&updated));
                                    }
                                    let tel = state.telemetry();
                                    state.dispatch_discord_presence(
                                        Some(updated.clone()),
                                        tel.status,
                                        tel.position_secs,
                                    );
                                    spawn_now_playing_cover_load(
                                        updated.clone(),
                                        tx.clone(),
                                        ui_ctx.clone(),
                                    );
                                    if matches!(
                                        cover_mode,
                                        CoverArtBgMode::CoverBraille | CoverArtBgMode::CoverAscii
                                    ) {
                                        spawn_cover_art_conversion(
                                            updated.clone(),
                                            cover_mode,
                                            cover_cache,
                                            tx.clone(),
                                            ui_ctx.clone(),
                                        );
                                    }
                                }
                                emit(
                                    &tx,
                                    &ui_ctx,
                                    BackendEvent::TrackTagsSaved {
                                        old_path,
                                        updated: Box::new(updated),
                                    },
                                );
                            }
                            Ok(Err(err)) => {
                                emit(
                                    &tx,
                                    &ui_ctx,
                                    BackendEvent::TrackTagsSaveFailed(err.to_string()),
                                );
                            }
                            Err(err) => {
                                emit(
                                    &tx,
                                    &ui_ctx,
                                    BackendEvent::TrackTagsSaveFailed(err.to_string()),
                                );
                            }
                        }
                    }
                    BackendCommand::FindTrackCover {
                        artist,
                        album,
                        title,
                    } => {
                        let http = state.http_client.clone();
                        let tx = evt_tx.clone();
                        let ui_ctx = ctx.clone();
                        tokio::spawn(async move {
                            match fetch_cover_from_coverartarchive(&http, &artist, &album, &title)
                                .await
                            {
                                Ok(bytes) => emit(
                                    &tx,
                                    &ui_ctx,
                                    BackendEvent::TrackCoverFound { bytes, error: None },
                                ),
                                Err(err) => emit(
                                    &tx,
                                    &ui_ctx,
                                    BackendEvent::TrackCoverFound {
                                        bytes: None,
                                        error: Some(err.to_string()),
                                    },
                                ),
                            }
                        });
                    }
                    BackendCommand::PlayTracks {
                        tracks,
                        start_index,
                    } => {
                        if !tracks.is_empty() {
                            let clamped = start_index.min(tracks.len() - 1);
                            state.queue.set_tracks(tracks);
                            if let Some(track) = state.queue.select(clamped).cloned() {
                                state.play_track(track, &evt_tx, &ctx);
                            }
                        }
                    }
                    BackendCommand::EnqueueTracks(tracks) => {
                        if !tracks.is_empty() {
                            let count = tracks.len();
                            let was_stopped = state.telemetry().status == PlaybackStatus::Stopped;
                            let was_empty = state.queue.is_empty();
                            state.queue.enqueue(tracks);
                            if (was_stopped || was_empty)
                                && let Some(current) = state.queue.current().cloned()
                            {
                                state.play_track(current, &evt_tx, &ctx);
                            } else {
                                state.emit_telemetry_and_queue(&evt_tx, &ctx);
                            }
                            emit(
                                &evt_tx,
                                &ctx,
                                BackendEvent::Notice {
                                    message: format!("{}: {count}", state.config.texts().msg_queued_tracks),
                                    is_error: false,
                                },
                            );
                        }
                    }
                    BackendCommand::PlayPaths(paths) => {
                        let tracks = probe_paths_blocking(paths).await;
                        if tracks.is_empty() {
                            emit(
                                &evt_tx,
                                &ctx,
                                BackendEvent::Notice {
                                    message: state.config.texts().msg_no_audio_files.to_owned(),
                                    is_error: true,
                                },
                            );
                        } else {
                            let count = tracks.len();
                            state.queue.set_tracks(tracks);
                            if let Some(first) = state.queue.current().cloned() {
                                state.play_track(first, &evt_tx, &ctx);
                            }
                            emit(
                                &evt_tx,
                                &ctx,
                                BackendEvent::Notice {
                                    message: format!("{}: {count}", state.config.texts().msg_queued_tracks),
                                    is_error: false,
                                },
                            );
                        }
                    }
                    BackendCommand::EnqueuePaths(paths) => {
                        let tracks = probe_paths_blocking(paths).await;
                        if tracks.is_empty() {
                            emit(
                                &evt_tx,
                                &ctx,
                                BackendEvent::Notice {
                                    message: state.config.texts().msg_no_audio_files.to_owned(),
                                    is_error: true,
                                },
                            );
                        } else {
                            let count = tracks.len();
                            let was_stopped = state.telemetry().status == PlaybackStatus::Stopped;
                            let was_empty = state.queue.is_empty();
                            state.queue.enqueue(tracks);
                            if (was_stopped || was_empty)
                                && let Some(current) = state.queue.current().cloned()
                            {
                                state.play_track(current, &evt_tx, &ctx);
                            } else {
                                state.emit_telemetry_and_queue(&evt_tx, &ctx);
                            }
                            emit(
                                &evt_tx,
                                &ctx,
                                BackendEvent::Notice {
                                    message: format!("{}: {count}", state.config.texts().msg_queued_tracks),
                                    is_error: false,
                                },
                            );
                        }
                    }
                    BackendCommand::PlayQueueIndex(idx) => {
                        if let Some(track) = state.queue.select(idx).cloned() {
                            state.play_track(track, &evt_tx, &ctx);
                        }
                    }
                    BackendCommand::TogglePlayPause => {
                        let tel = state.telemetry();
                        if tel.status == PlaybackStatus::Stopped {
                            if let Some(track) = state.queue.current().cloned() {
                                state.play_track(track, &evt_tx, &ctx);
                            }
                        } else if let Some(ref engine) = state.engine {
                            let next_status = if tel.status == PlaybackStatus::Playing {
                                PlaybackStatus::Paused
                            } else {
                                PlaybackStatus::Playing
                            };
                            engine.send(AudioCommand::TogglePlayPause);
                            state.mark_audio_transition();
                            state.sync_media_playback(next_status, tel.position_secs);
                            if next_status == PlaybackStatus::Paused {
                                state.save_session_now();
                            }
                            let cur_tel = state.telemetry();
                            state.last_emitted_status = cur_tel.status;
                            emit(
                                &evt_tx,
                                &ctx,
                                BackendEvent::PlaybackTelemetry(Box::new(cur_tel)),
                            );
                        }
                    }
                    BackendCommand::StopPlayback => {
                        if let Some(ref engine) = state.engine {
                            engine.send(AudioCommand::Stop);
                        }
                        state.sync_media_playback(PlaybackStatus::Stopped, 0.0);
                        state.save_session_now();
                        emit(
                            &evt_tx,
                            &ctx,
                            BackendEvent::PlaybackTelemetry(Box::new(state.telemetry())),
                        );
                    }
                    BackendCommand::NextTrack => {
                        if let Some(next) = state.queue.next_track(false).cloned() {
                            state.play_track(next, &evt_tx, &ctx);
                        } else if let Some(ref engine) = state.engine {
                            engine.send(AudioCommand::Stop);
                            state.sync_media_playback(PlaybackStatus::Stopped, 0.0);
                            state.emit_telemetry_and_queue(&evt_tx, &ctx);
                        }
                    }
                    BackendCommand::PrevTrack => {
                        let tel = state.telemetry();
                        let pos = tel.position_secs;
                        if pos > 3.0 && tel.status != PlaybackStatus::Stopped {
                            if let Some(ref engine) = state.engine {
                                engine.send(AudioCommand::Seek(0.0));
                                state.sync_media_playback(tel.status, 0.0);
                                emit(
                                    &evt_tx,
                                    &ctx,
                                    BackendEvent::PlaybackTelemetry(Box::new(state.telemetry())),
                                );
                            }
                        } else if let Some(prev) = state.queue.prev_track(pos).cloned() {
                            state.play_track(prev, &evt_tx, &ctx);
                        }
                    }
                    BackendCommand::Seek(secs) => {
                        let tel = state.telemetry();
                        if let Some(ref engine) = state.engine {
                            engine.send(AudioCommand::Seek(secs));
                            state.sync_media_playback(tel.status, secs.max(0.0));
                            emit(
                                &evt_tx,
                                &ctx,
                                BackendEvent::PlaybackTelemetry(Box::new(state.telemetry())),
                            );
                        }
                    }
                    BackendCommand::SetVolume(vol) => {
                        let clamped = vol.clamp(0.0, 1.0);
                        state.config.volume = clamped;
                        state.volume_dirty_since = Some(Instant::now());
                        if let Some(ref engine) = state.engine {
                            engine.send(AudioCommand::SetVolume(clamped));
                        }
                        emit(
                            &evt_tx,
                            &ctx,
                            BackendEvent::PlaybackTelemetry(Box::new(state.telemetry())),
                        );
                    }
                    BackendCommand::ToggleMute => {
                        let next_muted = !state.telemetry().muted;
                        if let Some(ref engine) = state.engine {
                            engine.send(AudioCommand::SetMuted(next_muted));
                        }
                        emit(
                            &evt_tx,
                            &ctx,
                            BackendEvent::PlaybackTelemetry(Box::new(state.telemetry())),
                        );
                    }
                    BackendCommand::CycleRepeat => {
                        state.queue.cycle_repeat();
                        state.save_session_now();
                        emit(
                            &evt_tx,
                            &ctx,
                            BackendEvent::QueueUpdated(state.queue.snapshot()),
                        );
                    }
                    BackendCommand::ToggleShuffle => {
                        state.queue.toggle_shuffle();
                        state.save_session_now();
                        emit(
                            &evt_tx,
                            &ctx,
                            BackendEvent::QueueUpdated(state.queue.snapshot()),
                        );
                    }
                    BackendCommand::RemoveQueueItem(idx) => {
                        let was_current = state.queue.current_index() == Some(idx);
                        let was_playing = state.is_playing_or_buffering();
                        state.queue.remove(idx);
                        if was_current {
                            if state.queue.is_empty() {
                                if let Some(ref engine) = state.engine {
                                    engine.send(AudioCommand::Stop);
                                }
                                state.sync_media_playback(PlaybackStatus::Stopped, 0.0);
                            } else if was_playing
                                && let Some(next) = state.queue.current().cloned()
                            {
                                state.play_track(next, &evt_tx, &ctx);
                                continue;
                            }
                        }
                        state.save_session_now();
                        state.emit_telemetry_and_queue(&evt_tx, &ctx);
                    }
                    BackendCommand::ClearQueue => {
                        state.queue.clear();
                        if let Some(ref engine) = state.engine {
                            engine.send(AudioCommand::Stop);
                        }
                        state.sync_media_playback(PlaybackStatus::Stopped, 0.0);
                        state.save_session_now();
                        state.emit_telemetry_and_queue(&evt_tx, &ctx);
                    }
                    BackendCommand::SetSleepTimer(mode) => {
                        state.set_sleep_timer(mode, &evt_tx, &ctx);
                    }
                    BackendCommand::Shutdown(ack) => {
                        for (_, tx) in state.download_cancels.drain() {
                            let _ = tx.send(true);
                        }
                        state.save_session_sync();
                        flush_pending_volume(&mut state).await;
                        shutdown_system_integrations(&mut state);
                        shutdown_engine(&mut state);
                        cleanup_pid_staging_caches().await;
                        moemusic_core::log_info!(LogCategory::System, "BACKEND", "shutting down backend");
                        let _ = ack.send(());
                        break;
                    }
                }
            }
            Some(action) = media_rx.recv() => {
                handle_gui_media_action(&mut state, action, &evt_tx, &ctx);
            }
            Some(incoming) = ipc_rx.recv() => {
                let response = handle_gui_ipc_request(&mut state, incoming.request, &evt_tx, &ctx).await;
                let _ = incoming.reply.send(response);
            }
            _ = sleep_tick.tick(), if sleep_countdown_active => {
                state.tick_sleep_timer(&evt_tx, &ctx);
            }
            _ = telemetry_tick.tick(), if active_audio => {
                poll_audio_events(&mut state, &evt_tx, &ctx);

                let tel = state.telemetry();
                let status_changed = tel.status != state.last_emitted_status;
                if status_changed {
                    state.last_emitted_status = tel.status;
                    state.pending_audio_transition_until = None;
                }

                if state.is_playing_or_buffering() {
                    let cf = f64::from(state.config.crossfade_secs);
                    if cf > 0.05
                        && state.sleep_mode != SleepTimerMode::EndOfTrack
                        && tel.status == PlaybackStatus::Playing
                        && tel.duration_secs > cf + 1.5
                        && (tel.duration_secs - tel.position_secs) <= cf
                        && let Some(ref cur) = tel.current_track
                        && state.crossfaded_track_id.as_deref() != Some(cur.id.as_str())
                    {
                        state.crossfaded_track_id = Some(cur.id.to_string());
                        if let Some(next) = state.queue.next_track(true).cloned() {
                            state.play_track(next, &evt_tx, &ctx);
                        }
                    }
                    if state.last_session_save.elapsed() >= Duration::from_secs(15) {
                        state.save_session_now();
                    }
                }

                if status_changed {
                    emit(
                        &evt_tx,
                        &ctx,
                        BackendEvent::PlaybackTelemetry(Box::new(tel)),
                    );
                } else if state.is_playing_or_buffering() {
                    emit_quiet(
                        &evt_tx,
                        BackendEvent::PlaybackTelemetry(Box::new(tel)),
                    );
                }

                if let Some(since) = state.volume_dirty_since
                    && since.elapsed() >= VOLUME_SAVE_DEBOUNCE
                {
                    flush_pending_volume(&mut state).await;
                }
            }
        }
    }
}

async fn push_and_emit_job(
    jobs: &DownloadJobsMap,
    job: DownloadJobSnapshot,
    evt_tx: &std_mpsc::Sender<BackendEvent>,
    ctx: &egui::Context,
) {
    let mut guard = jobs.lock().await;
    guard.push(job);
    let snap = guard.clone();
    drop(guard);
    emit(evt_tx, ctx, BackendEvent::DownloadsUpdated(snap));
}

async fn update_job_status(
    jobs: &DownloadJobsMap,
    job_id: u64,
    status: DownloadJobStatus,
    evt_tx: &std_mpsc::Sender<BackendEvent>,
    ctx: &egui::Context,
) {
    let mut guard = jobs.lock().await;
    if let Some(j) = guard.iter_mut().find(|j| j.id == job_id) {
        j.status = status;
    }
    let snap = guard.clone();
    drop(guard);
    emit(evt_tx, ctx, BackendEvent::DownloadsUpdated(snap));
}

async fn update_job_progress(
    jobs: &DownloadJobsMap,
    job_id: u64,
    progress: DownloadProgress,
    evt_tx: &std_mpsc::Sender<BackendEvent>,
    ctx: &egui::Context,
) {
    let mut guard = jobs.lock().await;
    if let Some(j) = guard.iter_mut().find(|j| j.id == job_id) {
        j.progress = progress;
    }
    let snap = guard.clone();
    drop(guard);
    emit(evt_tx, ctx, BackendEvent::DownloadsUpdated(snap));
}

#[allow(clippy::too_many_arguments)]
fn spawn_item_download(
    job_id: u64,
    item: SearchResultItem,
    http: HttpClient,
    config: AppConfig,
    jobs: DownloadJobsMap,
    cancel_rx: watch::Receiver<bool>,
    evt_tx: std_mpsc::Sender<BackendEvent>,
    ctx: egui::Context,
) {
    tokio::spawn(async move {
        let staging_dir = moemusic_core::sources::torrent::staging_root_dir()
            .join(format!("pid-{}-job-{job_id}", std::process::id()));

        let (prog_tx, mut prog_rx) = mpsc::unbounded_channel::<DownloadProgress>();
        let jobs_for_prog = jobs.clone();
        let tx_for_prog = evt_tx.clone();
        let ctx_for_prog = ctx.clone();
        let prog_task = tokio::spawn(async move {
            while let Some(p) = prog_rx.recv().await {
                update_job_progress(&jobs_for_prog, job_id, p, &tx_for_prog, &ctx_for_prog).await;
            }
        });

        let dl_res = if is_direct_audio_url(&item.uri) {
            download_direct_audio(
                &http,
                &item.uri,
                &staging_dir,
                Some(prog_tx),
                Some(cancel_rx),
            )
            .await
            .map(|file| (vec![file], None))
        } else {
            let Some(bin) = detect_ytdlp(&config.ytdlp_path) else {
                drop(prog_tx);
                let _ = prog_task.await;
                moemusic_core::log_error!(
                    LogCategory::Download,
                    "YT-DLP",
                    "cannot download '{}': yt-dlp not found",
                    item.uri
                );
                update_job_status(
                    &jobs,
                    job_id,
                    DownloadJobStatus::Failed("yt-dlp not found".to_owned()),
                    &evt_tx,
                    &ctx,
                )
                .await;
                return;
            };
            let proxy = (!config.proxy_url.trim().is_empty()).then_some(config.proxy_url.as_str());
            download_online_audio(
                &bin,
                &item.uri,
                &staging_dir,
                &config.preferred_download_format,
                proxy,
                YtDlpCookies::from_config(&config),
                Some(prog_tx),
                Some(cancel_rx),
            )
            .await
            .map(|(files, hint)| (files, Some(hint)))
        };

        let _ = prog_task.await;

        match dl_res {
            Ok((files, hint)) => {
                update_job_status(
                    &jobs,
                    job_id,
                    DownloadJobStatus::PostProcessing,
                    &evt_tx,
                    &ctx,
                )
                .await;
                let opts = PostDownloadOptions {
                    library_dir: config.library_dir.clone(),
                    feat_policy: config.feat_policy,
                    clean_tags: config.auto_clean_tags,
                    auto_fetch_lyrics: config.auto_fetch_lyrics,
                    metadata_hint: hint,
                };
                match finalize_downloaded_files(&staging_dir, &files, &http, &opts).await {
                    Ok(imported) => {
                        let mut guard = jobs.lock().await;
                        if let Some(j) = guard.iter_mut().find(|j| j.id == job_id) {
                            j.status = DownloadJobStatus::Completed;
                            j.progress.percent = 100.0;
                            j.imported_paths = imported;
                        }
                        let snap = guard.clone();
                        drop(guard);
                        emit(&evt_tx, &ctx, BackendEvent::DownloadsUpdated(snap));
                        spawn_library_scan(config.library_dir.clone(), evt_tx.clone(), ctx.clone());
                    }
                    Err(err) => {
                        moemusic_core::log_error!(
                            LogCategory::Download,
                            "POST",
                            "post-processing failed for '{}': {err}",
                            item.title
                        );
                        update_job_status(
                            &jobs,
                            job_id,
                            DownloadJobStatus::Failed(err.to_string()),
                            &evt_tx,
                            &ctx,
                        )
                        .await;
                    }
                }
            }
            Err(err) => {
                let _ = tokio::fs::remove_dir_all(&staging_dir).await;
                let st = if err.to_string().contains("cancelled") {
                    DownloadJobStatus::Cancelled
                } else {
                    moemusic_core::log_error!(
                        LogCategory::Download,
                        "DL",
                        "download failed for '{}' ({}): {err}",
                        item.title,
                        item.uri
                    );
                    DownloadJobStatus::Failed(err.to_string())
                };
                update_job_status(&jobs, job_id, st, &evt_tx, &ctx).await;
            }
        }
    });
}

#[allow(clippy::too_many_arguments)]
fn spawn_torrent_download(
    job_id: u64,
    uri: String,
    file_ids: Vec<usize>,
    cached_torrent_bytes: Option<Vec<u8>>,
    http: HttpClient,
    config: AppConfig,
    jobs: DownloadJobsMap,
    cancel_rx: watch::Receiver<bool>,
    evt_tx: std_mpsc::Sender<BackendEvent>,
    ctx: egui::Context,
) {
    tokio::spawn(async move {
        let staging_dir = moemusic_core::sources::torrent::staging_root_dir()
            .join(format!("pid-{}-torjob-{job_id}", std::process::id()));

        let tor = match OpenedMusicTorrent::open_in_dir_with_bytes(
            &uri,
            cached_torrent_bytes,
            &staging_dir,
            config.disable_upload,
        )
        .await
        {
            Ok(t) => t,
            Err(err) => {
                moemusic_core::log_error!(
                    LogCategory::Torrent,
                    "TORRENT",
                    "failed to open torrent for download: {err}"
                );
                update_job_status(
                    &jobs,
                    job_id,
                    DownloadJobStatus::Failed(err.to_string()),
                    &evt_tx,
                    &ctx,
                )
                .await;
                return;
            }
        };

        let (prog_tx, mut prog_rx) = mpsc::unbounded_channel::<DownloadProgress>();
        let jobs_for_prog = jobs.clone();
        let tx_for_prog = evt_tx.clone();
        let ctx_for_prog = ctx.clone();
        let prog_task = tokio::spawn(async move {
            while let Some(p) = prog_rx.recv().await {
                update_job_progress(&jobs_for_prog, job_id, p, &tx_for_prog, &ctx_for_prog).await;
            }
        });

        let effective_ids: Vec<usize> = if file_ids.is_empty() {
            tor.audio_files.iter().map(|f| f.file_id).collect()
        } else {
            file_ids
        };

        let dl_res = tor
            .download_files(&effective_ids, Some(prog_tx), Some(cancel_rx))
            .await;
        tor.shutdown(false).await;
        let _ = prog_task.await;

        match dl_res {
            Ok(files) => {
                update_job_status(
                    &jobs,
                    job_id,
                    DownloadJobStatus::PostProcessing,
                    &evt_tx,
                    &ctx,
                )
                .await;
                let opts = PostDownloadOptions {
                    library_dir: config.library_dir.clone(),
                    feat_policy: config.feat_policy,
                    clean_tags: config.auto_clean_tags,
                    auto_fetch_lyrics: config.auto_fetch_lyrics,
                    metadata_hint: None,
                };
                match finalize_downloaded_files(&staging_dir, &files, &http, &opts).await {
                    Ok(imported) => {
                        let mut guard = jobs.lock().await;
                        if let Some(j) = guard.iter_mut().find(|j| j.id == job_id) {
                            j.status = DownloadJobStatus::Completed;
                            j.progress.percent = 100.0;
                            j.imported_paths = imported;
                        }
                        let snap = guard.clone();
                        drop(guard);
                        emit(&evt_tx, &ctx, BackendEvent::DownloadsUpdated(snap));
                        spawn_library_scan(config.library_dir.clone(), evt_tx.clone(), ctx.clone());
                    }
                    Err(err) => {
                        moemusic_core::log_error!(
                            LogCategory::Torrent,
                            "POST",
                            "torrent post-processing failed for '{uri}': {err}"
                        );
                        update_job_status(
                            &jobs,
                            job_id,
                            DownloadJobStatus::Failed(err.to_string()),
                            &evt_tx,
                            &ctx,
                        )
                        .await;
                    }
                }
            }
            Err(err) => {
                let _ = tokio::fs::remove_dir_all(&staging_dir).await;
                let st = if err.to_string().contains("cancelled") {
                    DownloadJobStatus::Cancelled
                } else {
                    moemusic_core::log_error!(
                        LogCategory::Torrent,
                        "TORRENT",
                        "torrent download failed for '{uri}': {err}"
                    );
                    DownloadJobStatus::Failed(err.to_string())
                };
                update_job_status(&jobs, job_id, st, &evt_tx, &ctx).await;
            }
        }
    });
}

fn spawn_lyrics_lookup(
    client: HttpClient,
    track: TrackMeta,
    allow_network: bool,
    bypass_cache: bool,
    evt_tx: std_mpsc::Sender<BackendEvent>,
    ctx: egui::Context,
) {
    let request_id = NEXT_LYRICS_REQ_ID.fetch_add(1, Ordering::Relaxed);
    tokio::spawn(async move {
        let started = Instant::now();
        moemusic_core::log_info!(
            LogCategory::Lyrics,
            "FETCH",
            "req#{request_id} start '{} - {}' (net={allow_network}, bypass_cache={bypass_cache})",
            track.artist,
            track.title
        );
        let resolver = LyricsResolver::new(client);
        let result = resolver
            .resolve_for_track_with_options(&track, allow_network, bypass_cache)
            .await;
        moemusic_core::log_info!(
            LogCategory::Lyrics,
            "FETCH",
            "req#{request_id} done -> {} ({} synced, {}ms)",
            result.source.badge(),
            result.data.synced.len(),
            started.elapsed().as_millis()
        );
        emit(
            &evt_tx,
            &ctx,
            BackendEvent::LyricsLoaded {
                request_id,
                track_path: track.path_or_uri,
                result: Box::new(result),
            },
        );
    });
}

fn spawn_now_playing_cover_load(
    track: TrackMeta,
    evt_tx: std_mpsc::Sender<BackendEvent>,
    ctx: egui::Context,
) {
    let track_key = track.path_or_uri.clone();
    let path = PathBuf::from(&track.path_or_uri);
    tokio::spawn(async move {
        let payload = tokio::task::spawn_blocking(move || {
            let bytes = extract_cover_bytes(&path)?;
            let rgba = decode_cover_rgba_resized(&bytes, 512).ok();
            let braille = cover_bytes_to_braille(&bytes, 36).ok();
            let ascii = cover_bytes_to_ascii(&bytes, 36).ok();
            Some((rgba, braille, ascii))
        })
        .await
        .ok()
        .flatten();

        let (rgba, braille, ascii) = payload.unwrap_or((None, None, None));
        emit(
            &evt_tx,
            &ctx,
            BackendEvent::NowPlayingCoverReady {
                track_key,
                rgba,
                braille,
                ascii,
            },
        );
    });
}

fn spawn_cover_art_conversion(
    track: TrackMeta,
    mode: CoverArtBgMode,
    cache: CoverArtCache,
    evt_tx: std_mpsc::Sender<BackendEvent>,
    ctx: egui::Context,
) {
    let track_key = format!("{}::{:?}", track.path_or_uri, mode);
    let path = PathBuf::from(&track.path_or_uri);
    tokio::spawn(async move {
        let extracted = tokio::task::spawn_blocking(move || extract_cover_bytes(&path))
            .await
            .ok()
            .flatten();

        let Some(bytes) = extracted else {
            emit(
                &evt_tx,
                &ctx,
                BackendEvent::CoverBgArtReady {
                    track_key,
                    art_text: None,
                },
            );
            return;
        };

        let cache_key = (hash_bytes_fnv1a(&bytes), cover_mode_tag(mode));
        if let Some(hit) = cache.lock().await.get(&cache_key).cloned() {
            emit(
                &evt_tx,
                &ctx,
                BackendEvent::CoverBgArtReady {
                    track_key,
                    art_text: Some(hit),
                },
            );
            return;
        }

        let converted = tokio::task::spawn_blocking(move || match mode {
            CoverArtBgMode::CoverBraille => cover_bytes_to_braille(&bytes, COVER_ART_WIDTH_CHARS),
            CoverArtBgMode::CoverAscii => cover_bytes_to_ascii(&bytes, COVER_ART_WIDTH_CHARS),
            _ => Ok(String::new()),
        })
        .await;

        match converted {
            Ok(Ok(art)) if !art.is_empty() => {
                cache.lock().await.insert(cache_key, art.clone());
                emit(
                    &evt_tx,
                    &ctx,
                    BackendEvent::CoverBgArtReady {
                        track_key,
                        art_text: Some(art),
                    },
                );
            }
            Ok(Err(err)) => {
                moemusic_core::log_warn!(
                    LogCategory::Media,
                    "COVER",
                    "cover conversion failed: {err}"
                );
                emit(
                    &evt_tx,
                    &ctx,
                    BackendEvent::CoverBgArtReady {
                        track_key,
                        art_text: None,
                    },
                );
            }
            _ => {
                emit(
                    &evt_tx,
                    &ctx,
                    BackendEvent::CoverBgArtReady {
                        track_key,
                        art_text: None,
                    },
                );
            }
        }
    });
}

fn spawn_library_scan(
    library_dir: PathBuf,
    evt_tx: std_mpsc::Sender<BackendEvent>,
    ctx: egui::Context,
) {
    tokio::spawn(async move {
        let res = tokio::task::spawn_blocking(move || {
            let mut index = LibraryIndex::load_default().unwrap_or_default();
            let report = index.scan_library(&library_dir)?;
            let _ = index.save_default();
            Ok::<(LibrarySnapshot, LibraryScanReport), moemusic_core::CoreError>((
                index.snapshot(),
                report,
            ))
        })
        .await;

        match res {
            Ok(Ok((snapshot, report))) => {
                emit(
                    &evt_tx,
                    &ctx,
                    BackendEvent::LibraryLoaded(Box::new(snapshot)),
                );
                emit(&evt_tx, &ctx, BackendEvent::LibraryScanCompleted(report));
            }
            Ok(Err(err)) => {
                emit(
                    &evt_tx,
                    &ctx,
                    BackendEvent::Notice {
                        message: err.to_string(),
                        is_error: true,
                    },
                );
            }
            Err(err) => {
                emit(
                    &evt_tx,
                    &ctx,
                    BackendEvent::Notice {
                        message: format!("library scan task failed: {err}"),
                        is_error: true,
                    },
                );
            }
        }
    });
}

fn poll_audio_events(
    state: &mut BackendState,
    evt_tx: &std_mpsc::Sender<BackendEvent>,
    ctx: &egui::Context,
) {
    let mut events = Vec::new();
    if let Some(ref rx) = state.audio_evt_rx {
        while let Ok(evt) = rx.try_recv() {
            events.push(evt);
        }
    }

    for evt in events {
        match evt {
            AudioEvent::TrackFinished(_) => {
                if state.sleep_mode == SleepTimerMode::EndOfTrack {
                    state.sleep_mode = SleepTimerMode::Off;
                    state.sleep_deadline = None;
                    if let Some(ref engine) = state.engine {
                        engine.send(AudioCommand::SetSleepFadeGain(1.0));
                    }
                    state.sync_media_playback(PlaybackStatus::Stopped, 0.0);
                    state.save_session_now();
                    moemusic_core::log_info!(
                        LogCategory::Audio,
                        "SLEEP",
                        "end-of-track sleep timer finished — playback stopped"
                    );
                    emit(
                        evt_tx,
                        ctx,
                        BackendEvent::SleepTimerUpdated(state.sleep_snapshot()),
                    );
                    emit(
                        evt_tx,
                        ctx,
                        BackendEvent::Notice {
                            message: state.config.texts().msg_sleep_finished.to_owned(),
                            is_error: false,
                        },
                    );
                    state.emit_telemetry_and_queue(evt_tx, ctx);
                } else if let Some(next) = state.queue.next_track(true).cloned() {
                    state.play_track(next, evt_tx, ctx);
                } else {
                    state.sync_media_playback(PlaybackStatus::Stopped, 0.0);
                    state.save_session_now();
                    state.emit_telemetry_and_queue(evt_tx, ctx);
                }
            }
            AudioEvent::StateChanged => {
                emit(
                    evt_tx,
                    ctx,
                    BackendEvent::PlaybackTelemetry(Box::new(state.telemetry())),
                );
            }
            AudioEvent::Error(err) => {
                emit(
                    evt_tx,
                    ctx,
                    BackendEvent::Notice {
                        message: err,
                        is_error: true,
                    },
                );
                state.emit_telemetry_and_queue(evt_tx, ctx);
            }
        }
    }
}

async fn probe_paths_blocking(inputs: Vec<PathBuf>) -> Vec<TrackMeta> {
    tokio::task::spawn_blocking(move || {
        let paths = collect_audio_paths(&inputs);
        let mut tracks = Vec::with_capacity(paths.len());
        for path in paths {
            match probe_audio_file(&path) {
                Ok(meta) => tracks.push(meta),
                Err(err) => {
                    moemusic_core::log_warn!(
                        LogCategory::Audio,
                        "PROBE",
                        "skipping {}: {err}",
                        path.display()
                    );
                }
            }
        }
        tracks
    })
    .await
    .unwrap_or_default()
}

async fn flush_pending_volume(state: &mut BackendState) {
    if state.volume_dirty_since.take().is_some()
        && let Err(err) = state.config.save().await
    {
        moemusic_core::log_warn!(
            LogCategory::System,
            "BACKEND",
            "failed to persist volume change: {err}"
        );
    }
}

fn shutdown_system_integrations(state: &mut BackendState) {
    if let Some(mut mc) = state.media_controls.take() {
        mc.clear_and_cleanup();
    }
    if let Some(rpc) = state.discord_rpc.take()
        && let Ok(mut g) = rpc.lock()
    {
        g.disconnect();
    }
    if let Some(srv) = state.ipc_server.take() {
        srv.shutdown();
    }
}

fn handle_gui_media_action(
    state: &mut BackendState,
    action: MediaAction,
    evt_tx: &std_mpsc::Sender<BackendEvent>,
    ctx: &egui::Context,
) {
    match action {
        MediaAction::Play => {
            let tel = state.telemetry();
            if tel.status == PlaybackStatus::Stopped {
                if let Some(track) = state.queue.current().cloned() {
                    state.play_track(track, evt_tx, ctx);
                }
            } else if let Some(ref engine) = state.engine {
                engine.send(AudioCommand::Play);
                state.mark_audio_transition();
                state.sync_media_playback(PlaybackStatus::Playing, tel.position_secs);
                let cur_tel = state.telemetry();
                state.last_emitted_status = cur_tel.status;
                emit(
                    evt_tx,
                    ctx,
                    BackendEvent::PlaybackTelemetry(Box::new(cur_tel)),
                );
            }
        }
        MediaAction::Pause => {
            let tel = state.telemetry();
            if let Some(ref engine) = state.engine {
                engine.send(AudioCommand::Pause);
                state.mark_audio_transition();
                state.sync_media_playback(PlaybackStatus::Paused, tel.position_secs);
                let cur_tel = state.telemetry();
                state.last_emitted_status = cur_tel.status;
                emit(
                    evt_tx,
                    ctx,
                    BackendEvent::PlaybackTelemetry(Box::new(cur_tel)),
                );
            }
        }
        MediaAction::Toggle => {
            let tel = state.telemetry();
            if tel.status == PlaybackStatus::Stopped {
                if let Some(track) = state.queue.current().cloned() {
                    state.play_track(track, evt_tx, ctx);
                }
            } else if let Some(ref engine) = state.engine {
                let next_status = if tel.status == PlaybackStatus::Playing {
                    PlaybackStatus::Paused
                } else {
                    PlaybackStatus::Playing
                };
                engine.send(AudioCommand::TogglePlayPause);
                state.mark_audio_transition();
                state.sync_media_playback(next_status, tel.position_secs);
                let cur_tel = state.telemetry();
                state.last_emitted_status = cur_tel.status;
                emit(
                    evt_tx,
                    ctx,
                    BackendEvent::PlaybackTelemetry(Box::new(cur_tel)),
                );
            }
        }
        MediaAction::Stop => {
            if let Some(ref engine) = state.engine {
                engine.send(AudioCommand::Stop);
            }
            state.sync_media_playback(PlaybackStatus::Stopped, 0.0);
            emit(
                evt_tx,
                ctx,
                BackendEvent::PlaybackTelemetry(Box::new(state.telemetry())),
            );
        }
        MediaAction::Next => {
            if let Some(next) = state.queue.next_track(false).cloned() {
                state.play_track(next, evt_tx, ctx);
            } else if let Some(ref engine) = state.engine {
                engine.send(AudioCommand::Stop);
                state.sync_media_playback(PlaybackStatus::Stopped, 0.0);
                state.emit_telemetry_and_queue(evt_tx, ctx);
            }
        }
        MediaAction::Previous => {
            let tel = state.telemetry();
            if tel.position_secs > 3.0 && tel.status != PlaybackStatus::Stopped {
                if let Some(ref engine) = state.engine {
                    engine.send(AudioCommand::Seek(0.0));
                    state.sync_media_playback(tel.status, 0.0);
                    emit(
                        evt_tx,
                        ctx,
                        BackendEvent::PlaybackTelemetry(Box::new(state.telemetry())),
                    );
                }
            } else if let Some(prev) = state.queue.prev_track(tel.position_secs).cloned() {
                state.play_track(prev, evt_tx, ctx);
            }
        }
        MediaAction::SeekAbsolute(pos) => {
            let tel = state.telemetry();
            let target = pos.max(0.0);
            if let Some(ref engine) = state.engine {
                engine.send(AudioCommand::Seek(target));
                state.sync_media_playback(tel.status, target);
                emit(
                    evt_tx,
                    ctx,
                    BackendEvent::PlaybackTelemetry(Box::new(state.telemetry())),
                );
            }
        }
        MediaAction::SeekRelative(delta) => {
            let tel = state.telemetry();
            let target = (tel.position_secs + delta).max(0.0);
            if let Some(ref engine) = state.engine {
                engine.send(AudioCommand::Seek(target));
                state.sync_media_playback(tel.status, target);
                emit(
                    evt_tx,
                    ctx,
                    BackendEvent::PlaybackTelemetry(Box::new(state.telemetry())),
                );
            }
        }
        MediaAction::SetVolume(vol) => {
            let clamped = vol.clamp(0.0, 1.0);
            state.config.volume = clamped;
            state.volume_dirty_since = Some(Instant::now());
            if let Some(ref engine) = state.engine {
                engine.send(AudioCommand::SetVolume(clamped));
            }
            emit(
                evt_tx,
                ctx,
                BackendEvent::PlaybackTelemetry(Box::new(state.telemetry())),
            );
        }
    }
}

async fn handle_gui_ipc_request(
    state: &mut BackendState,
    request: IpcRequest,
    evt_tx: &std_mpsc::Sender<BackendEvent>,
    ctx: &egui::Context,
) -> IpcResponse {
    match request {
        IpcRequest::Ping => IpcResponse::Ok {
            message: "pong".to_owned(),
        },
        IpcRequest::Status => IpcResponse::Status(Box::new(state.status_snapshot())),
        IpcRequest::Play => {
            handle_gui_media_action(state, MediaAction::Play, evt_tx, ctx);
            IpcResponse::Ok {
                message: "playing".to_owned(),
            }
        }
        IpcRequest::Pause => {
            handle_gui_media_action(state, MediaAction::Pause, evt_tx, ctx);
            IpcResponse::Ok {
                message: "paused".to_owned(),
            }
        }
        IpcRequest::Toggle => {
            handle_gui_media_action(state, MediaAction::Toggle, evt_tx, ctx);
            IpcResponse::Ok {
                message: "toggled".to_owned(),
            }
        }
        IpcRequest::Stop => {
            handle_gui_media_action(state, MediaAction::Stop, evt_tx, ctx);
            IpcResponse::Ok {
                message: "stopped".to_owned(),
            }
        }
        IpcRequest::Next => {
            handle_gui_media_action(state, MediaAction::Next, evt_tx, ctx);
            IpcResponse::Ok {
                message: "next".to_owned(),
            }
        }
        IpcRequest::Prev => {
            handle_gui_media_action(state, MediaAction::Previous, evt_tx, ctx);
            IpcResponse::Ok {
                message: "previous".to_owned(),
            }
        }
        IpcRequest::SeekAbsolute { position_secs } => {
            let target = position_secs.max(0.0);
            handle_gui_media_action(state, MediaAction::SeekAbsolute(target), evt_tx, ctx);
            IpcResponse::Ok {
                message: format!("seeked to {}", format_duration(target)),
            }
        }
        IpcRequest::SeekRelative { delta_secs } => {
            let target = (state.telemetry().position_secs + delta_secs).max(0.0);
            handle_gui_media_action(state, MediaAction::SeekAbsolute(target), evt_tx, ctx);
            IpcResponse::Ok {
                message: format!("seeked to {}", format_duration(target)),
            }
        }
        IpcRequest::SetVolume { volume } => {
            let clamped = volume.clamp(0.0, 1.0);
            handle_gui_media_action(state, MediaAction::SetVolume(clamped), evt_tx, ctx);
            IpcResponse::Ok {
                message: format!("volume {}%", (clamped * 100.0).round() as u32),
            }
        }
        IpcRequest::ToggleMute => {
            let next_muted = !state.telemetry().muted;
            if let Some(ref engine) = state.engine {
                engine.send(AudioCommand::SetMuted(next_muted));
            }
            emit(
                evt_tx,
                ctx,
                BackendEvent::PlaybackTelemetry(Box::new(state.telemetry())),
            );
            IpcResponse::Ok {
                message: if next_muted {
                    "muted".to_owned()
                } else {
                    "unmuted".to_owned()
                },
            }
        }
        IpcRequest::CycleRepeat => {
            state.queue.cycle_repeat();
            let snap = state.queue.snapshot();
            let mode = snap.repeat;
            emit(evt_tx, ctx, BackendEvent::QueueUpdated(snap));
            IpcResponse::Ok {
                message: format!("repeat: {mode:?}"),
            }
        }
        IpcRequest::ToggleShuffle => {
            state.queue.toggle_shuffle();
            let snap = state.queue.snapshot();
            let shuffle = snap.shuffle;
            emit(evt_tx, ctx, BackendEvent::QueueUpdated(snap));
            IpcResponse::Ok {
                message: format!("shuffle: {}", if shuffle { "on" } else { "off" }),
            }
        }
        IpcRequest::PlayPaths { paths, enqueue } => {
            let tracks = probe_paths_blocking(paths).await;
            if tracks.is_empty() {
                return IpcResponse::Error("no supported audio files found".to_owned());
            }
            let count = tracks.len();
            if enqueue {
                let was_stopped = state.telemetry().status == PlaybackStatus::Stopped;
                let was_empty = state.queue.is_empty();
                state.queue.enqueue(tracks);
                if (was_stopped || was_empty)
                    && let Some(current) = state.queue.current().cloned()
                {
                    state.play_track(current, evt_tx, ctx);
                } else {
                    state.emit_telemetry_and_queue(evt_tx, ctx);
                }
                IpcResponse::Ok {
                    message: format!("enqueued {count} track(s)"),
                }
            } else {
                state.queue.set_tracks(tracks);
                if let Some(first) = state.queue.current().cloned() {
                    state.play_track(first, evt_tx, ctx);
                }
                IpcResponse::Ok {
                    message: format!("playing {count} track(s)"),
                }
            }
        }
        IpcRequest::GetQueue => {
            let snap = state.queue.snapshot();
            IpcResponse::Queue {
                current_index: snap.current_index,
                items: snap.items,
            }
        }
    }
}

fn shutdown_engine(state: &mut BackendState) {
    if let Some(engine) = state.engine.take() {
        engine.send(AudioCommand::Shutdown);
        drop(engine);
    }
    state.audio_evt_rx = None;
}
