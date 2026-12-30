use std::cmp::Ordering;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::models::{RepeatMode, TrackMeta};

const SUPPORTED_EXTENSIONS: [&str; 8] = ["flac", "mp3", "m4a", "aac", "ogg", "opus", "wav", "alac"];

/// Lightweight `xorshift64` PRNG for queue shuffling (zero external crates).
#[derive(Debug, Clone)]
struct XorShift64 {
    state: u64,
}

impl XorShift64 {
    fn from_system_time() -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0x9E37_79B9_7F4A_7C15);
        let seed = nanos ^ (u64::from(std::process::id()) << 32) ^ 0xA076_1D64_78BD_642F;
        Self::with_seed(seed)
    }

    fn with_seed(seed: u64) -> Self {
        Self {
            state: if seed == 0 {
                0x9E37_79B9_7F4A_7C15
            } else {
                seed
            },
        }
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.state;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.state = x;
        x
    }

    fn shuffle_slice<T>(&mut self, slice: &mut [T]) {
        if slice.len() <= 1 {
            return;
        }
        for i in (1..slice.len()).rev() {
            let j = (self.next_u64() as usize) % (i + 1);
            slice.swap(i, j);
        }
    }
}

/// Immutable snapshot of queue state for GUI/CLI display.
#[derive(Debug, Clone, Default)]
pub struct QueueSnapshot {
    pub items: Vec<TrackMeta>,
    pub current_index: Option<usize>,
    pub repeat: RepeatMode,
    pub shuffle: bool,
}

/// Playback queue supporting sequential playback, shuffle, and repeat modes.
#[derive(Debug, Clone)]
pub struct PlaybackQueue {
    items: Vec<TrackMeta>,
    current_index: Option<usize>,
    repeat: RepeatMode,
    shuffle: bool,
    shuffle_order: Vec<usize>,
    shuffle_pos: usize,
    rng: XorShift64,
}

impl Default for PlaybackQueue {
    fn default() -> Self {
        Self::new()
    }
}

impl PlaybackQueue {
    pub fn new() -> Self {
        Self {
            items: Vec::new(),
            current_index: None,
            repeat: RepeatMode::Off,
            shuffle: false,
            shuffle_order: Vec::new(),
            shuffle_pos: 0,
            rng: XorShift64::from_system_time(),
        }
    }

