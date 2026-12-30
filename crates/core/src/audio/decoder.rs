use std::fs::File;
use std::io::ErrorKind;
use std::path::Path;

use symphonia::core::audio::SampleBuffer;
use symphonia::core::codecs::{
    CODEC_TYPE_AAC, CODEC_TYPE_ALAC, CODEC_TYPE_FLAC, CODEC_TYPE_MP3, CODEC_TYPE_NULL,
    CODEC_TYPE_VORBIS, CodecType, Decoder, DecoderOptions,
};
use symphonia::core::errors::Error as SymphoniaError;
use symphonia::core::formats::{FormatOptions, FormatReader, SeekMode, SeekTo};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use symphonia::core::probe::Hint;
use symphonia::core::units::{Time, TimeBase};

use crate::error::{CoreError, Result};
use crate::logging::LogCategory;
use crate::models::{AudioFormat, TrackMeta};

/// Technical stream metadata extracted from an opened audio file.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AudioStreamInfo {
    pub sample_rate: u32,
    pub channels: u16,
    pub duration_secs: Option<f64>,
    pub format: AudioFormat,
    pub bitrate_kbps: Option<u32>,
}

/// Result of decoding one audio packet.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum DecodeOutcome {
    Decoded {
        channels: usize,
        frames: usize,
        position_secs: f64,
    },
    Eof,
}

/// Pure-Rust streaming audio decoder backed by `symphonia`.
pub struct SymphoniaDecoder {
    format: Box<dyn FormatReader>,
    decoder: Box<dyn Decoder>,
    track_id: u32,
    time_base: Option<TimeBase>,
    info: AudioStreamInfo,
    sample_buf: Option<SampleBuffer<f32>>,
    current_pos_secs: f64,
}

impl SymphoniaDecoder {
    pub fn open(path: &Path) -> Result<Self> {
        let file = File::open(path).map_err(CoreError::Io)?;
        let file_len = file.metadata().map(|m| m.len()).unwrap_or(0);
        let mss = MediaSourceStream::new(Box::new(file), Default::default());

        let mut hint = Hint::new();
        let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
        if !ext.is_empty() {
            hint.with_extension(ext);
        }

        let probed = symphonia::default::get_probe()
            .format(
                &hint,
                mss,
                &FormatOptions {
                    enable_gapless: true,
                    ..Default::default()
                },
                &MetadataOptions::default(),
            )
            .map_err(|err| {
                CoreError::Audio(format!("probe failed for {}: {err}", path.display()))
            })?;

        let format = probed.format;
        let track = format
            .default_track()
            .filter(|t| t.codec_params.codec != CODEC_TYPE_NULL)
            .or_else(|| {
                format
                    .tracks()
                    .iter()
                    .find(|t| t.codec_params.codec != CODEC_TYPE_NULL)
            })
            .ok_or_else(|| {
                CoreError::Audio(format!("no supported audio track in {}", path.display()))
            })?;

        let track_id = track.id;
        let codec_params = track.codec_params.clone();
        let decoder = symphonia::default::get_codecs()
            .make(&codec_params, &DecoderOptions::default())
            .map_err(|err| {
                CoreError::Audio(format!("decoder init failed for {}: {err}", path.display()))
            })?;

        let sample_rate = codec_params.sample_rate.unwrap_or(44_100);
        let channels = codec_params.channels.map(|c| c.count() as u16).unwrap_or(2);
        let time_base = codec_params.time_base;
        let mut duration_secs = match (codec_params.n_frames, time_base) {
            (Some(frames), Some(tb)) if frames > 0 => {
                let t = tb.calc_time(frames);
                let secs = t.seconds as f64 + t.frac;
                (secs.is_finite() && secs > 0.0).then_some(secs)
            }
            (Some(frames), None) if frames > 0 && sample_rate > 0 => {
                Some(frames as f64 / f64::from(sample_rate))
            }
            _ => None,
        };
        if duration_secs.is_none() {
            duration_secs = probe_packet_duration_secs(path);
        }

        let audio_format = detect_format(ext, codec_params.codec);
        let bitrate_kbps = duration_secs.and_then(|dur| {
            if dur > 0.1 && file_len > 0 {
                Some(((file_len as f64 * 8.0) / dur / 1000.0).round() as u32)
            } else {
                None
            }
        });

        let info = AudioStreamInfo {
            sample_rate,
            channels,
            duration_secs,
            format: audio_format,
            bitrate_kbps,
        };

        Ok(Self {
            format,
            decoder,
            track_id,
            time_base,
            info,
            sample_buf: None,
            current_pos_secs: 0.0,
        })
    }

