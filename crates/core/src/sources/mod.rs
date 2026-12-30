pub mod direct;
pub mod torrent;
pub mod ytdlp;

use std::time::{Duration, Instant};

const TORRENT_SEARCH_TIMEOUT: Duration = Duration::from_secs(6);

use serde::{Deserialize, Serialize};

use crate::config::AppConfig;
use crate::http::HttpClient;
use crate::library::LibraryIndex;
use crate::logging::LogCategory;
use crate::models::SourceKind;

pub use direct::download_direct_audio;
pub use torrent::{
    OpenedMusicTorrent, TorrentAudioFile, cleanup_pid_staging_caches, enrich_magnet_with_trackers,
};
pub use ytdlp::{
    YtDlpCookies, YtDlpMetadataHint, detect_ffmpeg, detect_ytdlp, download_online_audio,
    parse_ytdlp_progress, search_soundcloud, search_ytdlp,
};

/// Source filter for unified multi-source music search.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SearchSourceFilter {
    #[default]
    All,
    Local,
    Torrent,
    Online,
}

/// Single search result entry across local, BitTorrent, direct URL, and online sources.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SearchResultItem {
    pub id: String,
    pub title: String,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub duration_secs: Option<f64>,
    pub size_bytes: Option<u64>,
    pub seeders: Option<u32>,
    pub format_badge: String,
    pub source_name: String,
    pub source_kind: SourceKind,
    pub uri: String,
    pub thumbnail_url: Option<String>,
    pub is_pack: bool,
}

/// Per-provider status report for UI chips (`[LOCAL: N] [NYAA: N] [YT-DLP: N]`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceReport {
    pub name: String,
    pub count: usize,
    pub duration_ms: u64,
    pub error: Option<String>,
}

/// Combined multi-source search response.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SearchReport {
    pub results: Vec<SearchResultItem>,
    pub sources: Vec<SourceReport>,
}

/// Returns `true` if `s` starts with `magnet:?` (case-insensitive).
pub fn is_magnet_uri(s: &str) -> bool {
    let trimmed = s.trim();
    trimmed
        .get(..8)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("magnet:?"))
}

/// Returns `true` if `s` points to a `.torrent` URL or local `.torrent` file.
pub fn is_torrent_url_or_file(s: &str) -> bool {
    let trimmed = s.trim();
    let lower = trimmed.to_ascii_lowercase();
    if lower.ends_with(".torrent") {
        return true;
    }
    if let Ok(parsed) = url::Url::parse(trimmed) {
        return parsed.path().to_ascii_lowercase().ends_with(".torrent");
    }
    false
}

/// Returns `true` if `s` is an HTTP(S) URL whose path ends with a supported audio extension.
pub fn is_direct_audio_url(s: &str) -> bool {
    if !is_web_url(s) {
        return false;
    }
    let Ok(parsed) = url::Url::parse(s.trim()) else {
        return false;
    };
    let lower_path = parsed.path().to_ascii_lowercase();
    const EXTS: [&str; 8] = [
        ".flac", ".mp3", ".m4a", ".aac", ".ogg", ".opus", ".wav", ".alac",
    ];
    EXTS.iter().any(|ext| lower_path.ends_with(ext))
}

/// Returns `true` if `s` starts with `http://` or `https://`.
pub fn is_web_url(s: &str) -> bool {
    let trimmed = s.trim();
    trimmed
        .get(..7)
        .is_some_and(|p| p.eq_ignore_ascii_case("http://"))
        || trimmed
            .get(..8)
            .is_some_and(|p| p.eq_ignore_ascii_case("https://"))
}

/// Multi-source search orchestrator (Local + Knaben Audio + Torrents-CSV + ApiBay + JacRed + Nyaa + Torznab + YouTube + SoundCloud).
pub struct MusicSearchClient {
    http: HttpClient,
    nyaa_url: String,
    jacred_url: String,
    jacred_api_key: String,
    enable_torrent: bool,
    enable_jacred: bool,
    enable_knaben: bool,
    enable_torrents_csv: bool,
    enable_apibay: bool,
    torznab_url: String,
    torznab_api_key: String,
    enable_online: bool,
    enable_soundcloud: bool,
    ytdlp_path: String,
    ytdlp_cookies_browser: String,
    ytdlp_cookies_file: String,
    proxy_url: String,
}

impl MusicSearchClient {
    pub fn from_config(http: HttpClient, config: &AppConfig) -> Self {
        Self {
            http,
            nyaa_url: config.nyaa_url.trim_end_matches('/').to_owned(),
            jacred_url: config.jacred_url.trim_end_matches('/').to_owned(),
            jacred_api_key: config.jacred_api_key.trim().to_owned(),
            enable_torrent: config.enable_torrent_search,
            enable_jacred: config.enable_jacred,
            enable_knaben: config.enable_knaben,
            enable_torrents_csv: config.enable_torrents_csv,
            enable_apibay: config.enable_apibay,
            torznab_url: config.torznab_url.trim_end_matches('/').to_owned(),
            torznab_api_key: config.torznab_api_key.trim().to_owned(),
            enable_online: config.enable_online_search,
            enable_soundcloud: config.enable_soundcloud_search,
            ytdlp_path: config.ytdlp_path.clone(),
            ytdlp_cookies_browser: config.ytdlp_cookies_browser.clone(),
            ytdlp_cookies_file: config.ytdlp_cookies_file.clone(),
            proxy_url: config.proxy_url.clone(),
        }
    }