    pub fn items(&self) -> &[TrackMeta] {
        &self.items
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn current_index(&self) -> Option<usize> {
        self.current_index
    }

    pub fn repeat(&self) -> RepeatMode {
        self.repeat
    }

    pub fn set_repeat(&mut self, repeat: RepeatMode) {
        self.repeat = repeat;
    }

    pub fn shuffle(&self) -> bool {
        self.shuffle
    }

    pub fn set_shuffle(&mut self, enabled: bool) {
        if self.shuffle != enabled {
            self.shuffle = enabled;
            if enabled {
                self.rebuild_shuffle_order(self.current_index);
            } else {
                self.shuffle_order.clear();
                self.shuffle_pos = 0;
            }
        }
    }

    pub fn set_tracks(&mut self, tracks: Vec<TrackMeta>) {
        self.items = tracks;
        self.current_index = if self.items.is_empty() { None } else { Some(0) };
        if self.shuffle {
            self.rebuild_shuffle_order(self.current_index);
            if let Some(&first) = self.shuffle_order.first() {
                self.current_index = Some(first);
                self.shuffle_pos = 0;
            }
        } else {
            self.shuffle_order.clear();
            self.shuffle_pos = 0;
        }
    }

    pub fn enqueue(&mut self, tracks: Vec<TrackMeta>) {
        if tracks.is_empty() {
            return;
        }
        let start_idx = self.items.len();
        self.items.extend(tracks);
        if self.current_index.is_none() {
            self.current_index = Some(0);
        }
        if self.shuffle {
            let mut new_indices: Vec<usize> = (start_idx..self.items.len()).collect();
            self.rng.shuffle_slice(&mut new_indices);
            self.shuffle_order.extend(new_indices);
        }
    }

    pub fn play_now(&mut self, track: TrackMeta) -> &TrackMeta {
        let idx = self.items.len();
        self.items.push(track);
        self.current_index = Some(idx);
        if self.shuffle {
            self.rebuild_shuffle_order(Some(idx));
        }
        &self.items[idx]
    }

    pub fn select(&mut self, index: usize) -> Option<&TrackMeta> {
        if index >= self.items.len() {
            return None;
        }
        self.current_index = Some(index);
        if self.shuffle {
            if let Some(pos) = self.shuffle_order.iter().position(|&i| i == index) {
                self.shuffle_pos = pos;
            } else {
                self.rebuild_shuffle_order(Some(index));
            }
        }
        self.items.get(index)
    }

    pub fn current(&self) -> Option<&TrackMeta> {
        self.current_index.and_then(|i| self.items.get(i))
    }

    /// Advances to the next track respecting `repeat` and `shuffle`.
    /// When `auto_advance` is true and `repeat == RepeatMode::One`, returns the current track again.
    pub fn next_track(&mut self, auto_advance: bool) -> Option<&TrackMeta> {
        if self.items.is_empty() {
            self.current_index = None;
            return None;
        }

        if auto_advance && self.repeat == RepeatMode::One {
            let idx = self.current_index.unwrap_or(0);
            self.current_index = Some(idx);
            return self.items.get(idx);
        }

        if self.shuffle {
            if self.shuffle_order.len() != self.items.len() {
                self.rebuild_shuffle_order(self.current_index);
            }
            if self.shuffle_pos + 1 < self.shuffle_order.len() {
                self.shuffle_pos += 1;
                let idx = self.shuffle_order[self.shuffle_pos];
                self.current_index = Some(idx);
                return self.items.get(idx);
            }
            if self.repeat == RepeatMode::All {
                self.rebuild_shuffle_order(None);
                self.shuffle_pos = 0;
                let idx = self.shuffle_order[0];
                self.current_index = Some(idx);
                return self.items.get(idx);
            }
            return None;
        }

        let next_idx = match self.current_index {
            None => 0,
            Some(cur) if cur + 1 < self.items.len() => cur + 1,
            Some(_) if self.repeat == RepeatMode::All => 0,
            Some(_) => return None,
        };
        self.current_index = Some(next_idx);
        self.items.get(next_idx)
    }

    /// Returns the previous track, or restarts the current track if `current_position_secs > 3.0`.
    pub fn prev_track(&mut self, current_position_secs: f64) -> Option<&TrackMeta> {
        if self.items.is_empty() {
            self.current_index = None;
            return None;
        }

        if current_position_secs > 3.0
            && let Some(cur) = self.current_index
        {
            return self.items.get(cur);
        }

        if self.shuffle {
            if self.shuffle_order.len() != self.items.len() {
                self.rebuild_shuffle_order(self.current_index);
            }
            if self.shuffle_pos > 0 {
                self.shuffle_pos -= 1;
                let idx = self.shuffle_order[self.shuffle_pos];
                self.current_index = Some(idx);
                return self.items.get(idx);
            }
            if self.repeat == RepeatMode::All && !self.shuffle_order.is_empty() {
                self.shuffle_pos = self.shuffle_order.len() - 1;
                let idx = self.shuffle_order[self.shuffle_pos];
                self.current_index = Some(idx);
                return self.items.get(idx);
            }
            return self.current_index.and_then(|i| self.items.get(i));
        }

        let prev_idx = match self.current_index {
            None => 0,
            Some(0) if self.repeat == RepeatMode::All => self.items.len() - 1,
            Some(0) => 0,
            Some(cur) => cur - 1,
        };
        self.current_index = Some(prev_idx);
        self.items.get(prev_idx)
    }

    pub fn remove(&mut self, index: usize) -> Option<TrackMeta> {
        if index >= self.items.len() {
            return None;
        }
        let removed = self.items.remove(index);

        self.current_index = match self.current_index {
            None => None,
            Some(_) if self.items.is_empty() => None,
            Some(cur) if index < cur => Some(cur - 1),
            Some(cur) if index == cur => Some(cur.min(self.items.len() - 1)),
            Some(cur) => Some(cur),
        };

        if self.shuffle {
            self.rebuild_shuffle_order(self.current_index);
        }

        Some(removed)
    }

    pub fn move_item(&mut self, from: usize, to: usize) -> bool {
        if from >= self.items.len() || to >= self.items.len() || from == to {
            return false;
        }
        let item = self.items.remove(from);
        self.items.insert(to, item);

        self.current_index = self.current_index.map(|cur| {
            if cur == from {
                to
            } else if from < cur && cur <= to {
                cur - 1
            } else if to <= cur && cur < from {
                cur + 1
            } else {
                cur
            }
        });

        if self.shuffle {
            self.rebuild_shuffle_order(self.current_index);
        }
        true
    }

    pub fn clear(&mut self) {
        self.items.clear();
        self.current_index = None;
        self.shuffle_order.clear();
        self.shuffle_pos = 0;
    }

    pub fn toggle_shuffle(&mut self) -> bool {
        self.set_shuffle(!self.shuffle);
        self.shuffle
    }

    pub fn cycle_repeat(&mut self) -> RepeatMode {
        self.repeat = match self.repeat {
            RepeatMode::Off => RepeatMode::All,
            RepeatMode::All => RepeatMode::One,
            RepeatMode::One => RepeatMode::Off,
        };
        self.repeat
    }

    pub fn snapshot(&self) -> QueueSnapshot {
        QueueSnapshot {
            items: self.items.clone(),
            current_index: self.current_index,
            repeat: self.repeat,
            shuffle: self.shuffle,
        }
    }

    fn rebuild_shuffle_order(&mut self, anchor: Option<usize>) {
        self.shuffle_order = (0..self.items.len()).collect();
        self.rng.shuffle_slice(&mut self.shuffle_order);
        if let Some(cur) = anchor
            && let Some(pos) = self.shuffle_order.iter().position(|&i| i == cur)
        {
            self.shuffle_order.swap(0, pos);
        }
        self.shuffle_pos = 0;
    }
}

/// Returns `true` if `path` has a supported audio file extension.
pub fn is_supported_audio_path(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| {
            SUPPORTED_EXTENSIONS
                .iter()
                .any(|supported| ext.eq_ignore_ascii_case(supported))
        })
}

