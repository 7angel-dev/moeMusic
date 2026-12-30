use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::{mpsc, oneshot};

use crate::config::project_dirs;
use crate::error::{CoreError, Result};
use crate::logging::LogCategory;
use crate::models::{PlaybackStatus, RepeatMode, TrackMeta};

const IPC_CLIENT_TIMEOUT: Duration = Duration::from_millis(1500);
const IPC_STALE_PING_TIMEOUT: Duration = Duration::from_millis(150);

/// Parsed seek specification for CLI `seek` command.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SeekSpec {
    Absolute(f64),
    Relative(f64),
}

/// Parses seek targets such as `"90"`, `"1:30"`, `"+10"`, or `"-5.5"`.
pub fn parse_seek_spec(raw: &str) -> Result<SeekSpec> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(CoreError::Ipc("empty seek specification".to_owned()));
    }

    if let Some(rest) = trimmed.strip_prefix('+') {
        let secs = parse_seconds_or_mmss(rest)?;
        return Ok(SeekSpec::Relative(secs));
    }
    if let Some(rest) = trimmed.strip_prefix('-') {
        let secs = parse_seconds_or_mmss(rest)?;
        return Ok(SeekSpec::Relative(-secs));
    }

    let secs = parse_seconds_or_mmss(trimmed)?;
    Ok(SeekSpec::Absolute(secs))
}

fn parse_seconds_or_mmss(raw: &str) -> Result<f64> {
    let s = raw.trim();
    if let Some((min_str, sec_str)) = s.split_once(':') {
        let mins: f64 = min_str
            .trim()
            .parse()
            .map_err(|_| CoreError::Ipc(format!("invalid minutes in '{raw}'")))?;
        let secs: f64 = sec_str
            .trim()
            .parse()
            .map_err(|_| CoreError::Ipc(format!("invalid seconds in '{raw}'")))?;
        if !mins.is_finite() || !secs.is_finite() || mins < 0.0 || secs < 0.0 {
            return Err(CoreError::Ipc(format!("invalid seek time '{raw}'")));
        }
        return Ok(mins * 60.0 + secs);
    }

    let secs: f64 = s
        .parse()
        .map_err(|_| CoreError::Ipc(format!("invalid seek time '{raw}'")))?;
    if !secs.is_finite() || secs < 0.0 {
        return Err(CoreError::Ipc(format!("invalid seek time '{raw}'")));
    }
    Ok(secs)
}

/// Snapshot of active player status returned over local IPC.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PlayerStatusSnapshot {
    pub status: PlaybackStatus,
    pub current_track: Option<TrackMeta>,
    pub position_secs: f64,
    pub duration_secs: f64,
    pub volume: f32,
    pub muted: bool,
    pub repeat: RepeatMode,
    pub shuffle: bool,
    pub queue_len: usize,
    pub queue_index: Option<usize>,
}

/// Newline-delimited JSON IPC request sent from CLI to a running `moeMusic` instance.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum IpcRequest {
    Ping,
    Status,
    Play,
    Pause,
    Toggle,
    Stop,
    Next,
    Prev,
    SeekAbsolute { position_secs: f64 },
    SeekRelative { delta_secs: f64 },
    SetVolume { volume: f32 },
    ToggleMute,
    CycleRepeat,
    ToggleShuffle,
    PlayPaths { paths: Vec<PathBuf>, enqueue: bool },
    GetQueue,
}

/// Newline-delimited JSON IPC response returned by the running `moeMusic` instance.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum IpcResponse {
    Ok {
        message: String,
    },
    Status(Box<PlayerStatusSnapshot>),
    Queue {
        current_index: Option<usize>,
        items: Vec<TrackMeta>,
    },
    Error(String),
}

/// Incoming IPC request paired with its oneshot reply channel.
pub struct IpcIncoming {
    pub request: IpcRequest,
    pub reply: oneshot::Sender<IpcResponse>,
}

