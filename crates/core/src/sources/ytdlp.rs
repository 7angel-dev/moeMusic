use std::path::{Path, PathBuf};
use std::process::Stdio;

use serde::Deserialize;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;
use tokio::sync::{mpsc, watch};

use crate::downloader::DownloadProgress;
use crate::error::{CoreError, Result};
use crate::logging::LogCategory;
use crate::models::SourceKind;
use crate::sources::SearchResultItem;

/// Metadata hints extracted from `yt-dlp --print-json` output.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct YtDlpMetadataHint {
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub year: Option<u32>,
    pub thumbnail_url: Option<String>,
}

/// Detects `yt-dlp` binary path from custom path, `PATH`, or common macOS/Linux install paths.
pub fn detect_ytdlp(custom_path: &str) -> Option<PathBuf> {
    let trimmed = custom_path.trim();
    if !trimmed.is_empty() {
        let p = PathBuf::from(trimmed);
        if p.is_file() {
            return Some(p);
        }
    }
    find_in_path_or_common("yt-dlp")
}

/// Returns `true` if `ffmpeg` is available on `PATH` or common macOS/Linux install paths.
pub fn detect_ffmpeg() -> bool {
    detect_ffmpeg_path().is_some()
}

/// Returns the detected `ffmpeg` executable path if present.
pub fn detect_ffmpeg_path() -> Option<PathBuf> {
    find_in_path_or_common("ffmpeg")
}

/// Builds an enriched `PATH` for child processes (`yt-dlp`) so macOS `.app` bundles launched
/// from Finder/Dock still find `ffmpeg`, `deno`, `node`, and managed tools.
fn enriched_child_path() -> std::ffi::OsString {
    let mut dirs: Vec<PathBuf> = vec![
        crate::tool_installer::managed_tools_dir(),
        PathBuf::from("/opt/homebrew/bin"),
        PathBuf::from("/usr/local/bin"),
    ];
    if let Ok(home) = std::env::var("HOME") {
        let h = PathBuf::from(home);
        dirs.push(h.join(".deno/bin"));
        dirs.push(h.join(".bun/bin"));
        dirs.push(h.join(".local/bin"));
    }
    if let Some(existing) = std::env::var_os("PATH") {
        for d in std::env::split_paths(&existing) {
            if !dirs.contains(&d) {
                dirs.push(d);
            }
        }
    }
    std::env::join_paths(dirs).unwrap_or_else(|_| std::env::var_os("PATH").unwrap_or_default())
}

