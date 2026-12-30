use std::collections::VecDeque;
use std::fmt;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::config::project_dirs;

pub const DEFAULT_LOG_CAPACITY: usize = 500;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogLevel {
    Info,
    Warn,
    Error,
}

impl LogLevel {
    pub const fn tag(self) -> &'static str {
        match self {
            Self::Info => "INFO",
            Self::Warn => "WARN",
            Self::Error => "ERR ",
        }
    }
}

impl fmt::Display for LogLevel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.tag().trim())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogCategory {
    System,
    Audio,
    Library,
    Search,
    Download,
    Torrent,
    Lyrics,
    Media,
    Net,
}

impl LogCategory {
    pub const fn tag(self) -> &'static str {
        match self {
            Self::System => "SYS",
            Self::Audio => "AUDIO",
            Self::Library => "LIB",
            Self::Search => "SEARCH",
            Self::Download => "DL",
            Self::Torrent => "TORRENT",
            Self::Lyrics => "LYRICS",
            Self::Media => "MEDIA",
            Self::Net => "NET",
        }
    }
}

impl fmt::Display for LogCategory {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.tag())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogEntry {
    pub timestamp: String,
    pub level: LogLevel,
    pub category: LogCategory,
    pub source: String,
    pub message: String,
}

impl LogEntry {
    pub fn format_line(&self) -> String {
        format!(
            "[{}] [{}] [{}/{}] {}",
            self.timestamp,
            self.level.tag(),
            self.category.tag(),
            self.source,
            self.message
        )
    }
}

/// Thread-safe fixed-capacity ring buffer for diagnostic logs.
#[derive(Debug)]
pub struct DebugLogBuffer {
    entries: VecDeque<LogEntry>,
    capacity: usize,
    total_warn_count: usize,
    total_error_count: usize,
}

impl Default for DebugLogBuffer {
    fn default() -> Self {
        Self::new(DEFAULT_LOG_CAPACITY)
    }
}

impl DebugLogBuffer {
    pub fn new(capacity: usize) -> Self {
        let cap = capacity.max(1);
        Self {
            entries: VecDeque::with_capacity(cap),
            capacity: cap,
            total_warn_count: 0,
            total_error_count: 0,
        }
    }

    pub fn push(
        &mut self,
        level: LogLevel,
        category: LogCategory,
        source: impl Into<String>,
        message: impl Into<String>,
    ) {
        if self.entries.len() >= self.capacity {
            self.entries.pop_front();
        }
        match level {
            LogLevel::Warn => self.total_warn_count = self.total_warn_count.saturating_add(1),
            LogLevel::Error => self.total_error_count = self.total_error_count.saturating_add(1),
            LogLevel::Info => {}
        }
        self.entries.push_back(LogEntry {
            timestamp: format_timestamp_hms_ms(),
            level,
            category,
            source: source.into(),
            message: message.into(),
        });
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn entries(&self) -> Vec<LogEntry> {
        self.entries.iter().cloned().collect()
    }

    pub fn filtered(
        &self,
        only_warn_err: bool,
        category: Option<LogCategory>,
        substr: &str,
    ) -> Vec<LogEntry> {
        let needle = substr.trim().to_ascii_lowercase();
        self.entries
            .iter()
            .filter(|entry| {
                if only_warn_err && matches!(entry.level, LogLevel::Info) {
                    return false;
                }
                if let Some(cat) = category
                    && entry.category != cat
                {
                    return false;
                }
                if !needle.is_empty() {
                    let hay = format!(
                        "{} {} {} {}",
                        entry.category.tag(),
                        entry.source,
                        entry.level.tag(),
                        entry.message
                    )
                    .to_ascii_lowercase();
                    if !hay.contains(&needle) {
                        return false;
                    }
                }
                true
            })
            .cloned()
            .collect()
    }

    /// Returns `(warn_in_buffer, error_in_buffer)`.
    pub fn warn_err_in_buffer(&self) -> (usize, usize) {
        let mut warns = 0usize;
        let mut errors = 0usize;
        for entry in &self.entries {
            match entry.level {
                LogLevel::Warn => warns += 1,
                LogLevel::Error => errors += 1,
                LogLevel::Info => {}
            }
        }
        (warns, errors)
    }

    /// Monotonic `(total_warns, total_errors)` counters used to track unread entries in the UI.
    pub fn total_warn_err_counts(&self) -> (usize, usize) {
        (self.total_warn_count, self.total_error_count)
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }

    pub fn format_all(&self) -> String {
        let mut out = String::new();
        for (i, entry) in self.entries.iter().enumerate() {
            if i > 0 {
                out.push('\n');
            }
            out.push_str(&entry.format_line());
        }
        out
    }
}

static GLOBAL_LOG_BUFFER: OnceLock<Mutex<DebugLogBuffer>> = OnceLock::new();

fn global_buffer() -> &'static Mutex<DebugLogBuffer> {
    GLOBAL_LOG_BUFFER.get_or_init(|| Mutex::new(DebugLogBuffer::new(DEFAULT_LOG_CAPACITY)))
}

