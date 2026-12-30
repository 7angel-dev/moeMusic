pub mod audio;
pub mod bg_art;
pub mod config;
pub mod cover_art;
pub mod discord_rpc;
pub mod downloader;
pub mod error;
pub mod http;
pub mod i18n;
pub mod ipc;
pub mod library;
pub mod logging;
pub mod lyrics;
pub mod media_controls;
pub mod models;
pub mod organizer;
pub mod process;
pub mod queue;
pub mod session;
pub mod sources;
pub mod tags;
pub mod tool_installer;
pub mod translate;

pub use audio::{
    AudioCommand, AudioEngine, AudioEvent, AudioLiveMeter, AudioStreamInfo, AudioTelemetry,
    DecodeOutcome, LEVEL_BARS, StereoResampler, SymphoniaDecoder, WAVEFORM_SAMPLES,
    equal_power_gains, probe_audio_file, step_smooth_gain,
};
pub use bg_art::{
    arts_dir, decode_braille_dots, decode_braille_mask, delete_bg_art, is_braille_art,
    list_bg_arts, load_bg_art, save_bg_art,
};
pub use config::{
    AppConfig, BgArtTone, ButtonStyle, CoverArtBgMode, DEFAULT_BG_ART_SCALE,
    DEFAULT_BG_ART_STRENGTH, DEFAULT_CROSSFADE_SECS, DEFAULT_DOWNLOAD_FORMAT,
    DEFAULT_JACRED_API_KEY, DEFAULT_JACRED_URL, DEFAULT_NYAA_URL, DEFAULT_PLAYER_COVER_TINT,
    DEFAULT_SMOOTH_PAUSE_MS, DEFAULT_THEME, DEFAULT_VOLUME, FeatPolicy, LyricsBackdropMode,
    PlayerCoverMode, UnfocusedFpsMode, VisualizerMode, default_library_dir, project_dirs,
};
pub use cover_art::{
    cover_bytes_to_ascii, cover_bytes_to_braille, decode_cover_rgba_resized, extract_cover_bytes,
    fetch_cover_from_coverartarchive, hash_bytes_fnv1a, normalize_cover_to_square_jpeg,
};
pub use discord_rpc::{DiscordRpcClient, DiscordRpcStatus};
pub use downloader::{
    DownloadJobSnapshot, DownloadJobStatus, DownloadProgress, PostDownloadOptions,
    finalize_downloaded_files,
};
pub use error::{CoreError, Result};
pub use http::{HttpClient, build_http_client};
pub use i18n::{AppLanguage, Texts, texts_for};
pub use ipc::{
    IpcClient, IpcIncoming, IpcRequest, IpcResponse, IpcServer, PlayerStatusSnapshot, SeekSpec,
    default_ipc_socket_path, parse_seek_spec,
};
pub use library::{
    AlbumSummary, ArtistSummary, IndexedTrack, LibraryIndex, LibraryScanReport, LibrarySnapshot,
};
pub use logging::{
    DEFAULT_LOG_CAPACITY, DebugLogBuffer, LogCategory, LogEntry, LogLevel, clear_global_logs,
    crash_log_path, format_error_chain, format_global_logs, global_logs_filtered,
    global_logs_snapshot, global_warn_err_counts, install_panic_hook, push_log, snippet_for_log,
    truncate_utf8,
};
pub use lyrics::{
    LrcLibRecord, LyricsResolver, LyricsResult, LyricsSource, active_line_index, format_lrc,
    parse_lrc, save_sidecar_lrc, select_best_lrclib_candidate,
};
pub use media_controls::{MediaAction, OsMediaControls};
pub use models::{
    AudioFormat, LyricsData, PlaybackStatus, RepeatMode, SourceKind, SyncedLine, TrackId,
    TrackMeta, format_bytes, format_duration,
};
pub use organizer::{
    OrganizeMode, OrganizeOutcome, OrganizePlanItem, OrganizeSummary, compute_target_path,
    import_and_organize_file, organize_directory, sanitize_path_component,
};
pub use process::{hidden_std_command, hidden_tokio_command};
pub use queue::{PlaybackQueue, QueueSnapshot, collect_audio_paths, is_supported_audio_path};
pub use session::{PlaybackSessionState, SleepTimerMode, SleepTimerSnapshot};
pub use sources::{
    MusicSearchClient, OpenedMusicTorrent, SearchReport, SearchResultItem, SearchSourceFilter,
    SourceReport, TorrentAudioFile, YtDlpCookies, YtDlpMetadataHint, cleanup_pid_staging_caches,
    deduplicate_torrents_by_btih, detect_ffmpeg, detect_ytdlp, download_direct_audio,
    download_online_audio, enrich_magnet_with_trackers, extract_btih_from_uri, is_direct_audio_url,
    is_magnet_uri, is_strict_audio_torrent_title, is_torrent_url_or_file, is_web_url,
    parse_apibay_audio_json, parse_knaben_json, parse_nyaa_rss, parse_torrents_csv_json,
    parse_torznab_xml, parse_ytdlp_progress, search_soundcloud, search_ytdlp,
};
pub use tags::{
    FeaturedArtists, TagCleanReport, TrackTagEdit, apply_track_tag_edit, clean_promo_text,
    clean_track_tags, normalize_whitespace, parse_featured_artists, read_track_metadata,
    resolve_artist_folder,
};
pub use tool_installer::{
    ToolInstallProgress, install_deno, install_ffmpeg, install_ytdlp, is_managed_ytdlp,
    managed_tools_dir, resolve_deno_binary, update_ytdlp,
};
pub use translate::{
    TranslateEndpoint, TranslatedLyrics, align_translated_batch, deduplicate_lines,
    load_cached_translation, parse_clients5_json, parse_google_mobile_html,
    parse_google_translate_json, reconstruct_lines, translate_lyrics,
};
