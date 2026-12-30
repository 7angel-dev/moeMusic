use thiserror::Error;

/// Core domain and infrastructure errors for moeMusic.
#[derive(Debug, Error)]
pub enum CoreError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("TOML configuration error: {0}")]
    ConfigToml(String),

    #[error("invalid path or filename: {0}")]
    InvalidPath(String),

    #[error("audio engine error: {0}")]
    Audio(String),

    #[error("network error: {0}")]
    Network(String),

    #[error("image processing error: {0}")]
    Image(String),

    #[error("torrent error: {0}")]
    Torrent(String),

    #[error("download error: {0}")]
    Download(String),

    #[error("IPC error: {0}")]
    Ipc(String),

    #[error("media controls error: {0}")]
    Media(String),
}

pub type Result<T> = std::result::Result<T, CoreError>;