    fn ytdlp_cookies(&self) -> YtDlpCookies<'_> {
        let browser = Some(self.ytdlp_cookies_browser.trim())
            .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("none"));
        let file = Some(self.ytdlp_cookies_file.trim()).filter(|s| !s.is_empty());
        YtDlpCookies { browser, file }
    }

    /// Runs enabled search providers concurrently and merges results + source status reports.
    pub async fn search(
        &self,
        query: &str,
        filter: SearchSourceFilter,
        local_index: Option<&LibraryIndex>,
        limit: usize,
    ) -> SearchReport {
        let trimmed = query.trim();
        if trimmed.is_empty() {
            return SearchReport::default();
        }
        let per_source_limit = limit.clamp(1, 100);

        let run_local = matches!(filter, SearchSourceFilter::All | SearchSourceFilter::Local)
            && local_index.is_some();
        let want_torrent = matches!(
            filter,
            SearchSourceFilter::All | SearchSourceFilter::Torrent
        );
        let run_nyaa = want_torrent && self.enable_torrent;
        let run_jacred = want_torrent && self.enable_jacred;
        let run_knaben = want_torrent && self.enable_knaben;
        let run_tcsv = want_torrent && self.enable_torrents_csv;
        let run_apibay = want_torrent && self.enable_apibay;
        let run_torznab = want_torrent && !self.torznab_url.is_empty();
        let run_online = matches!(filter, SearchSourceFilter::All | SearchSourceFilter::Online)
            && self.enable_online;
        let run_sc = run_online && self.enable_soundcloud;

        let local_fut = async {
            if !run_local {
                return None;
            }
            let started = Instant::now();
            let idx = local_index?;
            let tracks = idx.tracks_filtered(None, None, trimmed);
            let items: Vec<SearchResultItem> = tracks
                .into_iter()
                .take(per_source_limit)
                .map(|tr| SearchResultItem {
                    id: format!("local:{}", tr.id),
                    title: tr.title,
                    artist: Some(tr.artist),
                    album: tr.album,
                    duration_secs: tr.duration_secs,
                    size_bytes: None,
                    seeders: None,
                    format_badge: tr.format.badge().to_owned(),
                    source_name: "LOCAL".to_owned(),
                    source_kind: SourceKind::Local,
                    uri: tr.path_or_uri,
                    thumbnail_url: None,
                    is_pack: false,
                })
                .collect();
            let report = SourceReport {
                name: "LOCAL".to_owned(),
                count: items.len(),
                duration_ms: started.elapsed().as_millis() as u64,
                error: None,
            };
            Some((items, report))
        };

        let nyaa_fut = async {
            if !run_nyaa {
                return None;
            }
            Some(self.search_nyaa_audio(trimmed, per_source_limit).await)
        };

        let jacred_fut = async {
            if !run_jacred {
                return None;
            }
            Some(self.search_jacred_audio(trimmed, per_source_limit).await)
        };

        let knaben_fut = async {
            if !run_knaben {
                return None;
            }
            Some(self.search_knaben_audio(trimmed, per_source_limit).await)
        };

        let tcsv_fut = async {
            if !run_tcsv {
                return None;
            }
            Some(self.search_torrents_csv(trimmed, per_source_limit).await)
        };

        let apibay_fut = async {
            if !run_apibay {
                return None;
            }
            Some(self.search_apibay_audio(trimmed, per_source_limit).await)
        };

        let torznab_fut = async {
            if !run_torznab {
                return None;
            }
            Some(self.search_torznab_audio(trimmed, per_source_limit).await)
        };

        let online_fut = async {
            if !run_online {
                return None;
            }
            let started = Instant::now();
            let Some(bin) = detect_ytdlp(&self.ytdlp_path) else {
                return Some((
                    Vec::new(),
                    SourceReport {
                        name: "YT-DLP".to_owned(),
                        count: 0,
                        duration_ms: started.elapsed().as_millis() as u64,
                        error: Some("NOT FOUND".to_owned()),
                    },
                ));
            };
            let proxy = (!self.proxy_url.trim().is_empty()).then_some(self.proxy_url.as_str());
            match search_ytdlp(
                &bin,
                trimmed,
                per_source_limit.min(12),
                proxy,
                self.ytdlp_cookies(),
            )
            .await
            {
                Ok(items) => {
                    let report = SourceReport {
                        name: "YT-DLP".to_owned(),
                        count: items.len(),
                        duration_ms: started.elapsed().as_millis() as u64,
                        error: None,
                    };
                    Some((items, report))
                }
                Err(err) => {
                    crate::log_warn!(LogCategory::Search, "YT-DLP", "search failed: {err}");
                    Some((
                        Vec::new(),
                        SourceReport {
                            name: "YT-DLP".to_owned(),
                            count: 0,
                            duration_ms: started.elapsed().as_millis() as u64,
                            error: Some(short_err(&err.to_string())),
                        },
                    ))
                }
            }
        };

        let sc_fut = async {
            if !run_sc {
                return None;
            }
            let started = Instant::now();
            let bin = detect_ytdlp(&self.ytdlp_path)?;
            let proxy = (!self.proxy_url.trim().is_empty()).then_some(self.proxy_url.as_str());
            match search_soundcloud(
                &bin,
                trimmed,
                per_source_limit.min(8),
                proxy,
                self.ytdlp_cookies(),
            )
            .await
            {
                Ok(items) => Some((
                    items.clone(),
                    SourceReport {
                        name: "SC".to_owned(),
                        count: items.len(),
                        duration_ms: started.elapsed().as_millis() as u64,
                        error: None,
                    },
                )),
                Err(err) => {
                    crate::log_warn!(LogCategory::Search, "SOUNDCLOUD", "search failed: {err}");
                    Some((
                        Vec::new(),
                        SourceReport {
                            name: "SC".to_owned(),
                            count: 0,
                            duration_ms: started.elapsed().as_millis() as u64,
                            error: Some(short_err(&err.to_string())),
                        },
                    ))
                }
            }
        };

        let (
            local_res,
            knaben_res,
            tcsv_res,
            apibay_res,
            torznab_res,
            jacred_res,
            nyaa_res,
            online_res,
            sc_res,
        ) = tokio::join!(
            local_fut,
            knaben_fut,
            tcsv_fut,
            apibay_fut,
            torznab_fut,
            jacred_fut,
            nyaa_fut,
            online_fut,
            sc_fut
        );

        let mut results = Vec::new();
        let mut sources = Vec::new();
        let mut torrent_items = Vec::new();

        if let Some((items, report)) = local_res {
            results.extend(items);
            sources.push(report);
        }
        for res in [
            knaben_res,
            tcsv_res,
            apibay_res,
            torznab_res,
            jacred_res,
            nyaa_res,
        ]
        .into_iter()
        .flatten()
        {
            torrent_items.extend(res.0);
            sources.push(res.1);
        }

        // Deduplicate by 40-char btih infohash (keeping highest seeders) and sort by relevance + seeders.
        let mut torrent_items = deduplicate_torrents_by_btih(torrent_items);
        let query_lower = trimmed.to_lowercase();
        torrent_items.sort_by(|a, b| {
            let a_exact = a.title.to_lowercase().contains(&query_lower);
            let b_exact = b.title.to_lowercase().contains(&query_lower);
            b_exact
                .cmp(&a_exact)
                .then_with(|| b.seeders.unwrap_or(0).cmp(&a.seeders.unwrap_or(0)))
                .then_with(|| b.size_bytes.unwrap_or(0).cmp(&a.size_bytes.unwrap_or(0)))
        });
        results.extend(torrent_items);

        if let Some((items, report)) = online_res {
            results.extend(items);
            sources.push(report);
        }
        if let Some((items, report)) = sc_res {
            results.extend(items);
            sources.push(report);
        }

        crate::log_info!(
            LogCategory::Search,
            "SEARCH",
            "query='{trimmed}' -> total={} sources={:?}",
            results.len(),
            sources
                .iter()
                .map(|s| format!("{}:{}", s.name, s.count))
                .collect::<Vec<_>>()
        );

        SearchReport { results, sources }
    }

    async fn search_nyaa_audio(
        &self,
        query: &str,
        limit: usize,
    ) -> (Vec<SearchResultItem>, SourceReport) {
        let started = Instant::now();
        let base = if self.nyaa_url.is_empty() {
            crate::config::DEFAULT_NYAA_URL
        } else {
            self.nyaa_url.as_str()
        };
        let rss_url = build_nyaa_rss_url(base, query);
        let resp = match self
            .http
            .get(rss_url)
            .timeout(TORRENT_SEARCH_TIMEOUT)
            .send()
            .await
        {
            Ok(r) => r,
            Err(err) => {
                crate::log_warn!(LogCategory::Net, "NYAA", "RSS request failed: {err}");
                return (
                    Vec::new(),
                    SourceReport {
                        name: "NYAA".to_owned(),
                        count: 0,
                        duration_ms: started.elapsed().as_millis() as u64,
                        error: Some(short_err(&err.to_string())),
                    },
                );
            }
        };

        if !resp.status().is_success() {
            let status = resp.status();
            return (
                Vec::new(),
                SourceReport {
                    name: "NYAA".to_owned(),
                    count: 0,
                    duration_ms: started.elapsed().as_millis() as u64,
                    error: Some(format!("HTTP {}", status.as_u16())),
                },
            );
        }

        let body = match resp.text().await {
            Ok(text) => text,
            Err(err) => {
                return (
                    Vec::new(),
                    SourceReport {
                        name: "NYAA".to_owned(),
                        count: 0,
                        duration_ms: started.elapsed().as_millis() as u64,
                        error: Some(short_err(&err.to_string())),
                    },
                );
            }
        };

        match parse_nyaa_rss(&body, limit) {
            Ok(items) => (
                items.clone(),
                SourceReport {
                    name: "NYAA".to_owned(),
                    count: items.len(),
                    duration_ms: started.elapsed().as_millis() as u64,
                    error: None,
                },
            ),
            Err(err) => (
                Vec::new(),
                SourceReport {
                    name: "NYAA".to_owned(),
                    count: 0,
                    duration_ms: started.elapsed().as_millis() as u64,
                    error: Some(short_err(&err)),
                },
            ),
        }
    }

    async fn search_jacred_audio(
        &self,
        query: &str,
        limit: usize,
    ) -> (Vec<SearchResultItem>, SourceReport) {
        let started = Instant::now();
        let base = if self.jacred_url.is_empty() {
            crate::config::DEFAULT_JACRED_URL
        } else {
            self.jacred_url.as_str()
        };
        let url = build_jacred_search_url(base, query, &self.jacred_api_key);
        let resp = match self
            .http
            .get(&url)
            .timeout(TORRENT_SEARCH_TIMEOUT)
            .send()
            .await
        {
            Ok(r) => r,
            Err(err) => {
                crate::log_warn!(LogCategory::Net, "JACRED", "request failed: {err}");
                return (
                    Vec::new(),
                    SourceReport {
                        name: "JACRED".to_owned(),
                        count: 0,
                        duration_ms: started.elapsed().as_millis() as u64,
                        error: Some(short_err(&err.to_string())),
                    },
                );
            }
        };

        if !resp.status().is_success() {
            let code = resp.status().as_u16();
            crate::log_warn!(LogCategory::Net, "JACRED", "HTTP {code} for '{query}'");
            return (
                Vec::new(),
                SourceReport {
                    name: "JACRED".to_owned(),
                    count: 0,
                    duration_ms: started.elapsed().as_millis() as u64,
                    error: Some(format!("HTTP {code}")),
                },
            );
        }

        let body = match resp.text().await {
            Ok(t) => t,
            Err(err) => {
                return (
                    Vec::new(),
                    SourceReport {
                        name: "JACRED".to_owned(),
                        count: 0,
                        duration_ms: started.elapsed().as_millis() as u64,
                        error: Some(short_err(&err.to_string())),
                    },
                );
            }
        };

        match parse_jacred_audio_json(&body, limit) {
            Ok(items) => (
                items.clone(),
                SourceReport {
                    name: "JACRED".to_owned(),
                    count: items.len(),
                    duration_ms: started.elapsed().as_millis() as u64,
                    error: None,
                },
            ),
            Err(err) => {
                crate::log_warn!(LogCategory::Search, "JACRED", "parse failed: {err}");
                (
                    Vec::new(),
                    SourceReport {
                        name: "JACRED".to_owned(),
                        count: 0,
                        duration_ms: started.elapsed().as_millis() as u64,
                        error: Some(short_err(&err)),
                    },
                )
            }
        }
    }

    async fn search_knaben_audio(
        &self,
        query: &str,
        limit: usize,
    ) -> (Vec<SearchResultItem>, SourceReport) {
        let started = Instant::now();
        let body = serde_json::json!({
            "query": query,
            "search_field": "title",
            "categories": [1_000_000],
            "order_by": "seeders",
            "order_direction": "desc",
            "size": limit.clamp(1, 50),
        });
        let payload = serde_json::to_vec(&body).unwrap_or_default();
        let resp = match self
            .http
            .post("https://api.knaben.org/v1")
            .timeout(TORRENT_SEARCH_TIMEOUT)
            .header("Content-Type", "application/json")
            .body(payload)
            .send()
            .await
        {
            Ok(r) => r,
            Err(err) => {
                crate::log_warn!(LogCategory::Net, "KNABEN", "request failed: {err}");
                return (
                    Vec::new(),
                    SourceReport {
                        name: "KNABEN".to_owned(),
                        count: 0,
                        duration_ms: started.elapsed().as_millis() as u64,
                        error: Some(short_err(&err.to_string())),
                    },
                );
            }
        };

        if !resp.status().is_success() {
            let code = resp.status().as_u16();
            return (
                Vec::new(),
                SourceReport {
                    name: "KNABEN".to_owned(),
                    count: 0,
                    duration_ms: started.elapsed().as_millis() as u64,
                    error: Some(format!("HTTP {code}")),
                },
            );
        }

        let text = match resp.text().await {
            Ok(t) => t,
            Err(err) => {
                return (
                    Vec::new(),
                    SourceReport {
                        name: "KNABEN".to_owned(),
                        count: 0,
                        duration_ms: started.elapsed().as_millis() as u64,
                        error: Some(short_err(&err.to_string())),
                    },
                );
            }
        };

        match parse_knaben_json(&text, limit) {
            Ok(items) => (
                items.clone(),
                SourceReport {
                    name: "KNABEN".to_owned(),
                    count: items.len(),
                    duration_ms: started.elapsed().as_millis() as u64,
                    error: None,
                },
            ),
            Err(err) => (
                Vec::new(),
                SourceReport {
                    name: "KNABEN".to_owned(),
                    count: 0,
                    duration_ms: started.elapsed().as_millis() as u64,
                    error: Some(short_err(&err)),
                },
            ),
        }
    }

    async fn search_torrents_csv(
        &self,
        query: &str,
        limit: usize,
    ) -> (Vec<SearchResultItem>, SourceReport) {
        let started = Instant::now();
        let url = url::Url::parse_with_params(
            "https://torrents-csv.com/service/search",
            &[("q", query), ("size", "40")],
        )
        .map(|u| u.to_string())
        .unwrap_or_else(|_| "https://torrents-csv.com/service/search".to_owned());

        let resp = match self
            .http
            .get(&url)
            .timeout(TORRENT_SEARCH_TIMEOUT)
            .send()
            .await
        {
            Ok(r) => r,
            Err(err) => {
                crate::log_warn!(LogCategory::Net, "T-CSV", "request failed: {err}");
                return (
                    Vec::new(),
                    SourceReport {
                        name: "T-CSV".to_owned(),
                        count: 0,
                        duration_ms: started.elapsed().as_millis() as u64,
                        error: Some(short_err(&err.to_string())),
                    },
                );
            }
        };

        if !resp.status().is_success() {
            let code = resp.status().as_u16();
            return (
                Vec::new(),
                SourceReport {
                    name: "T-CSV".to_owned(),
                    count: 0,
                    duration_ms: started.elapsed().as_millis() as u64,
                    error: Some(format!("HTTP {code}")),
                },
            );
        }

        let text = match resp.text().await {
            Ok(t) => t,
            Err(err) => {
                return (
                    Vec::new(),
                    SourceReport {
                        name: "T-CSV".to_owned(),
                        count: 0,
                        duration_ms: started.elapsed().as_millis() as u64,
                        error: Some(short_err(&err.to_string())),
                    },
                );
            }
        };

        match parse_torrents_csv_json(&text, limit) {
            Ok(items) => (
                items.clone(),
                SourceReport {
                    name: "T-CSV".to_owned(),
                    count: items.len(),
                    duration_ms: started.elapsed().as_millis() as u64,
                    error: None,
                },
            ),
            Err(err) => (
                Vec::new(),
                SourceReport {
                    name: "T-CSV".to_owned(),
                    count: 0,
                    duration_ms: started.elapsed().as_millis() as u64,
                    error: Some(short_err(&err)),
                },
            ),
        }
    }

    async fn search_apibay_audio(
        &self,
        query: &str,
        limit: usize,
    ) -> (Vec<SearchResultItem>, SourceReport) {
        let started = Instant::now();
        let url = url::Url::parse_with_params(
            "https://apibay.org/q.php",
            &[("q", query), ("cat", "100")],
        )
        .map(|u| u.to_string())
        .unwrap_or_else(|_| "https://apibay.org/q.php?cat=100".to_owned());

        let resp = match self
            .http
            .get(&url)
            .timeout(TORRENT_SEARCH_TIMEOUT)
            .send()
            .await
        {
            Ok(r) => r,
            Err(err) => {
                crate::log_warn!(LogCategory::Net, "APIBAY", "request failed: {err}");
                return (
                    Vec::new(),
                    SourceReport {
                        name: "APIBAY".to_owned(),
                        count: 0,
                        duration_ms: started.elapsed().as_millis() as u64,
                        error: Some(short_err(&err.to_string())),
                    },
                );
            }
        };

        if !resp.status().is_success() {
            let code = resp.status().as_u16();
            return (
                Vec::new(),
                SourceReport {
                    name: "APIBAY".to_owned(),
                    count: 0,
                    duration_ms: started.elapsed().as_millis() as u64,
                    error: Some(format!("HTTP {code}")),
                },
            );
        }

        let text = match resp.text().await {
            Ok(t) => t,
            Err(err) => {
                return (
                    Vec::new(),
                    SourceReport {
                        name: "APIBAY".to_owned(),
                        count: 0,
                        duration_ms: started.elapsed().as_millis() as u64,
                        error: Some(short_err(&err.to_string())),
                    },
                );
            }
        };

        match parse_apibay_audio_json(&text, limit) {
            Ok(items) => (
                items.clone(),
                SourceReport {
                    name: "APIBAY".to_owned(),
                    count: items.len(),
                    duration_ms: started.elapsed().as_millis() as u64,
                    error: None,
                },
            ),
            Err(err) => (
                Vec::new(),
                SourceReport {
                    name: "APIBAY".to_owned(),
                    count: 0,
                    duration_ms: started.elapsed().as_millis() as u64,
                    error: Some(short_err(&err)),
                },
            ),
        }
    }

    async fn search_torznab_audio(
        &self,
        query: &str,
        limit: usize,
    ) -> (Vec<SearchResultItem>, SourceReport) {
        let started = Instant::now();
        for mode in ["music", "search"] {
            let mut params = vec![("t", mode), ("q", query)];
            if !self.torznab_api_key.is_empty() {
                params.push(("apikey", self.torznab_api_key.as_str()));
            }
            let Ok(url) = url::Url::parse_with_params(&self.torznab_url, &params) else {
                return (
                    Vec::new(),
                    SourceReport {
                        name: "TORZNAB".to_owned(),
                        count: 0,
                        duration_ms: started.elapsed().as_millis() as u64,
                        error: Some("invalid torznab_url".to_owned()),
                    },
                );
            };
            let resp = match self
                .http
                .get(url)
                .timeout(TORRENT_SEARCH_TIMEOUT)
                .send()
                .await
            {
                Ok(r) => r,
                Err(err) => {
                    crate::log_warn!(LogCategory::Net, "TORZNAB", "request failed: {err}");
                    return (
                        Vec::new(),
                        SourceReport {
                            name: "TORZNAB".to_owned(),
                            count: 0,
                            duration_ms: started.elapsed().as_millis() as u64,
                            error: Some(short_err(&err.to_string())),
                        },
                    );
                }
            };
            if !resp.status().is_success() {
                let code = resp.status().as_u16();
                return (
                    Vec::new(),
                    SourceReport {
                        name: "TORZNAB".to_owned(),
                        count: 0,
                        duration_ms: started.elapsed().as_millis() as u64,
                        error: Some(format!("HTTP {code}")),
                    },
                );
            }
            let xml = match resp.text().await {
                Ok(t) => t,
                Err(err) => {
                    return (
                        Vec::new(),
                        SourceReport {
                            name: "TORZNAB".to_owned(),
                            count: 0,
                            duration_ms: started.elapsed().as_millis() as u64,
                            error: Some(short_err(&err.to_string())),
                        },
                    );
                }
            };
            match parse_torznab_xml(&xml, limit) {
                Ok(items) if !items.is_empty() || mode == "search" => {
                    return (
                        items.clone(),
                        SourceReport {
                            name: "TORZNAB".to_owned(),
                            count: items.len(),
                            duration_ms: started.elapsed().as_millis() as u64,
                            error: None,
                        },
                    );
                }
                Ok(_) => continue,
                Err(err) => {
                    return (
                        Vec::new(),
                        SourceReport {
                            name: "TORZNAB".to_owned(),
                            count: 0,
                            duration_ms: started.elapsed().as_millis() as u64,
                            error: Some(short_err(&err)),
                        },
                    );
                }
            }
        }

        (
            Vec::new(),
            SourceReport {
                name: "TORZNAB".to_owned(),
                count: 0,
                duration_ms: started.elapsed().as_millis() as u64,
                error: None,
            },
        )
    }
}