    pub fn info(&self) -> AudioStreamInfo {
        self.info
    }

    /// Decodes the next audio packet into interleaved `f32` samples (clearing `out` first).
    pub fn next_packet_interleaved(&mut self, out: &mut Vec<f32>) -> Result<DecodeOutcome> {
        out.clear();

        loop {
            let packet = match self.format.next_packet() {
                Ok(pkt) => pkt,
                Err(SymphoniaError::IoError(err)) if err.kind() == ErrorKind::UnexpectedEof => {
                    return Ok(DecodeOutcome::Eof);
                }
                Err(SymphoniaError::ResetRequired) => {
                    self.decoder.reset();
                    continue;
                }
                Err(err) => {
                    return Err(CoreError::Audio(format!("packet read error: {err}")));
                }
            };

            if packet.track_id() != self.track_id {
                continue;
            }

            let packet_ts = packet.ts();
            match self.decoder.decode(&packet) {
                Ok(decoded) => {
                    let spec = *decoded.spec();
                    let channels = spec.channels.count().max(1);
                    let frames = decoded.frames();
                    if frames == 0 {
                        continue;
                    }

                    let buf_cap = decoded.capacity() as u64;
                    let needs_realloc = self
                        .sample_buf
                        .as_ref()
                        .is_none_or(|b| b.capacity() < buf_cap as usize);
                    if needs_realloc {
                        self.sample_buf = Some(SampleBuffer::<f32>::new(buf_cap, spec));
                    }

                    let sample_buf = self.sample_buf.as_mut().expect("sample buffer initialized");
                    sample_buf.copy_interleaved_ref(decoded);
                    out.extend_from_slice(sample_buf.samples());

                    if let Some(tb) = self.time_base {
                        let t = tb.calc_time(packet_ts);
                        self.current_pos_secs = t.seconds as f64 + t.frac;
                    } else if spec.rate > 0 {
                        self.current_pos_secs += frames as f64 / f64::from(spec.rate);
                    }

                    return Ok(DecodeOutcome::Decoded {
                        channels,
                        frames,
                        position_secs: self.current_pos_secs,
                    });
                }
                Err(SymphoniaError::DecodeError(msg)) => {
                    crate::log_warn!(
                        LogCategory::Audio,
                        "DECODER",
                        "skipping corrupt frame: {msg}"
                    );
                }
                Err(SymphoniaError::ResetRequired) => {
                    self.decoder.reset();
                }
                Err(SymphoniaError::IoError(err)) if err.kind() == ErrorKind::UnexpectedEof => {
                    return Ok(DecodeOutcome::Eof);
                }
                Err(err) => {
                    return Err(CoreError::Audio(format!("decode error: {err}")));
                }
            }
        }
    }

