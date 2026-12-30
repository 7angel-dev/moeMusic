use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{SampleFormat, StreamConfig};
use ringbuf::HeapRb;
use ringbuf::traits::{Consumer, Observer, Producer, Split};

use crate::audio::decoder::{DecodeOutcome, SymphoniaDecoder};
use crate::audio::resampler::StereoResampler;
use crate::error::{CoreError, Result};
use crate::logging::LogCategory;
use crate::models::{PlaybackStatus, TrackId, TrackMeta};

pub const LEVEL_BARS: usize = 20;
pub const WAVEFORM_SAMPLES: usize = 128;

/// Computes equal-power crossfade gains `(outgoing_gain, incoming_gain)` for `t` in `0.0..=1.0`,
/// maintaining constant perceived loudness (`out^2 + in^2 == 1.0`).
pub fn equal_power_gains(t: f32) -> (f32, f32) {
    let clamped = t.clamp(0.0, 1.0);
    let angle = clamped * std::f32::consts::FRAC_PI_2;
    (angle.cos(), angle.sin())
}

/// Steps a linear smooth-pause gain envelope toward `target` (`0.0` or `1.0`).
pub fn step_smooth_gain(current: f32, target: f32, step: f32) -> f32 {
    if step <= 0.0 {
        return target;
    }
    if current < target {
        (current + step).min(target)
    } else if current > target {
        (current - step).max(target)
    } else {
        target
    }
}

/// Control commands sent to `AudioEngine`.
#[derive(Debug, Clone)]
pub enum AudioCommand {
    LoadAndPlay(TrackMeta),
    LoadPausedAt {
        track: TrackMeta,
        position_secs: f64,
    },
    CrossfadeTo(TrackMeta),
    Play,
    Pause,
    TogglePlayPause,
    Stop,
    Seek(f64),
    SetVolume(f32),
    SetMuted(bool),
    SetSleepFadeGain(f32),
    SetPlaybackTransitions {
        smooth_pause_ms: u16,
        crossfade_secs: f32,
    },
    Shutdown,
}

/// Asynchronous events emitted by `AudioEngine` (e.g. natural track EOF).
#[derive(Debug, Clone)]
pub enum AudioEvent {
    TrackFinished(TrackId),
    StateChanged,
    Error(String),
}

/// Snapshot of current playback state and 20-bar real-time metering.
#[derive(Debug, Clone)]
pub struct AudioTelemetry {
    pub status: PlaybackStatus,
    pub current_track: Option<TrackMeta>,
    pub position_secs: f64,
    pub duration_secs: f64,
    pub volume: f32,
    pub muted: bool,
    pub sample_rate_hz: u32,
    pub channels: u16,
    pub levels: [f32; LEVEL_BARS],
    pub waveform_l: [f32; WAVEFORM_SAMPLES],
    pub waveform_r: [f32; WAVEFORM_SAMPLES],
}

impl Default for AudioTelemetry {
    fn default() -> Self {
        Self {
            status: PlaybackStatus::Stopped,
            current_track: None,
            position_secs: 0.0,
            duration_secs: 0.0,
            volume: 0.85,
            muted: false,
            sample_rate_hz: 48_000,
            channels: 2,
            levels: [0.0; LEVEL_BARS],
            waveform_l: [0.0; WAVEFORM_SAMPLES],
            waveform_r: [0.0; WAVEFORM_SAMPLES],
        }
    }
}

/// Lock-free atomic state shared between the decoder thread and the `cpal` real-time callback.
struct AudioShared {
    playing: AtomicBool,
    muted: AtomicBool,
    volume_bits: AtomicU32,
    sleep_fade_gain_bits: AtomicU32,
    smooth_pause_ms: AtomicU32,
    flush_generation: AtomicU32,
    micro_fade_generation: AtomicU32,
    device_stream_error: AtomicBool,
    played_frames: AtomicU64,
    levels: [AtomicU32; LEVEL_BARS],
    waveform_l: [AtomicU32; WAVEFORM_SAMPLES],
    waveform_r: [AtomicU32; WAVEFORM_SAMPLES],
    waveform_cursor: AtomicUsize,
    output_sample_rate: AtomicU32,
}

impl AudioShared {
    fn new(initial_volume: f32, output_sample_rate: u32) -> Self {
        Self {
            playing: AtomicBool::new(false),
            muted: AtomicBool::new(false),
            volume_bits: AtomicU32::new(initial_volume.clamp(0.0, 1.0).to_bits()),
            sleep_fade_gain_bits: AtomicU32::new(1.0_f32.to_bits()),
            smooth_pause_ms: AtomicU32::new(u32::from(crate::config::DEFAULT_SMOOTH_PAUSE_MS)),
            flush_generation: AtomicU32::new(0),
            micro_fade_generation: AtomicU32::new(0),
            device_stream_error: AtomicBool::new(false),
            played_frames: AtomicU64::new(0),
            levels: std::array::from_fn(|_| AtomicU32::new(0.0_f32.to_bits())),
            waveform_l: std::array::from_fn(|_| AtomicU32::new(0.0_f32.to_bits())),
            waveform_r: std::array::from_fn(|_| AtomicU32::new(0.0_f32.to_bits())),
            waveform_cursor: AtomicUsize::new(0),
            output_sample_rate: AtomicU32::new(output_sample_rate.max(1)),
        }
    }

    fn set_sleep_fade_gain(&self, gain: f32) {
        let clamped = if gain.is_finite() {
            gain.clamp(0.0, 1.0)
        } else {
            1.0
        };
        self.sleep_fade_gain_bits
            .store(clamped.to_bits(), Ordering::Relaxed);
    }

    fn volume(&self) -> f32 {
        f32::from_bits(self.volume_bits.load(Ordering::Relaxed))
    }

    fn set_volume(&self, volume: f32) {
        let clamped = if volume.is_finite() {
            volume.clamp(0.0, 1.0)
        } else {
            0.85
        };
        self.volume_bits.store(clamped.to_bits(), Ordering::Relaxed);
    }

    fn read_levels(&self) -> [f32; LEVEL_BARS] {
        std::array::from_fn(|i| f32::from_bits(self.levels[i].load(Ordering::Relaxed)))
    }

