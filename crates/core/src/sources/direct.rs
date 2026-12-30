use std::path::{Path, PathBuf};
use std::time::Instant;

use tokio::io::AsyncWriteExt;
use tokio::sync::{mpsc, watch};

use crate::downloader::DownloadProgress;
use crate::error::{CoreError, Result};
use crate::http::HttpClient;
use crate::logging::LogCategory;
use crate::organizer::sanitize_path_component;

/// Streams a direct HTTP(S) audio URL into `staging_dir` with progress updates and cancellation.
pub async fn download_direct_audio(
    http: &HttpClient,
    url: &str,
    staging_dir: &Path,
    progress_tx: Option<mpsc::UnboundedSender<DownloadProgress>>,
    mut cancel_rx: Option<watch::Receiver<bool>>,
) -> Result<PathBuf> {
    tokio::fs::create_dir_all(staging_dir)
        .await
        .map_err(CoreError::Io)?;

    let mut resp = http
        .get(url)
        .send()
        .await
        .map_err(|err| CoreError::Network(format!("GET {url} failed: {err}")))?;

    if !resp.status().is_success() {
        return Err(CoreError::Download(format!(
            "HTTP {} while downloading {url}",
            resp.status().as_u16()
        )));
    }

    let total_bytes = resp.content_length().unwrap_or(0);
    let filename = derive_filename(url, resp.headers());
    let dest_path = staging_dir.join(filename);

    let mut file = tokio::fs::File::create(&dest_path)
        .await
        .map_err(CoreError::Io)?;

    let started = Instant::now();
    let mut downloaded_bytes: u64 = 0;

    loop {
        let next_chunk = if let Some(ref mut rx) = cancel_rx {
            tokio::select! {
                _ = rx.changed() => {
                    if *rx.borrow() {
                        drop(file);
                        let _ = tokio::fs::remove_file(&dest_path).await;
                        return Err(CoreError::Download("cancelled".to_owned()));
                    }
                    continue;
                }
                chunk = resp.chunk() => chunk,
            }
        } else {
            resp.chunk().await
        };

        match next_chunk {
            Ok(Some(bytes)) => {
                file.write_all(&bytes).await.map_err(CoreError::Io)?;
                downloaded_bytes += bytes.len() as u64;

                if let Some(ref tx) = progress_tx {
                    let elapsed = started.elapsed().as_secs_f64().max(0.05);
                    let speed_bps = (downloaded_bytes as f64 / elapsed) as u64;
                    let percent = if total_bytes > 0 {
                        ((downloaded_bytes as f64 / total_bytes as f64) * 100.0).clamp(0.0, 100.0)
                            as f32
                    } else {
                        0.0
                    };
                    let _ = tx.send(DownloadProgress {
                        downloaded_bytes,
                        total_bytes,
                        speed_bps,
                        peers: 0,
                        percent,
                    });
                }
            }
            Ok(None) => break,
            Err(err) => {
                drop(file);
                let _ = tokio::fs::remove_file(&dest_path).await;
                return Err(CoreError::Network(format!("stream read error: {err}")));
            }
        }
    }

    file.flush().await.map_err(CoreError::Io)?;
    crate::log_info!(
        LogCategory::Download,
        "HTTP",
        "downloaded {} ({} bytes)",
        dest_path.display(),
        downloaded_bytes
    );
    Ok(dest_path)
}

fn derive_filename(raw_url: &str, headers: &reqwest::header::HeaderMap) -> String {
    if let Some(cd) = headers
        .get(reqwest::header::CONTENT_DISPOSITION)
        .and_then(|v| v.to_str().ok())
        && let Some(idx) = cd.to_ascii_lowercase().find("filename=")
    {
        let tail = cd[idx + 9..].trim().trim_matches('"').trim_matches('\'');
        let clean = sanitize_path_component(tail, "");
        if !clean.is_empty() {
            return clean;
        }
    }

    if let Ok(parsed) = url::Url::parse(raw_url)
        && let Some(seg) = parsed.path_segments().and_then(|mut s| s.next_back())
    {
        let decoded = url::form_urlencoded::parse(format!("k={seg}").as_bytes())
            .next()
            .map(|(_, v)| v.into_owned())
            .unwrap_or_else(|| seg.to_owned());
        let clean = sanitize_path_component(&decoded, "");
        if !clean.is_empty() {
            return clean;
        }
    }

    "download.mp3".to_owned()
}