/// Returns the default local IPC endpoint path.
///
/// On Unix (macOS / Linux): `$XDG_RUNTIME_DIR/moemusic.sock` when available,
/// otherwise `<cache_dir>/moemusic.sock`.
/// On Windows: `<cache_dir>/ipc_port.txt`.
pub fn default_ipc_socket_path() -> PathBuf {
    #[cfg(unix)]
    {
        if let Ok(runtime_dir) = std::env::var("XDG_RUNTIME_DIR") {
            let p = PathBuf::from(runtime_dir);
            if p.is_dir() {
                return p.join("moemusic.sock");
            }
        }
        project_dirs()
            .map(|d| d.cache_dir().join("moemusic.sock"))
            .unwrap_or_else(|| std::env::temp_dir().join("moemusic.sock"))
    }
    #[cfg(windows)]
    {
        project_dirs()
            .map(|d| d.cache_dir().join("ipc_port.txt"))
            .unwrap_or_else(|| std::env::temp_dir().join("moemusic-ipc-port.txt"))
    }
}

/// Running local IPC server handle (cleans up its socket file on drop/shutdown).
pub struct IpcServer {
    endpoint: PathBuf,
    abort_handle: tokio::task::AbortHandle,
}

impl IpcServer {
    /// Binds the IPC server at `default_ipc_socket_path()`.
    ///
    /// Returns `Ok(None)` if another live `moeMusic` instance already owns the socket.
    pub async fn bind_default(
        handler_tx: mpsc::UnboundedSender<IpcIncoming>,
    ) -> Result<Option<Self>> {
        Self::bind_at(default_ipc_socket_path(), handler_tx).await
    }

    /// Binds the IPC server at an explicit socket/port-file path with stale-socket recovery.
    ///
    /// Returns `Ok(None)` if another live instance responds to `Ping` within 150 ms.
    pub async fn bind_at(
        endpoint: PathBuf,
        handler_tx: mpsc::UnboundedSender<IpcIncoming>,
    ) -> Result<Option<Self>> {
        if let Some(parent) = endpoint.parent() {
            tokio::fs::create_dir_all(parent)
                .await
                .map_err(CoreError::Io)?;
        }

        // Stale socket recovery: probe existing endpoint before unlinking.
        if endpoint.exists() {
            let alive = tokio::time::timeout(
                IPC_STALE_PING_TIMEOUT,
                IpcClient::send_to(&endpoint, &IpcRequest::Ping),
            )
            .await
            .is_ok_and(|res| res.is_ok());

            if alive {
                crate::log_info!(
                    LogCategory::System,
                    "IPC",
                    "another live moeMusic instance already owns {}; skipping IPC bind",
                    endpoint.display()
                );
                return Ok(None);
            }

            let _ = tokio::fs::remove_file(&endpoint).await;
        }

        #[cfg(unix)]
        {
            let listener = tokio::net::UnixListener::bind(&endpoint).map_err(|err| {
                CoreError::Ipc(format!("failed to bind {}: {err}", endpoint.display()))
            })?;
            crate::log_info!(
                LogCategory::System,
                "IPC",
                "listening on {}",
                endpoint.display()
            );

            let task = tokio::spawn(async move {
                loop {
                    let Ok((stream, _)) = listener.accept().await else {
                        break;
                    };
                    let tx = handler_tx.clone();
                    tokio::spawn(handle_ipc_stream(stream, tx));
                }
            });

            Ok(Some(Self {
                endpoint,
                abort_handle: task.abort_handle(),
            }))
        }

        #[cfg(windows)]
        {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
                .await
                .map_err(|err| CoreError::Ipc(format!("failed to bind TCP IPC: {err}")))?;
            let port = listener.local_addr().map_err(CoreError::Io)?.port();
            tokio::fs::write(&endpoint, port.to_string().as_bytes())
                .await
                .map_err(CoreError::Io)?;
            crate::log_info!(
                LogCategory::System,
                "IPC",
                "listening on 127.0.0.1:{port} ({})",
                endpoint.display()
            );

            let task = tokio::spawn(async move {
                loop {
                    let Ok((stream, _)) = listener.accept().await else {
                        break;
                    };
                    let tx = handler_tx.clone();
                    tokio::spawn(handle_ipc_stream(stream, tx));
                }
            });

            Ok(Some(Self {
                endpoint,
                abort_handle: task.abort_handle(),
            }))
        }
    }

