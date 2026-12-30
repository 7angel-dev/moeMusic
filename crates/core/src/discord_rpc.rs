use std::io::{Read, Write};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

use crate::error::{CoreError, Result};
use crate::logging::LogCategory;
use crate::models::{PlaybackStatus, TrackMeta};

/// Live connection status of the pure-Rust Discord Rich Presence IPC client.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DiscordRpcStatus {
    #[default]
    Off,
    Waiting,
    Connected,
}

#[cfg(unix)]
type IpcStream = std::os::unix::net::UnixStream;
#[cfg(windows)]
type IpcStream = std::fs::File;

/// Minimal pure-Rust Discord IPC Rich Presence client (zero external SDK crates).
pub struct DiscordRpcClient {
    client_id: String,
    stream: Option<IpcStream>,
    nonce: u64,
    logged_unavailable: bool,
}

impl DiscordRpcClient {
    pub fn new(client_id: String) -> Self {
        Self {
            client_id: client_id.trim().to_owned(),
            stream: None,
            nonce: 0,
            logged_unavailable: false,
        }
    }

    pub fn client_id(&self) -> &str {
        &self.client_id
    }

    pub fn is_connected(&self) -> bool {
        self.stream.is_some()
    }

    pub fn status(&self) -> DiscordRpcStatus {
        if self.client_id.is_empty() {
            DiscordRpcStatus::Off
        } else if self.stream.is_some() {
            DiscordRpcStatus::Connected
        } else {
            DiscordRpcStatus::Waiting
        }
    }

    /// Lazily connects and performs the Discord IPC v1 handshake if not already connected.
    fn ensure_connected(&mut self) -> bool {
        if self.stream.is_some() {
            return true;
        }
        if self.client_id.is_empty() {
            return false;
        }
        match connect_discord_ipc(&self.client_id) {
            Ok(stream) => {
                self.stream = Some(stream);
                self.logged_unavailable = false;
                crate::log_info!(
                    LogCategory::Media,
                    "DISCORD",
                    "connected to local Discord IPC"
                );
                true
            }
            Err(err) => {
                if !self.logged_unavailable {
                    crate::log_info!(
                        LogCategory::Media,
                        "DISCORD",
                        "Discord IPC unavailable (will retry lazily on next track change): {err}"
                    );
                    self.logged_unavailable = true;
                }
                false
            }
        }
    }

    /// Publishes or clears "Listening to" Rich Presence activity on state transitions.
    pub fn update_presence(
        &mut self,
        track: Option<&TrackMeta>,
        status: PlaybackStatus,
        position_secs: f64,
    ) {
        if status == PlaybackStatus::Stopped || track.is_none() {
            self.clear_activity();
            return;
        }
        if !self.ensure_connected() {
            return;
        }
        self.nonce = self.nonce.wrapping_add(1);
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        let payload = build_set_activity_payload(
            std::process::id(),
            self.nonce,
            track,
            status,
            position_secs,
            now_ms,
        );
        if self.send_frame(1, &payload).is_err() {
            self.stream = None;
        }
    }

    /// Clears any active Rich Presence without blocking if disconnected.
    pub fn clear_activity(&mut self) {
        if self.stream.is_none() {
            return;
        }
        self.nonce = self.nonce.wrapping_add(1);
        let payload = build_set_activity_payload(
            std::process::id(),
            self.nonce,
            None,
            PlaybackStatus::Stopped,
            0.0,
            0,
        );
        if self.send_frame(1, &payload).is_err() {
            self.stream = None;
        }
    }

    /// Clears activity and closes the local IPC socket cleanly.
    pub fn disconnect(&mut self) {
        self.clear_activity();
        self.stream = None;
    }

    fn send_frame(&mut self, opcode: u32, payload: &Value) -> Result<()> {
        let Some(ref mut stream) = self.stream else {
            return Err(CoreError::Ipc("discord IPC not connected".to_owned()));
        };
        let frame = encode_ipc_frame(opcode, payload)?;
        stream
            .write_all(&frame)
            .map_err(|err| CoreError::Ipc(format!("discord write failed: {err}")))?;
        let _ = read_ipc_frame(stream);
        Ok(())
    }
}

