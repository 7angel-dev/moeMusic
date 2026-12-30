use std::path::{Path, PathBuf};
use std::time::Duration;

use souvlaki::{
    MediaControlEvent, MediaControls, MediaMetadata, MediaPlayback, MediaPosition, PlatformConfig,
    SeekDirection,
};
use tokio::sync::mpsc;

use crate::config::project_dirs;
use crate::cover_art::extract_cover_bytes;
use crate::error::{CoreError, Result};
use crate::logging::LogCategory;
use crate::models::{PlaybackStatus, TrackMeta};

/// Normalized playback control actions emitted by OS media widgets
/// (macOS Now Playing / Control Center, Linux MPRIS2 D-Bus).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum MediaAction {
    Play,
    Pause,
    Toggle,
    Stop,
    Next,
    Previous,
    SeekAbsolute(f64),
    SeekRelative(f64),
    SetVolume(f32),
}

/// Defensive wrapper around `souvlaki::MediaControls` for macOS Now Playing & Linux MPRIS2.
pub struct OsMediaControls {
    controls: MediaControls,
    cover_cache_dir: PathBuf,
    last_track_id: Option<String>,
    last_cover_path: Option<PathBuf>,
}

impl OsMediaControls {
    /// Initializes OS media controls without a window handle (suitable for macOS/Linux).
    ///
    /// Gracefully returns `Err(CoreError::Media(_))` in headless / unavailable environments
    /// (e.g. Linux without a D-Bus session, or Windows without an HWND) without panicking.
    pub fn new(action_tx: mpsc::UnboundedSender<MediaAction>) -> Result<Self> {
        Self::new_with_hwnd(action_tx, None)
    }