fn find_in_path_or_common(bin_name: &str) -> Option<PathBuf> {
    let managed_candidate = crate::tool_installer::managed_tools_dir().join(bin_name);
    if managed_candidate.is_file() {
        return Some(managed_candidate);
    }
    #[cfg(target_os = "windows")]
    {
        let managed_exe =
            crate::tool_installer::managed_tools_dir().join(format!("{bin_name}.exe"));
        if managed_exe.is_file() {
            return Some(managed_exe);
        }
    }

    if let Ok(path_var) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join(bin_name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }

    let mut extra_dirs = vec![
        PathBuf::from("/opt/homebrew/bin"),
        PathBuf::from("/usr/local/bin"),
        PathBuf::from("/usr/bin"),
    ];
    if let Ok(home) = std::env::var("HOME") {
        extra_dirs.push(PathBuf::from(home).join(".local/bin"));
    }

    for dir in extra_dirs {
        let candidate = dir.join(bin_name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

#[derive(Debug, Deserialize)]
struct YtDlpThumbnail {
    url: Option<String>,
    width: Option<u32>,
    height: Option<u32>,
    preference: Option<i32>,
}

#[derive(Debug, Deserialize)]
struct YtDlpFlatSearch {
    #[serde(default)]
    entries: Vec<YtDlpFlatEntry>,
}

#[derive(Debug, Deserialize)]
struct YtDlpFlatEntry {
    id: Option<String>,
    title: Option<String>,
    artist: Option<String>,
    #[serde(default)]
    artists: Vec<String>,
    creator: Option<String>,
    uploader: Option<String>,
    channel: Option<String>,
    duration: Option<f64>,
    url: Option<String>,
    webpage_url: Option<String>,
    thumbnail: Option<String>,
    #[serde(default)]
    thumbnails: Vec<YtDlpThumbnail>,
}

#[derive(Debug, Deserialize)]
struct YtDlpInfoJson {
    title: Option<String>,
    track: Option<String>,
    artist: Option<String>,
    #[serde(default)]
    artists: Vec<String>,
    creator: Option<String>,
    uploader: Option<String>,
    channel: Option<String>,
    album: Option<String>,
    release_year: Option<u32>,
    upload_date: Option<String>,
    thumbnail: Option<String>,
    #[serde(default)]
    thumbnails: Vec<YtDlpThumbnail>,
}

fn non_empty_trimmed(opt: Option<&str>) -> Option<String> {
    opt.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn strip_topic_suffix(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some(prefix) = trimmed.strip_suffix(" - Topic") {
        prefix.trim().to_owned()
    } else if let Some(prefix) = trimmed.strip_suffix(" - topic") {
        prefix.trim().to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn is_http_url(s: &str) -> bool {
    let trimmed = s.trim();
    trimmed
        .get(..7)
        .is_some_and(|p| p.eq_ignore_ascii_case("http://"))
        || trimmed
            .get(..8)
            .is_some_and(|p| p.eq_ignore_ascii_case("https://"))
}

fn best_thumbnail_url(primary: Option<&str>, thumbnails: &[YtDlpThumbnail]) -> Option<String> {
    if let Some(url) = non_empty_trimmed(primary) {
        return Some(url);
    }
    thumbnails
        .iter()
        .filter_map(|t| {
            let url = non_empty_trimmed(t.url.as_deref())?;
            let area = u64::from(t.width.unwrap_or(0)) * u64::from(t.height.unwrap_or(0));
            let pref = t.preference.unwrap_or(0);
            Some((area, pref, url))
        })
        .max_by_key(|(area, pref, _)| (*area, *pref))
        .map(|(_, _, url)| url)
}

fn split_artist_title(raw_title: &str) -> Option<(String, String)> {
    const SEPARATORS: [&str; 4] = [" - ", " \u{2014} ", " \u{2013} ", " | "];
    for sep in SEPARATORS {
        if let Some((left, right)) = raw_title.split_once(sep) {
            let artist = left.trim();
            let title = right.trim();
            if !artist.is_empty() && !title.is_empty() {
                return Some((artist.to_owned(), title.to_owned()));
            }
        }
    }
    None
}

fn resolve_entry_uri(entry: &YtDlpFlatEntry) -> Option<String> {
    if let Some(url) = non_empty_trimmed(entry.webpage_url.as_deref())
        && is_http_url(&url)
    {
        return Some(url);
    }
    if let Some(url) = non_empty_trimmed(entry.url.as_deref()) {
        if is_http_url(&url) {
            return Some(url);
        }
        return Some(format!("https://www.youtube.com/watch?v={url}"));
    }
    non_empty_trimmed(entry.id.as_deref()).map(|id| format!("https://www.youtube.com/watch?v={id}"))
}

fn resolve_entry_artist(entry: &YtDlpFlatEntry) -> Option<String> {
    if let Some(a) = non_empty_trimmed(entry.artist.as_deref()) {
        return Some(strip_topic_suffix(&a));
    }
    if let Some(first) = entry
        .artists
        .iter()
        .find_map(|s| non_empty_trimmed(Some(s.as_str())))
    {
        return Some(strip_topic_suffix(&first));
    }
    if let Some(c) = non_empty_trimmed(entry.creator.as_deref()) {
        return Some(strip_topic_suffix(&c));
    }
    if let Some(ch) = non_empty_trimmed(entry.channel.as_deref()) {
        return Some(strip_topic_suffix(&ch));
    }
    non_empty_trimmed(entry.uploader.as_deref()).map(|u| strip_topic_suffix(&u))
}

fn entry_to_search_item(entry: YtDlpFlatEntry, fallback_idx: usize) -> Option<SearchResultItem> {
    let title = non_empty_trimmed(entry.title.as_deref())?;
    let uri = resolve_entry_uri(&entry)?;
    let artist = resolve_entry_artist(&entry);
    let thumbnail_url = best_thumbnail_url(entry.thumbnail.as_deref(), &entry.thumbnails);
    let id = non_empty_trimmed(entry.id.as_deref())
        .map(|i| format!("ytdlp:{i}"))
        .unwrap_or_else(|| format!("ytdlp:{fallback_idx}"));

    Some(SearchResultItem {
        id,
        title,
        artist,
        album: None,
        duration_secs: entry.duration,
        size_bytes: None,
        seeders: None,
        format_badge: "WEB".to_owned(),
        source_name: "YT-DLP".to_owned(),
        source_kind: SourceKind::Online,
        uri,
        thumbnail_url,
        is_pack: false,
    })
}

/// Parses `yt-dlp` search stdout supporting BOTH `--dump-single-json` (`{ "entries": [...] }`)
/// and newline-delimited JSON objects as fallback.
pub fn parse_ytdlp_search_output(raw: &str) -> Result<Vec<SearchResultItem>> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }

    // 1. Primary path: single JSON object with `"entries": [...]`.
    if let Ok(parsed) = serde_json::from_str::<YtDlpFlatSearch>(trimmed)
        && !parsed.entries.is_empty()
    {
        let mut results = Vec::with_capacity(parsed.entries.len());
        for entry in parsed.entries {
            if let Some(item) = entry_to_search_item(entry, results.len()) {
                results.push(item);
            }
        }
        return Ok(results);
    }

    // 2. Fallback: newline-delimited JSON objects (or single flat entry JSON).
    let mut results = Vec::new();
    let mut parsed_any = false;
    for line in trimmed.lines() {
        let l = line.trim();
        if !l.starts_with('{') {
            continue;
        }
        if let Ok(batch) = serde_json::from_str::<YtDlpFlatSearch>(l)
            && !batch.entries.is_empty()
        {
            parsed_any = true;
            for entry in batch.entries {
                if let Some(item) = entry_to_search_item(entry, results.len()) {
                    results.push(item);
                }
            }
            continue;
        }
        if let Ok(entry) = serde_json::from_str::<YtDlpFlatEntry>(l) {
            parsed_any = true;
            if let Some(item) = entry_to_search_item(entry, results.len()) {
                results.push(item);
            }
        }
    }

    if parsed_any {
        return Ok(results);
    }

    // 3. Valid empty playlist `{ "entries": [] }` is not an error, just 0 items.
    if serde_json::from_str::<YtDlpFlatSearch>(trimmed).is_ok() {
        return Ok(Vec::new());
    }

    Err(CoreError::Download(format!(
        "invalid yt-dlp search JSON: {}",
        crate::logging::snippet_for_log(trimmed, 160)
    )))
}

/// Extracts normalized artist, title, album, year, and thumbnail URL from `yt-dlp --print-json`.
pub fn parse_ytdlp_metadata_hint(json_str: &str) -> Option<YtDlpMetadataHint> {
    let info = serde_json::from_str::<YtDlpInfoJson>(json_str).ok()?;
    let year = info.release_year.or_else(|| {
        info.upload_date
            .as_deref()
            .and_then(|d| d.get(..4))
            .and_then(|y| y.parse::<u32>().ok())
    });

    let raw_title = non_empty_trimmed(info.title.as_deref());
    let split = raw_title.as_deref().and_then(split_artist_title);

    let joined_artists = {
        let cleaned: Vec<String> = info
            .artists
            .iter()
            .filter_map(|a| non_empty_trimmed(Some(a.as_str())))
            .map(|a| strip_topic_suffix(&a))
            .filter(|a| !a.is_empty())
            .collect();
        (!cleaned.is_empty()).then(|| cleaned.join(", "))
    };

    let artist = non_empty_trimmed(info.artist.as_deref())
        .map(|a| strip_topic_suffix(&a))
        .or(joined_artists)
        .or_else(|| non_empty_trimmed(info.creator.as_deref()).map(|c| strip_topic_suffix(&c)))
        .or_else(|| split.as_ref().map(|(a, _)| a.clone()))
        .or_else(|| non_empty_trimmed(info.channel.as_deref()).map(|c| strip_topic_suffix(&c)))
        .or_else(|| non_empty_trimmed(info.uploader.as_deref()).map(|u| strip_topic_suffix(&u)))
        .filter(|a| !a.is_empty());

    let title = non_empty_trimmed(info.track.as_deref())
        .or_else(|| split.map(|(_, t)| t))
        .or(raw_title);

    let album = non_empty_trimmed(info.album.as_deref());
    let thumbnail_url = best_thumbnail_url(info.thumbnail.as_deref(), &info.thumbnails);

    Some(YtDlpMetadataHint {
        title,
        artist,
        album,
        year,
        thumbnail_url,
    })
}

/// Optional cookie settings passed to `yt-dlp` to bypass YouTube bot verification.
#[derive(Debug, Clone, Copy, Default)]
pub struct YtDlpCookies<'a> {
    pub browser: Option<&'a str>,
    pub file: Option<&'a str>,
}

impl<'a> YtDlpCookies<'a> {
    pub fn from_config(config: &'a crate::config::AppConfig) -> Self {
        let browser = Some(config.ytdlp_cookies_browser.trim())
            .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("none"));
        let file = Some(config.ytdlp_cookies_file.trim()).filter(|s| !s.is_empty());
        Self { browser, file }
    }

    pub fn is_configured(self) -> bool {
        self.file.is_some() || self.browser.is_some()
    }
}

/// Resolves a user-selected browser name into a `yt-dlp --cookies-from-browser` argument.
/// - Native `yt-dlp` browsers (`safari`, `chrome`, `firefox`, `brave`, `edge`, `chromium`, `opera`, `vivaldi`, `whale`)
///   and custom `browser:profile` specs pass through directly.
/// - `"orion"` (macOS WebKit browser by Kagi) probes standard Orion `Cookies.binarycookies` paths and maps to `safari:<path>`.
/// - `"arc"` (macOS Chromium browser) probes Arc's profile directory and maps to `chrome:<path>`.
/// - `"zen"` (Zen Browser, Firefox/Gecko fork) probes Zen profile directories containing `cookies.sqlite` and maps to `firefox:<profile_dir>`.
pub fn resolve_ytdlp_cookies_browser_arg(browser: &str) -> Option<String> {
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from);
    let xdg_config_home = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from);
    let appdata = std::env::var_os("APPDATA").map(PathBuf::from);
    resolve_ytdlp_cookies_browser_arg_with_env(
        browser,
        home.as_deref(),
        xdg_config_home.as_deref(),
        appdata.as_deref(),
    )
}

#[cfg(test)]
fn resolve_ytdlp_cookies_browser_arg_with_home(
    browser: &str,
    home: Option<&Path>,
) -> Option<String> {
    resolve_ytdlp_cookies_browser_arg_with_env(browser, home, None, None)
}