/// Encodes a Discord IPC frame: little-endian `[opcode: u32, length: u32]` + UTF-8 JSON bytes.
pub fn encode_ipc_frame(opcode: u32, payload: &Value) -> Result<Vec<u8>> {
    let body = serde_json::to_vec(payload)
        .map_err(|err| CoreError::Ipc(format!("discord json encode failed: {err}")))?;
    let mut buf = Vec::with_capacity(8 + body.len());
    buf.extend_from_slice(&opcode.to_le_bytes());
    buf.extend_from_slice(&(body.len() as u32).to_le_bytes());
    buf.extend_from_slice(&body);
    Ok(buf)
}

/// Decodes a Discord IPC frame from a reader, returning `(opcode, json_value)`.
pub fn read_ipc_frame<R: Read>(reader: &mut R) -> Result<(u32, Value)> {
    let mut header = [0u8; 8];
    reader
        .read_exact(&mut header)
        .map_err(|err| CoreError::Ipc(format!("discord header read failed: {err}")))?;
    let opcode = u32::from_le_bytes([header[0], header[1], header[2], header[3]]);
    let len = u32::from_le_bytes([header[4], header[5], header[6], header[7]]) as usize;
    if len > 1024 * 1024 {
        return Err(CoreError::Ipc(format!(
            "discord frame too large: {len} bytes"
        )));
    }
    let mut body = vec![0u8; len];
    reader
        .read_exact(&mut body)
        .map_err(|err| CoreError::Ipc(format!("discord body read failed: {err}")))?;
    let val: Value = serde_json::from_slice(&body)
        .map_err(|err| CoreError::Ipc(format!("discord json decode failed: {err}")))?;
    Ok((opcode, val))
}

/// Builds a Discord `SET_ACTIVITY` JSON payload (`type: 2` = Listening to).
pub fn build_set_activity_payload(
    pid: u32,
    nonce: u64,
    track: Option<&TrackMeta>,
    status: PlaybackStatus,
    position_secs: f64,
    now_unix_ms: i64,
) -> Value {
    let activity = match track {
        Some(tr) if status != PlaybackStatus::Stopped => {
            let details = clamp_rpc_text(&tr.title, 128);
            let state = clamp_rpc_text(&format!("by {}", tr.artist), 128);
            let large_text = tr
                .album
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("moeMusic");
            let mut act = json!({
                "type": 2,
                "details": details,
                "state": state,
                "assets": {
                    "large_text": clamp_rpc_text(large_text, 128),
                }
            });
            if status == PlaybackStatus::Playing {
                let pos_ms = (position_secs.max(0.0) * 1000.0).round() as i64;
                let start_ms = now_unix_ms.saturating_sub(pos_ms);
                if let Some(dur) = tr.duration_secs.filter(|&d| d > 0.5) {
                    let dur_ms = (dur * 1000.0).round() as i64;
                    let end_ms = start_ms.saturating_add(dur_ms);
                    act["timestamps"] = json!({ "start": start_ms, "end": end_ms });
                } else {
                    act["timestamps"] = json!({ "start": start_ms });
                }
            }
            act
        }
        _ => Value::Null,
    };

    json!({
        "cmd": "SET_ACTIVITY",
        "args": {
            "pid": pid,
            "activity": activity,
        },
        "nonce": format!("moemusic-{nonce}")
    })
}

fn clamp_rpc_text(raw: &str, max_chars: usize) -> String {
    let trimmed = raw.trim();
    if trimmed.chars().count() < 2 {
        return format!("{trimmed} ");
    }
    trimmed.chars().take(max_chars).collect()
}