    /// Seeks to `position_secs` and returns the actual seeked position in seconds.
    pub fn seek(&mut self, position_secs: f64) -> Result<f64> {
        let mut target = if position_secs.is_finite() {
            position_secs.max(0.0)
        } else {
            0.0
        };
        if let Some(dur) = self.info.duration_secs {
            target = target.min(dur);
        }

        let seeked = self
            .format
            .seek(
                SeekMode::Accurate,
                SeekTo::Time {
                    time: Time::from(target),
                    track_id: Some(self.track_id),
                },
            )
            .or_else(|_| {
                self.format.seek(
                    SeekMode::Coarse,
                    SeekTo::Time {
                        time: Time::from(target),
                        track_id: Some(self.track_id),
                    },
                )
            })
            .map_err(|err| CoreError::Audio(format!("seek to {target:.2}s failed: {err}")))?;

        self.decoder.reset();

        let actual = if let Some(tb) = self.time_base {
            let t = tb.calc_time(seeked.actual_ts);
            t.seconds as f64 + t.frac
        } else {
            target
        };
        self.current_pos_secs = actual;
        Ok(actual)
    }
}

fn detect_format(ext: &str, codec: CodecType) -> AudioFormat {
    match codec {
        CODEC_TYPE_FLAC => AudioFormat::Flac,
        CODEC_TYPE_MP3 => AudioFormat::Mp3,
        CODEC_TYPE_AAC => AudioFormat::Aac,
        CODEC_TYPE_ALAC => AudioFormat::Alac,
        CODEC_TYPE_VORBIS => AudioFormat::Ogg,
        _ => {
            let from_ext = AudioFormat::from_extension(ext);
            if from_ext != AudioFormat::Unknown {
                from_ext
            } else {
                AudioFormat::Unknown
            }
        }
    }
}

const MAX_DURATION_SCAN_PACKETS: usize = 500_000;

/// Fast packet-header duration scan via `symphonia` (no PCM decoding).
/// Handles fragmented MP4 / HLS `.m4a` files whose `mvhd` atom stores `0` duration.
pub fn probe_packet_duration_secs(path: &Path) -> Option<f64> {
    let file = File::open(path).ok()?;
    let mss = MediaSourceStream::new(Box::new(file), Default::default());

    let mut hint = Hint::new();
    if let Some(ext) = path.extension().and_then(|e| e.to_str())
        && !ext.is_empty()
    {
        hint.with_extension(ext);
    }

    let probed = symphonia::default::get_probe()
        .format(
            &hint,
            mss,
            &FormatOptions {
                enable_gapless: true,
                ..Default::default()
            },
            &MetadataOptions::default(),
        )
        .ok()?;

    let mut format = probed.format;
    let track = format
        .default_track()
        .filter(|t| t.codec_params.codec != CODEC_TYPE_NULL)
        .or_else(|| {
            format
                .tracks()
                .iter()
                .find(|t| t.codec_params.codec != CODEC_TYPE_NULL)
        })?;

    let track_id = track.id;
    let time_base = track.codec_params.time_base;
    let sample_rate = track.codec_params.sample_rate.unwrap_or(0);

    // Fast path if container header actually populated `n_frames`.
    if let Some(frames) = track.codec_params.n_frames
        && frames > 0
    {
        let secs = if let Some(tb) = time_base {
            let t = tb.calc_time(frames);
            t.seconds as f64 + t.frac
        } else if sample_rate > 0 {
            frames as f64 / f64::from(sample_rate)
        } else {
            0.0
        };
        if secs.is_finite() && secs > 0.0 {
            return Some(secs);
        }
    }

    let mut max_end_ts: u64 = 0;
    let mut summed_dur: u64 = 0;
    for _ in 0..MAX_DURATION_SCAN_PACKETS {
        let packet = match format.next_packet() {
            Ok(pkt) => pkt,
            Err(SymphoniaError::IoError(err)) if err.kind() == ErrorKind::UnexpectedEof => break,
            Err(SymphoniaError::ResetRequired) => continue,
            Err(_) => break,
        };
        if packet.track_id() != track_id {
            continue;
        }
        let dur = packet.dur();
        let end_ts = packet.ts().saturating_add(dur);
        if end_ts > max_end_ts {
            max_end_ts = end_ts;
        }
        summed_dur = summed_dur.saturating_add(dur);
    }

    let total_units = max_end_ts.max(summed_dur);
    if total_units == 0 {
        return None;
    }

    let secs = if let Some(tb) = time_base {
        let t = tb.calc_time(total_units);
        t.seconds as f64 + t.frac
    } else if sample_rate > 0 {
        total_units as f64 / f64::from(sample_rate)
    } else {
        return None;
    };

    (secs.is_finite() && secs > 0.0).then_some(secs)
}