fn resolve_ytdlp_cookies_browser_arg_with_env(
    browser: &str,
    home: Option<&Path>,
    xdg_config_home: Option<&Path>,
    appdata: Option<&Path>,
) -> Option<String> {
    let trimmed = browser.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("none") {
        return None;
    }
    if let Some((prefix, rest)) = trimmed.split_once(':') {
        if prefix.eq_ignore_ascii_case("zen") {
            let custom = Path::new(rest.trim());
            let resolved = resolve_zen_profile_in_root(custom)
                .or_else(|| custom.is_dir().then(|| custom.to_path_buf()));
            if let Some(dir) = resolved {
                crate::log_info!(
                    LogCategory::Download,
                    "YT-DLP",
                    "resolved custom Zen profile -> firefox:{}",
                    dir.display()
                );
                return Some(format!("firefox:{}", dir.display()));
            }
            crate::log_warn!(
                LogCategory::Download,
                "YT-DLP",
                "custom Zen profile path not found: {}",
                custom.display()
            );
            return None;
        }
        return Some(trimmed.to_owned());
    }

    let lower = trimmed.to_ascii_lowercase();
    match lower.as_str() {
        "safari" | "chrome" | "firefox" | "brave" | "edge" | "chromium" | "opera" | "vivaldi"
        | "whale" => Some(lower),
        "zen" => {
            let home_dir = home?;
            if let Some(profile_dir) = resolve_zen_profile_dir(home_dir, xdg_config_home, appdata) {
                crate::log_info!(
                    LogCategory::Download,
                    "YT-DLP",
                    "resolved Zen Browser profile -> firefox:{}",
                    profile_dir.display()
                );
                return Some(format!("firefox:{}", profile_dir.display()));
            }
            let checked: Vec<String> = zen_candidate_roots(home_dir, xdg_config_home, appdata)
                .into_iter()
                .map(|p| p.display().to_string())
                .collect();
            crate::log_warn!(
                LogCategory::Download,
                "YT-DLP",
                "Zen Browser profile with cookies.sqlite not found (checked: {})",
                checked.join(", ")
            );
            None
        }
        "orion" => {
            let home_dir = home?;
            let http_storages = home_dir.join("Library").join("HTTPStorages");
            let primary_candidates = [
                http_storages.join("com.kagi.kagimacOS.binarycookies"),
                http_storages.join("com.kagi.kagimacOS.RC.binarycookies"),
            ];
            for cand in primary_candidates {
                if cand.is_file() {
                    crate::log_info!(
                        LogCategory::Download,
                        "YT-DLP",
                        "resolved Orion cookies -> safari:{}",
                        cand.display()
                    );
                    return Some(format!("safari:{}", cand.display()));
                }
            }

            // Scan ~/Library/HTTPStorages/ for non-PrivateBrowsing com.kagi.kagimacOS*.binarycookies
            // (preferring the most recently modified non-empty profile cookie file).
            if let Ok(entries) = std::fs::read_dir(&http_storages) {
                let mut profile_matches: Vec<(std::time::SystemTime, u64, PathBuf)> = Vec::new();
                for entry in entries.flatten() {
                    let path = entry.path();
                    if !path.is_file() {
                        continue;
                    }
                    let name = entry.file_name().to_string_lossy().into_owned();
                    let lower_name = name.to_ascii_lowercase();
                    if name.starts_with("com.kagi.kagimacOS")
                        && lower_name.ends_with(".binarycookies")
                        && !lower_name.contains("privatebrowsing")
                        && let Ok(meta) = entry.metadata()
                    {
                        let mtime = meta.modified().unwrap_or(std::time::UNIX_EPOCH);
                        profile_matches.push((mtime, meta.len(), path));
                    }
                }
                profile_matches.sort_by(|a, b| {
                    let a_non_empty = a.1 > 0;
                    let b_non_empty = b.1 > 0;
                    b_non_empty.cmp(&a_non_empty).then_with(|| b.0.cmp(&a.0))
                });
                if let Some((_, _, best_path)) = profile_matches.into_iter().next() {
                    crate::log_info!(
                        LogCategory::Download,
                        "YT-DLP",
                        "resolved Orion profile cookies -> safari:{}",
                        best_path.display()
                    );
                    return Some(format!("safari:{}", best_path.display()));
                }
            }

            // Fallback to legacy Orion / WebKit paths.
            let legacy_candidates = [
                home_dir
                    .join("Library")
                    .join("Cookies")
                    .join("com.kagi.kagimacOS.binarycookies"),
                http_storages
                    .join("com.kagi.kagimacOS")
                    .join("Cookies.binarycookies"),
                home_dir
                    .join("Library")
                    .join("Application Support")
                    .join("Orion")
                    .join("Defaults")
                    .join("Cookies.binarycookies"),
            ];
            for cand in legacy_candidates {
                if cand.is_file() {
                    crate::log_info!(
                        LogCategory::Download,
                        "YT-DLP",
                        "resolved legacy Orion cookies -> safari:{}",
                        cand.display()
                    );
                    return Some(format!("safari:{}", cand.display()));
                }
            }

            crate::log_warn!(
                LogCategory::Download,
                "YT-DLP",
                "Orion Cookies.binarycookies not found under ~/Library/HTTPStorages (or blocked by macOS Full Disk Access)"
            );
            None
        }
        "arc" => {
            let home_dir = home?;
            let arc_candidates = [
                home_dir
                    .join("Library")
                    .join("Application Support")
                    .join("Arc")
                    .join("User Data")
                    .join("Default"),
                home_dir
                    .join("Library")
                    .join("Application Support")
                    .join("Arc")
                    .join("User Data"),
            ];
            for cand in arc_candidates {
                if cand.is_dir() {
                    crate::log_info!(
                        LogCategory::Download,
                        "YT-DLP",
                        "resolved Arc profile -> chrome:{}",
                        cand.display()
                    );
                    return Some(format!("chrome:{}", cand.display()));
                }
            }
            crate::log_warn!(
                LogCategory::Download,
                "YT-DLP",
                "Arc profile directory not found under ~/Library/Application Support/Arc"
            );
            None
        }
        _ => Some(trimmed.to_owned()),
    }
}

fn zen_candidate_roots(
    home: &Path,
    xdg_config_home: Option<&Path>,
    appdata: Option<&Path>,
) -> Vec<PathBuf> {
    let mut roots = Vec::with_capacity(8);

    #[cfg(target_os = "macos")]
    {
        let app_support = home.join("Library").join("Application Support");
        roots.push(app_support.join("zen"));
        roots.push(app_support.join("ZenBrowser"));
    }

    #[cfg(target_os = "windows")]
    if let Some(ad) = appdata {
        roots.push(ad.join("zen"));
        roots.push(ad.join("ZenBrowser"));
    }
    #[cfg(not(target_os = "windows"))]
    let _ = appdata;

    // Linux native, XDG (Zen 1.18.6b+), and Flatpak (current + legacy app IDs).
    roots.push(home.join(".zen"));
    let xdg_zen = xdg_config_home
        .map(|x| x.join("zen"))
        .unwrap_or_else(|| home.join(".config").join("zen"));
    roots.push(xdg_zen);
    let var_app = home.join(".var").join("app");
    let flathub_cur = var_app.join("app.zen_browser.zen");
    roots.push(flathub_cur.join(".zen"));
    roots.push(flathub_cur.join("config").join("zen"));
    let flathub_old = var_app.join("io.github.zen_browser.zen");
    roots.push(flathub_old.join(".zen"));
    roots.push(flathub_old.join("config").join("zen"));

    roots
}

