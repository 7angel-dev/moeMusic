use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

use crate::config::project_dirs;
use crate::error::{CoreError, Result};
use crate::logging::LogCategory;
use crate::models::RepeatMode;

const SESSION_FILE_NAME: &str = "session.json";
static SESSION_TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Sleep timer mode selected by the user.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SleepTimerMode {
    #[default]
    Off,
    Minutes(u32),
    EndOfTrack,
}

/// Live snapshot of the sleep timer for UI rendering.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct SleepTimerSnapshot {
    pub mode: SleepTimerMode,
    pub remaining_secs: Option<f64>,
}

/// Persisted playback session restored on startup when `restore_session` is enabled.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PlaybackSessionState {
    pub queue_paths: Vec<PathBuf>,
    pub current_index: Option<usize>,
    pub position_secs: f64,
    pub repeat: RepeatMode,
    pub shuffle: bool,
    pub volume: f32,
    pub muted: bool,
}

impl Default for PlaybackSessionState {
    fn default() -> Self {
        Self {
            queue_paths: Vec::new(),
            current_index: None,
            position_secs: 0.0,
            repeat: RepeatMode::Off,
            shuffle: false,
            volume: crate::config::DEFAULT_VOLUME,
            muted: false,
        }
    }
}

impl PlaybackSessionState {
    /// Returns the default `session.json` path inside the platform data directory.
    pub fn default_path() -> PathBuf {
        project_dirs()
            .map(|dirs| dirs.data_dir().join(SESSION_FILE_NAME))
            .unwrap_or_else(|| {
                std::env::temp_dir()
                    .join("moemusic-data")
                    .join(SESSION_FILE_NAME)
            })
    }

    /// Loads the saved session from the default path, returning `None` if absent or corrupt.
    pub fn load_default() -> Option<Self> {
        Self::load_from(&Self::default_path())
    }

    /// Loads a saved session from `path`, returning `None` if missing or unreadable.
    pub fn load_from(path: &Path) -> Option<Self> {
        let raw = match std::fs::read_to_string(path) {
            Ok(s) => s,
            Err(err) => {
                if err.kind() != std::io::ErrorKind::NotFound {
                    crate::log_warn!(
                        LogCategory::System,
                        "SESSION",
                        "failed to read {}: {err}",
                        path.display()
                    );
                }
                return None;
            }
        };
        if raw.trim().is_empty() {
            return None;
        }
        match serde_json::from_str::<Self>(&raw) {
            Ok(mut state) => {
                if !state.position_secs.is_finite() || state.position_secs < 0.0 {
                    state.position_secs = 0.0;
                }
                state.volume = if state.volume.is_finite() {
                    state.volume.clamp(0.0, 1.0)
                } else {
                    crate::config::DEFAULT_VOLUME
                };
                Some(state)
            }
            Err(err) => {
                crate::log_warn!(
                    LogCategory::System,
                    "SESSION",
                    "corrupt session file {} ignored: {err}",
                    path.display()
                );
                None
            }
        }
    }

    /// Atomically saves the session to the default path.
    pub fn save_default(&self) -> Result<()> {
        self.save_atomic(&Self::default_path())
    }

    /// Atomically persists the session JSON via temp file + rename.
    pub fn save_atomic(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }

        let payload = serde_json::to_string_pretty(self)
            .map_err(|err| CoreError::Io(std::io::Error::other(err)))?;

        let nonce = SESSION_TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let tmp_name = format!(
            ".{}.tmp-{}-{}",
            path.file_name()
                .and_then(|n| n.to_str())
                .unwrap_or(SESSION_FILE_NAME),
            std::process::id(),
            nonce
        );
        let tmp_path = path.with_file_name(tmp_name);
        std::fs::write(&tmp_path, payload.as_bytes())?;
        if let Err(err) = std::fs::rename(&tmp_path, path) {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(CoreError::Io(err));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrips_session_atomically_and_handles_missing_or_corrupt() {
        let dir =
            std::env::temp_dir().join(format!("moemusic-session-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("session.json");

        assert!(PlaybackSessionState::load_from(&path).is_none());

        let original = PlaybackSessionState {
            queue_paths: vec![
                PathBuf::from("/music/a.flac"),
                PathBuf::from("/music/b.mp3"),
            ],
            current_index: Some(1),
            position_secs: 74.25,
            repeat: RepeatMode::All,
            shuffle: true,
            volume: 0.72,
            muted: false,
        };
        original.save_atomic(&path).unwrap();

        let loaded = PlaybackSessionState::load_from(&path).unwrap();
        assert_eq!(loaded, original);

        // Corrupt JSON degrades gracefully to None without panicking.
        std::fs::write(&path, "{not valid json").unwrap();
        assert!(PlaybackSessionState::load_from(&path).is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