    /// Initializes OS media controls with an optional native Win32 `HWND` (`usize`) for Windows SMTC.
    ///
    /// Never panics even if the platform media controls backend is unavailable.
    pub fn new_with_hwnd(
        action_tx: mpsc::UnboundedSender<MediaAction>,
        native_hwnd: Option<usize>,
    ) -> Result<Self> {
        #[cfg(target_os = "windows")]
        let hwnd = match native_hwnd {
            Some(raw) if raw != 0 => Some(raw as *mut std::ffi::c_void),
            _ => {
                let msg = "OS media controls disabled: missing Windows HWND".to_owned();
                crate::log_warn!(LogCategory::Media, "MEDIA/OS", "{msg}");
                return Err(CoreError::Media(msg));
            }
        };
        #[cfg(not(target_os = "windows"))]
        let hwnd = {
            let _ = native_hwnd;
            None
        };

        let config = PlatformConfig {
            dbus_name: "moemusic",
            display_name: "moeMusic",
            hwnd,
        };

        let created =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| MediaControls::new(config)))
                .map_err(|_| {
                let msg =
                    "OS media controls initialization panicked; continuing without SMTC/MPRIS"
                        .to_owned();
                crate::log_warn!(LogCategory::Media, "MEDIA/OS", "{msg}");
                CoreError::Media(msg)
            })?;

        let mut controls = created.map_err(|err| {
            let msg = format!("OS media controls unavailable: {err:?}");
            crate::log_warn!(LogCategory::Media, "MEDIA/OS", "{msg}");
            CoreError::Media(msg)
        })?;

        controls
            .attach(move |event: MediaControlEvent| {
                let action = match event {
                    MediaControlEvent::Play => Some(MediaAction::Play),
                    MediaControlEvent::Pause => Some(MediaAction::Pause),
                    MediaControlEvent::Toggle => Some(MediaAction::Toggle),
                    MediaControlEvent::Stop => Some(MediaAction::Stop),
                    MediaControlEvent::Next => Some(MediaAction::Next),
                    MediaControlEvent::Previous => Some(MediaAction::Previous),
                    MediaControlEvent::SetPosition(MediaPosition(dur)) => {
                        Some(MediaAction::SeekAbsolute(dur.as_secs_f64()))
                    }
                    MediaControlEvent::Seek(SeekDirection::Forward) => {
                        Some(MediaAction::SeekRelative(5.0))
                    }
                    MediaControlEvent::Seek(SeekDirection::Backward) => {
                        Some(MediaAction::SeekRelative(-5.0))
                    }
                    MediaControlEvent::SeekBy(SeekDirection::Forward, dur) => {
                        Some(MediaAction::SeekRelative(dur.as_secs_f64()))
                    }
                    MediaControlEvent::SeekBy(SeekDirection::Backward, dur) => {
                        Some(MediaAction::SeekRelative(-dur.as_secs_f64()))
                    }
                    MediaControlEvent::SetVolume(vol) => {
                        Some(MediaAction::SetVolume((vol as f32).clamp(0.0, 1.0)))
                    }
                    _ => None,
                };
                if let Some(act) = action {
                    let _ = action_tx.send(act);
                }
            })
            .map_err(|err| {
                let msg = format!("failed to attach OS media listener: {err:?}");
                crate::log_warn!(LogCategory::Media, "MEDIA/OS", "{msg}");
                CoreError::Media(msg)
            })?;

        let cover_cache_dir = project_dirs()
            .map(|d| d.cache_dir().to_path_buf())
            .unwrap_or_else(|| std::env::temp_dir().join("moemusic-cache"));

        crate::log_info!(
            LogCategory::Media,
            "MEDIA/OS",
            "OS media controls initialized (Now Playing / MPRIS2)"
        );

        Ok(Self {
            controls,
            cover_cache_dir,
            last_track_id: None,
            last_cover_path: None,
        })
    }

    /// Publishes track metadata and cover art URL (only extracting cover bytes on track change).
    pub fn update_track(&mut self, track: Option<&TrackMeta>) {
        let Some(tr) = track else {
            self.last_track_id = None;
            let _ = self.controls.set_metadata(MediaMetadata::default());
            return;
        };

        let same_track = self.last_track_id.as_deref() == Some(tr.id.as_str());
        let cover_url = if same_track {
            self.last_cover_path
                .as_deref()
                .and_then(|p| url::Url::from_file_path(p).ok())
                .map(|u| u.to_string())
        } else {
            self.last_track_id = Some(tr.id.as_str().to_owned());
            self.write_now_playing_cover(Path::new(&tr.path_or_uri))
        };

        let duration = tr
            .duration_secs
            .filter(|&d| d.is_finite() && d > 0.0)
            .map(Duration::from_secs_f64);

        let metadata = MediaMetadata {
            title: Some(&tr.title),
            artist: Some(&tr.artist),
            album: tr.album.as_deref(),
            cover_url: cover_url.as_deref(),
            duration,
        };

        if let Err(err) = self.controls.set_metadata(metadata) {
            crate::log_warn!(
                LogCategory::Media,
                "MEDIA/OS",
                "set_metadata failed: {err:?}"
            );
        }
    }

    /// Updates playback state and position anchor.
    ///
    /// Call ONLY on state transitions (play/pause/stop/track change/seek), NOT every 60ms tick,
    /// because macOS Now Playing and MPRIS2 interpolate elapsed time automatically.
    pub fn update_playback(&mut self, status: PlaybackStatus, position_secs: f64) {
        let safe_pos = if position_secs.is_finite() && position_secs > 0.0 {
            position_secs
        } else {
            0.0
        };
        let progress = Some(MediaPosition(Duration::from_secs_f64(safe_pos)));
        let playback = match status {
            PlaybackStatus::Playing => MediaPlayback::Playing { progress },
            PlaybackStatus::Paused | PlaybackStatus::Buffering => {
                MediaPlayback::Paused { progress }
            }
            PlaybackStatus::Stopped => MediaPlayback::Stopped,
        };
        if let Err(err) = self.controls.set_playback(playback) {
            crate::log_warn!(
                LogCategory::Media,
                "MEDIA/OS",
                "set_playback failed: {err:?}"
            );
        }
    }

    /// Resets playback to stopped and removes temporary cover artwork files.
    pub fn clear_and_cleanup(&mut self) {
        let _ = self.controls.set_playback(MediaPlayback::Stopped);
        let _ = self.controls.set_metadata(MediaMetadata::default());
        self.remove_cover_files();
        self.last_track_id = None;
        self.last_cover_path = None;
    }

    fn write_now_playing_cover(&mut self, track_path: &Path) -> Option<String> {
        self.remove_cover_files();
        self.last_cover_path = None;

        let bytes = extract_cover_bytes(track_path)?;
        let ext = detect_cover_extension(&bytes);
        let _ = std::fs::create_dir_all(&self.cover_cache_dir);
        let file_path = self
            .cover_cache_dir
            .join(format!("now_playing_cover.{ext}"));
        std::fs::write(&file_path, &bytes).ok()?;
        let url_str = url::Url::from_file_path(&file_path).ok()?.to_string();
        self.last_cover_path = Some(file_path);
        Some(url_str)
    }

    fn remove_cover_files(&self) {
        for ext in ["jpg", "png", "webp"] {
            let p = self
                .cover_cache_dir
                .join(format!("now_playing_cover.{ext}"));
            let _ = std::fs::remove_file(p);
        }
    }
}

impl Drop for OsMediaControls {
    fn drop(&mut self) {
        self.clear_and_cleanup();
    }
}

fn detect_cover_extension(bytes: &[u8]) -> &'static str {
    if bytes.starts_with(&[0x89, b'P', b'N', b'G']) {
        "png"
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        "webp"
    } else {
        "jpg"
    }
}
