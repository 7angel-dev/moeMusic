use std::path::PathBuf;
use std::process::Stdio;

use tokio::io::AsyncWriteExt;
#[cfg(target_os = "macos")]
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::sync::mpsc;

use crate::config::project_dirs;
use crate::error::{CoreError, Result};
use crate::http::HttpClient;
use crate::logging::LogCategory;

/// Live progress update emitted while installing an optional runtime tool.
#[derive(Debug, Clone)]
pub struct ToolInstallProgress {
    pub tool: String,
    pub percent: f32,
    pub message: String,
}

/// Returns the managed binary directory (`<data_dir>/bin`) for user-consented tool installs.
pub fn managed_tools_dir() -> PathBuf {
    project_dirs()
        .map(|d| d.data_dir().join("bin"))
        .unwrap_or_else(|| std::env::temp_dir().join("moemusic-bin"))
}

fn ytdlp_release_url() -> &'static str {
    #[cfg(target_os = "macos")]
    {
        "https://github.com/yt-dlp/yt-dlp/releases/latest/download/yt-dlp_macos"
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        "https://github.com/yt-dlp/yt-dlp/releases/latest/download/yt-dlp_linux_aarch64"
    }
    #[cfg(all(target_os = "linux", not(target_arch = "aarch64")))]
    {
        "https://github.com/yt-dlp/yt-dlp/releases/latest/download/yt-dlp_linux"
    }
    #[cfg(target_os = "windows")]
    {
        "https://github.com/yt-dlp/yt-dlp/releases/latest/download/yt-dlp.exe"
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        "https://github.com/yt-dlp/yt-dlp/releases/latest/download/yt-dlp"
    }
}

fn ytdlp_binary_name() -> &'static str {
    #[cfg(target_os = "windows")]
    {
        "yt-dlp.exe"
    }
    #[cfg(not(target_os = "windows"))]
    {
        "yt-dlp"
    }
}

/// Downloads the official standalone `yt-dlp` binary into `managed_tools_dir()`,
/// sets executable permissions on Unix, and verifies `--version`.
pub async fn install_ytdlp(
    http: &HttpClient,
    progress_tx: Option<mpsc::UnboundedSender<ToolInstallProgress>>,
) -> Result<PathBuf> {
    let dir = managed_tools_dir();
    tokio::fs::create_dir_all(&dir)
        .await
        .map_err(CoreError::Io)?;

    let url = ytdlp_release_url();
    let final_path = dir.join(ytdlp_binary_name());
    let tmp_path = dir.join(format!(".yt-dlp.{}.tmp", std::process::id()));

    crate::log_info!(
        LogCategory::System,
        "INSTALL",
        "downloading yt-dlp from {url} -> {}",
        final_path.display()
    );
    if let Some(ref tx) = progress_tx {
        let _ = tx.send(ToolInstallProgress {
            tool: "yt-dlp".to_owned(),
            percent: 0.0,
            message: "Connecting to GitHub...".to_owned(),
        });
    }

    let mut resp = http.get(url).send().await.map_err(|err| {
        crate::log_error!(
            LogCategory::System,
            "INSTALL",
            "yt-dlp download request failed: {err}"
        );
        CoreError::Network(format!("yt-dlp download failed: {err}"))
    })?;

    if !resp.status().is_success() {
        let code = resp.status().as_u16();
        crate::log_error!(
            LogCategory::System,
            "INSTALL",
            "yt-dlp download returned HTTP {code}"
        );
        return Err(CoreError::Network(format!(
            "yt-dlp download returned HTTP {code}"
        )));
    }

    let total = resp.content_length().unwrap_or(0);
    let mut downloaded = 0u64;
    let mut file = tokio::fs::File::create(&tmp_path)
        .await
        .map_err(CoreError::Io)?;

    while let Some(chunk) = resp.chunk().await.map_err(|err| {
        crate::log_error!(
            LogCategory::System,
            "INSTALL",
            "yt-dlp stream read error: {err}"
        );
        CoreError::Network(format!("yt-dlp stream error: {err}"))
    })? {
        file.write_all(&chunk).await.map_err(CoreError::Io)?;
        downloaded += chunk.len() as u64;
        if let Some(ref tx) = progress_tx {
            let pct = if total > 0 {
                (downloaded as f32 / total as f32 * 95.0).clamp(0.0, 95.0)
            } else {
                50.0
            };
            let _ = tx.send(ToolInstallProgress {
                tool: "yt-dlp".to_owned(),
                percent: pct,
                message: format!("Downloading yt-dlp {:.0}%", pct),
            });
        }
    }

    file.flush().await.map_err(CoreError::Io)?;
    drop(file);

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let perms = std::fs::Permissions::from_mode(0o755);
        tokio::fs::set_permissions(&tmp_path, perms)
            .await
            .map_err(CoreError::Io)?;
    }

    tokio::fs::rename(&tmp_path, &final_path)
        .await
        .map_err(CoreError::Io)?;

    if let Some(ref tx) = progress_tx {
        let _ = tx.send(ToolInstallProgress {
            tool: "yt-dlp".to_owned(),
            percent: 98.0,
            message: "Verifying yt-dlp --version...".to_owned(),
        });
    }

    let ver_out = crate::process::hidden_tokio_command(&final_path)
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .await
        .map_err(|err| {
            crate::log_error!(
                LogCategory::System,
                "INSTALL",
                "failed to execute installed yt-dlp: {err}"
            );
            CoreError::Download(format!("installed yt-dlp failed to start: {err}"))
        })?;

    if !ver_out.status.success() {
        let stderr = String::from_utf8_lossy(&ver_out.stderr);
        crate::log_error!(
            LogCategory::System,
            "INSTALL",
            "installed yt-dlp --version failed ({}): {}",
            ver_out.status,
            stderr.trim()
        );
        return Err(CoreError::Download(format!(
            "yt-dlp verification failed ({})",
            ver_out.status
        )));
    }

    let version = String::from_utf8_lossy(&ver_out.stdout).trim().to_owned();
    crate::log_info!(
        LogCategory::System,
        "INSTALL",
        "installed yt-dlp {version} at {}",
        final_path.display()
    );
    if let Some(ref tx) = progress_tx {
        let _ = tx.send(ToolInstallProgress {
            tool: "yt-dlp".to_owned(),
            percent: 100.0,
            message: format!("Installed yt-dlp {version}"),
        });
    }

    Ok(final_path)
}