/// Parses `apibay.org/q.php?cat=100` JSON array into `SearchResultItem`s.
pub fn parse_apibay_audio_json(
    json_str: &str,
    limit: usize,
) -> std::result::Result<Vec<SearchResultItem>, String> {
    let parsed: serde_json::Value =
        serde_json::from_str(json_str).map_err(|err| format!("invalid ApiBay JSON: {err}"))?;
    let Some(arr) = parsed.as_array() else {
        return Ok(Vec::new());
    };

    let mut items = Vec::new();
    for entry in arr {
        if items.len() >= limit {
            break;
        }
        let id = entry.get("id").and_then(|v| v.as_str()).unwrap_or("");
        let name = entry
            .get("name")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim();
        let info_hash = entry
            .get("info_hash")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();

        // Ignore the ApiBay "No results returned" all-zero sentinel.
        if id == "0"
            || name.is_empty()
            || info_hash.len() < 32
            || info_hash.chars().all(|c| c == '0')
        {
            continue;
        }
        if !is_strict_audio_torrent_title(name, true) {
            continue;
        }

        let seeders = entry
            .get("seeders")
            .and_then(|v| {
                v.as_u64()
                    .or_else(|| v.as_str().and_then(|s| s.parse::<u64>().ok()))
            })
            .map(|n| n as u32);
        let size_bytes = entry.get("size").and_then(|v| {
            v.as_u64()
                .or_else(|| v.as_str().and_then(|s| s.parse::<u64>().ok()))
        });

        let raw_magnet = format!(
            "magnet:?xt=urn:btih:{info_hash}&dn={}",
            url::form_urlencoded::byte_serialize(name.as_bytes()).collect::<String>()
        );
        let uri = enrich_magnet_with_trackers(&raw_magnet);
        let (format_badge, is_pack) = classify_audio_torrent(name, None);

        items.push(SearchResultItem {
            id: format!("apibay:{id}:{info_hash}"),
            title: name.to_owned(),
            artist: None,
            album: None,
            duration_secs: None,
            size_bytes,
            seeders,
            format_badge,
            source_name: "APIBAY".to_owned(),
            source_kind: SourceKind::Torrent,
            uri,
            thumbnail_url: None,
            is_pack,
        });
    }

    items.sort_by_key(|a| std::cmp::Reverse(a.seeders.unwrap_or(0)));
    Ok(items)
}