pub fn push_log(level: LogLevel, category: LogCategory, source: &str, message: impl Into<String>) {
    let msg = message.into();
    if let Ok(mut guard) = global_buffer().lock() {
        guard.push(level, category, source, msg);
    }
}

pub fn global_logs_snapshot() -> Vec<LogEntry> {
    global_buffer()
        .lock()
        .map(|g| g.entries())
        .unwrap_or_default()
}

pub fn global_logs_filtered(
    only_warn_err: bool,
    category: Option<LogCategory>,
    substr: &str,
) -> Vec<LogEntry> {
    global_buffer()
        .lock()
        .map(|g| g.filtered(only_warn_err, category, substr))
        .unwrap_or_default()
}

pub fn global_warn_err_counts() -> (usize, usize) {
    global_buffer()
        .lock()
        .map(|g| g.total_warn_err_counts())
        .unwrap_or((0, 0))
}

pub fn clear_global_logs() {
    if let Ok(mut guard) = global_buffer().lock() {
        guard.clear();
    }
}

pub fn format_global_logs() -> String {
    global_buffer()
        .lock()
        .map(|g| g.format_all())
        .unwrap_or_default()
}

/// Formats the full `std::error::Error` source chain separated by ` -> `.
pub fn format_error_chain(err: &dyn std::error::Error) -> String {
    let mut out = err.to_string();
    let mut prev = out.clone();
    let mut cur = err.source();
    while let Some(cause) = cur {
        let text = cause.to_string();
        if !text.is_empty() && text != prev {
            out.push_str(" -> ");
            out.push_str(&text);
            prev = text;
        }
        cur = cause.source();
    }
    out
}

/// Safely truncates `s` to at most `max_chars` Unicode scalar values on a UTF-8 char boundary.
pub fn truncate_utf8(s: &str, max_chars: usize) -> &str {
    if max_chars == 0 {
        return "";
    }
    match s.char_indices().nth(max_chars) {
        Some((byte_idx, _)) => &s[..byte_idx],
        None => s,
    }
}

pub fn snippet_for_log(body: &str, max_chars: usize) -> String {
    let clean: String = body.split_whitespace().collect::<Vec<_>>().join(" ");
    let head = truncate_utf8(&clean, max_chars);
    if head.len() < clean.len() {
        format!("{head}...")
    } else {
        head.to_owned()
    }
}

/// Returns the default crash log path (`<data_local_dir>/crash.log`).
pub fn crash_log_path() -> PathBuf {
    project_dirs()
        .map(|dirs| dirs.data_local_dir().join("crash.log"))
        .unwrap_or_else(|| std::env::temp_dir().join("moemusic-crash.log"))
}

fn format_crash_timestamp_utc() -> String {
    let dur = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let total_secs = dur.as_secs();
    let days = (total_secs / 86_400) as i64;
    let rem = (total_secs % 86_400) as u32;
    let hh = rem / 3600;
    let mm = (rem % 3600) / 60;
    let ss = rem % 60;
    let ms = dur.subsec_millis();

    // Howard Hinnant civil-from-days algorithm (UTC calendar date without external crates).
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(m <= 2);

    format!("{year:04}-{m:02}-{d:02}T{hh:02}:{mm:02}:{ss:02}.{ms:03}Z (unix={total_secs})")
}

