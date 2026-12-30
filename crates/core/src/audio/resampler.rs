/// Pure-Rust streaming stereo converter and cubic Hermite resampler.
///
/// Converts mono (`1ch`), stereo (`2ch`), or multichannel (`>2ch`) interleaved `f32` audio
/// into interleaved stereo (`2ch`) at the target output sample rate without external DSP crates.
#[derive(Debug, Clone)]
pub struct StereoResampler {
    in_rate: u32,
    out_rate: u32,
    ratio: f64,
    frac: f64,
    history: [[f32; 2]; 4],
    initialized: bool,
}

impl StereoResampler {
    pub fn new(in_rate: u32, out_rate: u32) -> Self {
        let safe_in = in_rate.max(1);
        let safe_out = out_rate.max(1);
        Self {
            in_rate: safe_in,
            out_rate: safe_out,
            ratio: f64::from(safe_in) / f64::from(safe_out),
            frac: 0.0,
            history: [[0.0; 2]; 4],
            initialized: false,
        }
    }

    pub fn reset(&mut self) {
        self.frac = 0.0;
        self.history = [[0.0; 2]; 4];
        self.initialized = false;
    }

    pub fn in_rate(&self) -> u32 {
        self.in_rate
    }

    pub fn out_rate(&self) -> u32 {
        self.out_rate
    }

    /// Processes interleaved input samples with `in_channels` channels and appends
    /// interleaved stereo (`2ch`) resampled `f32` samples to `out`.
    pub fn process_interleaved(&mut self, input: &[f32], in_channels: usize, out: &mut Vec<f32>) {
        if input.is_empty() || in_channels == 0 {
            return;
        }

        let frame_count = input.len() / in_channels;
        if frame_count == 0 {
            return;
        }

        if self.in_rate == self.out_rate {
            out.reserve(frame_count * 2);
            for frame in input.chunks_exact(in_channels) {
                let stereo = fold_to_stereo(frame);
                out.push(stereo[0]);
                out.push(stereo[1]);
            }
            return;
        }

        let est_frames = ((frame_count as f64) / self.ratio).ceil() as usize + 4;
        out.reserve(est_frames * 2);

        for frame in input.chunks_exact(in_channels) {
            let stereo = fold_to_stereo(frame);
            if !self.initialized {
                self.history = [stereo; 4];
                self.initialized = true;
                self.frac = 0.0;
            } else {
                self.history[0] = self.history[1];
                self.history[1] = self.history[2];
                self.history[2] = self.history[3];
                self.history[3] = stereo;
            }

            while self.frac < 1.0 {
                let t = self.frac as f32;
                let left = hermite_interp(
                    self.history[0][0],
                    self.history[1][0],
                    self.history[2][0],
                    self.history[3][0],
                    t,
                );
                let right = hermite_interp(
                    self.history[0][1],
                    self.history[1][1],
                    self.history[2][1],
                    self.history[3][1],
                    t,
                );
                out.push(left.clamp(-1.0, 1.0));
                out.push(right.clamp(-1.0, 1.0));
                self.frac += self.ratio;
            }
            self.frac -= 1.0;
        }
    }
}

#[inline]
fn fold_to_stereo(frame: &[f32]) -> [f32; 2] {
    match frame.len() {
        0 => [0.0, 0.0],
        1 => [frame[0], frame[0]],
        2 => [frame[0], frame[1]],
        _ => {
            // Mix front L/R with center channel (if present) using -3 dB scaling.
            const INV_SQRT_2: f32 = std::f32::consts::FRAC_1_SQRT_2;
            let center = frame[2] * INV_SQRT_2;
            let l = (frame[0] + center) * INV_SQRT_2;
            let r = (frame[1] + center) * INV_SQRT_2;
            [l.clamp(-1.0, 1.0), r.clamp(-1.0, 1.0)]
        }
    }
}

#[inline]
fn hermite_interp(y0: f32, y1: f32, y2: f32, y3: f32, t: f32) -> f32 {
    let c0 = y1;
    let c1 = 0.5 * (y2 - y0);
    let c2 = y0 - 2.5 * y1 + 2.0 * y2 - 0.5 * y3;
    let c3 = 0.5 * (y3 - y0) + 1.5 * (y1 - y2);
    ((c3 * t + c2) * t + c1) * t + c0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_mono_to_interleaved_stereo_without_resampling() {
        let mut resampler = StereoResampler::new(48_000, 48_000);
        let mono = [0.25_f32, -0.5, 0.75, 0.0];
        let mut out = Vec::new();
        resampler.process_interleaved(&mono, 1, &mut out);

        assert_eq!(out, vec![0.25, 0.25, -0.5, -0.5, 0.75, 0.75, 0.0, 0.0]);
    }

    #[test]
    fn resamples_44100_to_48000_with_expected_frame_count_and_continuity() {
        let in_rate = 44_100u32;
        let out_rate = 48_000u32;
        let mut resampler = StereoResampler::new(in_rate, out_rate);

        // Generate 1 second of stereo 440 Hz sine wave split across multiple chunks.
        let total_in_frames = in_rate as usize;
        let mut input = Vec::with_capacity(total_in_frames * 2);
        for i in 0..total_in_frames {
            let phase = 2.0 * std::f32::consts::PI * 440.0 * (i as f32) / (in_rate as f32);
            let s = phase.sin() * 0.8;
            input.push(s);
            input.push(-s);
        }

        let mut output = Vec::new();
        for chunk in input.chunks(1024 * 2) {
            resampler.process_interleaved(chunk, 2, &mut output);
        }

        let out_frames = output.len() / 2;
        assert!(
            (out_frames as isize - out_rate as isize).abs() <= 2,
            "expected ~{out_rate} frames, got {out_frames}"
        );

        // Verify smooth continuity across chunk boundaries (no sudden spikes or clicks).
        let max_step = (2.0 * std::f32::consts::PI * 440.0 / (out_rate as f32)) * 0.8 * 1.5;
        for i in 1..out_frames {
            let diff_l = (output[i * 2] - output[(i - 1) * 2]).abs();
            let diff_r = (output[i * 2 + 1] - output[(i - 1) * 2 + 1]).abs();
            assert!(
                diff_l <= max_step && diff_r <= max_step,
                "discontinuity at frame {i}: diff_l={diff_l}, diff_r={diff_r}, max={max_step}"
            );
        }
    }
}