/// Installs `ffmpeg` with explicit user consent when a supported local package manager
/// (e.g. Homebrew on macOS) is available, or returns a clear actionable install command.
pub async fn install_ffmpeg(
    progress_tx: Option<mpsc::UnboundedSender<ToolInstallProgress>>,
) -> Result<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        let Some(brew) = find_brew() else {
            return Err(CoreError::Download(
                "Homebrew not found. Install Homebrew (https://brew.sh) then run: brew install ffmpeg"
                    .to_owned(),
            ));
        };

        crate::log_info!(
            LogCategory::System,
            "INSTALL",
            "running {} install ffmpeg",
            brew.display()
        );
        if let Some(ref tx) = progress_tx {
            let _ = tx.send(ToolInstallProgress {
                tool: "ffmpeg".to_owned(),
                percent: 15.0,
                message: "Running brew install ffmpeg...".to_owned(),
            });
        }

        let mut child = crate::process::hidden_tokio_command(&brew)
            .args(["install", "ffmpeg"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|err| CoreError::Download(format!("failed to start brew: {err}")))?;

        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let mut out_lines = stdout.map(|s| BufReader::new(s).lines());
        let mut err_lines = stderr.map(|s| BufReader::new(s).lines());
        let mut out_done = out_lines.is_none();
        let mut err_done = err_lines.is_none();
        let mut last_err = String::new();

        while !out_done || !err_done {
            tokio::select! {
                res = async {
                    match out_lines.as_mut() {
                        Some(lines) => lines.next_line().await,
                        None => std::future::pending().await,
                    }
                }, if !out_done => {
                    match res {
                        Ok(Some(line)) => {
                            let trimmed = line.trim();
                            if !trimmed.is_empty() {
                                crate::log_info!(LogCategory::System, "BREW", "{trimmed}");
                                if let Some(ref tx) = progress_tx {
                                    let _ = tx.send(ToolInstallProgress {
                                        tool: "ffmpeg".to_owned(),
                                        percent: 55.0,
                                        message: trimmed.to_owned(),
                                    });
                                }
                            }
                        }
                        _ => out_done = true,
                    }
                }
                res = async {
                    match err_lines.as_mut() {
                        Some(lines) => lines.next_line().await,
                        None => std::future::pending().await,
                    }
                }, if !err_done => {
                    match res {
                        Ok(Some(line)) => {
                            let trimmed = line.trim();
                            if !trimmed.is_empty() {
                                last_err = trimmed.to_owned();
                                crate::log_warn!(LogCategory::System, "BREW", "{trimmed}");
                            }
                        }
                        _ => err_done = true,
                    }
                }
            }
        }

        let status = child
            .wait()
            .await
            .map_err(|err| CoreError::Download(format!("brew wait failed: {err}")))?;
        if !status.success() {
            crate::log_error!(
                LogCategory::System,
                "INSTALL",
                "brew install ffmpeg failed ({status}): {last_err}"
            );
            return Err(CoreError::Download(format!(
                "brew install ffmpeg failed ({status}): {last_err}"
            )));
        }

        if let Some(ref tx) = progress_tx {
            let _ = tx.send(ToolInstallProgress {
                tool: "ffmpeg".to_owned(),
                percent: 100.0,
                message: "Installed ffmpeg via Homebrew".to_owned(),
            });
        }
        Ok(PathBuf::from("ffmpeg"))
    }

    #[cfg(target_os = "linux")]
    {
        let _ = progress_tx;
        let cmd_hint = if PathBuf::from("/usr/bin/pacman").is_file() {
            "sudo pacman -S ffmpeg"
        } else if PathBuf::from("/usr/bin/apt").is_file() {
            "sudo apt install ffmpeg"
        } else if PathBuf::from("/usr/bin/dnf").is_file() {
            "sudo dnf install ffmpeg"
        } else {
            "Install ffmpeg via your distribution package manager"
        };
        Err(CoreError::Download(format!(
            "Install ffmpeg in your terminal: {cmd_hint}"
        )))
    }

    #[cfg(target_os = "windows")]
    {
        let _ = progress_tx;
        Err(CoreError::Download(
            "Install ffmpeg in PowerShell: winget install Gyan.FFmpeg".to_owned(),
        ))
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        let _ = progress_tx;
        Err(CoreError::Download(
            "Please install ffmpeg via your platform package manager".to_owned(),
        ))
    }
}

#[cfg(target_os = "macos")]
fn find_brew() -> Option<PathBuf> {
    if let Ok(path_var) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let cand = dir.join("brew");
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    for path in ["/opt/homebrew/bin/brew", "/usr/local/bin/brew"] {
        let cand = PathBuf::from(path);
        if cand.is_file() {
            return Some(cand);
        }
    }
    None
}