/// Installs a global panic hook that writes crash diagnostics and backtrace to `crash.log` and stderr.
pub fn install_panic_hook() {
    let log_path = crash_log_path();
    std::panic::set_hook(Box::new(move |info| {
        use std::io::Write as _;

        let ts = format_crash_timestamp_utc();
        let message = if let Some(s) = info.payload().downcast_ref::<&str>() {
            (*s).to_owned()
        } else if let Some(s) = info.payload().downcast_ref::<String>() {
            s.clone()
        } else {
            "non-string panic payload".to_owned()
        };
        let location = info
            .location()
            .map(|loc| format!("{}:{}:{}", loc.file(), loc.line(), loc.column()))
            .unwrap_or_else(|| "<unknown>".to_owned());
        let backtrace = std::backtrace::Backtrace::force_capture();
        let thread_name = std::thread::current()
            .name()
            .unwrap_or("unnamed")
            .to_owned();

        let report = format!(
            "=== MOEMUSIC CRASH REPORT ===\nTimestamp: {ts}\nThread: {thread_name}\nLocation: {location}\nMessage: {message}\nBacktrace:\n{backtrace}\n"
        );
        eprintln!("{report}");

        if let Some(parent) = log_path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log_path)
        {
            let _ = file.write_all(report.as_bytes());
            let _ = file.flush();
        }
    }));
}

fn format_timestamp_hms_ms() -> String {
    let dur = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let day_secs = (dur.as_secs() % 86_400) as u32;
    let hh = day_secs / 3600;
    let mm = (day_secs % 3600) / 60;
    let ss = day_secs % 60;
    let ms = dur.subsec_millis();
    format!("{hh:02}:{mm:02}:{ss:02}.{ms:03}")
}

#[macro_export]
macro_rules! log_info {
    ($cat:expr, $src:expr, $($arg:tt)+) => {
        $crate::logging::push_log(
            $crate::logging::LogLevel::Info,
            $cat,
            $src,
            format!($($arg)+),
        )
    };
}

#[macro_export]
macro_rules! log_warn {
    ($cat:expr, $src:expr, $($arg:tt)+) => {
        $crate::logging::push_log(
            $crate::logging::LogLevel::Warn,
            $cat,
            $src,
            format!($($arg)+),
        )
    };
}

#[macro_export]
macro_rules! log_error {
    ($cat:expr, $src:expr, $($arg:tt)+) => {
        $crate::logging::push_log(
            $crate::logging::LogLevel::Error,
            $cat,
            $src,
            format!($($arg)+),
        )
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_log_buffer_enforces_ring_capacity_and_filters() {
        let mut buf = DebugLogBuffer::new(3);
        buf.push(LogLevel::Info, LogCategory::Net, "HTTP", "GET /tracks #1");
        buf.push(
            LogLevel::Warn,
            LogCategory::Audio,
            "SINK",
            "buffer underrun",
        );
        buf.push(
            LogLevel::Error,
            LogCategory::Library,
            "SCAN",
            "unreadable tag",
        );
        buf.push(LogLevel::Info, LogCategory::Torrent, "BT", "peers=8");

        assert_eq!(buf.len(), 3);
        let all = buf.entries();
        assert_eq!(all[0].source, "SINK");
        assert_eq!(all[1].source, "SCAN");
        assert_eq!(all[2].source, "BT");
        assert_eq!(all[0].timestamp.len(), 12);

        let warn_err = buf.filtered(true, None, "");
        assert_eq!(warn_err.len(), 2);
        assert_eq!(warn_err[0].level, LogLevel::Warn);
        assert_eq!(warn_err[1].level, LogLevel::Error);

        let lib_only = buf.filtered(false, Some(LogCategory::Library), "tag");
        assert_eq!(lib_only.len(), 1);
        assert_eq!(lib_only[0].source, "SCAN");

        assert_eq!(buf.warn_err_in_buffer(), (1, 1));
        assert_eq!(buf.total_warn_err_counts(), (1, 1));

        buf.clear();
        assert!(buf.is_empty());
    }

    #[test]
    fn truncates_multibyte_utf8_safely() {
        let title = "Cafe\u{0301} \u{266B} Track";
        assert_eq!(truncate_utf8(title, 0), "");
        assert_eq!(truncate_utf8(title, 4), "Cafe");
        assert_eq!(truncate_utf8(title, 7), "Cafe\u{0301} \u{266B}");
        assert_eq!(truncate_utf8(title, 100), title);
    }
}