/// Resolves the active Zen Browser profile directory containing `cookies.sqlite`.
pub fn resolve_zen_profile_dir(
    home: &Path,
    xdg_config_home: Option<&Path>,
    appdata: Option<&Path>,
) -> Option<PathBuf> {
    for root in zen_candidate_roots(home, xdg_config_home, appdata) {
        if !root.is_dir() {
            continue;
        }
        if let Some(profile) = resolve_zen_profile_in_root(&root) {
            return Some(profile);
        }
    }
    None
}

fn join_relative_segments(base: &Path, rel: &str) -> PathBuf {
    let mut out = base.to_path_buf();
    for seg in rel.split(['/', '\\']) {
        let s = seg.trim();
        if !s.is_empty() && s != "." {
            out.push(s);
        }
    }
    out
}

fn resolve_zen_profile_in_root(root: &Path) -> Option<PathBuf> {
    if root.join("cookies.sqlite").is_file() {
        return Some(root.to_path_buf());
    }

    // 1. Check `installs.ini` for `Default=<path>`.
    let installs_ini = root.join("installs.ini");
    if let Ok(content) = std::fs::read_to_string(&installs_ini) {
        for raw_line in content.lines() {
            let line = raw_line.trim();
            if let Some((k, v)) = line.split_once('=')
                && k.trim().eq_ignore_ascii_case("Default")
            {
                let val = v.trim();
                if !val.is_empty() {
                    let cand = if Path::new(val).is_absolute() {
                        PathBuf::from(val)
                    } else {
                        join_relative_segments(root, val)
                    };
                    if cand.join("cookies.sqlite").is_file() {
                        return Some(cand);
                    }
                }
            }
        }
    }

    // 2. Check `profiles.ini` (`[ProfileN]` sections, preferring `Default=1`).
    let profiles_ini = root.join("profiles.ini");
    if let Ok(content) = std::fs::read_to_string(&profiles_ini) {
        struct IniProfile {
            path: String,
            is_relative: bool,
            is_default: bool,
        }
        let mut profiles: Vec<IniProfile> = Vec::new();
        let mut current: Option<IniProfile> = None;

        for raw_line in content.lines() {
            let line = raw_line.trim();
            if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
                continue;
            }
            if line.starts_with('[') && line.ends_with(']') {
                if let Some(prev) = current.take()
                    && !prev.path.is_empty()
                {
                    profiles.push(prev);
                }
                let sec = &line[1..line.len() - 1];
                if sec.to_ascii_lowercase().starts_with("profile") {
                    current = Some(IniProfile {
                        path: String::new(),
                        is_relative: true,
                        is_default: false,
                    });
                }
                continue;
            }
            if let Some(ref mut prof) = current
                && let Some((k, v)) = line.split_once('=')
            {
                let key = k.trim();
                let val = v.trim();
                if key.eq_ignore_ascii_case("Path") {
                    prof.path = val.to_owned();
                } else if key.eq_ignore_ascii_case("IsRelative") {
                    prof.is_relative = val != "0";
                } else if key.eq_ignore_ascii_case("Default") {
                    prof.is_default = val == "1";
                }
            }
        }
        if let Some(last) = current
            && !last.path.is_empty()
        {
            profiles.push(last);
        }

        // Check `Default=1` profiles first, then remaining profiles.
        for want_default in [true, false] {
            for prof in profiles.iter().filter(|p| p.is_default == want_default) {
                let cand = if prof.is_relative {
                    join_relative_segments(root, &prof.path)
                } else {
                    PathBuf::from(&prof.path)
                };
                if cand.join("cookies.sqlite").is_file() {
                    return Some(cand);
                }
            }
        }
    }

    // 3. Fallback: scan direct children of `<root>` and `<root>/Profiles` for `cookies.sqlite`,
    // preferring the newest `cookies.sqlite` mtime (and `default` in directory name on ties).
    let scan_dirs = [root.to_path_buf(), root.join("Profiles")];
    let mut found: Vec<(std::time::SystemTime, bool, PathBuf)> = Vec::new();
    for dir in scan_dirs {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let cookie_db = path.join("cookies.sqlite");
            if let Ok(meta) = std::fs::metadata(&cookie_db)
                && meta.is_file()
            {
                let mtime = meta.modified().unwrap_or(std::time::UNIX_EPOCH);
                let is_default_name = entry
                    .file_name()
                    .to_string_lossy()
                    .to_ascii_lowercase()
                    .contains("default");
                found.push((mtime, is_default_name, path));
            }
        }
    }
    found.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
    found.into_iter().next().map(|(_, _, p)| p)
}

fn apply_cookie_args(cmd: &mut Command, cookies: YtDlpCookies<'_>) {
    if let Some(file) = cookies.file.map(str::trim).filter(|s| !s.is_empty()) {
        cmd.args(["--cookies", file]);
    } else if let Some(browser) = cookies.browser
        && let Some(resolved) = resolve_ytdlp_cookies_browser_arg(browser)
    {
        cmd.args(["--cookies-from-browser", &resolved]);
    }
}

/// Runs `yt-dlp --dump-single-json --flat-playlist --no-warnings "ytsearchN:<query>"`.
pub async fn search_ytdlp(
    ytdlp_bin: &Path,
    query: &str,
    limit: usize,
    proxy_url: Option<&str>,
    cookies: YtDlpCookies<'_>,
) -> Result<Vec<SearchResultItem>> {
    search_ytdlp_with_prefix(
        ytdlp_bin, "ytsearch", "YT-DLP", query, limit, proxy_url, cookies,
    )
    .await
}

/// Runs `yt-dlp --dump-single-json --flat-playlist --no-warnings "scsearchN:<query>"` for SoundCloud.
pub async fn search_soundcloud(
    ytdlp_bin: &Path,
    query: &str,
    limit: usize,
    proxy_url: Option<&str>,
    cookies: YtDlpCookies<'_>,
) -> Result<Vec<SearchResultItem>> {
    search_ytdlp_with_prefix(
        ytdlp_bin,
        "scsearch",
        "SOUNDCLOUD",
        query,
        limit,
        proxy_url,
        cookies,
    )
    .await
}

/// Returns `true` if `url_or_spec` targets YouTube (`youtube.com`, `youtu.be`, `music.youtube.com`, or `ytsearch`).
pub fn is_youtube_url(url_or_spec: &str) -> bool {
    let lower = url_or_spec.trim().to_ascii_lowercase();
    lower.starts_with("ytsearch")
        || lower.contains("youtube.com/")
        || lower.contains("youtu.be/")
        || lower.ends_with("youtube.com")
        || lower.ends_with("youtu.be")
}

/// Builds YouTube-specific `yt-dlp` EJS & `deno` JS runtime arguments.
/// Returns an empty `Vec` for non-YouTube URLs.
pub fn build_youtube_js_args(url_or_spec: &str, deno_bin: Option<&Path>) -> Vec<String> {
    if !is_youtube_url(url_or_spec) {
        return Vec::new();
    }
    let mut args = Vec::with_capacity(4);
    if let Some(deno) = deno_bin {
        args.push("--js-runtimes".to_owned());
        args.push(format!("deno:{}", deno.display()));
    }
    args.push("--remote-components".to_owned());
    args.push("ejs:github".to_owned());
    args
}

/// Returns `true` if `yt-dlp` stderr indicates an older binary that does not recognize
/// `--remote-components` or `--js-runtimes`.
pub fn is_unrecognized_ytdlp_flag_error(stderr: &str) -> bool {
    let lower = stderr.to_ascii_lowercase();
    lower.contains("unrecognized arguments: --remote-components")
        || lower.contains("unrecognized arguments: --js-runtimes")
        || lower.contains("no such option: --remote-components")
        || lower.contains("no such option: --js-runtimes")
}