/// Parses a Torznab (Jackett / Prowlarr) RSS/XML response using `roxmltree`.
pub fn parse_torznab_xml(
    xml: &str,
    limit: usize,
) -> std::result::Result<Vec<SearchResultItem>, String> {
    let doc =
        roxmltree::Document::parse(xml).map_err(|err| format!("invalid Torznab XML: {err}"))?;
    let mut items = Vec::new();

    for (idx, item) in doc
        .descendants()
        .filter(|n| n.is_element() && n.tag_name().name() == "item")
        .enumerate()
    {
        if items.len() >= limit {
            break;
        }
        let title = item
            .children()
            .find(|n| n.is_element() && n.tag_name().name() == "title")
            .and_then(|n| n.text())
            .unwrap_or("")
            .trim()
            .to_owned();
        if title.is_empty() {
            continue;
        }

        let mut seeders: Option<u32> = None;
        let mut magnet_attr: Option<String> = None;
        let mut size_bytes: Option<u64> = item
            .children()
            .find(|n| n.is_element() && n.tag_name().name() == "size")
            .and_then(|n| n.text())
            .and_then(|s| s.trim().parse::<u64>().ok());

        for child in item.children().filter(|n| n.is_element()) {
            if child.tag_name().name() == "attr" {
                let name = child.attribute("name").unwrap_or("");
                let val = child.attribute("value").unwrap_or("").trim();
                match name {
                    "seeders" => seeders = val.parse::<u32>().ok(),
                    "magneturl" if !val.is_empty() => magnet_attr = Some(val.to_owned()),
                    "size" if size_bytes.is_none() => size_bytes = val.parse::<u64>().ok(),
                    _ => {}
                }
            }
        }

        let enclosure_url = item
            .children()
            .find(|n| n.is_element() && n.tag_name().name() == "enclosure")
            .and_then(|n| {
                if size_bytes.is_none() {
                    size_bytes = n.attribute("length").and_then(|s| s.parse::<u64>().ok());
                }
                n.attribute("url")
            })
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);

        let link_url = item
            .children()
            .find(|n| n.is_element() && n.tag_name().name() == "link")
            .and_then(|n| n.text())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);

        let Some(raw_uri) = magnet_attr.or(enclosure_url).or(link_url) else {
            continue;
        };
        let uri = if is_magnet_uri(&raw_uri) {
            enrich_magnet_with_trackers(&raw_uri)
        } else {
            raw_uri
        };
        let (format_badge, is_pack) = classify_audio_torrent(&title, None);

        items.push(SearchResultItem {
            id: format!("torznab:{idx}"),
            title,
            artist: None,
            album: None,
            duration_secs: None,
            size_bytes,
            seeders,
            format_badge,
            source_name: "TORZNAB".to_owned(),
            source_kind: SourceKind::Torrent,
            uri,
            thumbnail_url: None,
            is_pack,
        });
    }

    items.sort_by_key(|a| std::cmp::Reverse(a.seeders.unwrap_or(0)));
    Ok(items)
}

