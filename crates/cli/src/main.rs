use std::io::{self, Write};
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand, ValueEnum};
use moemusic_core::{
    AppConfig, AppLanguage, AudioCommand, AudioEngine, AudioEvent, DownloadProgress, FeatPolicy,
    IpcClient, IpcIncoming, IpcRequest, IpcResponse, IpcServer, LibraryIndex, LogCategory,
    LyricsResolver, MediaAction, MusicSearchClient, OpenedMusicTorrent, OrganizeMode,
    OsMediaControls, PlaybackQueue, PlaybackStatus, PlayerStatusSnapshot, PostDownloadOptions,
    RepeatMode, SearchSourceFilter, SeekSpec, TrackMeta, build_http_client, clean_track_tags,
    cleanup_pid_staging_caches, collect_audio_paths, detect_ytdlp, download_direct_audio,
    download_online_audio, finalize_downloaded_files, format_bytes, format_duration, format_lrc,
    install_panic_hook, is_direct_audio_url, is_magnet_uri, is_torrent_url_or_file, is_web_url,
    organize_directory, parse_seek_spec, probe_audio_file, read_track_metadata, save_sidecar_lrc,
};

#[derive(Debug, Clone, Copy, ValueEnum)]
enum CliLang {
    En,
    Ru,
}