    fn read_waveform(&self) -> ([f32; WAVEFORM_SAMPLES], [f32; WAVEFORM_SAMPLES]) {
        let start = self.waveform_cursor.load(Ordering::Acquire) % WAVEFORM_SAMPLES;
        let left = std::array::from_fn(|i| {
            let idx = (start + i) % WAVEFORM_SAMPLES;
            f32::from_bits(self.waveform_l[idx].load(Ordering::Relaxed))
        });
        let right = std::array::from_fn(|i| {
            let idx = (start + i) % WAVEFORM_SAMPLES;
            f32::from_bits(self.waveform_r[idx].load(Ordering::Relaxed))
        });
        (left, right)
    }

    fn clear_levels(&self) {
        for bar in &self.levels {
            bar.store(0.0_f32.to_bits(), Ordering::Relaxed);
        }
        for s in &self.waveform_l {
            s.store(0.0_f32.to_bits(), Ordering::Relaxed);
        }
        for s in &self.waveform_r {
            s.store(0.0_f32.to_bits(), Ordering::Relaxed);
        }
    }
}

/// Non-realtime metadata snapshot shared only between the decoder thread and UI/CLI callers.
#[derive(Debug, Clone)]
struct PlaybackMetaState {
    status: PlaybackStatus,
    current_track: Option<TrackMeta>,
    base_position_secs: f64,
    base_played_frames: u64,
    duration_secs: f64,
    track_sample_rate_hz: u32,
    track_channels: u16,
}

impl Default for PlaybackMetaState {
    fn default() -> Self {
        Self {
            status: PlaybackStatus::Stopped,
            current_track: None,
            base_position_secs: 0.0,
            base_played_frames: 0,
            duration_secs: 0.0,
            track_sample_rate_hz: 48_000,
            track_channels: 2,
        }
    }
}

type WorkerInitPayload = (Arc<AudioShared>, Arc<Mutex<PlaybackMetaState>>);

/// Lightweight, cloneable lock-free reader for 60–120 fps GUI visualizers.
/// Reads directly from atomics with zero allocations, zero locks, and zero channel latency.
#[derive(Clone)]
pub struct AudioLiveMeter {
    shared: Arc<AudioShared>,
}

impl AudioLiveMeter {
    pub fn is_playing(&self) -> bool {
        self.shared.playing.load(Ordering::Acquire)
    }

    pub fn read_levels(&self) -> [f32; LEVEL_BARS] {
        if self.is_playing() {
            self.shared.read_levels()
        } else {
            [0.0; LEVEL_BARS]
        }
    }

    pub fn read_waveform(&self) -> ([f32; WAVEFORM_SAMPLES], [f32; WAVEFORM_SAMPLES]) {
        if self.is_playing() {
            self.shared.read_waveform()
        } else {
            ([0.0; WAVEFORM_SAMPLES], [0.0; WAVEFORM_SAMPLES])
        }
    }
}

/// Pure-Rust thread-safe audio playback engine (`symphonia` + `ringbuf` + `cpal`).
pub struct AudioEngine {
    cmd_tx: mpsc::Sender<AudioCommand>,
    shared: Arc<AudioShared>,
    meta: Arc<Mutex<PlaybackMetaState>>,
    worker: Option<JoinHandle<()>>,
}

impl AudioEngine {
    /// Returns a lock-free live meter handle suitable for 60–120 fps UI rendering.
    pub fn live_meter(&self) -> AudioLiveMeter {
        AudioLiveMeter {
            shared: self.shared.clone(),
        }
    }
    /// Initializes the default system audio output device and starts the decoder thread.
    pub fn spawn(initial_volume: f32) -> Result<(Self, mpsc::Receiver<AudioEvent>)> {
        let (cmd_tx, cmd_rx) = mpsc::channel::<AudioCommand>();
        let (evt_tx, evt_rx) = mpsc::channel::<AudioEvent>();
        let (init_tx, init_rx) = mpsc::sync_channel::<Result<WorkerInitPayload>>(1);

        let worker = thread::Builder::new()
            .name("moemusic-audio".to_owned())
            .spawn(move || {
                run_audio_worker(initial_volume, cmd_rx, evt_tx, init_tx);
            })
            .map_err(|err| CoreError::Audio(format!("failed to spawn audio thread: {err}")))?;

        let (shared, meta) = init_rx.recv().map_err(|_| {
            CoreError::Audio("audio worker exited during initialization".to_owned())
        })??;

        Ok((
            Self {
                cmd_tx,
                shared,
                meta,
                worker: Some(worker),
            },
            evt_rx,
        ))
    }

    /// Sends a control command to the audio worker.
    pub fn send(&self, cmd: AudioCommand) {
        let _ = self.cmd_tx.send(cmd);
    }

    /// Returns a live telemetry snapshot for UI or CLI rendering.
    pub fn telemetry(&self) -> AudioTelemetry {
        let meta = self.meta.lock().map(|g| g.clone()).unwrap_or_default();
        let played_now = self.shared.played_frames.load(Ordering::Relaxed);
        let delta_frames = played_now.saturating_sub(meta.base_played_frames);
        let output_rate = self
            .shared
            .output_sample_rate
            .load(Ordering::Relaxed)
            .max(1);
        let mut position_secs =
            meta.base_position_secs + (delta_frames as f64 / f64::from(output_rate));
        if meta.duration_secs > 0.0 {
            position_secs = position_secs.clamp(0.0, meta.duration_secs);
        }
        if meta.status == PlaybackStatus::Stopped {
            position_secs = 0.0;
        }

        let (waveform_l, waveform_r) = if meta.status == PlaybackStatus::Playing {
            self.shared.read_waveform()
        } else {
            ([0.0; WAVEFORM_SAMPLES], [0.0; WAVEFORM_SAMPLES])
        };

        AudioTelemetry {
            status: meta.status,
            current_track: meta.current_track,
            position_secs,
            duration_secs: meta.duration_secs,
            volume: self.shared.volume(),
            muted: self.shared.muted.load(Ordering::Relaxed),
            sample_rate_hz: meta.track_sample_rate_hz,
            channels: meta.track_channels,
            levels: if meta.status == PlaybackStatus::Playing {
                self.shared.read_levels()
            } else {
                [0.0; LEVEL_BARS]
            },
            waveform_l,
            waveform_r,
        }
    }
}