/// Builds a percent-encoded JacRed `/api/v1.0/torrents` search URL.
pub fn build_jacred_search_url(base: &str, query: &str, api_key: &str) -> String {
    let trimmed_base = base.trim_end_matches('/');
    let endpoint = if trimmed_base.ends_with("/api/v1.0/torrents") {
        trimmed_base.to_owned()
    } else {
        format!("{trimmed_base}/api/v1.0/torrents")
    };
    let mut params: Vec<(&str, &str)> = vec![("search", query)];
    if !api_key.trim().is_empty() {
        params.push(("apikey", api_key.trim()));
    }
    url::Url::parse_with_params(&endpoint, &params)
        .map(|u| u.to_string())
        .unwrap_or(endpoint)
}

#[derive(Debug, Deserialize)]
struct JacRedItem {
    #[serde(default)]
    title: String,
    magnet: Option<String>,
    url: Option<String>,
    size: Option<u64>,
    sid: Option<u32>,
    seeders: Option<u32>,
    tracker: Option<String>,
    types: Option<Vec<String>>,
    categories: Option<Vec<serde_json::Value>>,
}

fn is_audio_jacred_item(item: &JacRedItem) -> bool {
    // Check explicit category/type metadata first.
    let type_is_audio = item.types.as_deref().unwrap_or(&[]).iter().any(|t| {
        let tl = t.to_ascii_lowercase();
        tl.contains("music")
            || tl.contains("audio")
            || tl.contains("lossless")
            || tl.contains("mp3")
    });
    let cat_is_audio = item
        .categories
        .as_deref()
        .unwrap_or(&[])
        .iter()
        .any(|c| match c {
            serde_json::Value::String(s) => {
                let sl = s.to_ascii_lowercase();
                sl.contains("music")
                    || sl.contains("audio")
                    || sl.contains("mp3")
                    || sl.contains("flac")
            }
            serde_json::Value::Number(n) => n.as_u64().is_some_and(|v| (3000..4000).contains(&v)),
            _ => false,
        });

    is_strict_audio_torrent_title(&item.title, type_is_audio || cat_is_audio)
}

/// Strictly filters torrent titles to music/audio releases, rejecting video rips & documentaries
/// (`HDTVRip`, `BDRip`, `WEBRip`, `1080p`, `2160p`, `MKV`, `x265`, etc.).
pub fn is_strict_audio_torrent_title(title: &str, explicit_audio_category: bool) -> bool {
    let lower = title.to_lowercase();
    const RU_DISCOGRAPHY: &str =
        "\u{0434}\u{0438}\u{0441}\u{043A}\u{043E}\u{0433}\u{0440}\u{0430}\u{0444}\u{0438}";

    let is_video_rip_or_doc = lower.contains("hdtvrip")
        || lower.contains("bdrip")
        || lower.contains("webrip")
        || lower.contains("dvdrip")
        || lower.contains("hdrip")
        || lower.contains("satrip")
        || lower.contains("documentary")
        || lower.contains("making of");
    if is_video_rip_or_doc {
        return false;
    }

    let has_explicit_audio_fmt = lower.contains("flac")
        || lower.contains("lossless")
        || lower.contains("mp3")
        || lower.contains("alac")
        || lower.contains("ape")
        || lower.contains("wv ")
        || lower.contains("[wv]")
        || lower.contains("discography")
        || lower.contains(RU_DISCOGRAPHY)
        || lower.contains("320 kbps")
        || lower.contains("320kbps")
        || lower.contains("192 kbps")
        || lower.contains("24-bit")
        || lower.contains("24bit");

    let has_video_tag = lower.contains("2160p")
        || lower.contains("1080p")
        || lower.contains("720p")
        || lower.contains("web-dl")
        || lower.contains("bluray")
        || lower.contains("blu-ray")
        || lower.contains("x264")
        || lower.contains("x265")
        || lower.contains("hevc")
        || lower.contains("mkv")
        || lower.contains("mp4")
        || lower.contains("av1");

    if has_video_tag && !has_explicit_audio_fmt {
        return false;
    }

    let has_soft_audio_marker = lower.contains("aac")
        || lower.contains(" ost")
        || lower.contains("soundtrack")
        || lower.contains("album")
        || lower.contains("vinyl")
        || lower.contains("[cd]")
        || lower.contains("(cd)");

    explicit_audio_category || has_explicit_audio_fmt || has_soft_audio_marker
}