/// Extracts the primary `ERROR:` line and up to 3 relevant `WARNING:` diagnostic lines
/// from `yt-dlp` stderr (JS runtime, challenge solver, remote components, cookies, keyring).
pub fn extract_ytdlp_diagnostics(stderr_lines: &[String]) -> (String, Vec<String>) {
    let primary_err = stderr_lines
        .iter()
        .find(|l| l.starts_with("ERROR:"))
        .or_else(|| stderr_lines.last())
        .cloned()
        .unwrap_or_else(|| "unknown yt-dlp error".to_owned());

    let mut warnings = Vec::new();
    for line in stderr_lines {
        if warnings.len() >= 3 {
            break;
        }
        let lower = line.to_ascii_lowercase();
        let is_warn = line.starts_with("WARNING:") || lower.contains("warning:");
        if is_warn
            && (lower.contains("js runtime")
                || lower.contains("javascript runtime")
                || lower.contains("challenge solver")
                || lower.contains("remote component")
                || lower.contains("cookies")
                || lower.contains("sign in")
                || lower.contains("dpapi")
                || lower.contains("keyring")
                || lower.contains("deno")
                || lower.contains("ejs"))
        {
            warnings.push(line.clone());
        }
    }
    (primary_err, warnings)
}

async fn search_ytdlp_with_prefix(
    ytdlp_bin: &Path,
    prefix: &str,
    source_label: &str,
    query: &str,
    limit: usize,
    proxy_url: Option<&str>,
    cookies: YtDlpCookies<'_>,
) -> Result<Vec<SearchResultItem>> {
    match search_ytdlp_with_prefix_inner(
        ytdlp_bin,
        prefix,
        source_label,
        query,
        limit,
        proxy_url,
        cookies,
        true,
    )
    .await
    {
        Ok(res) => Ok(res),
        Err(err) if is_unrecognized_ytdlp_flag_error(&err.to_string()) => {
            crate::log_warn!(
                LogCategory::Search,
                source_label,
                "yt-dlp binary is outdated — update yt-dlp in SETTINGS (retrying without JS/EJS flags)"
            );
            search_ytdlp_with_prefix_inner(
                ytdlp_bin,
                prefix,
                source_label,
                query,
                limit,
                proxy_url,
                cookies,
                false,
            )
            .await
        }
        Err(err) => Err(err),
    }
}

#[allow(clippy::too_many_arguments)]
async fn search_ytdlp_with_prefix_inner(
    ytdlp_bin: &Path,
    prefix: &str,
    source_label: &str,
    query: &str,
    limit: usize,
    proxy_url: Option<&str>,
    cookies: YtDlpCookies<'_>,
    use_js_flags: bool,
) -> Result<Vec<SearchResultItem>> {
    let search_spec = format!("{prefix}{}:{query}", limit.clamp(1, 20));
    let mut cmd = crate::process::hidden_tokio_command(ytdlp_bin);
    cmd.env("PATH", enriched_child_path());
    cmd.args([
        "--dump-single-json",
        "--flat-playlist",
        "--no-warnings",
        "--skip-download",
    ]);
    if use_js_flags {
        let deno = crate::tool_installer::resolve_deno_binary();
        cmd.args(build_youtube_js_args(&search_spec, deno.as_deref()));
    }
    if let Some(proxy) = proxy_url.map(str::trim).filter(|s| !s.is_empty()) {
        cmd.args(["--proxy", proxy]);
    }
    apply_cookie_args(&mut cmd, cookies);
    cmd.arg(&search_spec);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let output = tokio::time::timeout(std::time::Duration::from_secs(20), cmd.output())
        .await
        .map_err(|_| CoreError::Network(format!("{source_label} search timed out")))?
        .map_err(|e| CoreError::Download(format!("failed to run yt-dlp: {e}")))?;

    let stdout_str = String::from_utf8_lossy(&output.stdout);
    let stderr_str = String::from_utf8_lossy(&output.stderr);

    if !output.status.success() {
        let stderr_snip = crate::logging::snippet_for_log(&stderr_str, 200);
        crate::log_warn!(
            LogCategory::Search,
            source_label,
            "search exited with {} for '{}': {}",
            output.status,
            query,
            stderr_snip
        );
        return Err(CoreError::Download(format!(
            "{source_label} search exited with {}: {}",
            output.status,
            stderr_str.lines().next().unwrap_or("unknown error")
        )));
    }

    let mut results = parse_ytdlp_search_output(&stdout_str)?;
    for item in &mut results {
        item.source_name = source_label.to_owned();
        if source_label == "SOUNDCLOUD" {
            item.format_badge = "SC".to_owned();
            if item.id.starts_with("ytdlp:") {
                item.id = item.id.replacen("ytdlp:", "sc:", 1);
            }
        }
    }
    if results.is_empty() {
        let stdout_snip = crate::logging::snippet_for_log(&stdout_str, 180);
        let stderr_snip = crate::logging::snippet_for_log(&stderr_str, 180);
        crate::log_warn!(
            LogCategory::Search,
            source_label,
            "search for '{}' returned 0 entries (status={}, stdout='{}', stderr='{}')",
            query,
            output.status,
            stdout_snip,
            stderr_snip
        );
    }

    Ok(results)
}