/// Estimates track duration in seconds from audio payload byte size and average bitrate.
pub fn estimate_duration_from_size_and_bitrate(
    file_size_bytes: u64,
    picture_bytes: u64,
    bitrate_kbps: u32,
) -> Option<f64> {
    if bitrate_kbps == 0 {
        return None;
    }
    let audio_bytes = file_size_bytes.saturating_sub(picture_bytes);
    if audio_bytes == 0 {
        return None;
    }
    let secs = (audio_bytes as f64 * 8.0) / (f64::from(bitrate_kbps) * 1000.0);
    (secs.is_finite() && secs > 0.0).then_some(secs)
}

/// Probes audio metadata of `path` using `lofty` (with Symphonia + filename fallback).
pub fn probe_audio_file(path: &Path) -> Result<TrackMeta> {
    crate::tags::read_track_metadata(path)
}

pub(crate) fn parse_filename_fallback(stem: &str) -> (Option<u32>, String, String) {
    let trimmed = stem.trim();
    let (track_num, rest) = strip_leading_track_number(trimmed);

    if let Some((left, right)) = rest.split_once(" - ") {
        let artist = left.trim();
        let title = right.trim();
        if !artist.is_empty() && !title.is_empty() {
            return (track_num, artist.to_owned(), title.to_owned());
        }
    }

    (
        track_num,
        "Unknown Artist".to_owned(),
        if rest.is_empty() {
            trimmed.to_owned()
        } else {
            rest.to_owned()
        },
    )
}

fn strip_leading_track_number(s: &str) -> (Option<u32>, &str) {
    let bytes = s.as_bytes();
    let mut digits_end = 0;
    while digits_end < bytes.len() && bytes[digits_end].is_ascii_digit() {
        digits_end += 1;
    }
    if digits_end == 0 || digits_end > 3 || digits_end >= bytes.len() {
        return (None, s);
    }

    let num = s[..digits_end].parse::<u32>().ok();
    let tail = &s[digits_end..];
    for sep in [" - ", ". ", " "] {
        if let Some(rest) = tail.strip_prefix(sep) {
            let clean = rest.trim();
            if !clean.is_empty() {
                return (num, clean);
            }
        }
    }
    (None, s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_filename_fallback_artist_title_and_track_number() {
        assert_eq!(
            parse_filename_fallback("03. Nujabes - Feather"),
            (Some(3), "Nujabes".to_owned(), "Feather".to_owned())
        );
        assert_eq!(
            parse_filename_fallback("01 - Kensuke Ushio - lit"),
            (Some(1), "Kensuke Ushio".to_owned(), "lit".to_owned())
        );
        assert_eq!(
            parse_filename_fallback("Aruarian Dance"),
            (
                None,
                "Unknown Artist".to_owned(),
                "Aruarian Dance".to_owned()
            )
        );
    }

    #[test]
    fn estimates_duration_from_size_and_bitrate_excluding_picture_bytes() {
        // 3_200_000 bytes of 160 kbps audio = 160.0s, plus 200_000 bytes of embedded cover art.
        let est = estimate_duration_from_size_and_bitrate(3_400_000, 200_000, 160).unwrap();
        assert!((est - 160.0).abs() < 0.001, "expected 160.0s, got {est}");
        assert_eq!(estimate_duration_from_size_and_bitrate(1000, 0, 0), None);
        assert_eq!(
            estimate_duration_from_size_and_bitrate(1000, 2000, 160),
            None
        );
    }
}