fn classify_audio_torrent(title: &str, size_bytes: Option<u64>) -> (String, bool) {
    const RU_DISCOGRAPHY: &str =
        "\u{0434}\u{0438}\u{0441}\u{043A}\u{043E}\u{0433}\u{0440}\u{0430}\u{0444}\u{0438}";
    let lower = title.to_lowercase();
    let is_pack = lower.contains("discography")
        || lower.contains(RU_DISCOGRAPHY)
        || lower.contains("collection")
        || lower.contains("album")
        || lower.contains("ost")
        || size_bytes.is_some_and(|b| b > 80 * 1024 * 1024);

    let badge = if lower.contains("flac") || lower.contains("lossless") {
        "FLAC".to_owned()
    } else if lower.contains("alac") {
        "ALAC".to_owned()
    } else if lower.contains("mp3") {
        "MP3".to_owned()
    } else if lower.contains("aac") || lower.contains("m4a") {
        "M4A".to_owned()
    } else if is_pack {
        "PACK".to_owned()
    } else {
        "TOR".to_owned()
    };
    (badge, is_pack)
}

/// Extracts a normalized 40-char hex `btih` infohash from a `magnet:?` URI if present.
pub fn extract_btih_from_uri(uri: &str) -> Option<String> {
    let lower = uri.to_ascii_lowercase();
    let pos = lower.find("urn:btih:")?;
    let rest = &lower[pos + 9..];
    let hash: String = rest
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric())
        .collect();
    (hash.len() == 40 || hash.len() == 32).then_some(hash)
}

/// Deduplicates torrent search results by normalized `btih` infohash, keeping the highest seeder count.
pub fn deduplicate_torrents_by_btih(items: Vec<SearchResultItem>) -> Vec<SearchResultItem> {
    let mut by_hash: std::collections::HashMap<String, SearchResultItem> =
        std::collections::HashMap::new();
    let mut unhashed = Vec::new();

    for item in items {
        if let Some(hash) = extract_btih_from_uri(&item.uri) {
            match by_hash.get(&hash) {
                Some(existing) if existing.seeders.unwrap_or(0) >= item.seeders.unwrap_or(0) => {}
                _ => {
                    by_hash.insert(hash, item);
                }
            }
        } else {
            unhashed.push(item);
        }
    }

    let mut out: Vec<SearchResultItem> = by_hash.into_values().collect();
    out.extend(unhashed);
    out
}

#[derive(Debug, Deserialize)]
struct KnabenResponse {
    #[serde(default)]
    hits: Vec<KnabenHit>,
}

#[derive(Debug, Deserialize)]
struct KnabenHit {
    #[serde(default)]
    title: String,
    #[serde(rename = "magnetUrl")]
    magnet_url: Option<String>,
    hash: Option<String>,
    bytes: Option<u64>,
    seeders: Option<u32>,
    #[serde(rename = "cachedOrigin")]
    cached_origin: Option<String>,
}

/// Parses Knaben `/v1` Audio category JSON response into `SearchResultItem`s.
pub fn parse_knaben_json(
    json: &str,
    limit: usize,
) -> std::result::Result<Vec<SearchResultItem>, String> {
    let parsed: KnabenResponse =
        serde_json::from_str(json).map_err(|e| format!("Knaben JSON error: {e}"))?;
    let mut out = Vec::new();

    for hit in parsed.hits {
        if out.len() >= limit {
            break;
        }
        let title = hit.title.trim().to_owned();
        if title.is_empty() {
            continue;
        }
        let uri = if let Some(m) = hit
            .magnet_url
            .as_deref()
            .map(str::trim)
            .filter(|s| is_magnet_uri(s))
        {
            enrich_magnet_with_trackers(m)
        } else if let Some(h) = hit.hash.as_deref().map(str::trim).filter(|s| s.len() == 40) {
            let dn: String = url::form_urlencoded::byte_serialize(title.as_bytes()).collect();
            enrich_magnet_with_trackers(&format!("magnet:?xt=urn:btih:{h}&dn={dn}"))
        } else {
            continue;
        };

        let origin = hit
            .cached_origin
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.to_ascii_uppercase())
            .unwrap_or_else(|| "KNABEN".to_owned());
        let (format_badge, is_pack) = classify_audio_torrent(&title, hit.bytes);
        out.push(SearchResultItem {
            id: format!("knaben:{}", out.len()),
            title,
            artist: None,
            album: None,
            duration_secs: None,
            size_bytes: hit.bytes,
            seeders: hit.seeders,
            format_badge,
            source_name: origin,
            source_kind: SourceKind::Torrent,
            uri,
            thumbnail_url: None,
            is_pack,
        });
    }
    Ok(out)
}

#[derive(Debug, Deserialize)]
struct TorrentsCsvResponse {
    #[serde(default)]
    torrents: Vec<TorrentsCsvEntry>,
}

#[derive(Debug, Deserialize)]
struct TorrentsCsvEntry {
    #[serde(default)]
    infohash: String,
    #[serde(default)]
    name: String,
    size_bytes: Option<u64>,
    seeders: Option<u32>,
}

/// Parses Torrents-CSV `/service/search` JSON response, strictly filtering to audio/music releases.
pub fn parse_torrents_csv_json(
    json: &str,
    limit: usize,
) -> std::result::Result<Vec<SearchResultItem>, String> {
    let parsed: TorrentsCsvResponse =
        serde_json::from_str(json).map_err(|e| format!("Torrents-CSV JSON error: {e}"))?;
    let mut out = Vec::new();

    for entry in parsed.torrents {
        if out.len() >= limit {
            break;
        }
        let title = entry.name.trim().to_owned();
        let hash = entry.infohash.trim().to_ascii_lowercase();
        if title.is_empty() || hash.len() != 40 {
            continue;
        }
        if !is_strict_audio_torrent_title(&title, false) {
            continue;
        }
        let dn: String = url::form_urlencoded::byte_serialize(title.as_bytes()).collect();
        let uri = enrich_magnet_with_trackers(&format!("magnet:?xt=urn:btih:{hash}&dn={dn}"));
        let (format_badge, is_pack) = classify_audio_torrent(&title, entry.size_bytes);
        out.push(SearchResultItem {
            id: format!("tcsv:{hash}"),
            title,
            artist: None,
            album: None,
            duration_secs: None,
            size_bytes: entry.size_bytes,
            seeders: entry.seeders,
            format_badge,
            source_name: "T-CSV".to_owned(),
            source_kind: SourceKind::Torrent,
            uri,
            thumbnail_url: None,
            is_pack,
        });
    }
    Ok(out)
}