#[cfg(unix)]
fn connect_discord_ipc(client_id: &str) -> Result<IpcStream> {
    use std::path::PathBuf;
    use std::time::Duration;

    let mut dirs: Vec<PathBuf> = Vec::new();
    for var in ["XDG_RUNTIME_DIR", "TMPDIR", "TMP", "TEMP"] {
        if let Ok(val) = std::env::var(var)
            && !val.trim().is_empty()
        {
            let p = PathBuf::from(val);
            dirs.push(p.clone());
            dirs.push(p.join("app").join("com.discordapp.Discord"));
            dirs.push(p.join("snap.discord"));
        }
    }
    dirs.push(PathBuf::from("/tmp"));

    for dir in dirs {
        for idx in 0..10 {
            let sock = dir.join(format!("discord-ipc-{idx}"));
            if !sock.exists() {
                continue;
            }
            if let Ok(mut stream) = std::os::unix::net::UnixStream::connect(&sock) {
                let _ = stream.set_read_timeout(Some(Duration::from_millis(150)));
                let _ = stream.set_write_timeout(Some(Duration::from_millis(150)));
                let handshake = json!({ "v": 1, "client_id": client_id });
                let frame = encode_ipc_frame(0, &handshake)?;
                if stream.write_all(&frame).is_ok() && read_ipc_frame(&mut stream).is_ok() {
                    return Ok(stream);
                }
            }
        }
    }
    Err(CoreError::Ipc(
        "no local discord-ipc socket found".to_owned(),
    ))
}

#[cfg(windows)]
fn connect_discord_ipc(client_id: &str) -> Result<IpcStream> {
    use std::fs::OpenOptions;

    for idx in 0..10 {
        let pipe = format!(r"\\.\pipe\discord-ipc-{idx}");
        if let Ok(mut file) = OpenOptions::new().read(true).write(true).open(&pipe) {
            let handshake = json!({ "v": 1, "client_id": client_id });
            let frame = encode_ipc_frame(0, &handshake)?;
            if file.write_all(&frame).is_ok() && read_ipc_frame(&mut file).is_ok() {
                return Ok(file);
            }
        }
    }
    Err(CoreError::Ipc(
        "no local discord-ipc named pipe found".to_owned(),
    ))
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;
    use crate::models::{AudioFormat, SourceKind, TrackId};

    #[test]
    fn encodes_and_decodes_discord_ipc_frames() {
        let payload = json!({ "v": 1, "client_id": "123456789" });
        let bytes = encode_ipc_frame(0, &payload).unwrap();
        assert!(bytes.len() > 8);
        let mut cursor = Cursor::new(bytes);
        let (op, decoded) = read_ipc_frame(&mut cursor).unwrap();
        assert_eq!(op, 0);
        assert_eq!(decoded["v"], 1);
        assert_eq!(decoded["client_id"], "123456789");
    }

    #[test]
    fn formats_set_activity_listening_payload_for_playing_and_paused() {
        let track = TrackMeta {
            id: TrackId::from("t1"),
            title: "Nightcall".to_owned(),
            artist: "Kavinsky".to_owned(),
            album_artist: None,
            album: Some("OutRun".to_owned()),
            track_number: Some(1),
            disc_number: None,
            year: Some(2013),
            duration_secs: Some(258.0),
            format: AudioFormat::Flac,
            bitrate_kbps: Some(950),
            sample_rate_hz: Some(44_100),
            path_or_uri: "/music/nightcall.flac".to_owned(),
            source: SourceKind::Local,
            has_cover: true,
            has_lyrics: true,
        };

        let playing = build_set_activity_payload(
            42,
            1,
            Some(&track),
            PlaybackStatus::Playing,
            60.0,
            1_700_000_060_000,
        );
        assert_eq!(playing["cmd"], "SET_ACTIVITY");
        assert_eq!(playing["args"]["activity"]["type"], 2);
        assert_eq!(playing["args"]["activity"]["details"], "Nightcall");
        assert_eq!(playing["args"]["activity"]["state"], "by Kavinsky");
        assert_eq!(
            playing["args"]["activity"]["timestamps"]["start"],
            1_700_000_000_000i64
        );
        assert_eq!(
            playing["args"]["activity"]["timestamps"]["end"],
            1_700_000_258_000i64
        );

        let paused = build_set_activity_payload(
            42,
            2,
            Some(&track),
            PlaybackStatus::Paused,
            60.0,
            1_700_000_060_000,
        );
        assert_eq!(paused["args"]["activity"]["type"], 2);
        assert!(paused["args"]["activity"]["timestamps"].is_null());

        let cleared =
            build_set_activity_payload(42, 3, None, PlaybackStatus::Stopped, 0.0, 1_700_000_000);
        assert!(cleared["args"]["activity"].is_null());
    }
}