    pub fn endpoint(&self) -> &Path {
        &self.endpoint
    }

    pub fn shutdown(self) {
        drop(self);
    }
}

impl Drop for IpcServer {
    fn drop(&mut self) {
        self.abort_handle.abort();
        let _ = std::fs::remove_file(&self.endpoint);
    }
}

async fn handle_ipc_stream<S>(stream: S, handler_tx: mpsc::UnboundedSender<IpcIncoming>)
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let (read_half, mut write_half) = tokio::io::split(stream);
    let mut reader = BufReader::new(read_half);
    let mut line = String::new();

    if reader.read_line(&mut line).await.unwrap_or(0) == 0 {
        return;
    }

    let response = match serde_json::from_str::<IpcRequest>(line.trim()) {
        Ok(IpcRequest::Ping) => IpcResponse::Ok {
            message: "pong".to_owned(),
        },
        Ok(req) => {
            let (reply_tx, reply_rx) = oneshot::channel();
            if handler_tx
                .send(IpcIncoming {
                    request: req,
                    reply: reply_tx,
                })
                .is_err()
            {
                IpcResponse::Error("player backend unavailable".to_owned())
            } else {
                tokio::time::timeout(IPC_CLIENT_TIMEOUT, reply_rx)
                    .await
                    .ok()
                    .and_then(|r| r.ok())
                    .unwrap_or_else(|| IpcResponse::Error("player backend timed out".to_owned()))
            }
        }
        Err(err) => IpcResponse::Error(format!("invalid IPC request: {err}")),
    };

    if let Ok(mut encoded) = serde_json::to_string(&response) {
        encoded.push('\n');
        let _ = write_half.write_all(encoded.as_bytes()).await;
        let _ = write_half.flush().await;
    }
}

/// Client for sending one-shot JSON IPC commands to a running `moeMusic` instance.
pub struct IpcClient;

impl IpcClient {
    /// Sends `request` to the default IPC socket path.
    pub async fn send(request: &IpcRequest) -> Result<IpcResponse> {
        Self::send_to(&default_ipc_socket_path(), request).await
    }

    /// Sends `request` to an explicit IPC socket/port-file path with a 1.5s timeout.
    pub async fn send_to(endpoint: &Path, request: &IpcRequest) -> Result<IpcResponse> {
        tokio::time::timeout(IPC_CLIENT_TIMEOUT, send_raw(endpoint, request))
            .await
            .map_err(|_| CoreError::Ipc("IPC request timed out".to_owned()))?
    }
}

async fn send_raw(endpoint: &Path, request: &IpcRequest) -> Result<IpcResponse> {
    let mut payload = serde_json::to_string(request)
        .map_err(|e| CoreError::Ipc(format!("failed to encode IPC request: {e}")))?;
    payload.push('\n');

    #[cfg(unix)]
    let stream = tokio::net::UnixStream::connect(endpoint)
        .await
        .map_err(|err| {
            CoreError::Ipc(format!(
                "no active moeMusic instance at {}: {err}",
                endpoint.display()
            ))
        })?;

    #[cfg(windows)]
    let stream = {
        let port_str = tokio::fs::read_to_string(endpoint).await.map_err(|err| {
            CoreError::Ipc(format!(
                "no active moeMusic instance at {}: {err}",
                endpoint.display()
            ))
        })?;
        let port: u16 = port_str
            .trim()
            .parse()
            .map_err(|_| CoreError::Ipc("invalid IPC port file".to_owned()))?;
        tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .map_err(|err| CoreError::Ipc(format!("failed to connect to IPC port {port}: {err}")))?
    };

    let (read_half, mut write_half) = tokio::io::split(stream);
    write_half
        .write_all(payload.as_bytes())
        .await
        .map_err(CoreError::Io)?;
    write_half.flush().await.map_err(CoreError::Io)?;

    let mut reader = BufReader::new(read_half);
    let mut line = String::new();
    let n = reader.read_line(&mut line).await.map_err(CoreError::Io)?;
    if n == 0 {
        return Err(CoreError::Ipc("IPC server closed connection".to_owned()));
    }

    serde_json::from_str::<IpcResponse>(line.trim())
        .map_err(|err| CoreError::Ipc(format!("invalid IPC response: {err}")))
}