impl From<CliLang> for AppLanguage {
    fn from(value: CliLang) -> Self {
        match value {
            CliLang::En => Self::En,
            CliLang::Ru => Self::Ru,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum SearchSourceArg {
    All,
    Torrent,
    Online,
    Local,
}

impl From<SearchSourceArg> for SearchSourceFilter {
    fn from(value: SearchSourceArg) -> Self {
        match value {
            SearchSourceArg::All => Self::All,
            SearchSourceArg::Torrent => Self::Torrent,
            SearchSourceArg::Online => Self::Online,
            SearchSourceArg::Local => Self::Local,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum DownloadFormatArg {
    Best,
    M4a,
    Mp3,
    Flac,
}

impl DownloadFormatArg {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Best => "best",
            Self::M4a => "m4a",
            Self::Mp3 => "mp3",
            Self::Flac => "flac",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum FeatPolicyArg {
    Primary,
    Separate,
}

impl From<FeatPolicyArg> for FeatPolicy {
    fn from(value: FeatPolicyArg) -> Self {
        match value {
            FeatPolicyArg::Primary => Self::PrimaryArtist,
            FeatPolicyArg::Separate => Self::SeparateFeat,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum RepeatModeArg {
    Off,
    All,
    One,
}

impl From<RepeatModeArg> for RepeatMode {
    fn from(value: RepeatModeArg) -> Self {
        match value {
            RepeatModeArg::Off => Self::Off,
            RepeatModeArg::All => Self::All,
            RepeatModeArg::One => Self::One,
        }
    }
}

#[derive(Debug, Parser)]
#[command(
    name = "moemusic",
    version,
    about = "Minimalist cross-platform music player and downloader"
)]
struct Cli {
    /// Custom path to config.toml
    #[arg(long, global = true, value_name = "PATH")]
    config: Option<PathBuf>,

    /// Override interface language
    #[arg(long, global = true, value_enum)]
    lang: Option<CliLang>,

    /// Enable verbose diagnostic logging to stderr
    #[arg(short, long, global = true)]
    verbose: bool,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Play one or more local audio files or directories (or send to a running instance with --remote)
    Play {
        /// Audio files or directories to play
        #[arg(required = true, value_name = "TARGETS")]
        targets: Vec<PathBuf>,

        /// Send targets to a running moeMusic instance over local IPC instead of playing locally
        #[arg(long)]
        remote: bool,

        /// Enqueue targets instead of replacing the active queue (used with --remote)
        #[arg(long)]
        enqueue: bool,

        /// Shuffle playback order
        #[arg(long)]
        shuffle: bool,

        /// Repeat mode (off, all, one)
        #[arg(long, value_enum, default_value_t = RepeatModeArg::Off)]
        repeat: RepeatModeArg,

        /// Playback volume (0-100)
        #[arg(long, value_parser = clap::value_parser!(u8).range(0..=100))]
        volume: Option<u8>,
    },

    /// Manage the local music library
    Library {
        #[command(subcommand)]
        action: LibraryAction,
    },

    /// Search tracks across local, torrent (Nyaa Audio), and online (yt-dlp) sources
    Search {
        /// Search query
        query: String,

        /// Filter search sources
        #[arg(long, value_enum, default_value_t = SearchSourceArg::All)]
        source: SearchSourceArg,

        /// Maximum results per source
        #[arg(long, default_value_t = 15)]
        limit: usize,

        /// Output search report as pretty-printed JSON
        #[arg(long)]
        json: bool,
    },

    /// Download a track, album, torrent, direct URL, or search query into the library
    Download {
        /// Magnet URI, .torrent file/URL, direct audio URL, web URL, or search query
        target: String,

        /// Override feat. folder placement policy for this download
        #[arg(long, value_enum)]
        feat_policy: Option<FeatPolicyArg>,

        /// Preferred audio format for online (yt-dlp) downloads
        #[arg(long, value_enum)]
        format: Option<DownloadFormatArg>,

        /// Download only a single 1-based track index when target is a torrent
        #[arg(long)]
        track: Option<usize>,

        /// Skip automatic tag cleaning after download
        #[arg(long)]
        no_clean_tags: bool,

        /// Skip automatic lyrics lookup after download
        #[arg(long)]
        no_lyrics: bool,
    },

    /// Fetch or inspect synchronized lyrics (sidecar .lrc, embedded, or LRCLIB)
    Lyrics {
        /// Audio file path or track title query
        target: String,

        /// Artist name when searching by query
        #[arg(long)]
        artist: Option<String>,

        /// Allow online LRCLIB lookup even if auto_fetch_lyrics is disabled
        #[arg(long)]
        fetch: bool,

        /// Save fetched lyrics as a sidecar .lrc next to the local audio file
        #[arg(long)]
        save: bool,

        /// Strip timestamps and print plain lyrics text
        #[arg(long)]
        plain: bool,
    },

    /// Inspect or modify moeMusic configuration
    Config {
        #[command(subcommand)]
        action: ConfigAction,
    },

    /// Show active player status over local IPC
    Status {
        /// Output status as pretty-printed JSON
        #[arg(long)]
        json: bool,
    },

    /// Toggle play/pause on the active moeMusic instance
    Toggle,

    /// Pause playback on the active moeMusic instance
    Pause,

    /// Resume playback on the active moeMusic instance
    Resume,

    /// Stop playback on the active moeMusic instance
    Stop,

    /// Skip to the next track on the active moeMusic instance
    Next,

    /// Go to the previous track (or restart current track) on the active moeMusic instance
    Prev,

    /// Seek to an absolute (90, 1:30) or relative (+10, -5) position on the active instance
    Seek {
        /// Target time specification (e.g. 90, 1:30, +10, -5)
        #[arg(allow_hyphen_values = true)]
        spec: String,
    },

    /// Set volume (0-100), adjust relatively (+5 / -5), or toggle mute (`mute`)
    Volume {
        /// Volume value (0-100, +N, -N, or `mute`)
        #[arg(allow_hyphen_values = true)]
        value: String,
    },

    /// Show the active player's playback queue over local IPC
    Queue {
        /// Output queue as pretty-printed JSON
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Subcommand)]
enum LibraryAction {
    /// Scan library directory for audio tracks and update index
    Scan,
    /// List indexed tracks in the library
    List {
        /// Filter by artist name
        #[arg(long)]
        artist: Option<String>,
        /// Filter by album name
        #[arg(long)]
        album: Option<String>,
        /// Substring search query across artist, album, and title
        #[arg(long)]
        query: Option<String>,
        /// Output tracks as pretty-printed JSON
        #[arg(long)]
        json: bool,
    },
    /// Organize tracks into Artist/Album/Track folders using feat_policy
    Organize {
        /// Optional input directory to import from (defaults to library_dir in-place)
        #[arg(long, value_name = "PATH")]
        input: Option<PathBuf>,
        /// Override feat. folder placement policy
        #[arg(long, value_enum)]
        feat_policy: Option<FeatPolicyArg>,
        /// Strip clutter/promo tags while preserving lyrics and cover art
        #[arg(long)]
        clean_tags: bool,
        /// Copy files instead of moving them
        #[arg(long)]
        copy: bool,
        /// Preview planned moves without modifying files
        #[arg(long)]
        dry_run: bool,
    },
    /// Clean clutter/promo tags from an audio file or directory
    CleanTags {
        /// Audio file or directory to clean
        target: PathBuf,
        /// Preview tag cleanups without writing files
        #[arg(long)]
        dry_run: bool,
    },
}

#[derive(Debug, Subcommand)]
enum ConfigAction {
    /// Print current configuration as TOML
    Show,
    /// Print resolved path to config.toml
    Path,
    /// Set library directory path and save
    SetLibraryDir {
        /// New library directory path
        path: PathBuf,
    },
    /// Set feat. folder policy and save
    SetFeatPolicy {
        /// Policy: primary or separate
        #[arg(value_enum)]
        policy: FeatPolicyArg,
    },
    /// Reset configuration to defaults and save
    Reset,
}

#[tokio::main]
async fn main() -> Result<()> {
    install_panic_hook();
    let cli = Cli::parse();
    let config_path = cli.config.clone().unwrap_or_else(AppConfig::default_path);

    if cli.verbose {
        eprintln!("[moemusic] config_path={}", config_path.display());
    }

    match cli.command {
        Commands::Config { action } => handle_config_cmd(action, &config_path, cli.verbose).await,
        Commands::Library { action } => {
            let config = AppConfig::load_or_create_at(&config_path)
                .await
                .with_context(|| format!("failed to load config at {}", config_path.display()))?;
            handle_library_cmd(action, &config, cli.verbose)
        }
        Commands::Lyrics {
            target,
            artist,
            fetch,
            save,
            plain,
        } => {
            let config = AppConfig::load_or_create_at(&config_path)
                .await
                .with_context(|| format!("failed to load config at {}", config_path.display()))?;
            handle_lyrics_cmd(target, artist, fetch, save, plain, &config).await
        }
        Commands::Search {
            query,
            source,
            limit,
            json,
        } => {
            let config = AppConfig::load_or_create_at(&config_path)
                .await
                .with_context(|| format!("failed to load config at {}", config_path.display()))?;
            handle_search_cmd(query, source.into(), limit, json, &config).await
        }
        Commands::Download {
            target,
            feat_policy,
            format,
            track,
            no_clean_tags,
            no_lyrics,
        } => {
            let config = AppConfig::load_or_create_at(&config_path)
                .await
                .with_context(|| format!("failed to load config at {}", config_path.display()))?;
            let policy = feat_policy.map(Into::into).unwrap_or(config.feat_policy);
            let fmt = format
                .map(|f| f.as_str().to_owned())
                .unwrap_or_else(|| config.preferred_download_format.clone());
            let clean = !no_clean_tags && config.auto_clean_tags;
            let lyrics = !no_lyrics && config.auto_fetch_lyrics;
            let res =
                handle_download_cmd(target, policy, &fmt, track, clean, lyrics, &config).await;
            cleanup_pid_staging_caches().await;
            res
        }
        Commands::Play {
            targets,
            remote,
            enqueue,
            shuffle,
            repeat,
            volume,
        } => {
            if remote {
                let resolved: Vec<PathBuf> = targets
                    .into_iter()
                    .map(|p| std::fs::canonicalize(&p).unwrap_or(p))
                    .collect();
                handle_ipc_simple_cmd(IpcRequest::PlayPaths {
                    paths: resolved,
                    enqueue,
                })
                .await
            } else {
                let config = AppConfig::load_or_create_at(&config_path)
                    .await
                    .with_context(|| {
                        format!("failed to load config at {}", config_path.display())
                    })?;
                let vol = volume
                    .map(|v| f32::from(v) / 100.0)
                    .unwrap_or(config.volume)
                    .clamp(0.0, 1.0);
                handle_play_cmd(targets, shuffle, repeat.into(), vol, &config, cli.verbose).await
            }
        }
        Commands::Status { json } => handle_ipc_status_cmd(json).await,
        Commands::Toggle => handle_ipc_simple_cmd(IpcRequest::Toggle).await,
        Commands::Pause => handle_ipc_simple_cmd(IpcRequest::Pause).await,
        Commands::Resume => handle_ipc_simple_cmd(IpcRequest::Play).await,
        Commands::Stop => handle_ipc_simple_cmd(IpcRequest::Stop).await,
        Commands::Next => handle_ipc_simple_cmd(IpcRequest::Next).await,
        Commands::Prev => handle_ipc_simple_cmd(IpcRequest::Prev).await,
        Commands::Seek { spec } => {
            let req = match parse_seek_spec(&spec).context("invalid seek specification")? {
                SeekSpec::Absolute(position_secs) => IpcRequest::SeekAbsolute { position_secs },
                SeekSpec::Relative(delta_secs) => IpcRequest::SeekRelative { delta_secs },
            };
            handle_ipc_simple_cmd(req).await
        }
        Commands::Volume { value } => handle_ipc_volume_cmd(&value).await,
        Commands::Queue { json } => handle_ipc_queue_cmd(json).await,
    }
}

async fn handle_play_cmd(
    targets: Vec<PathBuf>,
    shuffle: bool,
    repeat: RepeatMode,
    volume: f32,
    config: &AppConfig,
    verbose: bool,
) -> Result<()> {
    let audio_paths = collect_audio_paths(&targets);
    if audio_paths.is_empty() {
        bail!("no supported audio files found in the provided targets");
    }

    let mut tracks: Vec<TrackMeta> = Vec::with_capacity(audio_paths.len());
    for path in &audio_paths {
        match probe_audio_file(path) {
            Ok(meta) => tracks.push(meta),
            Err(err) => {
                if verbose {
                    eprintln!("[moemusic] skipping {}: {err}", path.display());
                }
            }
        }
    }

    if tracks.is_empty() {
        bail!("failed to probe any playable audio tracks");
    }

    let mut queue = PlaybackQueue::new();
    queue.set_repeat(repeat);
    queue.set_shuffle(shuffle);
    queue.set_tracks(tracks);

    let (engine, evt_rx) = AudioEngine::spawn(volume).context("failed to start audio engine")?;

    // Optional OS Media Controls (macOS Now Playing / Linux MPRIS2).
    let (media_tx, mut media_rx) = tokio::sync::mpsc::unbounded_channel::<MediaAction>();
    let mut media_controls = if config.enable_media_controls {
        OsMediaControls::new(media_tx).ok()
    } else {
        None
    };

    // Optional local CLI-IPC server so other terminals can run `moemusic status/pause/next`.
    let (ipc_tx, mut ipc_rx) = tokio::sync::mpsc::unbounded_channel::<IpcIncoming>();
    let ipc_server = if config.enable_ipc {
        IpcServer::bind_default(ipc_tx).await.ok().flatten()
    } else {
        None
    };

    let Some(first) = queue.current().cloned() else {
        return Ok(());
    };
    engine.send(AudioCommand::LoadAndPlay(first.clone()));
    if let Some(ref mut mc) = media_controls {
        mc.update_track(Some(&first));
        mc.update_playback(PlaybackStatus::Playing, 0.0);
    }

    let mut tick = tokio::time::interval(Duration::from_millis(120));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    let ctrl_c = tokio::signal::ctrl_c();
    tokio::pin!(ctrl_c);

    loop {
        tokio::select! {
            _ = &mut ctrl_c => {
                engine.send(AudioCommand::Stop);
                clear_status_line();
                println!("[STOP] Playback interrupted.");
                break;
            }
            Some(action) = media_rx.recv() => {
                handle_cli_media_action(action, &engine, &mut queue, &mut media_controls);
            }
            Some(incoming) = ipc_rx.recv() => {
                let stop_requested = handle_cli_ipc_request(incoming, &engine, &mut queue, &mut media_controls);
                if stop_requested {
                    clear_status_line();
                    println!("[STOP] Stopped via IPC.");
                    break;
                }
            }
            _ = tick.tick() => {
                let mut finished_queue = false;
                while let Ok(evt) = evt_rx.try_recv() {
                    match evt {
                        AudioEvent::TrackFinished(_) => {
                            if let Some(next) = queue.next_track(true).cloned() {
                                engine.send(AudioCommand::LoadAndPlay(next.clone()));
                                if let Some(ref mut mc) = media_controls {
                                    mc.update_track(Some(&next));
                                    mc.update_playback(PlaybackStatus::Playing, 0.0);
                                }
                            } else {
                                finished_queue = true;
                            }
                        }
                        AudioEvent::Error(err) => {
                            clear_status_line();
                            eprintln!("[ERR ] {err}");
                            if let Some(next) = queue.next_track(true).cloned() {
                                engine.send(AudioCommand::LoadAndPlay(next.clone()));
                                if let Some(ref mut mc) = media_controls {
                                    mc.update_track(Some(&next));
                                    mc.update_playback(PlaybackStatus::Playing, 0.0);
                                }
                            } else {
                                finished_queue = true;
                            }
                        }
                        AudioEvent::StateChanged => {}
                    }
                }

                if finished_queue {
                    clear_status_line();
                    println!("[DONE] Queue finished.");
                    break;
                }

                let tel = engine.telemetry();
                render_cli_status_line(&tel, queue.current_index().unwrap_or(0) + 1, queue.len());
            }
        }
    }

    if let Some(mut mc) = media_controls {
        mc.clear_and_cleanup();
    }
    if let Some(srv) = ipc_server {
        srv.shutdown();
    }
    engine.send(AudioCommand::Shutdown);
    Ok(())
}

fn handle_cli_media_action(
    action: MediaAction,
    engine: &AudioEngine,
    queue: &mut PlaybackQueue,
    media_controls: &mut Option<OsMediaControls>,
) {
    let tel = engine.telemetry();
    match action {
        MediaAction::Play => {
            engine.send(AudioCommand::Play);
            if let Some(mc) = media_controls.as_mut() {
                mc.update_playback(PlaybackStatus::Playing, tel.position_secs);
            }
        }
        MediaAction::Pause => {
            engine.send(AudioCommand::Pause);
            if let Some(mc) = media_controls.as_mut() {
                mc.update_playback(PlaybackStatus::Paused, tel.position_secs);
            }
        }
        MediaAction::Toggle => {
            engine.send(AudioCommand::TogglePlayPause);
            let next_st = if tel.status == PlaybackStatus::Playing {
                PlaybackStatus::Paused
            } else {
                PlaybackStatus::Playing
            };
            if let Some(mc) = media_controls.as_mut() {
                mc.update_playback(next_st, tel.position_secs);
            }
        }
        MediaAction::Stop => {
            engine.send(AudioCommand::Stop);
            if let Some(mc) = media_controls.as_mut() {
                mc.update_playback(PlaybackStatus::Stopped, 0.0);
            }
        }
        MediaAction::Next => {
            if let Some(next) = queue.next_track(false).cloned() {
                engine.send(AudioCommand::LoadAndPlay(next.clone()));
                if let Some(mc) = media_controls.as_mut() {
                    mc.update_track(Some(&next));
                    mc.update_playback(PlaybackStatus::Playing, 0.0);
                }
            }
        }
        MediaAction::Previous => {
            if tel.position_secs > 3.0 {
                engine.send(AudioCommand::Seek(0.0));
                if let Some(mc) = media_controls.as_mut() {
                    mc.update_playback(tel.status, 0.0);
                }
            } else if let Some(prev) = queue.prev_track(tel.position_secs).cloned() {
                engine.send(AudioCommand::LoadAndPlay(prev.clone()));
                if let Some(mc) = media_controls.as_mut() {
                    mc.update_track(Some(&prev));
                    mc.update_playback(PlaybackStatus::Playing, 0.0);
                }
            }
        }
        MediaAction::SeekAbsolute(pos) => {
            let clamped = pos.max(0.0);
            engine.send(AudioCommand::Seek(clamped));
            if let Some(mc) = media_controls.as_mut() {
                mc.update_playback(tel.status, clamped);
            }
        }
        MediaAction::SeekRelative(delta) => {
            let target = (tel.position_secs + delta).max(0.0);
            engine.send(AudioCommand::Seek(target));
            if let Some(mc) = media_controls.as_mut() {
                mc.update_playback(tel.status, target);
            }
        }
        MediaAction::SetVolume(v) => {
            engine.send(AudioCommand::SetVolume(v.clamp(0.0, 1.0)));
        }
    }
}

fn handle_cli_ipc_request(
    incoming: IpcIncoming,
    engine: &AudioEngine,
    queue: &mut PlaybackQueue,
    media_controls: &mut Option<OsMediaControls>,
) -> bool {
    let tel = engine.telemetry();
    let mut stop_cli = false;

    let response = match incoming.request {
        IpcRequest::Ping => IpcResponse::Ok {
            message: "pong".to_owned(),
        },
        IpcRequest::Status => IpcResponse::Status(Box::new(PlayerStatusSnapshot {
            status: tel.status,
            current_track: tel.current_track,
            position_secs: tel.position_secs,
            duration_secs: tel.duration_secs,
            volume: tel.volume,
            muted: tel.muted,
            repeat: queue.repeat(),
            shuffle: queue.shuffle(),
            queue_len: queue.len(),
            queue_index: queue.current_index(),
        })),
        IpcRequest::Play => {
            handle_cli_media_action(MediaAction::Play, engine, queue, media_controls);
            IpcResponse::Ok {
                message: "playing".to_owned(),
            }
        }
        IpcRequest::Pause => {
            handle_cli_media_action(MediaAction::Pause, engine, queue, media_controls);
            IpcResponse::Ok {
                message: "paused".to_owned(),
            }
        }
        IpcRequest::Toggle => {
            handle_cli_media_action(MediaAction::Toggle, engine, queue, media_controls);
            IpcResponse::Ok {
                message: "toggled".to_owned(),
            }
        }
        IpcRequest::Stop => {
            handle_cli_media_action(MediaAction::Stop, engine, queue, media_controls);
            stop_cli = true;
            IpcResponse::Ok {
                message: "stopped".to_owned(),
            }
        }
        IpcRequest::Next => {
            handle_cli_media_action(MediaAction::Next, engine, queue, media_controls);
            IpcResponse::Ok {
                message: "next".to_owned(),
            }
        }
        IpcRequest::Prev => {
            handle_cli_media_action(MediaAction::Previous, engine, queue, media_controls);
            IpcResponse::Ok {
                message: "prev".to_owned(),
            }
        }
        IpcRequest::SeekAbsolute { position_secs } => {
            handle_cli_media_action(
                MediaAction::SeekAbsolute(position_secs),
                engine,
                queue,
                media_controls,
            );
            IpcResponse::Ok {
                message: format!("seeked to {}", format_duration(position_secs)),
            }
        }
        IpcRequest::SeekRelative { delta_secs } => {
            handle_cli_media_action(
                MediaAction::SeekRelative(delta_secs),
                engine,
                queue,
                media_controls,
            );
            IpcResponse::Ok {
                message: format!("seeked {delta_secs:+.1}s"),
            }
        }
        IpcRequest::SetVolume { volume } => {
            let clamped = volume.clamp(0.0, 1.0);
            engine.send(AudioCommand::SetVolume(clamped));
            IpcResponse::Ok {
                message: format!("volume {}%", (clamped * 100.0).round() as u32),
            }
        }
        IpcRequest::ToggleMute => {
            let next = !tel.muted;
            engine.send(AudioCommand::SetMuted(next));
            IpcResponse::Ok {
                message: if next { "muted" } else { "unmuted" }.to_owned(),
            }
        }
        IpcRequest::CycleRepeat => {
            let next = queue.cycle_repeat();
            IpcResponse::Ok {
                message: format!("repeat {next:?}"),
            }
        }
        IpcRequest::ToggleShuffle => {
            let on = queue.toggle_shuffle();
            IpcResponse::Ok {
                message: if on { "shuffle on" } else { "shuffle off" }.to_owned(),
            }
        }
        IpcRequest::PlayPaths { paths, enqueue } => {
            let found = collect_audio_paths(&paths);
            let tracks: Vec<TrackMeta> = found
                .iter()
                .filter_map(|p| probe_audio_file(p).ok())
                .collect();
            if tracks.is_empty() {
                IpcResponse::Error("no playable audio files found".to_owned())
            } else {
                let count = tracks.len();
                if enqueue {
                    queue.enqueue(tracks);
                } else {
                    queue.set_tracks(tracks);
                    if let Some(first) = queue.current().cloned() {
                        engine.send(AudioCommand::LoadAndPlay(first.clone()));
                        if let Some(mc) = media_controls.as_mut() {
                            mc.update_track(Some(&first));
                            mc.update_playback(PlaybackStatus::Playing, 0.0);
                        }
                    }
                }
                IpcResponse::Ok {
                    message: format!("loaded {count} track(s)"),
                }
            }
        }
        IpcRequest::GetQueue => {
            let snap = queue.snapshot();
            IpcResponse::Queue {
                current_index: snap.current_index,
                items: snap.items,
            }
        }
    };

    let _ = incoming.reply.send(response);
    stop_cli
}

fn render_cli_status_line(
    tel: &moemusic_core::AudioTelemetry,
    track_num: usize,
    total_tracks: usize,
) {
    let status_tag = match tel.status {
        PlaybackStatus::Playing => "PLAY",
        PlaybackStatus::Paused => "PAUS",
        PlaybackStatus::Buffering => "BUFF",
        PlaybackStatus::Stopped => "STOP",
    };

    let ratio = if tel.duration_secs > 0.0 {
        (tel.position_secs / tel.duration_secs).clamp(0.0, 1.0)
    } else {
        0.0
    };
    const BAR_WIDTH: usize = 16;
    let filled = (ratio * BAR_WIDTH as f64).round() as usize;
    let mut bar = String::with_capacity(BAR_WIDTH * 3);
    for i in 0..BAR_WIDTH {
        bar.push(if i < filled { '█' } else { '░' });
    }

    let (fmt_badge, rate_khz, title_label) = if let Some(ref tr) = tel.current_track {
        let rate = tr.sample_rate_hz.unwrap_or(tel.sample_rate_hz) as f64 / 1000.0;
        (
            tr.format.badge(),
            rate,
            format!("{} - {}", tr.artist, tr.title),
        )
    } else {
        ("UNK", tel.sample_rate_hz as f64 / 1000.0, "-".to_owned())
    };

    let line = format!(
        "[{status_tag}] {} / {} [{bar}] {fmt_badge} {rate_khz:.1}kHz | Track {track_num}/{total_tracks}: {title_label}",
        format_duration(tel.position_secs),
        format_duration(tel.duration_secs),
    );
    let mut stdout = io::stdout().lock();
    let _ = write!(stdout, "\r\x1b[2K{line}");
    let _ = stdout.flush();
}

fn clear_status_line() {
    let mut stdout = io::stdout().lock();
    let _ = write!(stdout, "\r\x1b[2K");
    let _ = stdout.flush();
}

async fn handle_config_cmd(
    action: ConfigAction,
    config_path: &std::path::Path,
    verbose: bool,
) -> Result<()> {
    match action {
        ConfigAction::Path => {
            println!("{}", config_path.display());
        }
        ConfigAction::Show => {
            let config = AppConfig::load_or_create_at(config_path)
                .await
                .with_context(|| format!("failed to load config at {}", config_path.display()))?;
            let rendered = config
                .to_toml_pretty()
                .context("failed to serialize config as TOML")?;
            print!("{rendered}");
        }
        ConfigAction::SetLibraryDir { path } => {
            let mut config = AppConfig::load_or_create_at(config_path)
                .await
                .with_context(|| format!("failed to load config at {}", config_path.display()))?;
            config.library_dir = path.clone();
            config
                .save_to(config_path)
                .await
                .with_context(|| format!("failed to save config at {}", config_path.display()))?;
            moemusic_core::log_info!(
                LogCategory::System,
                "CLI",
                "updated library_dir={}",
                path.display()
            );
            println!("library_dir = {}", path.display());
        }
        ConfigAction::SetFeatPolicy { policy } => {
            let mut config = AppConfig::load_or_create_at(config_path)
                .await
                .with_context(|| format!("failed to load config at {}", config_path.display()))?;
            let resolved: FeatPolicy = policy.into();
            config.feat_policy = resolved;
            config
                .save_to(config_path)
                .await
                .with_context(|| format!("failed to save config at {}", config_path.display()))?;
            moemusic_core::log_info!(
                LogCategory::System,
                "CLI",
                "updated feat_policy={}",
                resolved.as_cli_str()
            );
            println!("feat_policy = {}", resolved.as_cli_str());
        }
        ConfigAction::Reset => {
            let defaults = AppConfig::default();
            defaults
                .save_to(config_path)
                .await
                .with_context(|| format!("failed to reset config at {}", config_path.display()))?;
            moemusic_core::log_info!(
                LogCategory::System,
                "CLI",
                "reset configuration to defaults at {}",
                config_path.display()
            );
            println!("Configuration reset to defaults: {}", config_path.display());
        }
    }

    if verbose {
        eprintln!("[moemusic] config command completed");
    }
    Ok(())
}

fn handle_library_cmd(action: LibraryAction, config: &AppConfig, verbose: bool) -> Result<()> {
    match action {
        LibraryAction::Scan => {
            let mut index = LibraryIndex::load_default().context("failed to load library index")?;
            let report = index
                .scan_library(&config.library_dir)
                .with_context(|| format!("failed to scan {}", config.library_dir.display()))?;
            index
                .save_default()
                .context("failed to save library index")?;
            println!(
                "Scanned {}: {} tracks | {} artists | {} albums | {} (+{} ~{} -{}) in {} ms",
                config.library_dir.display(),
                report.total_tracks,
                report.artist_count,
                report.album_count,
                format_duration(report.total_duration_secs),
                report.added,
                report.updated,
                report.removed,
                report.elapsed_ms,
            );
        }
        LibraryAction::List {
            artist,
            album,
            query,
            json,
        } => {
            let index = LibraryIndex::load_default().context("failed to load library index")?;
            let tracks = index.tracks_filtered(
                artist.as_deref(),
                album.as_deref(),
                query.as_deref().unwrap_or(""),
            );
            if json {
                let rendered = serde_json::to_string_pretty(&tracks)
                    .context("failed to serialize tracks as JSON")?;
                println!("{rendered}");
            } else if tracks.is_empty() {
                println!(
                    "[library empty or no matching tracks — run `moemusic library scan` first]"
                );
            } else {
                println!(
                    "{:<4} {:<5} {:<7} {:<24} {:<24} TITLE",
                    "#", "FMT", "TIME", "ARTIST", "ALBUM"
                );
                for (idx, tr) in tracks.iter().enumerate() {
                    let dur = tr
                        .duration_secs
                        .map(format_duration)
                        .unwrap_or_else(|| "--:--".to_owned());
                    let album_str = tr.album.as_deref().unwrap_or("Singles");
                    println!(
                        "{:<4} {:<5} {:<7} {:<24} {:<24} {}",
                        idx + 1,
                        tr.format.badge(),
                        dur,
                        truncate_col(&tr.artist, 23),
                        truncate_col(album_str, 23),
                        tr.title,
                    );
                }
            }
        }
        LibraryAction::Organize {
            input,
            feat_policy,
            clean_tags,
            copy,
            dry_run,
        } => {
            let source_dir = input.unwrap_or_else(|| config.library_dir.clone());
            let policy: FeatPolicy = feat_policy.map(Into::into).unwrap_or(config.feat_policy);
            let mode = if copy {
                OrganizeMode::Copy
            } else {
                OrganizeMode::Move
            };
            let summary = organize_directory(
                &source_dir,
                &config.library_dir,
                policy,
                clean_tags,
                mode,
                dry_run,
            )
            .with_context(|| format!("failed to organize {}", source_dir.display()))?;

            let tag = if dry_run { "DRY-RUN" } else { "DONE" };
            println!(
                "[{tag}] scanned={} moved={} skipped={} tags_cleaned={} errors={} (policy={})",
                summary.total_scanned,
                summary.moved_or_copied,
                summary.skipped,
                summary.tags_cleaned,
                summary.errors.len(),
                policy.as_cli_str(),
            );
            for item in &summary.planned {
                let clean_mark = if item.would_clean_tags {
                    " [CLEAN]"
                } else {
                    ""
                };
                println!(
                    "  {} -> {}{clean_mark}",
                    item.source.display(),
                    item.target.display()
                );
            }
            for err in &summary.errors {
                eprintln!("  [ERR] {err}");
            }

            if !dry_run {
                let mut index = LibraryIndex::load_default().unwrap_or_default();
                let _ = index.scan_library(&config.library_dir);
                let _ = index.save_default();
            }
        }
        LibraryAction::CleanTags { target, dry_run } => {
            let paths = collect_audio_paths(std::slice::from_ref(&target));
            if paths.is_empty() {
                bail!("no supported audio files found at {}", target.display());
            }
            let mut modified_count = 0usize;
            let mut total_removed = 0usize;
            for p in &paths {
                match clean_track_tags(p, dry_run) {
                    Ok(report) => {
                        if report.modified {
                            modified_count += 1;
                            total_removed += report.removed_items;
                            if verbose || dry_run {
                                println!(
                                    "  {} (removed={}, updated={:?})",
                                    report.path.display(),
                                    report.removed_items,
                                    report.updated_fields
                                );
                            }
                        }
                    }
                    Err(err) => {
                        eprintln!("  [ERR] {}: {err}", p.display());
                    }
                }
            }
            let tag = if dry_run { "DRY-RUN" } else { "CLEAN" };
            println!(
                "[{tag}] checked={} modified={} removed_items={total_removed}",
                paths.len(),
                modified_count,
            );
        }
    }
    Ok(())
}

fn truncate_col(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        return s.to_owned();
    }
    let head: String = s.chars().take(max_chars.saturating_sub(1)).collect();
    format!("{head}…")
}

async fn handle_lyrics_cmd(
    target: String,
    artist: Option<String>,
    fetch: bool,
    save: bool,
    plain: bool,
    config: &AppConfig,
) -> Result<()> {
    let proxy = (!config.proxy_url.trim().is_empty()).then_some(config.proxy_url.as_str());
    let client = build_http_client(proxy).context("failed to build HTTP client")?;
    let resolver = LyricsResolver::new(client);

    let target_path = PathBuf::from(&target);
    let (result, local_file) = if target_path.is_file() {
        let meta = read_track_metadata(&target_path)
            .with_context(|| format!("failed to read metadata from {}", target_path.display()))?;
        let allow_network = fetch || config.auto_fetch_lyrics;
        let res = resolver.resolve_for_track(&meta, allow_network).await;
        (res, Some(target_path))
    } else {
        let res = resolver.search_online(&target, artist.as_deref()).await;
        (res, None)
    };

    if result.is_instrumental {
        println!("[INSTRUMENTAL]");
        return Ok(());
    }

    if !result.has_content() {
        println!("[NOT FOUND]");
        return Ok(());
    }

    eprintln!("Source: {}", result.source.badge());

    if plain {
        if let Some(ref p) = result.data.plain {
            println!("{p}");
        } else {
            for line in &result.data.synced {
                println!("{}", line.text);
            }
        }
    } else {
        println!("{}", format_lrc(&result.data));
    }

    if save {
        if let Some(path) = local_file {
            let saved_path = save_sidecar_lrc(&path, &result.data)
                .with_context(|| format!("failed to save sidecar .lrc for {}", path.display()))?;
            eprintln!("Saved sidecar: {}", saved_path.display());
        } else {
            eprintln!("[WARN] --save ignored because target is not a local audio file.");
        }
    }

    Ok(())
}

async fn handle_search_cmd(
    query: String,
    filter: SearchSourceFilter,
    limit: usize,
    json: bool,
    config: &AppConfig,
) -> Result<()> {
    let proxy = (!config.proxy_url.trim().is_empty()).then_some(config.proxy_url.as_str());
    let http = build_http_client(proxy).context("failed to build HTTP client")?;
    let client = MusicSearchClient::from_config(http, config);
    let local_index = LibraryIndex::load_default().ok();

    let report = client
        .search(&query, filter, local_index.as_ref(), limit)
        .await;

    if json {
        let rendered =
            serde_json::to_string_pretty(&report).context("failed to serialize search report")?;
        println!("{rendered}");
        return Ok(());
    }

    let chips: Vec<String> = report
        .sources
        .iter()
        .map(|s| match s.error {
            Some(ref err) => format!("[{}: {err}]", s.name),
            None => format!("[{}: {}]", s.name, s.count),
        })
        .collect();
    println!("{}", chips.join(" "));

    if report.results.is_empty() {
        println!("[no results found for '{query}']");
        return Ok(());
    }

    println!(
        "{:<4} {:<7} {:<8} {:<10} {:<6} TITLE",
        "#", "SRC", "SEEDS/T", "SIZE", "FMT"
    );
    for (idx, item) in report.results.iter().enumerate() {
        let metric = if let Some(seeds) = item.seeders {
            format!("S:{seeds}")
        } else if let Some(dur) = item.duration_secs {
            format_duration(dur)
        } else {
            "-".to_owned()
        };
        let size = item
            .size_bytes
            .map(format_bytes)
            .unwrap_or_else(|| "-".to_owned());
        println!(
            "{:<4} {:<7} {:<8} {:<10} {:<6} {}",
            idx + 1,
            item.source_name,
            metric,
            size,
            item.format_badge,
            item.title
        );
    }

    Ok(())
}

async fn handle_download_cmd(
    target: String,
    feat_policy: FeatPolicy,
    preferred_format: &str,
    track_idx_1based: Option<usize>,
    clean_tags: bool,
    auto_fetch_lyrics: bool,
    config: &AppConfig,
) -> Result<()> {
    let proxy = (!config.proxy_url.trim().is_empty()).then_some(config.proxy_url.as_str());
    let http = build_http_client(proxy).context("failed to build HTTP client")?;

    let mut effective_target = target.trim().to_owned();
    if !is_magnet_uri(&effective_target)
        && !is_torrent_url_or_file(&effective_target)
        && !is_web_url(&effective_target)
    {
        println!("[SEARCH] Resolving query '{effective_target}'...");
        let client = MusicSearchClient::from_config(http.clone(), config);
        let report = client
            .search(&effective_target, SearchSourceFilter::Online, None, 5)
            .await;
        let top = report.results.into_iter().next();
        let chosen = if let Some(item) = top {
            item
        } else {
            let tor_rep = client
                .search(&effective_target, SearchSourceFilter::Torrent, None, 5)
                .await;
            tor_rep.results.into_iter().next().ok_or_else(|| {
                anyhow::anyhow!("no online or torrent match for '{effective_target}'")
            })?
        };
        println!(
            "[MATCH] [{}] {} -> {}",
            chosen.source_name, chosen.title, chosen.uri
        );
        effective_target = chosen.uri;
    }

    let (prog_tx, mut prog_rx) = tokio::sync::mpsc::unbounded_channel::<DownloadProgress>();
    let progress_printer = tokio::spawn(async move {
        while let Some(p) = prog_rx.recv().await {
            let speed = if p.speed_bps > 0 {
                format!(" {}/s", format_bytes(p.speed_bps))
            } else {
                String::new()
            };
            let peers = if p.peers > 0 {
                format!(" peers:{}", p.peers)
            } else {
                String::new()
            };
            let mut stdout = io::stdout().lock();
            let _ = write!(stdout, "\r\x1b[2K[DL {:>5.1}%]{speed}{peers}", p.percent);
            let _ = stdout.flush();
        }
    });

    let staging_dir = moemusic_core::sources::torrent::staging_root_dir()
        .join(format!("pid-{}-cli-dl", std::process::id()));

    let (audio_files, metadata_hint, final_staging) =
        if is_magnet_uri(&effective_target) || is_torrent_url_or_file(&effective_target) {
            println!("[TORRENT] Loading metadata...");
            let tor = OpenedMusicTorrent::open(&effective_target, config.disable_upload)
                .await
                .context("failed to open torrent")?;
            println!("[TORRENT] Found {} audio track(s).", tor.audio_files.len());
            let file_ids: Vec<usize> = if let Some(one_based) = track_idx_1based {
                let idx = one_based.saturating_sub(1);
                let chosen = tor
                    .audio_files
                    .get(idx)
                    .ok_or_else(|| anyhow::anyhow!("track index {one_based} out of range"))?;
                vec![chosen.file_id]
            } else {
                tor.audio_files.iter().map(|f| f.file_id).collect()
            };

            let files = tor
                .download_files(&file_ids, Some(prog_tx), None)
                .await
                .context("torrent download failed")?;
            let work_dir = tor.work_dir().to_path_buf();
            tor.shutdown(false).await;
            (files, None, work_dir)
        } else if is_direct_audio_url(&effective_target) {
            let file =
                download_direct_audio(&http, &effective_target, &staging_dir, Some(prog_tx), None)
                    .await
                    .context("direct audio download failed")?;
            (vec![file], None, staging_dir)
        } else {
            let ytdlp_bin = detect_ytdlp(&config.ytdlp_path).ok_or_else(|| {
                anyhow::anyhow!(
                    "yt-dlp not found in PATH or config.ytdlp_path; install yt-dlp for web URLs"
                )
            })?;
            let (files, hint) = download_online_audio(
                &ytdlp_bin,
                &effective_target,
                &staging_dir,
                preferred_format,
                proxy,
                moemusic_core::YtDlpCookies::from_config(config),
                Some(prog_tx),
                None,
            )
            .await
            .context("yt-dlp download failed")?;
            (files, Some(hint), staging_dir)
        };

    let _ = progress_printer.await;
    clear_status_line();

    println!(
        "[POST] Cleaning tags -> Organizing ({}) -> Lyrics...",
        feat_policy.as_cli_str()
    );
    let opts = PostDownloadOptions {
        library_dir: config.library_dir.clone(),
        feat_policy,
        clean_tags,
        auto_fetch_lyrics,
        metadata_hint,
    };
    let imported = finalize_downloaded_files(&final_staging, &audio_files, &http, &opts)
        .await
        .context("post-download pipeline failed")?;

    for path in &imported {
        println!("  + {}", path.display());
    }

    let mut index = LibraryIndex::load_default().unwrap_or_default();
    let _ = index.scan_library(&config.library_dir);
    let _ = index.save_default();
    println!("[DONE] Imported {} track(s) into library.", imported.len());
    Ok(())
}

async fn handle_ipc_status_cmd(json: bool) -> Result<()> {
    match IpcClient::send(&IpcRequest::Status).await {
        Ok(IpcResponse::Status(snap)) => {
            if json {
                let rendered = serde_json::to_string_pretty(&snap)
                    .context("failed to serialize status as JSON")?;
                println!("{rendered}");
            } else {
                let tag = match snap.status {
                    PlaybackStatus::Playing => "PLAY",
                    PlaybackStatus::Paused => "PAUSE",
                    PlaybackStatus::Buffering => "BUFF",
                    PlaybackStatus::Stopped => "STOP",
                };
                let vol_pct = (snap.volume.clamp(0.0, 1.0) * 100.0).round() as u32;
                let vol_str = if snap.muted {
                    "MUTED".to_owned()
                } else {
                    format!("VOL {vol_pct}%")
                };
                if let Some(ref tr) = snap.current_track {
                    let rate = tr
                        .sample_rate_hz
                        .map(|hz| format!(" {:.1}kHz", f64::from(hz) / 1000.0))
                        .unwrap_or_default();
                    println!(
                        "[{tag}] {} / {} | {}{rate} | {} - {} | {vol_str}",
                        format_duration(snap.position_secs),
                        format_duration(snap.duration_secs),
                        tr.format.badge(),
                        tr.artist,
                        tr.title,
                    );
                } else {
                    println!("[{tag}] No active track | {vol_str}");
                }
            }
        }
        Ok(IpcResponse::Error(err)) => {
            eprintln!("[ERR] {err}");
        }
        Ok(_) => {
            eprintln!("[ERR] unexpected IPC response");
        }
        Err(_) => {
            if json {
                println!("{{\"status\":\"offline\",\"running\":false}}");
            } else {
                println!("[OFFLINE] No active moeMusic instance");
            }
        }
    }
    Ok(())
}

async fn handle_ipc_simple_cmd(req: IpcRequest) -> Result<()> {
    match IpcClient::send(&req).await {
        Ok(IpcResponse::Ok { message }) => {
            println!("[OK] {message}");
            Ok(())
        }
        Ok(IpcResponse::Error(err)) => bail!("IPC error: {err}"),
        Ok(_) => Ok(()),
        Err(err) => bail!("No active moeMusic instance ({err})"),
    }
}

async fn handle_ipc_volume_cmd(raw: &str) -> Result<()> {
    let trimmed = raw.trim();
    if trimmed.eq_ignore_ascii_case("mute") {
        return handle_ipc_simple_cmd(IpcRequest::ToggleMute).await;
    }

    if trimmed.starts_with('+') || trimmed.starts_with('-') {
        let delta_pct: f32 = trimmed
            .parse()
            .with_context(|| format!("invalid relative volume '{trimmed}'"))?;
        let current = match IpcClient::send(&IpcRequest::Status).await {
            Ok(IpcResponse::Status(s)) => s.volume,
            Err(err) => bail!("No active moeMusic instance ({err})"),
            _ => 0.85,
        };
        let next = (current + delta_pct / 100.0).clamp(0.0, 1.0);
        return handle_ipc_simple_cmd(IpcRequest::SetVolume { volume: next }).await;
    }

    let pct: f32 = trimmed
        .parse()
        .with_context(|| format!("invalid volume '{trimmed}' (expected 0-100, +N, -N, or mute)"))?;
    let clamped = (pct / 100.0).clamp(0.0, 1.0);
    handle_ipc_simple_cmd(IpcRequest::SetVolume { volume: clamped }).await
}

async fn handle_ipc_queue_cmd(json: bool) -> Result<()> {
    match IpcClient::send(&IpcRequest::GetQueue).await {
        Ok(IpcResponse::Queue {
            current_index,
            items,
        }) => {
            if json {
                let rendered = serde_json::to_string_pretty(&serde_json::json!({
                    "current_index": current_index,
                    "items": items,
                }))
                .context("failed to serialize queue as JSON")?;
                println!("{rendered}");
            } else if items.is_empty() {
                println!("[QUEUE] Empty");
            } else {
                for (idx, tr) in items.iter().enumerate() {
                    let marker = if current_index == Some(idx) { ">" } else { " " };
                    let dur = tr
                        .duration_secs
                        .map(format_duration)
                        .unwrap_or_else(|| "--:--".to_owned());
                    println!(
                        "{marker} {:>2}. [{}] {}  {} - {}",
                        idx + 1,
                        tr.format.badge(),
                        dur,
                        tr.artist,
                        tr.title
                    );
                }
            }
            Ok(())
        }
        Ok(IpcResponse::Error(err)) => bail!("IPC error: {err}"),
        Ok(_) => Ok(()),
        Err(_) => {
            if json {
                println!("{{\"status\":\"offline\",\"items\":[]}}");
            } else {
                println!("[OFFLINE] No active moeMusic instance");
            }
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_config_play_ipc_and_subcommands() {
        let cli = Cli::try_parse_from(["moemusic", "--lang", "ru", "config", "path"]).unwrap();
        assert!(matches!(cli.lang, Some(CliLang::Ru)));
        assert!(matches!(
            cli.command,
            Commands::Config {
                action: ConfigAction::Path
            }
        ));

        let play = Cli::try_parse_from([
            "moemusic",
            "play",
            "track1.flac",
            "album_dir",
            "--remote",
            "--enqueue",
            "--shuffle",
            "--repeat",
            "all",
            "--volume",
            "75",
        ])
        .unwrap();
        assert!(matches!(
            play.command,
            Commands::Play {
                targets,
                remote: true,
                enqueue: true,
                shuffle: true,
                repeat: RepeatModeArg::All,
                volume: Some(75),
            } if targets.len() == 2
        ));

        let seek = Cli::try_parse_from(["moemusic", "seek", "-5"]).unwrap();
        assert!(matches!(seek.command, Commands::Seek { ref spec } if spec == "-5"));

        let vol = Cli::try_parse_from(["moemusic", "volume", "-10"]).unwrap();
        assert!(matches!(vol.command, Commands::Volume { ref value } if value == "-10"));

        let search =
            Cli::try_parse_from(["moemusic", "search", "nujabes", "--source", "torrent"]).unwrap();
        assert!(matches!(
            search.command,
            Commands::Search {
                source: SearchSourceArg::Torrent,
                ..
            }
        ));

        let dl = Cli::try_parse_from([
            "moemusic",
            "download",
            "magnet:?xt=urn:btih:test",
            "--feat-policy",
            "separate",
        ])
        .unwrap();
        assert!(matches!(
            dl.command,
            Commands::Download {
                feat_policy: Some(FeatPolicyArg::Separate),
                ..
            }
        ));
    }
}