/// Parses JacRed `/api/v1.0/torrents` JSON into filtered, seeder-ranked audio `SearchResultItem`s.
pub fn parse_jacred_audio_json(
    json: &str,
    limit: usize,
) -> std::result::Result<Vec<SearchResultItem>, String> {
    let value: serde_json::Value =
        serde_json::from_str(json).map_err(|e| format!("JSON parse error: {e}"))?;

    let raw_items: Vec<JacRedItem> = match value {
        serde_json::Value::Null => return Ok(Vec::new()),
        serde_json::Value::Array(arr) => serde_json::from_value(serde_json::Value::Array(arr))
            .map_err(|e| format!("JSON array decode error: {e}"))?,
        serde_json::Value::Object(ref map) => {
            let Some(list) = map.get("results").or_else(|| map.get("torrents")).cloned() else {
                return Ok(Vec::new());
            };
            serde_json::from_value(list).map_err(|e| format!("JSON list decode error: {e}"))?
        }
        _ => return Ok(Vec::new()),
    };

    const RU_DISCOGRAPHY: &str =
        "\u{0434}\u{0438}\u{0441}\u{043A}\u{043E}\u{0433}\u{0440}\u{0430}\u{0444}\u{0438}";

    let mut out = Vec::new();
    for item in raw_items {
        if !is_audio_jacred_item(&item) {
            continue;
        }
        let title = item.title.trim().to_owned();
        if title.is_empty() {
            continue;
        }
        let uri = if let Some(m) = item
            .magnet
            .as_deref()
            .map(str::trim)
            .filter(|s| is_magnet_uri(s))
        {
            enrich_magnet_with_trackers(m)
        } else if let Some(u) = item
            .url
            .as_deref()
            .map(str::trim)
            .filter(|s| is_torrent_url_or_file(s))
        {
            u.to_owned()
        } else {
            continue;
        };

        let seeders = item.sid.or(item.seeders);
        let size_bytes = item.size;
        let tracker_upper = item
            .tracker
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.to_ascii_uppercase())
            .unwrap_or_else(|| "JACRED".to_owned());

        let lower = title.to_lowercase();
        let is_pack = lower.contains("discography")
            || lower.contains(RU_DISCOGRAPHY)
            || lower.contains("collection")
            || lower.contains("album")
            || lower.contains("ost")
            || size_bytes.is_some_and(|b| b > 80 * 1024 * 1024);

        let format_badge = if lower.contains("flac") || lower.contains("lossless") {
            "FLAC".to_owned()
        } else if lower.contains("alac") {
            "ALAC".to_owned()
        } else if lower.contains("mp3") {
            "MP3".to_owned()
        } else if lower.contains("aac") || lower.contains("m4a") {
            "M4A".to_owned()
        } else if is_pack {
            "PACK".to_owned()
        } else {
            "TOR".to_owned()
        };

        let id = format!(
            "jacred:{}:{}",
            tracker_upper.to_ascii_lowercase(),
            out.len()
        );
        out.push(SearchResultItem {
            id,
            title,
            artist: None,
            album: None,
            duration_secs: None,
            size_bytes,
            seeders,
            format_badge,
            source_name: tracker_upper,
            source_kind: SourceKind::Torrent,
            uri,
            thumbnail_url: None,
            is_pack,
        });
    }

    out.sort_by(|a, b| {
        b.seeders
            .unwrap_or(0)
            .cmp(&a.seeders.unwrap_or(0))
            .then_with(|| b.size_bytes.unwrap_or(0).cmp(&a.size_bytes.unwrap_or(0)))
    });
    out.truncate(limit);
    Ok(out)
}

/// Builds a properly percent-encoded Nyaa Audio RSS search URL (handling spaces, UTF-8, and punctuation).
pub fn build_nyaa_rss_url(base: &str, query: &str) -> String {
    let base_root = format!("{}/", base.trim_end_matches('/'));
    url::Url::parse_with_params(
        &base_root,
        &[
            ("page", "rss"),
            ("c", "2_0"),
            ("q", query),
            ("s", "seeders"),
            ("o", "desc"),
        ],
    )
    .map(|u| u.to_string())
    .unwrap_or(base_root)
}

/// Parses Nyaa Audio RSS XML into `SearchResultItem` entries using `roxmltree`.
pub fn parse_nyaa_rss(
    xml: &str,
    limit: usize,
) -> std::result::Result<Vec<SearchResultItem>, String> {
    let doc = roxmltree::Document::parse(xml).map_err(|e| format!("XML parse error: {e}"))?;
    let mut out = Vec::new();

    for node in doc.descendants().filter(|n| n.has_tag_name("item")) {
        if out.len() >= limit {
            break;
        }
        let title = child_text(node, "title").unwrap_or("").trim().to_owned();
        if title.is_empty() {
            continue;
        }
        let link = child_text(node, "link").unwrap_or("").trim().to_owned();
        let info_hash = child_text(node, "infoHash").map(|s| s.trim().to_ascii_lowercase());
        let seeders = child_text(node, "seeders").and_then(|s| s.trim().parse::<u32>().ok());
        let size_bytes = child_text(node, "size").and_then(parse_human_size);

        let uri = if let Some(ref hash) = info_hash
            && hash.len() == 40
        {
            let dn: String = url::form_urlencoded::byte_serialize(title.as_bytes()).collect();
            enrich_magnet_with_trackers(&format!("magnet:?xt=urn:btih:{hash}&dn={dn}"))
        } else if !link.is_empty() {
            link
        } else {
            continue;
        };

        let lower = title.to_ascii_lowercase();
        let is_pack = lower.contains("discography")
            || lower.contains("collection")
            || lower.contains("album")
            || lower.contains("ost")
            || lower.contains("complete")
            || size_bytes.is_some_and(|b| b > 80 * 1024 * 1024);

        let format_badge = if lower.contains("flac") || lower.contains("lossless") {
            "FLAC".to_owned()
        } else if lower.contains("alac") {
            "ALAC".to_owned()
        } else if lower.contains("mp3") {
            "MP3".to_owned()
        } else if lower.contains("aac") || lower.contains("m4a") {
            "M4A".to_owned()
        } else if is_pack {
            "PACK".to_owned()
        } else {
            "TOR".to_owned()
        };

        let id = info_hash
            .map(|h| format!("nyaa:{h}"))
            .unwrap_or_else(|| format!("nyaa:{}", out.len()));

        out.push(SearchResultItem {
            id,
            title,
            artist: None,
            album: None,
            duration_secs: None,
            size_bytes,
            seeders,
            format_badge,
            source_name: "NYAA".to_owned(),
            source_kind: SourceKind::Torrent,
            uri,
            thumbnail_url: None,
            is_pack,
        });
    }

    Ok(out)
}

fn child_text<'a>(node: roxmltree::Node<'a, 'a>, local_name: &str) -> Option<&'a str> {
    node.children()
        .find(|c| c.is_element() && c.tag_name().name() == local_name)
        .and_then(|c| c.text())
}

fn parse_human_size(raw: &str) -> Option<u64> {
    let mut parts = raw.split_whitespace();
    let num: f64 = parts.next()?.parse().ok()?;
    let unit = parts.next().unwrap_or("B").to_ascii_lowercase();
    let mult: f64 = match unit.as_str() {
        "b" | "bytes" => 1.0,
        "kb" | "kib" => 1024.0,
        "mb" | "mib" => 1024.0 * 1024.0,
        "gb" | "gib" => 1024.0 * 1024.0 * 1024.0,
        "tb" | "tib" => 1024.0 * 1024.0 * 1024.0 * 1024.0,
        _ => 1.0,
    };
    Some((num * mult).round() as u64)
}