#[cfg(test)]
mod tests {
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::*;

    fn temp_socket_path(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        std::env::temp_dir().join(format!(
            "moemusic-ipc-{tag}-{}-{nanos}.sock",
            std::process::id()
        ))
    }

    #[test]
    fn parses_absolute_and_relative_seek_specs() {
        assert_eq!(parse_seek_spec("90").unwrap(), SeekSpec::Absolute(90.0));
        assert_eq!(parse_seek_spec("1:30").unwrap(), SeekSpec::Absolute(90.0));
        assert_eq!(parse_seek_spec("+10").unwrap(), SeekSpec::Relative(10.0));
        assert_eq!(parse_seek_spec("-5.5").unwrap(), SeekSpec::Relative(-5.5));
        assert!(parse_seek_spec("").is_err());
        assert!(parse_seek_spec("abc").is_err());
    }

    #[tokio::test]
    async fn ipc_client_server_roundtrip_stale_recovery_and_cleanup() {
        let sock = temp_socket_path("roundtrip");

        // Create a stale socket placeholder file to verify stale-socket recovery.
        std::fs::write(&sock, b"stale").unwrap();
        assert!(sock.exists());

        let (tx, mut rx) = mpsc::unbounded_channel::<IpcIncoming>();
        let server = IpcServer::bind_at(sock.clone(), tx)
            .await
            .unwrap()
            .expect("should recover stale socket and bind");

        let responder = tokio::spawn(async move {
            while let Some(inc) = rx.recv().await {
                let resp = match inc.request {
                    IpcRequest::Status => IpcResponse::Status(Box::new(PlayerStatusSnapshot {
                        status: PlaybackStatus::Playing,
                        position_secs: 42.0,
                        duration_secs: 180.0,
                        volume: 0.75,
                        ..Default::default()
                    })),
                    IpcRequest::Toggle => IpcResponse::Ok {
                        message: "toggled".to_owned(),
                    },
                    IpcRequest::SeekRelative { delta_secs } => IpcResponse::Ok {
                        message: format!("seeked {delta_secs:+.1}s"),
                    },
                    _ => IpcResponse::Ok {
                        message: "ok".to_owned(),
                    },
                };
                let _ = inc.reply.send(resp);
            }
        });

        // Ping must succeed.
        let ping = IpcClient::send_to(&sock, &IpcRequest::Ping).await.unwrap();
        assert!(matches!(ping, IpcResponse::Ok { ref message } if message == "pong"));

        // Second bind while live must NOT steal the socket.
        let (tx2, _rx2) = mpsc::unbounded_channel::<IpcIncoming>();
        let second = IpcServer::bind_at(sock.clone(), tx2).await.unwrap();
        assert!(second.is_none());

        // Status, Toggle, SeekRelative roundtrips.
        let st = IpcClient::send_to(&sock, &IpcRequest::Status)
            .await
            .unwrap();
        assert!(matches!(
            st,
            IpcResponse::Status(ref snap) if snap.status == PlaybackStatus::Playing && (snap.position_secs - 42.0).abs() < 1e-6
        ));

        let tog = IpcClient::send_to(&sock, &IpcRequest::Toggle)
            .await
            .unwrap();
        assert!(matches!(tog, IpcResponse::Ok { ref message } if message == "toggled"));

        let seek = IpcClient::send_to(&sock, &IpcRequest::SeekRelative { delta_secs: -5.5 })
            .await
            .unwrap();
        assert!(matches!(seek, IpcResponse::Ok { ref message } if message == "seeked -5.5s"));

        // Shutdown must unlink the socket cleanly.
        server.shutdown();
        responder.abort();
        assert!(!sock.exists());
    }
}