/// Downloads an online audio URL into `staging_dir` via `yt-dlp`, returning downloaded audio paths + metadata hint.
/// Automatically retries once on YouTube bot checks (when no cookies are configured) or on
/// `"Requested format is not available"` with a broad `-f ba/b` fallback.
#[allow(clippy::too_many_arguments)]
pub async fn download_online_audio(
    ytdlp_bin: &Path,
    url: &str,
    staging_dir: &Path,
    preferred_format: &str,
    proxy_url: Option<&str>,
    cookies: YtDlpCookies<'_>,
    progress_tx: Option<mpsc::UnboundedSender<DownloadProgress>>,
    cancel_rx: Option<watch::Receiver<bool>>,
) -> Result<(Vec<PathBuf>, YtDlpMetadataHint)> {
    match run_ytdlp_download_once(
        ytdlp_bin,
        url,
        staging_dir,
        preferred_format,
        proxy_url,
        cookies,
        None,
        None,
        true,
        progress_tx.clone(),
        cancel_rx.clone(),
    )
    .await
    {
        Ok(res) => Ok(res),
        Err(err) => {
            let err_str = err.to_string();
            if is_unrecognized_ytdlp_flag_error(&err_str) {
                crate::log_warn!(
                    LogCategory::Download,
                    "DL/YT-DLP",
                    "yt-dlp binary is outdated — update yt-dlp in SETTINGS (retrying without JS/EJS flags)"
                );
                return run_ytdlp_download_once(
                    ytdlp_bin,
                    url,
                    staging_dir,
                    preferred_format,
                    proxy_url,
                    cookies,
                    None,
                    None,
                    false,
                    progress_tx,
                    cancel_rx,
                )
                .await;
            }

            let err_lower = err_str.to_ascii_lowercase();
            let is_bot_check = err_lower.contains("sign in to confirm")
                || err_lower.contains("not a bot")
                || err_lower.contains("confirm you're not a bot");
            if is_bot_check && !cookies.is_configured() {
                crate::log_warn!(
                    LogCategory::Download,
                    "DL/YT-DLP",
                    "YouTube bot check hit for '{url}'; retrying once with android_vr,tv client"
                );
                match run_ytdlp_download_once(
                    ytdlp_bin,
                    url,
                    staging_dir,
                    preferred_format,
                    proxy_url,
                    cookies,
                    Some("youtube:player_client=android_vr,tv"),
                    None,
                    true,
                    progress_tx,
                    cancel_rx,
                )
                .await
                {
                    Ok(res) => return Ok(res),
                    Err(_) => {
                        let msg = "YouTube bot check: select your browser in SETTINGS -> YT-DLP COOKIES (e.g. zen/firefox/orion/safari/chrome) or use SoundCloud/Torrents".to_owned();
                        crate::log_error!(LogCategory::Download, "DL/YT-DLP", "{msg}");
                        return Err(CoreError::Download(msg));
                    }
                }
            }

            if err_lower.contains("requested format is not available") {
                crate::log_warn!(
                    LogCategory::Download,
                    "DL/YT-DLP",
                    "format unavailable for '{url}'; retrying once with -f ba/b"
                );
                let retry_res = run_ytdlp_download_once(
                    ytdlp_bin,
                    url,
                    staging_dir,
                    preferred_format,
                    proxy_url,
                    cookies,
                    None,
                    Some("ba/b"),
                    true,
                    progress_tx,
                    cancel_rx,
                )
                .await;
                if let Err(retry_err) = retry_res {
                    let retry_str = retry_err.to_string();
                    if is_youtube_url(url)
                        && retry_str
                            .to_ascii_lowercase()
                            .contains("requested format is not available")
                        && crate::tool_installer::resolve_deno_binary().is_none()
                    {
                        let hinted = format!(
                            "{retry_str} | hint: install Deno and update yt-dlp in SETTINGS -> TOOLS for YouTube JS challenges"
                        );
                        crate::log_warn!(LogCategory::Download, "DL/YT-DLP", "{hinted}");
                        return Err(CoreError::Download(hinted));
                    }
                    return Err(retry_err);
                }
                return retry_res;
            }

            Err(err)
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_ytdlp_download_once(
    ytdlp_bin: &Path,
    url: &str,
    staging_dir: &Path,
    preferred_format: &str,
    proxy_url: Option<&str>,
    cookies: YtDlpCookies<'_>,
    extractor_args: Option<&str>,
    format_override: Option<&str>,
    use_js_flags: bool,
    progress_tx: Option<mpsc::UnboundedSender<DownloadProgress>>,
    mut cancel_rx: Option<watch::Receiver<bool>>,
) -> Result<(Vec<PathBuf>, YtDlpMetadataHint)> {
    tokio::fs::create_dir_all(staging_dir)
        .await
        .map_err(CoreError::Io)?;

    let ffmpeg_path = detect_ffmpeg_path();
    let fmt = preferred_format.trim().to_ascii_lowercase();
    let output_tmpl = staging_dir.join("%(title).100s.%(ext)s");

    let mut cmd = crate::process::hidden_tokio_command(ytdlp_bin);
    cmd.stdin(Stdio::null());
    cmd.env("PATH", enriched_child_path());
    cmd.args([
        "--newline",
        "--no-playlist",
        "--no-write-info-json",
        "--print-json",
        "--no-simulate",
        "-o",
        &output_tmpl.to_string_lossy(),
    ]);
    if use_js_flags {
        let deno = crate::tool_installer::resolve_deno_binary();
        cmd.args(build_youtube_js_args(url, deno.as_deref()));
    }

    if let Some(ref ff) = ffmpeg_path {
        let format_spec =
            format_override.unwrap_or("bestaudio[ext=m4a]/bestaudio/best[ext=mp4]/best");
        let audio_target = match fmt.as_str() {
            "flac" | "mp3" | "m4a" => fmt.as_str(),
            _ => "m4a",
        };
        cmd.args([
            "-f",
            format_spec,
            "-x",
            "--audio-format",
            audio_target,
            "--postprocessor-args",
            "FixupM4a+ffmpeg_o:-movflags +faststart",
        ]);
        if let Some(ff_dir) = ff.parent() {
            cmd.args(["--ffmpeg-location", &ff_dir.to_string_lossy()]);
        }
    } else {
        let format_spec = format_override.unwrap_or(
            "bestaudio[ext=m4a]/bestaudio[ext=mp3]/bestaudio[ext=ogg]/bestaudio/best[ext=mp4]/best",
        );
        cmd.args(["-f", format_spec]);
    }

    if let Some(proxy) = proxy_url.map(str::trim).filter(|s| !s.is_empty()) {
        cmd.args(["--proxy", proxy]);
    }
    apply_cookie_args(&mut cmd, cookies);
    if let Some(eargs) = extractor_args {
        cmd.args(["--extractor-args", eargs]);
    }
    cmd.arg(url);
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());

    let mut child = cmd
        .spawn()
        .map_err(|e| CoreError::Download(format!("failed to spawn yt-dlp: {e}")))?;

    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| CoreError::Download("yt-dlp stdout unavailable".to_owned()))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| CoreError::Download("yt-dlp stderr unavailable".to_owned()))?;

    let mut out_lines = BufReader::new(stdout).lines();
    let mut err_lines = BufReader::new(stderr).lines();
    let mut out_done = false;
    let mut err_done = false;
    let mut json_line: Option<String> = None;
    let mut stderr_lines: Vec<String> = Vec::new();

    while !out_done || !err_done {
        tokio::select! {
            _ = async {
                if let Some(ref mut rx) = cancel_rx {
                    let _ = rx.changed().await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => {
                if cancel_rx.as_ref().is_some_and(|rx| *rx.borrow()) {
                    let _ = child.kill().await;
                    return Err(CoreError::Download("cancelled".to_owned()));
                }
            }
            line_res = out_lines.next_line(), if !out_done => {
                match line_res {
                    Ok(Some(line)) => {
                        let trimmed = line.trim();
                        if trimmed.starts_with('{') && trimmed.ends_with('}') {
                            json_line = Some(trimmed.to_owned());
                        } else if let Some(pct) = parse_ytdlp_progress(trimmed)
                            && let Some(ref tx) = progress_tx
                        {
                            let _ = tx.send(DownloadProgress {
                                downloaded_bytes: 0,
                                total_bytes: 0,
                                speed_bps: 0,
                                peers: 0,
                                percent: pct,
                            });
                        }
                    }
                    _ => out_done = true,
                }
            }
            err_res = err_lines.next_line(), if !err_done => {
                match err_res {
                    Ok(Some(line)) => {
                        let trimmed = line.trim();
                        if let Some(pct) = parse_ytdlp_progress(trimmed)
                            && let Some(ref tx) = progress_tx
                        {
                            let _ = tx.send(DownloadProgress {
                                downloaded_bytes: 0,
                                total_bytes: 0,
                                speed_bps: 0,
                                peers: 0,
                                percent: pct,
                            });
                        } else if !trimmed.is_empty() && stderr_lines.len() < 40 {
                            stderr_lines.push(trimmed.to_owned());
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
        .map_err(|e| CoreError::Download(format!("yt-dlp wait failed: {e}")))?;

    if !status.success() {
        let (primary_err, key_warnings) = extract_ytdlp_diagnostics(&stderr_lines);
        for w in &key_warnings {
            crate::log_warn!(
                LogCategory::Download,
                "DL/YT-DLP",
                "{}",
                crate::logging::snippet_for_log(w, 260)
            );
        }
        let full_stderr = stderr_lines.join(" | ");
        crate::log_error!(
            LogCategory::Download,
            "DL/YT-DLP",
            "download failed ({status}) for '{url}' [bin={}]: {}",
            ytdlp_bin.display(),
            crate::logging::snippet_for_log(&full_stderr, 400)
        );

        let lower_err = full_stderr.to_ascii_lowercase();
        if lower_err.contains("drm protected") {
            return Err(CoreError::Download(
                "SoundCloud Go+ DRM-protected track (try another upload or source)".to_owned(),
            ));
        }
        if lower_err.contains("operation not permitted")
            && (lower_err.contains("cookie") || lower_err.contains("binarycookies"))
        {
            return Err(CoreError::Download(
                "macOS denied access to browser cookies — grant Full Disk Access to moeMusic in System Settings -> Privacy & Security, or use Firefox / cookies.txt".to_owned(),
            ));
        }

        return Err(CoreError::Download(format!(
            "yt-dlp failed ({status}): {primary_err}"
        )));
    }

    let hint = json_line
        .as_deref()
        .and_then(parse_ytdlp_metadata_hint)
        .unwrap_or_default();

    let mut files = crate::queue::collect_audio_paths(&[staging_dir.to_path_buf()]);
    if files.is_empty() {
        // Fallback when ffmpeg was unavailable and YouTube delivered a muxed `.mp4` (AAC inside ISO MP4):
        // rename `.mp4` -> `.m4a` so symphonia/lofty handle it cleanly.
        if let Ok(entries) = std::fs::read_dir(staging_dir) {
            for entry in entries.flatten() {
                let p = entry.path();
                if p.is_file()
                    && p.extension()
                        .and_then(|e| e.to_str())
                        .is_some_and(|e| e.eq_ignore_ascii_case("mp4"))
                {
                    let m4a_path = p.with_extension("m4a");
                    if std::fs::rename(&p, &m4a_path).is_ok() {
                        files.push(m4a_path);
                    }
                }
            }
        }
    }
    if files.is_empty() {
        let staged_names: Vec<String> = std::fs::read_dir(staging_dir)
            .ok()
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        let has_webm = staged_names
            .iter()
            .any(|n| n.to_ascii_lowercase().ends_with(".webm"));
        let msg = if has_webm && ffmpeg_path.is_none() {
            "YouTube returned a .webm audio stream — click INSTALL FFMPEG in SEARCH/SETTINGS to convert automatically".to_owned()
        } else {
            format!(
                "yt-dlp exited 0 but produced no supported audio files (staged: {staged_names:?})"
            )
        };
        crate::log_error!(LogCategory::Download, "YT-DLP", "{msg}");
        return Err(CoreError::Download(msg));
    }
    crate::log_info!(
        LogCategory::Download,
        "YT-DLP",
        "downloaded {} audio file(s) from {url} (artist={:?}, title={:?}, thumb={})",
        files.len(),
        hint.artist,
        hint.title,
        hint.thumbnail_url.is_some()
    );

    Ok((files, hint))
}

/// Parses percentage from a `yt-dlp --newline` progress line (e.g. `[download]  42.3% of 4.12MiB`).
pub fn parse_ytdlp_progress(line: &str) -> Option<f32> {
    if !line.starts_with("[download]") {
        return None;
    }
    let pct_pos = line.find('%')?;
    let before = line[..pct_pos].trim();
    let token = before.split_whitespace().last()?;
    let val: f32 = token.parse().ok()?;
    val.is_finite().then(|| val.clamp(0.0, 100.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_ytdlp_progress_lines() {
        assert_eq!(
            parse_ytdlp_progress("[download]  42.3% of   4.12MiB at    1.50MiB/s ETA 00:01"),
            Some(42.3)
        );
        assert_eq!(
            parse_ytdlp_progress("[download] 100% of 3.50MiB in 00:02"),
            Some(100.0)
        );
        assert_eq!(
            parse_ytdlp_progress("[ExtractAudio] Destination: foo.mp3"),
            None
        );
    }

    #[test]
    fn parses_flat_playlist_json_with_bare_id_and_utf8_title() {
        // Unicode-escaped non-ASCII title ("Daite tank(!) - Lyudi" in Russian) to verify UTF-8
        // handling while keeping source files strictly ASCII-safe.
        let utf8_title = "\u{0414}\u{0430}\u{0439}\u{0442}\u{0435} \u{0442}\u{0430}\u{043D}\u{043A}(!) - \u{041B}\u{044E}\u{0434}\u{0438}";
        let json = format!(
            r#"{{
              "id": "ytsearch12:query",
              "entries": [
                {{
                  "id": "abc123XYZ90",
                  "url": "abc123XYZ90",
                  "title": "{utf8_title}",
                  "uploader": "Daite Tank - Topic",
                  "duration": 214.0,
                  "thumbnails": [
                    {{"url": "https://i.ytimg.com/vi/abc123XYZ90/default.jpg", "width": 120, "height": 90}},
                    {{"url": "https://i.ytimg.com/vi_webp/abc123XYZ90/maxresdefault.webp", "width": 1280, "height": 720}}
                  ]
                }}
              ]
            }}"#
        );

        let items = parse_ytdlp_search_output(&json).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].title, utf8_title);
        assert_eq!(items[0].uri, "https://www.youtube.com/watch?v=abc123XYZ90");
        assert_eq!(items[0].artist.as_deref(), Some("Daite Tank"));
        assert_eq!(
            items[0].thumbnail_url.as_deref(),
            Some("https://i.ytimg.com/vi_webp/abc123XYZ90/maxresdefault.webp")
        );
    }

    #[test]
    fn parses_ytdlp_metadata_hint_topic_and_title_split_fallbacks() {
        let json_split = r#"{
            "title": "Kenshi Yonezu - Kick Back",
            "artist": null,
            "channel": "Kenshi Yonezu - Topic",
            "upload_date": "20221012",
            "thumbnails": [
                {"url": "https://i.ytimg.com/vi/x/hqdefault.jpg", "width": 480, "height": 360}
            ]
        }"#;
        let hint = parse_ytdlp_metadata_hint(json_split).unwrap();
        assert_eq!(hint.artist.as_deref(), Some("Kenshi Yonezu"));
        assert_eq!(hint.title.as_deref(), Some("Kick Back"));
        assert_eq!(hint.year, Some(2022));
        assert_eq!(
            hint.thumbnail_url.as_deref(),
            Some("https://i.ytimg.com/vi/x/hqdefault.jpg")
        );

        let json_topic_only = r#"{
            "title": "Idol",
            "artist": null,
            "uploader": "YOASOBI - Topic",
            "album": "THE BOOK 3",
            "release_year": 2023
        }"#;
        let hint2 = parse_ytdlp_metadata_hint(json_topic_only).unwrap();
        assert_eq!(hint2.artist.as_deref(), Some("YOASOBI"));
        assert_eq!(hint2.title.as_deref(), Some("Idol"));
        assert_eq!(hint2.album.as_deref(), Some("THE BOOK 3"));
        assert_eq!(hint2.year, Some(2023));
    }

    #[test]
    fn resolves_ytdlp_browser_cookies_for_native_custom_and_orion() {
        assert_eq!(
            resolve_ytdlp_cookies_browser_arg_with_home("firefox", None).as_deref(),
            Some("firefox")
        );
        assert_eq!(
            resolve_ytdlp_cookies_browser_arg_with_home(
                "safari:/custom/Cookies.binarycookies",
                None
            )
            .as_deref(),
            Some("safari:/custom/Cookies.binarycookies")
        );
        assert_eq!(
            resolve_ytdlp_cookies_browser_arg_with_home("none", None),
            None
        );

        let fake_home =
            std::env::temp_dir().join(format!("moemusic-orion-test-{}", std::process::id()));
        let storages = fake_home.join("Library").join("HTTPStorages");
        std::fs::create_dir_all(&storages).unwrap();

        // PrivateBrowsing cookie file must be ignored.
        let private_cookie =
            storages.join("com.kagi.kagimacOS.PrivateBrowsing.12345.binarycookies");
        std::fs::write(&private_cookie, b"priv").unwrap();
        assert_eq!(
            resolve_ytdlp_cookies_browser_arg_with_home("orion", Some(&fake_home)),
            None
        );

        // Primary Orion cookie file directly inside ~/Library/HTTPStorages/ must be detected.
        let orion_cookie = storages.join("com.kagi.kagimacOS.binarycookies");
        std::fs::write(&orion_cookie, b"cook").unwrap();
        let resolved =
            resolve_ytdlp_cookies_browser_arg_with_home("orion", Some(&fake_home)).unwrap();
        assert_eq!(resolved, format!("safari:{}", orion_cookie.display()));

        let _ = std::fs::remove_dir_all(&fake_home);
    }

    #[test]
    fn resolves_zen_native_linux_via_profiles_ini_default() {
        let fake_home =
            std::env::temp_dir().join(format!("moemusic-zen-native-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&fake_home);

        let zen_root = fake_home.join(".zen");
        let prof_alt = zen_root.join("aaa111.other");
        let prof_def = zen_root.join("bbb222.default-release");
        std::fs::create_dir_all(&prof_alt).unwrap();
        std::fs::create_dir_all(&prof_def).unwrap();
        std::fs::write(prof_alt.join("cookies.sqlite"), b"alt").unwrap();
        std::fs::write(prof_def.join("cookies.sqlite"), b"def").unwrap();
        std::fs::write(
            zen_root.join("profiles.ini"),
            "[Profile0]\nName=Other\nIsRelative=1\nPath=aaa111.other\n\n[Profile1]\nName=Default\nIsRelative=1\nPath=bbb222.default-release\nDefault=1\n",
        )
        .unwrap();

        let resolved =
            resolve_ytdlp_cookies_browser_arg_with_env("zen", Some(&fake_home), None, None)
                .unwrap();
        assert_eq!(resolved, format!("firefox:{}", prof_def.display()));

        let _ = std::fs::remove_dir_all(&fake_home);
    }

    #[test]
    fn falls_back_to_zen_xdg_and_flatpak_roots() {
        let fake_home =
            std::env::temp_dir().join(format!("moemusic-zen-xdg-fp-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&fake_home);

        // 1. Flatpak root when neither ~/.zen nor ~/.config/zen exists.
        let fp_prof = fake_home
            .join(".var")
            .join("app")
            .join("app.zen_browser.zen")
            .join(".zen")
            .join("fp123.default");
        std::fs::create_dir_all(&fp_prof).unwrap();
        std::fs::write(fp_prof.join("cookies.sqlite"), b"fp").unwrap();

        let resolved_fp =
            resolve_ytdlp_cookies_browser_arg_with_env("zen", Some(&fake_home), None, None)
                .unwrap();
        assert_eq!(resolved_fp, format!("firefox:{}", fp_prof.display()));

        // 2. XDG ~/.config/zen takes priority over Flatpak when present.
        let xdg_prof = fake_home.join(".config").join("zen").join("xdg456.default");
        std::fs::create_dir_all(&xdg_prof).unwrap();
        std::fs::write(xdg_prof.join("cookies.sqlite"), b"xdg").unwrap();

        let resolved_xdg =
            resolve_ytdlp_cookies_browser_arg_with_env("zen", Some(&fake_home), None, None)
                .unwrap();
        assert_eq!(resolved_xdg, format!("firefox:{}", xdg_prof.display()));

        let _ = std::fs::remove_dir_all(&fake_home);
    }

    #[test]
    fn picks_newest_zen_cookies_sqlite_when_profiles_ini_absent() {
        let fake_home =
            std::env::temp_dir().join(format!("moemusic-zen-mtime-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&fake_home);

        let zen_root = fake_home.join(".zen");
        let older = zen_root.join("Profiles").join("old111.profile");
        let newer = zen_root.join("Profiles").join("new222.default");
        std::fs::create_dir_all(&older).unwrap();
        std::fs::create_dir_all(&newer).unwrap();
        std::fs::write(older.join("cookies.sqlite"), b"old").unwrap();
        // Ensure distinct mtime on filesystems with coarse timestamp resolution.
        std::thread::sleep(std::time::Duration::from_millis(25));
        std::fs::write(newer.join("cookies.sqlite"), b"new").unwrap();

        let resolved =
            resolve_ytdlp_cookies_browser_arg_with_env("zen", Some(&fake_home), None, None)
                .unwrap();
        assert_eq!(resolved, format!("firefox:{}", newer.display()));

        let _ = std::fs::remove_dir_all(&fake_home);
    }

    #[test]
    fn detects_youtube_urls_and_builds_ejs_deno_args_only_for_youtube() {
        assert!(is_youtube_url(
            "https://www.youtube.com/watch?v=dQw4w9WgXcQ"
        ));
        assert!(is_youtube_url("https://youtu.be/dQw4w9WgXcQ"));
        assert!(is_youtube_url("https://music.youtube.com/watch?v=abc123"));
        assert!(is_youtube_url("ytsearch12:daite tank"));
        assert!(!is_youtube_url("https://soundcloud.com/artist/track"));
        assert!(!is_youtube_url("scsearch8:daite tank"));

        let fake_deno = PathBuf::from("bin").join("deno");
        let yt_args = build_youtube_js_args(
            "https://www.youtube.com/watch?v=abc",
            Some(fake_deno.as_path()),
        );
        assert_eq!(
            yt_args,
            vec![
                "--js-runtimes".to_owned(),
                format!("deno:{}", fake_deno.display()),
                "--remote-components".to_owned(),
                "ejs:github".to_owned(),
            ]
        );

        let sc_args = build_youtube_js_args(
            "https://soundcloud.com/artist/track",
            Some(fake_deno.as_path()),
        );
        assert!(sc_args.is_empty());
    }

    #[test]
    fn detects_outdated_ytdlp_unrecognized_flags_and_extracts_key_warnings() {
        assert!(is_unrecognized_ytdlp_flag_error(
            "yt-dlp: error: unrecognized arguments: --remote-components ejs:github"
        ));
        assert!(is_unrecognized_ytdlp_flag_error(
            "Usage: yt-dlp [OPTIONS] URL\nyt-dlp: error: no such option: --js-runtimes"
        ));
        assert!(!is_unrecognized_ytdlp_flag_error(
            "ERROR: [youtube] Video unavailable"
        ));

        let lines = vec![
            "WARNING: [youtube] No supported JavaScript runtime could be found".to_owned(),
            "WARNING: [youtube] Some unrelated warning".to_owned(),
            "WARNING: [youtube] Challenge solver remote components disabled".to_owned(),
            "WARNING: [youtube] Cookies decryption failed via DPAPI".to_owned(),
            "WARNING: [youtube] Extra keyring warning ignored past cap of 3".to_owned(),
            "ERROR: [youtube] abc: Requested format is not available".to_owned(),
        ];
        let (err, warns) = extract_ytdlp_diagnostics(&lines);
        assert_eq!(
            err,
            "ERROR: [youtube] abc: Requested format is not available"
        );
        assert_eq!(warns.len(), 3);
        assert!(warns[0].contains("JavaScript runtime") || warns[0].contains("Challenge solver"));
    }
}