impl Drop for AudioEngine {
    fn drop(&mut self) {
        let _ = self.cmd_tx.send(AudioCommand::Shutdown);
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

struct ActiveDecoder {
    track: TrackMeta,
    decoder: SymphoniaDecoder,
    resampler: StereoResampler,
    eof_reached: bool,
    total_pushed_frames: u64,
    pending_stereo: Vec<f32>,
    pending_offset: usize,
}

struct OutgoingFade {
    decoder: SymphoniaDecoder,
    resampler: StereoResampler,
    eof_reached: bool,
    pending_stereo: Vec<f32>,
    pending_offset: usize,
    elapsed_frames: u64,
    total_frames: u64,
}

impl OutgoingFade {
    fn from_active(active: ActiveDecoder, total_frames: u64) -> Self {
        Self {
            decoder: active.decoder,
            resampler: active.resampler,
            eof_reached: active.eof_reached,
            pending_stereo: active.pending_stereo,
            pending_offset: active.pending_offset,
            elapsed_frames: 0,
            total_frames: total_frames.max(1),
        }
    }

    fn pull_stereo_frame(&mut self, raw_buf: &mut Vec<f32>) -> Option<(f32, f32)> {
        if self.elapsed_frames >= self.total_frames {
            return None;
        }
        while self.pending_offset + 2 > self.pending_stereo.len() {
            if self.eof_reached {
                return None;
            }
            match self.decoder.next_packet_interleaved(raw_buf) {
                Ok(DecodeOutcome::Decoded { channels, .. }) => {
                    self.pending_stereo.clear();
                    self.pending_offset = 0;
                    self.resampler
                        .process_interleaved(raw_buf, channels, &mut self.pending_stereo);
                }
                Ok(DecodeOutcome::Eof) | Err(_) => {
                    self.eof_reached = true;
                    return None;
                }
            }
        }
        let l = self.pending_stereo[self.pending_offset];
        let r = self.pending_stereo[self.pending_offset + 1];
        self.pending_offset += 2;
        Some((l, r))
    }
}

struct OutputDeviceHandle {
    stream: Option<cpal::Stream>,
    prod: ringbuf::HeapProd<f32>,
    device_name: String,
    sample_rate: u32,
    channels: u16,
}

fn query_default_device_identity() -> Option<(String, u32)> {
    let host = cpal::default_host();
    let device = host.default_output_device()?;
    let name = device
        .name()
        .unwrap_or_else(|_| "Default Output".to_owned());
    let rate = device
        .default_output_config()
        .ok()
        .map(|cfg| cfg.sample_rate().0.max(1))
        .unwrap_or(48_000);
    Some((name, rate))
}

fn open_default_output_stream(shared: &Arc<AudioShared>) -> Result<OutputDeviceHandle> {
    let host = cpal::default_host();
    let Some(device) = host.default_output_device() else {
        return Err(CoreError::Audio(
            "no default audio output device available".to_owned(),
        ));
    };
    let device_name = device
        .name()
        .unwrap_or_else(|_| "Default Output".to_owned());
    let supported_config = device
        .default_output_config()
        .map_err(|err| CoreError::Audio(format!("failed to query default output config: {err}")))?;

    let sample_format = supported_config.sample_format();
    let stream_config: StreamConfig = supported_config.into();
    let out_sample_rate = stream_config.sample_rate.0.max(1);
    let out_channels = stream_config.channels.max(1);

    let rb_samples = (out_sample_rate as usize) * 2 / 2;
    let rb = HeapRb::<f32>::new(rb_samples.max(8192));
    let (prod, cons) = rb.split();

    shared
        .output_sample_rate
        .store(out_sample_rate, Ordering::Release);
    shared.device_stream_error.store(false, Ordering::Release);

    let stream = build_cpal_stream(&device, &stream_config, sample_format, cons, shared.clone())?;
    stream
        .play()
        .map_err(|err| CoreError::Audio(format!("failed to start audio output stream: {err}")))?;

    Ok(OutputDeviceHandle {
        stream: Some(stream),
        prod,
        device_name,
        sample_rate: out_sample_rate,
        channels: out_channels,
    })
}

fn current_position_secs(shared: &Arc<AudioShared>, meta: &Arc<Mutex<PlaybackMetaState>>) -> f64 {
    let m = meta.lock().map(|g| g.clone()).unwrap_or_default();
    let played_now = shared.played_frames.load(Ordering::Relaxed);
    let delta_frames = played_now.saturating_sub(m.base_played_frames);
    let rate = shared.output_sample_rate.load(Ordering::Relaxed).max(1);
    let mut pos = m.base_position_secs + (delta_frames as f64 / f64::from(rate));
    if m.duration_secs > 0.0 {
        pos = pos.clamp(0.0, m.duration_secs);
    }
    pos
}

#[allow(clippy::too_many_arguments)]
fn maybe_hotswap_output_device(
    output: &mut OutputDeviceHandle,
    active: &mut Option<ActiveDecoder>,
    outgoing: &mut Option<OutgoingFade>,
    status: &mut PlaybackStatus,
    shared: &Arc<AudioShared>,
    meta: &Arc<Mutex<PlaybackMetaState>>,
    evt_tx: &mpsc::Sender<AudioEvent>,
    force_check: bool,
) {
    let stream_errored = shared.device_stream_error.load(Ordering::Acquire);
    let needs_swap = if stream_errored || output.stream.is_none() {
        true
    } else if force_check {
        match query_default_device_identity() {
            Some((name, rate)) => name != output.device_name || rate != output.sample_rate,
            None => true,
        }
    } else {
        false
    };

    if !needs_swap {
        return;
    }

    let was_playing = *status == PlaybackStatus::Playing;
    let saved_pos = current_position_secs(shared, meta);
    shared.playing.store(false, Ordering::Release);
    output.stream = None;

    match open_default_output_stream(shared) {
        Ok(new_out) => {
            let new_rate = new_out.sample_rate;
            let new_name = new_out.device_name.clone();
            *output = new_out;
            *outgoing = None;

            if let Some(dec) = active {
                let src_rate = dec.decoder.info().sample_rate;
                dec.resampler = StereoResampler::new(src_rate, new_rate);
                dec.pending_stereo.clear();
                dec.pending_offset = 0;
                dec.eof_reached = false;
                let actual_pos = dec.decoder.seek(saved_pos).unwrap_or(saved_pos);
                let played_now = shared.played_frames.load(Ordering::Relaxed);
                update_meta(meta, |m| {
                    m.base_position_secs = actual_pos;
                    m.base_played_frames = played_now;
                });
            }

            shared.flush_generation.fetch_add(1, Ordering::AcqRel);
            if was_playing {
                shared.micro_fade_generation.fetch_add(1, Ordering::AcqRel);
                shared.playing.store(true, Ordering::Release);
            }
            crate::log_info!(
                LogCategory::Audio,
                "AUDIO/HOTSWAP",
                "switched output to '{}' ({} Hz)",
                new_name,
                new_rate
            );
            let _ = evt_tx.send(AudioEvent::StateChanged);
        }
        Err(err) => {
            crate::log_warn!(
                LogCategory::Audio,
                "AUDIO/HOTSWAP",
                "output device unavailable, pausing cleanly: {err}"
            );
            if *status == PlaybackStatus::Playing {
                *status = PlaybackStatus::Paused;
                shared.playing.store(false, Ordering::Release);
                shared.clear_levels();
                update_meta(meta, |m| m.status = PlaybackStatus::Paused);
                let _ = evt_tx.send(AudioEvent::StateChanged);
            }
        }
    }
}

fn run_audio_worker(
    initial_volume: f32,
    cmd_rx: mpsc::Receiver<AudioCommand>,
    evt_tx: mpsc::Sender<AudioEvent>,
    init_tx: mpsc::SyncSender<Result<WorkerInitPayload>>,
) {
    let shared = Arc::new(AudioShared::new(initial_volume, 48_000));
    let mut output = match open_default_output_stream(&shared) {
        Ok(handle) => handle,
        Err(err) => {
            crate::log_error!(LogCategory::Audio, "CPAL", "{err}");
            let _ = init_tx.send(Err(err));
            return;
        }
    };

    let meta = Arc::new(Mutex::new(PlaybackMetaState {
        track_sample_rate_hz: output.sample_rate,
        track_channels: output.channels,
        ..Default::default()
    }));

    crate::log_info!(
        LogCategory::Audio,
        "CPAL",
        "initialized output stream '{}' ({} Hz, {} ch)",
        output.device_name,
        output.sample_rate,
        output.channels
    );

    if init_tx.send(Ok((shared.clone(), meta.clone()))).is_err() {
        return;
    }

    let mut active: Option<ActiveDecoder> = None;
    let mut outgoing: Option<OutgoingFade> = None;
    let mut crossfade_secs: f32 = crate::config::DEFAULT_CROSSFADE_SECS;
    let mut status = PlaybackStatus::Stopped;
    let mut raw_packet_buf: Vec<f32> = Vec::with_capacity(8192);
    let mut outgoing_raw_buf: Vec<f32> = Vec::with_capacity(8192);
    let mut last_device_check = Instant::now();

    loop {
        // When idle/paused, block on cmd_rx so the decoder thread uses 0% CPU.
        if status != PlaybackStatus::Playing || active.is_none() {
            match cmd_rx.recv() {
                Ok(cmd) => {
                    if matches!(
                        cmd,
                        AudioCommand::Play
                            | AudioCommand::TogglePlayPause
                            | AudioCommand::LoadAndPlay(_)
                            | AudioCommand::CrossfadeTo(_)
                    ) {
                        maybe_hotswap_output_device(
                            &mut output,
                            &mut active,
                            &mut outgoing,
                            &mut status,
                            &shared,
                            &meta,
                            &evt_tx,
                            true,
                        );
                        last_device_check = Instant::now();
                    }
                    if !handle_command(
                        cmd,
                        &mut active,
                        &mut outgoing,
                        &mut crossfade_secs,
                        &mut status,
                        &shared,
                        &meta,
                        &evt_tx,
                        output.sample_rate,
                    ) {
                        break;
                    }
                }
                Err(_) => break,
            }
            continue;
        }

        // Check for audio device hot-swap (error flag every tick; default device poll every 1.5s).
        let poll_due = last_device_check.elapsed() >= Duration::from_millis(1500);
        if poll_due || shared.device_stream_error.load(Ordering::Acquire) || output.stream.is_none()
        {
            maybe_hotswap_output_device(
                &mut output,
                &mut active,
                &mut outgoing,
                &mut status,
                &shared,
                &meta,
                &evt_tx,
                poll_due,
            );
            if poll_due {
                last_device_check = Instant::now();
            }
            if status != PlaybackStatus::Playing {
                continue;
            }
        }

        // Drain any pending commands without blocking while playing.
        let mut should_exit = false;
        while let Ok(cmd) = cmd_rx.try_recv() {
            if !handle_command(
                cmd,
                &mut active,
                &mut outgoing,
                &mut crossfade_secs,
                &mut status,
                &shared,
                &meta,
                &evt_tx,
                output.sample_rate,
            ) {
                should_exit = true;
                break;
            }
        }
        if should_exit {
            break;
        }

        if status != PlaybackStatus::Playing {
            continue;
        }

        let mut finished_track_id: Option<TrackId> = None;
        let mut decode_err: Option<String> = None;

        if let Some(ref mut dec) = active {
            // First push any leftover resampled stereo samples into the ring buffer.
            if dec.pending_offset < dec.pending_stereo.len() {
                let remaining = &dec.pending_stereo[dec.pending_offset..];
                let pushed = output.prod.push_slice(remaining);
                dec.pending_offset += pushed;
                dec.total_pushed_frames += (pushed / 2) as u64;
                if dec.pending_offset >= dec.pending_stereo.len() {
                    dec.pending_stereo.clear();
                    dec.pending_offset = 0;
                }
            }

            // Decode more packets while the ring buffer has room.
            while !dec.eof_reached
                && dec.pending_offset >= dec.pending_stereo.len()
                && output.prod.vacant_len() >= 2048
            {
                match dec.decoder.next_packet_interleaved(&mut raw_packet_buf) {
                    Ok(DecodeOutcome::Decoded { channels, .. }) => {
                        dec.pending_stereo.clear();
                        dec.pending_offset = 0;
                        dec.resampler.process_interleaved(
                            &raw_packet_buf,
                            channels,
                            &mut dec.pending_stereo,
                        );

                        // Apply equal-power crossfade mix when an outgoing track is fading out.
                        if let Some(ref mut out_fade) = outgoing {
                            let mut finished_fade = false;
                            for frame in dec.pending_stereo.as_chunks_mut::<2>().0 {
                                let t = (out_fade.elapsed_frames as f32
                                    / out_fade.total_frames as f32)
                                    .clamp(0.0, 1.0);
                                let (out_g, in_g) = equal_power_gains(t);
                                if let Some((ol, or)) =
                                    out_fade.pull_stereo_frame(&mut outgoing_raw_buf)
                                {
                                    frame[0] = (frame[0] * in_g + ol * out_g).clamp(-1.0, 1.0);
                                    frame[1] = (frame[1] * in_g + or * out_g).clamp(-1.0, 1.0);
                                    out_fade.elapsed_frames += 1;
                                    if out_fade.elapsed_frames >= out_fade.total_frames {
                                        finished_fade = true;
                                        break;
                                    }
                                } else {
                                    finished_fade = true;
                                    break;
                                }
                            }
                            if finished_fade {
                                outgoing = None;
                            }
                        }

                        let pushed = output.prod.push_slice(&dec.pending_stereo);
                        dec.pending_offset = pushed;
                        dec.total_pushed_frames += (pushed / 2) as u64;
                        if dec.pending_offset >= dec.pending_stereo.len() {
                            dec.pending_stereo.clear();
                            dec.pending_offset = 0;
                        }
                    }
                    Ok(DecodeOutcome::Eof) => {
                        dec.eof_reached = true;
                        break;
                    }
                    Err(err) => {
                        decode_err = Some(err.to_string());
                        break;
                    }
                }
            }

            // Check if natural EOF has finished draining through the audio output.
            if dec.eof_reached
                && dec.pending_offset >= dec.pending_stereo.len()
                && output.prod.is_empty()
            {
                finished_track_id = Some(dec.track.id.clone());
            }
        }

        if let Some(err_msg) = decode_err {
            crate::log_error!(LogCategory::Audio, "DECODER", "{err_msg}");
            active = None;
            status = PlaybackStatus::Stopped;
            shared.playing.store(false, Ordering::Release);
            shared.clear_levels();
            update_meta(&meta, |m| {
                m.status = PlaybackStatus::Stopped;
            });
            let _ = evt_tx.send(AudioEvent::Error(err_msg));
            let _ = evt_tx.send(AudioEvent::StateChanged);
            continue;
        }

        if let Some(track_id) = finished_track_id {
            crate::log_info!(LogCategory::Audio, "ENGINE", "track finished: {track_id}");
            active = None;
            status = PlaybackStatus::Stopped;
            shared.playing.store(false, Ordering::Release);
            shared.clear_levels();
            update_meta(&meta, |m| {
                m.status = PlaybackStatus::Stopped;
                m.base_position_secs = m.duration_secs;
            });
            let _ = evt_tx.send(AudioEvent::TrackFinished(track_id));
            let _ = evt_tx.send(AudioEvent::StateChanged);
            continue;
        }

        // Sleep 12 ms when the ring buffer is over 50% full (or EOF draining) to minimize wakeups.
        if output.prod.vacant_len() < (output.prod.capacity().get() / 2)
            || active.as_ref().is_some_and(|d| d.eof_reached)
        {
            thread::sleep(Duration::from_millis(12));
        }
    }

    shared.playing.store(false, Ordering::Release);
    shared.clear_levels();
    drop(output.stream);
}

#[allow(clippy::too_many_arguments)]
fn handle_command(
    cmd: AudioCommand,
    active: &mut Option<ActiveDecoder>,
    outgoing: &mut Option<OutgoingFade>,
    crossfade_secs: &mut f32,
    status: &mut PlaybackStatus,
    shared: &Arc<AudioShared>,
    meta: &Arc<Mutex<PlaybackMetaState>>,
    evt_tx: &mpsc::Sender<AudioEvent>,
    out_sample_rate: u32,
) -> bool {
    match cmd {
        AudioCommand::LoadAndPlay(track) => {
            *outgoing = None;
            shared.playing.store(false, Ordering::Release);
            shared.flush_generation.fetch_add(1, Ordering::AcqRel);
            shared.micro_fade_generation.fetch_add(1, Ordering::AcqRel);
            shared.clear_levels();
            open_and_activate_track(
                track,
                active,
                status,
                shared,
                meta,
                evt_tx,
                out_sample_rate,
                true,
                None,
            );
        }
        AudioCommand::LoadPausedAt {
            track,
            position_secs,
        } => {
            *outgoing = None;
            shared.playing.store(false, Ordering::Release);
            shared.flush_generation.fetch_add(1, Ordering::AcqRel);
            shared.clear_levels();
            open_and_activate_track(
                track,
                active,
                status,
                shared,
                meta,
                evt_tx,
                out_sample_rate,
                false,
                Some(position_secs.max(0.0)),
            );
        }
        AudioCommand::CrossfadeTo(track) => {
            let cf_secs = crossfade_secs.clamp(0.0, 8.0);
            if cf_secs > 0.05 && *status == PlaybackStatus::Playing && active.is_some() {
                let prev = active.take().expect("checked is_some");
                let total_frames = ((cf_secs as f64) * f64::from(out_sample_rate)).round() as u64;
                *outgoing = Some(OutgoingFade::from_active(prev, total_frames));
                // Do NOT flush ringbuf so outgoing audio continues seamlessly into the equal-power mix.
                open_and_activate_track(
                    track,
                    active,
                    status,
                    shared,
                    meta,
                    evt_tx,
                    out_sample_rate,
                    true,
                    None,
                );
            } else {
                *outgoing = None;
                shared.playing.store(false, Ordering::Release);
                shared.flush_generation.fetch_add(1, Ordering::AcqRel);
                shared.micro_fade_generation.fetch_add(1, Ordering::AcqRel);
                shared.clear_levels();
                open_and_activate_track(
                    track,
                    active,
                    status,
                    shared,
                    meta,
                    evt_tx,
                    out_sample_rate,
                    true,
                    None,
                );
            }
        }
        AudioCommand::Play => {
            if active.is_some() && *status != PlaybackStatus::Playing {
                *status = PlaybackStatus::Playing;
                shared.playing.store(true, Ordering::Release);
                update_meta(meta, |m| m.status = PlaybackStatus::Playing);
                let _ = evt_tx.send(AudioEvent::StateChanged);
            }
        }
        AudioCommand::Pause => {
            if *status == PlaybackStatus::Playing {
                *status = PlaybackStatus::Paused;
                shared.playing.store(false, Ordering::Release);
                shared.clear_levels();
                update_meta(meta, |m| m.status = PlaybackStatus::Paused);
                let _ = evt_tx.send(AudioEvent::StateChanged);
            }
        }
        AudioCommand::TogglePlayPause => {
            if *status == PlaybackStatus::Playing {
                *status = PlaybackStatus::Paused;
                shared.playing.store(false, Ordering::Release);
                shared.clear_levels();
                update_meta(meta, |m| m.status = PlaybackStatus::Paused);
                let _ = evt_tx.send(AudioEvent::StateChanged);
            } else if active.is_some() {
                *status = PlaybackStatus::Playing;
                shared.playing.store(true, Ordering::Release);
                update_meta(meta, |m| m.status = PlaybackStatus::Playing);
                let _ = evt_tx.send(AudioEvent::StateChanged);
            }
        }
        AudioCommand::Stop => {
            *active = None;
            *outgoing = None;
            *status = PlaybackStatus::Stopped;
            shared.playing.store(false, Ordering::Release);
            shared.flush_generation.fetch_add(1, Ordering::AcqRel);
            shared.clear_levels();
            let played_now = shared.played_frames.load(Ordering::Relaxed);
            update_meta(meta, |m| {
                m.status = PlaybackStatus::Stopped;
                m.base_position_secs = 0.0;
                m.base_played_frames = played_now;
            });
            let _ = evt_tx.send(AudioEvent::StateChanged);
        }
        AudioCommand::Seek(target_secs) => {
            *outgoing = None;
            if let Some(dec) = active.as_mut() {
                let was_playing = *status == PlaybackStatus::Playing;
                shared.playing.store(false, Ordering::Release);
                shared.flush_generation.fetch_add(1, Ordering::AcqRel);
                shared.micro_fade_generation.fetch_add(1, Ordering::AcqRel);

                match dec.decoder.seek(target_secs) {
                    Ok(actual_secs) => {
                        dec.resampler.reset();
                        dec.pending_stereo.clear();
                        dec.pending_offset = 0;
                        dec.eof_reached = false;
                        let played_now = shared.played_frames.load(Ordering::Relaxed);
                        update_meta(meta, |m| {
                            m.base_position_secs = actual_secs;
                            m.base_played_frames = played_now;
                        });
                        if was_playing {
                            shared.playing.store(true, Ordering::Release);
                        }
                        let _ = evt_tx.send(AudioEvent::StateChanged);
                    }
                    Err(err) => {
                        crate::log_warn!(LogCategory::Audio, "SEEK", "{err}");
                        if was_playing {
                            shared.playing.store(true, Ordering::Release);
                        }
                    }
                }
            }
        }
        AudioCommand::SetVolume(vol) => {
            shared.set_volume(vol);
            let _ = evt_tx.send(AudioEvent::StateChanged);
        }
        AudioCommand::SetMuted(muted) => {
            shared.muted.store(muted, Ordering::Relaxed);
            let _ = evt_tx.send(AudioEvent::StateChanged);
        }
        AudioCommand::SetSleepFadeGain(gain) => {
            shared.set_sleep_fade_gain(gain);
        }
        AudioCommand::SetPlaybackTransitions {
            smooth_pause_ms,
            crossfade_secs: cf,
        } => {
            shared
                .smooth_pause_ms
                .store(u32::from(smooth_pause_ms.min(400)), Ordering::Relaxed);
            *crossfade_secs = if cf.is_finite() {
                cf.clamp(0.0, 8.0)
            } else {
                0.0
            };
        }
        AudioCommand::Shutdown => {
            *outgoing = None;
            shared.playing.store(false, Ordering::Release);
            shared.flush_generation.fetch_add(1, Ordering::AcqRel);
            return false;
        }
    }
    true
}

#[allow(clippy::too_many_arguments)]
fn open_and_activate_track(
    track: TrackMeta,
    active: &mut Option<ActiveDecoder>,
    status: &mut PlaybackStatus,
    shared: &Arc<AudioShared>,
    meta: &Arc<Mutex<PlaybackMetaState>>,
    evt_tx: &mpsc::Sender<AudioEvent>,
    out_sample_rate: u32,
    start_playing: bool,
    seek_to: Option<f64>,
) {
    let path = Path::new(&track.path_or_uri);
    match SymphoniaDecoder::open(path) {
        Ok(mut decoder) => {
            let info = decoder.info();
            let resampler = StereoResampler::new(info.sample_rate, out_sample_rate);
            let duration_secs = info
                .duration_secs
                .filter(|&d| d > 0.0)
                .or(track.duration_secs.filter(|&d| d > 0.0))
                .unwrap_or(0.0);

            let mut actual_pos = 0.0;
            if let Some(target) = seek_to
                && target > 0.0
            {
                let clamped = if duration_secs > 0.0 {
                    target.min((duration_secs - 0.5).max(0.0))
                } else {
                    target
                };
                if let Ok(pos) = decoder.seek(clamped) {
                    actual_pos = pos;
                }
            }

            let mut enriched_track = track;
            if enriched_track.duration_secs.is_none_or(|d| d <= 0.0) {
                enriched_track.duration_secs = info.duration_secs.filter(|&d| d > 0.0);
            }
            if enriched_track.sample_rate_hz.is_none() {
                enriched_track.sample_rate_hz = Some(info.sample_rate);
            }
            if enriched_track.bitrate_kbps.is_none() {
                enriched_track.bitrate_kbps = info.bitrate_kbps;
            }

            let target_status = if start_playing {
                PlaybackStatus::Playing
            } else {
                PlaybackStatus::Paused
            };

            crate::log_info!(
                LogCategory::Audio,
                "ENGINE",
                "{} '{}' ({} {} Hz -> {} Hz)",
                if start_playing {
                    "playing"
                } else {
                    "restored paused"
                },
                enriched_track.title,
                info.format,
                info.sample_rate,
                out_sample_rate
            );

            let played_now = shared.played_frames.load(Ordering::Relaxed);
            update_meta(meta, |m| {
                m.status = target_status;
                m.current_track = Some(enriched_track.clone());
                m.base_position_secs = actual_pos;
                m.base_played_frames = played_now;
                m.duration_secs = duration_secs;
                m.track_sample_rate_hz = info.sample_rate;
                m.track_channels = info.channels;
            });

            *active = Some(ActiveDecoder {
                track: enriched_track,
                decoder,
                resampler,
                eof_reached: false,
                total_pushed_frames: 0,
                pending_stereo: Vec::new(),
                pending_offset: 0,
            });
            *status = target_status;
            shared.playing.store(start_playing, Ordering::Release);
            let _ = evt_tx.send(AudioEvent::StateChanged);
        }
        Err(err) => {
            let msg = err.to_string();
            crate::log_error!(LogCategory::Audio, "ENGINE", "{msg}");
            *active = None;
            *status = PlaybackStatus::Stopped;
            update_meta(meta, |m| {
                m.status = PlaybackStatus::Stopped;
            });
            let _ = evt_tx.send(AudioEvent::Error(msg));
            let _ = evt_tx.send(AudioEvent::StateChanged);
        }
    }
}

fn update_meta(meta: &Arc<Mutex<PlaybackMetaState>>, f: impl FnOnce(&mut PlaybackMetaState)) {
    if let Ok(mut guard) = meta.lock() {
        f(&mut guard);
    }
}

fn build_cpal_stream(
    device: &cpal::Device,
    config: &StreamConfig,
    sample_format: SampleFormat,
    cons: ringbuf::HeapCons<f32>,
    shared: Arc<AudioShared>,
) -> Result<cpal::Stream> {
    let err_shared = shared.clone();
    let err_fn = move |err| {
        err_shared
            .device_stream_error
            .store(true, Ordering::Release);
        crate::log_warn!(
            LogCategory::Audio,
            "AUDIO/HOTSWAP",
            "audio output stream error (will hot-swap): {err}"
        );
    };

    let channels = config.channels.max(1) as usize;
    let stream = match sample_format {
        SampleFormat::F32 => {
            let mut rt = RealtimeCallbackState::new(cons, shared, channels);
            device.build_output_stream(
                config,
                move |data: &mut [f32], _| rt.fill_buffer(data, |s| s),
                err_fn,
                None,
            )
        }
        SampleFormat::I16 => {
            let mut rt = RealtimeCallbackState::new(cons, shared, channels);
            device.build_output_stream(
                config,
                move |data: &mut [i16], _| {
                    rt.fill_buffer(data, |s| (s.clamp(-1.0, 1.0) * f32::from(i16::MAX)) as i16)
                },
                err_fn,
                None,
            )
        }
        SampleFormat::U16 => {
            let mut rt = RealtimeCallbackState::new(cons, shared, channels);
            device.build_output_stream(
                config,
                move |data: &mut [u16], _| {
                    rt.fill_buffer(data, |s| {
                        ((s.clamp(-1.0, 1.0) * 0.5 + 0.5) * f32::from(u16::MAX)) as u16
                    })
                },
                err_fn,
                None,
            )
        }
        other => {
            return Err(CoreError::Audio(format!(
                "unsupported cpal sample format: {other:?}"
            )));
        }
    }
    .map_err(|err| CoreError::Audio(format!("failed to build cpal output stream: {err}")))?;

    Ok(stream)
}

/// Real-time audio callback state: zero allocations, zero locks, zero I/O.
struct RealtimeCallbackState {
    cons: ringbuf::HeapCons<f32>,
    shared: Arc<AudioShared>,
    out_channels: usize,
    seen_flush_gen: u32,
    seen_micro_fade_gen: u32,
    env_gain: f32,
    micro_fade_active: bool,
    lp_state: f32,
    vis_lp1_l: f32,
    vis_lp2_l: f32,
    vis_lp1_r: f32,
    vis_lp2_r: f32,
    wave_decim: u8,
}

impl RealtimeCallbackState {
    fn new(cons: ringbuf::HeapCons<f32>, shared: Arc<AudioShared>, out_channels: usize) -> Self {
        let seen_flush_gen = shared.flush_generation.load(Ordering::Acquire);
        let seen_micro_fade_gen = shared.micro_fade_generation.load(Ordering::Acquire);
        Self {
            cons,
            shared,
            out_channels,
            seen_flush_gen,
            seen_micro_fade_gen,
            env_gain: 0.0,
            micro_fade_active: false,
            lp_state: 0.0,
            vis_lp1_l: 0.0,
            vis_lp2_l: 0.0,
            vis_lp1_r: 0.0,
            vis_lp2_r: 0.0,
            wave_decim: 0,
        }
    }

    fn fill_buffer<T: Copy>(&mut self, output: &mut [T], convert: impl Fn(f32) -> T) {
        let flush_gen = self.shared.flush_generation.load(Ordering::Acquire);
        if flush_gen != self.seen_flush_gen {
            self.cons.clear();
            self.seen_flush_gen = flush_gen;
            self.env_gain = 0.0;
        }

        let mf_gen = self.shared.micro_fade_generation.load(Ordering::Acquire);
        if mf_gen != self.seen_micro_fade_gen {
            self.seen_micro_fade_gen = mf_gen;
            self.env_gain = 0.0;
            self.micro_fade_active = true;
        }

        let zero = convert(0.0);
        let want_playing = self.shared.playing.load(Ordering::Acquire);
        if !want_playing && self.env_gain <= 0.0001 {
            self.env_gain = 0.0;
            for sample in output.iter_mut() {
                *sample = zero;
            }
            return;
        }

        let muted = self.shared.muted.load(Ordering::Relaxed);
        let sleep_gain = f32::from_bits(self.shared.sleep_fade_gain_bits.load(Ordering::Relaxed));
        let target_gain = if muted {
            0.0
        } else {
            f32::from_bits(self.shared.volume_bits.load(Ordering::Relaxed)) * sleep_gain
        };

        let out_rate = self
            .shared
            .output_sample_rate
            .load(Ordering::Relaxed)
            .max(1) as f32;
        let ramp_ms = if self.micro_fade_active && want_playing {
            12.0_f32
        } else {
            self.shared.smooth_pause_ms.load(Ordering::Relaxed) as f32
        };
        let env_step = if ramp_ms <= 0.5 {
            1.0
        } else {
            1.0 / (out_rate * (ramp_ms / 1000.0)).max(1.0)
        };
        let env_target = if want_playing { 1.0_f32 } else { 0.0_f32 };

        let frame_count = output.len() / self.out_channels;
        if frame_count == 0 {
            return;
        }

        let mut bar_peaks = [0.0_f32; LEVEL_BARS];
        let mut consumed_frames = 0u64;

        for (frame_idx, frame) in output.chunks_exact_mut(self.out_channels).enumerate() {
            self.env_gain = step_smooth_gain(self.env_gain, env_target, env_step);
            if self.micro_fade_active && self.env_gain >= 0.999 {
                self.micro_fade_active = false;
            }

            let effective_gain = target_gain * self.env_gain;
            let (l, r) = if self.env_gain > 0.0001 || want_playing {
                match (self.cons.try_pop(), self.cons.try_pop()) {
                    (Some(lv), Some(rv)) => {
                        consumed_frames += 1;
                        (lv * effective_gain, rv * effective_gain)
                    }
                    _ => (0.0, 0.0),
                }
            } else {
                (0.0, 0.0)
            };

            match self.out_channels {
                1 => {
                    frame[0] = convert((l + r) * 0.5);
                }
                2 => {
                    frame[0] = convert(l);
                    frame[1] = convert(r);
                }
                _ => {
                    frame[0] = convert(l);
                    frame[1] = convert(r);
                    for extra in &mut frame[2..] {
                        *extra = zero;
                    }
                }
            }

            // Condition stereo waveform with a 2-pole low-pass filter (~1100 Hz at 48 kHz)
            // + gentle soft-saturation so visualizers show smooth musical curves without aliasing.
            const VIS_LP_ALPHA: f32 = 0.14;
            self.vis_lp1_l += VIS_LP_ALPHA * (l - self.vis_lp1_l);
            self.vis_lp2_l += VIS_LP_ALPHA * (self.vis_lp1_l - self.vis_lp2_l);
            self.vis_lp1_r += VIS_LP_ALPHA * (r - self.vis_lp1_r);
            self.vis_lp2_r += VIS_LP_ALPHA * (self.vis_lp1_r - self.vis_lp2_r);

            // Decimate every 4th stereo frame across 128 samples (~11.6 ms musical window).
            self.wave_decim = self.wave_decim.wrapping_add(1);
            if (self.wave_decim & 3) == 0 {
                let sl = (self.vis_lp2_l * 1.15).tanh();
                let sr = (self.vis_lp2_r * 1.15).tanh();
                let cursor = self.shared.waveform_cursor.load(Ordering::Relaxed);
                let slot = cursor % WAVEFORM_SAMPLES;
                self.shared.waveform_l[slot].store(sl.to_bits(), Ordering::Relaxed);
                self.shared.waveform_r[slot].store(sr.to_bits(), Ordering::Relaxed);
                self.shared
                    .waveform_cursor
                    .store(cursor.wrapping_add(1), Ordering::Release);
            }

            // Lightweight frequency-weighted 20-bar envelope on the stack (zero heap / zero FFT).
            let mono = (l + r) * 0.5;
            self.lp_state += 0.08 * (mono - self.lp_state);
            let hp = mono - self.lp_state;
            let bar_idx = (frame_idx * LEVEL_BARS) / frame_count;
            let tilt = bar_idx as f32 / (LEVEL_BARS.saturating_sub(1) as f32);
            let band_val = (self.lp_state.abs() * (1.0 - tilt) + hp.abs() * (0.4 + tilt)).min(1.0);
            if band_val > bar_peaks[bar_idx] {
                bar_peaks[bar_idx] = band_val;
            }
        }

        if consumed_frames > 0 {
            self.shared
                .played_frames
                .fetch_add(consumed_frames, Ordering::Relaxed);
        }

        for (idx, peak) in bar_peaks.iter().enumerate() {
            let prev = f32::from_bits(self.shared.levels[idx].load(Ordering::Relaxed));
            let next = if *peak > prev {
                prev * 0.35 + *peak * 0.65
            } else {
                (prev * 0.82).max(0.0)
            };
            self.shared.levels[idx].store(next.to_bits(), Ordering::Relaxed);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn equal_power_crossfade_preserves_unity_energy() {
        for step in 0..=20 {
            let t = step as f32 / 20.0;
            let (out_g, in_g) = equal_power_gains(t);
            let power = out_g * out_g + in_g * in_g;
            assert!(
                (power - 1.0).abs() < 1e-5,
                "expected unity power at t={t}, got {power}"
            );
        }
        assert!((equal_power_gains(0.0).0 - 1.0).abs() < 1e-5);
        assert!(equal_power_gains(0.0).1.abs() < 1e-5);
        assert!(equal_power_gains(1.0).0.abs() < 1e-5);
        assert!((equal_power_gains(1.0).1 - 1.0).abs() < 1e-5);
    }

    #[test]
    fn smooth_pause_ramp_reaches_exact_bounds() {
        let mut gain = 1.0_f32;
        let step = 1.0 / 4800.0; // 100ms at 48kHz
        for _ in 0..4805 {
            gain = step_smooth_gain(gain, 0.0, step);
        }
        assert_eq!(gain, 0.0);

        for _ in 0..4805 {
            gain = step_smooth_gain(gain, 1.0, step);
        }
        assert_eq!(gain, 1.0);
    }

    #[test]
    fn pause_resume_state_transitions_update_status_and_gain_cleanly() {
        let shared = Arc::new(AudioShared::new(0.85, 48_000));
        let meta = Arc::new(Mutex::new(PlaybackMetaState {
            status: PlaybackStatus::Playing,
            ..Default::default()
        }));
        shared.playing.store(true, Ordering::Release);

        // Simulate Pause -> fade out to 0.0 -> Paused.
        shared.playing.store(false, Ordering::Release);
        update_meta(&meta, |m| m.status = PlaybackStatus::Paused);
        let mut gain = 1.0_f32;
        let step = 1.0 / 4800.0;
        for _ in 0..4805 {
            let target = if shared.playing.load(Ordering::Acquire) {
                1.0
            } else {
                0.0
            };
            gain = step_smooth_gain(gain, target, step);
        }
        assert_eq!(gain, 0.0);
        assert_eq!(meta.lock().unwrap().status, PlaybackStatus::Paused);

        // Simulate Resume -> status immediately Playing -> fade in back to 1.0.
        shared.playing.store(true, Ordering::Release);
        update_meta(&meta, |m| m.status = PlaybackStatus::Playing);
        assert_eq!(meta.lock().unwrap().status, PlaybackStatus::Playing);
        assert!(shared.playing.load(Ordering::Acquire));
        for _ in 0..4805 {
            let target = if shared.playing.load(Ordering::Acquire) {
                1.0
            } else {
                0.0
            };
            gain = step_smooth_gain(gain, target, step);
        }
        assert_eq!(gain, 1.0);
    }
}