fn short_err(err: &str) -> String {
    let lower = err.to_ascii_lowercase();
    if lower.contains("timed out") || lower.contains("timeout") {
        "TIMEOUT".to_owned()
    } else if lower.contains("dns") || lower.contains("resolve") {
        "DNS ERR".to_owned()
    } else if lower.contains("connect") {
        "CONN ERR".to_owned()
    } else {
        "ERR".to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_magnets_torrents_direct_audio_and_web_urls() {
        assert!(is_magnet_uri(
            "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567"
        ));
        assert!(!is_magnet_uri("https://example.com/track.flac"));

        assert!(is_torrent_url_or_file(
            "https://nyaa.si/download/12345.torrent"
        ));
        assert!(is_torrent_url_or_file("/tmp/album.TORRENT"));
        assert!(!is_torrent_url_or_file("https://example.com/song.mp3"));

        assert!(is_direct_audio_url(
            "https://cdn.example.com/music/01.flac?token=abc"
        ));
        assert!(is_direct_audio_url("http://host/track.MP3"));
        assert!(!is_direct_audio_url(
            "https://www.youtube.com/watch?v=dQw4w9WgXcQ"
        ));

        assert!(is_web_url("https://www.youtube.com/watch?v=dQw4w9WgXcQ"));
        assert!(!is_web_url("nujabes modal soul"));
    }

    #[test]
    fn parses_synthetic_nyaa_audio_rss_xml() {
        let rss = r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:nyaa="https://nyaa.si/xmlns/nyaa">
  <channel>
    <title>Nyaa - Audio</title>
    <item>
      <title>[Hi-Res] Nujabes - Modal Soul [FLAC]</title>
      <link>https://nyaa.si/download/999.torrent</link>
      <nyaa:seeders>42</nyaa:seeders>
      <nyaa:size>420.5 MiB</nyaa:size>
      <nyaa:infoHash>0123456789abcdef0123456789abcdef01234567</nyaa:infoHash>
    </item>
    <item>
      <title>Aimer - Brave Shine (MP3 320k)</title>
      <link>https://nyaa.si/download/1000.torrent</link>
      <nyaa:seeders>15</nyaa:seeders>
      <nyaa:size>12.0 MiB</nyaa:size>
      <nyaa:infoHash>abcdef0123456789abcdef0123456789abcdef01</nyaa:infoHash>
    </item>
  </channel>
</rss>"#;

        let items = parse_nyaa_rss(rss, 10).unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].format_badge, "FLAC");
        assert_eq!(items[0].seeders, Some(42));
        assert!(items[0].is_pack);
        assert!(
            items[0]
                .uri
                .starts_with("magnet:?xt=urn:btih:0123456789abcdef")
        );

        assert_eq!(items[1].format_badge, "MP3");
        assert_eq!(items[1].seeders, Some(15));
        assert!(!items[1].is_pack);
    }

    #[test]
    fn encodes_nyaa_rss_url_with_spaces_utf8_and_punctuation() {
        let q = "\u{0414}\u{0430}\u{0439}\u{0442}\u{0435} \u{0442}\u{0430}\u{043D}\u{043A}(!)";
        let url_str = build_nyaa_rss_url("https://nyaa.si", q);
        let parsed = url::Url::parse(&url_str).unwrap();
        let pairs: std::collections::HashMap<String, String> = parsed
            .query_pairs()
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect();
        assert_eq!(pairs.get("page").map(String::as_str), Some("rss"));
        assert_eq!(pairs.get("c").map(String::as_str), Some("2_0"));
        assert_eq!(pairs.get("q").map(String::as_str), Some(q));
        assert!(!url_str.contains(' '));
    }

    #[test]
    fn parses_jacred_audio_json_filtering_video_and_sorting_by_seeders() {
        let json = r#"[
          {
            "title": "Some Movie (2025) 1080p BDRip x265 HEVC MKV",
            "magnet": "magnet:?xt=urn:btih:1111111111111111111111111111111111111111",
            "size": 4500000000,
            "sid": 200,
            "tracker": "rutracker"
          },
          {
            "title": "Daite Tank (!) - Discography (2011-2026) MP3 320 kbps",
            "magnet": "magnet:?xt=urn:btih:2222222222222222222222222222222222222222",
            "size": 950000000,
            "sid": 35,
            "tracker": "rutracker"
          },
          {
            "title": "Daite Tank (!) - Discography (2011-2026) FLAC (tracks) lossless",
            "magnet": "magnet:?xt=urn:btih:3333333333333333333333333333333333333333",
            "size": 3200000000,
            "sid": 112,
            "tracker": "rutracker"
          }
        ]"#;

        let items = parse_jacred_audio_json(json, 10).unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].source_name, "RUTRACKER");
        assert_eq!(items[0].format_badge, "FLAC");
        assert_eq!(items[0].seeders, Some(112));
        assert!(items[0].is_pack);
        assert_eq!(items[1].format_badge, "MP3");
        assert_eq!(items[1].seeders, Some(35));
    }

    #[test]
    fn parses_knaben_torrents_csv_rejects_hdtvrip_and_deduplicates_btih() {
        assert!(!is_strict_audio_torrent_title(
            "Classic Albums: Pink Floyd - The Making Of (2003) HDTVRip",
            true
        ));
        assert!(is_strict_audio_torrent_title(
            "Pink Floyd - Discography (1967-2014) [FLAC Lossless]",
            false
        ));

        let knaben_json = r#"{
          "hits": [
            {
              "title": "Vundabar - Gawk (2015) [FLAC]",
              "hash": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
              "bytes": 280000000,
              "seeders": 24,
              "cachedOrigin": "RuTracker"
            }
          ]
        }"#;
        let k_items = parse_knaben_json(knaben_json, 10).unwrap();
        assert_eq!(k_items.len(), 1);
        assert_eq!(k_items[0].source_name, "RUTRACKER");
        assert_eq!(k_items[0].format_badge, "FLAC");
        assert!(k_items[0].uri.starts_with("magnet:?xt=urn:btih:aaaa"));

        let tcsv_json = r#"{
          "torrents": [
            {
              "infohash": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
              "name": "Vundabar - Gawk (2015) [FLAC]",
              "size_bytes": 280000000,
              "seeders": 9
            },
            {
              "infohash": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
              "name": "Random Documentary (2022) 1080p HDTVRip",
              "size_bytes": 900000000,
              "seeders": 50
            }
          ]
        }"#;
        let t_items = parse_torrents_csv_json(tcsv_json, 10).unwrap();
        assert_eq!(t_items.len(), 1);

        let mut combined = Vec::new();
        combined.extend(k_items);
        combined.extend(t_items);
        let deduped = deduplicate_torrents_by_btih(combined);
        assert_eq!(deduped.len(), 1);
        assert_eq!(deduped[0].seeders, Some(24));
    }

    #[test]
    fn parses_apibay_and_torznab_audio_sources() {
        let apibay_json = r#"[
          {
            "id": "0",
            "name": "No results returned",
            "info_hash": "0000000000000000000000000000000000000000",
            "size": "0",
            "seeders": "0"
          },
          {
            "id": "99123",
            "name": "Pink Floyd - Wish You Were Here (1975) [FLAC]",
            "info_hash": "1234567890abcdef1234567890abcdef12345678",
            "size": "320000000",
            "seeders": "48"
          }
        ]"#;
        let ab = parse_apibay_audio_json(apibay_json, 10).unwrap();
        assert_eq!(ab.len(), 1);
        assert_eq!(ab[0].source_name, "APIBAY");
        assert_eq!(ab[0].seeders, Some(48));
        assert_eq!(ab[0].format_badge, "FLAC");
        assert!(
            ab[0]
                .uri
                .starts_with("magnet:?xt=urn:btih:1234567890abcdef")
        );

        let torznab_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
        <rss version="2.0" xmlns:torznab="http://torznab.com/schemas/2015/feed">
          <channel>
            <item>
              <title>Radiohead - OK Computer (1997) [FLAC]</title>
              <size>385000000</size>
              <torznab:attr name="seeders" value="77" />
              <torznab:attr name="magneturl" value="magnet:?xt=urn:btih:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa" />
            </item>
          </channel>
        </rss>"#;
        let tz = parse_torznab_xml(torznab_xml, 10).unwrap();
        assert_eq!(tz.len(), 1);
        assert_eq!(tz[0].source_name, "TORZNAB");
        assert_eq!(tz[0].seeders, Some(77));
        assert_eq!(tz[0].size_bytes, Some(385_000_000));
        assert_eq!(tz[0].format_badge, "FLAC");
    }
}