/// Recursively collects supported audio files from `inputs` (files and/or directories),
/// deduplicated and sorted naturally by path.
pub fn collect_audio_paths(inputs: &[PathBuf]) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for input in inputs {
        collect_path_recursive(input, &mut out);
    }
    out.sort_by(|a, b| natural_cmp(&a.to_string_lossy(), &b.to_string_lossy()));
    out.dedup();
    out
}

fn collect_path_recursive(path: &Path, out: &mut Vec<PathBuf>) {
    if path.is_file() {
        if is_supported_audio_path(path) {
            out.push(path.to_path_buf());
        }
        return;
    }

    if path.is_dir()
        && let Ok(entries) = std::fs::read_dir(path)
    {
        let mut children: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
        children.sort_by(|a, b| natural_cmp(&a.to_string_lossy(), &b.to_string_lossy()));
        for child in children {
            collect_path_recursive(&child, out);
        }
    }
}

/// Natural case-insensitive alphanumeric comparison (so `"Track 2"` sorts before `"Track 10"`).
fn natural_cmp(a: &str, b: &str) -> Ordering {
    let mut ia = a.bytes().peekable();
    let mut ib = b.bytes().peekable();

    while let (Some(&ca), Some(&cb)) = (ia.peek(), ib.peek()) {
        if ca.is_ascii_digit() && cb.is_ascii_digit() {
            let mut na = 0u128;
            let mut len_a = 0usize;
            while let Some(&d) = ia.peek() {
                if !d.is_ascii_digit() {
                    break;
                }
                na = na.saturating_mul(10).saturating_add(u128::from(d - b'0'));
                len_a += 1;
                ia.next();
            }

            let mut nb = 0u128;
            let mut len_b = 0usize;
            while let Some(&d) = ib.peek() {
                if !d.is_ascii_digit() {
                    break;
                }
                nb = nb.saturating_mul(10).saturating_add(u128::from(d - b'0'));
                len_b += 1;
                ib.next();
            }

            match na.cmp(&nb) {
                Ordering::Equal => match len_a.cmp(&len_b) {
                    Ordering::Equal => {}
                    ord => return ord,
                },
                ord => return ord,
            }
        } else {
            let la = ca.to_ascii_lowercase();
            let lb = cb.to_ascii_lowercase();
            if la != lb {
                return la.cmp(&lb);
            }
            ia.next();
            ib.next();
        }
    }

    ia.next().is_some().cmp(&ib.next().is_some())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{AudioFormat, SourceKind, TrackId};

    fn dummy_track(idx: usize) -> TrackMeta {
        TrackMeta {
            id: TrackId::new(format!("track-{idx}")),
            title: format!("Track {idx}"),
            artist: "Artist".to_owned(),
            album_artist: None,
            album: None,
            track_number: Some(idx as u32),
            disc_number: None,
            year: None,
            duration_secs: Some(180.0),
            format: AudioFormat::Flac,
            bitrate_kbps: Some(900),
            sample_rate_hz: Some(44_100),
            path_or_uri: format!("/music/track-{idx}.flac"),
            source: SourceKind::Local,
            has_cover: false,
            has_lyrics: false,
        }
    }

    #[test]
    fn handles_next_prev_and_repeat_modes() {
        let mut q = PlaybackQueue::new();
        q.set_tracks((1..=3).map(dummy_track).collect());
        assert_eq!(q.current().unwrap().title, "Track 1");

        // Repeat::Off stops after last track.
        assert_eq!(q.next_track(true).unwrap().title, "Track 2");
        assert_eq!(q.next_track(true).unwrap().title, "Track 3");
        assert!(q.next_track(true).is_none());

        // prev_track > 3.0s restarts current track.
        assert_eq!(q.prev_track(12.5).unwrap().title, "Track 3");
        // prev_track <= 3.0s goes to previous track.
        assert_eq!(q.prev_track(1.0).unwrap().title, "Track 2");

        // Repeat::One repeats current track on auto_advance, advances on manual next.
        q.set_repeat(RepeatMode::One);
        assert_eq!(q.next_track(true).unwrap().title, "Track 2");
        assert_eq!(q.next_track(false).unwrap().title, "Track 3");

        // Repeat::All wraps around both forward and backward.
        q.set_repeat(RepeatMode::All);
        assert_eq!(q.next_track(true).unwrap().title, "Track 1");
        assert_eq!(q.prev_track(0.5).unwrap().title, "Track 3");
    }

    #[test]
    fn handles_shuffle_and_remove_edge_cases() {
        let mut q = PlaybackQueue::new();
        q.rng = XorShift64::with_seed(42);
        q.set_tracks((1..=5).map(dummy_track).collect());
        assert!(q.toggle_shuffle());

        let mut visited = vec![q.current_index().unwrap()];
        while q.next_track(true).is_some() {
            visited.push(q.current_index().unwrap());
        }
        assert_eq!(visited.len(), 5);
        visited.sort_unstable();
        assert_eq!(visited, vec![0, 1, 2, 3, 4]);

        // Removing items adjusts current_index safely.
        q.set_shuffle(false);
        q.select(2);
        q.remove(0);
        assert_eq!(q.current_index(), Some(1));
        assert_eq!(q.current().unwrap().title, "Track 3");

        // Removing the currently playing last item clamps cleanly.
        q.select(3);
        q.remove(3);
        assert_eq!(q.current_index(), Some(2));
        assert_eq!(q.len(), 3);
    }

    #[test]
    fn sorts_paths_naturally() {
        assert_eq!(natural_cmp("track 2.flac", "track 10.flac"), Ordering::Less);
        assert_eq!(natural_cmp("01_a.mp3", "02_a.mp3"), Ordering::Less);
    }
}
