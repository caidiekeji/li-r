//! Dependency-free PCM processing: channel conversion, linear resampling and NLMS AEC.

use crate::error::{ErrorCode, Result, RsreError};

/// Convert interleaved i16 PCM between mono and stereo.
pub struct ChannelConverter;

impl ChannelConverter {
    pub fn convert(input: &[i16], from: u16, to: u16) -> Vec<i16> {
        if from == to || from == 0 || to == 0 {
            return input.to_vec();
        }
        match (from, to) {
            (1, 2) => input.iter().flat_map(|&s| [s, s]).collect(),
            (2, 1) => input
                .chunks_exact(2)
                .map(|p| ((p[0] as i32 + p[1] as i32) / 2) as i16)
                .collect(),
            _ => input.to_vec(),
        }
    }
}

/// Streaming linear-interpolation resampler with one frame of history for continuity.
pub struct Resampler {
    in_rate: u32,
    out_rate: u32,
    channels: u16,
    /// Next output position measured from the previous input frame (index 0).
    t: f64,
    prev: Vec<f32>,
    initialized: bool,
}

impl Resampler {
    pub fn new(in_rate: u32, out_rate: u32, channels: u16) -> Self {
        Self {
            in_rate: in_rate.max(1),
            out_rate: out_rate.max(1),
            channels: channels.max(1),
            t: 1.0,
            prev: vec![0.0; channels.max(1) as usize],
            initialized: false,
        }
    }

    pub fn process(&mut self, input: &[i16]) -> Vec<i16> {
        let ch = self.channels as usize;
        let frames = input.len() / ch;
        if frames == 0 {
            return Vec::new();
        }
        let step = self.in_rate as f64 / self.out_rate as f64;
        // y[0] is the previous frame; y[1..=frames] are the current frames.
        let mut y = Vec::with_capacity((frames + 1) * ch);
        y.extend_from_slice(&self.prev);
        for frame in input.chunks_exact(ch) {
            for &s in frame {
                y.push(s as f32);
            }
        }
        let mut out = Vec::with_capacity(
            ((frames as f64 * self.out_rate as f64 / self.in_rate as f64).ceil() as usize + 2) * ch,
        );
        if !self.initialized {
            // Start at the first real input frame so the first output is not a zero padding frame.
            self.t = 1.0;
            self.initialized = true;
        }
        let max_pos = frames as f64;
        let mut t = self.t;
        while t < max_pos {
            let i0 = t.floor() as usize;
            let frac = (t - i0 as f64) as f32;
            let i1 = (i0 + 1).min(frames);
            for c in 0..ch {
                let a = y[i0 * ch + c];
                let b = y[i1 * ch + c];
                let v = a + (b - a) * frac;
                out.push(v.round().clamp(i16::MIN as f32, i16::MAX as f32) as i16);
            }
            t += step;
        }
        self.t = (t - frames as f64).max(0.0);
        for c in 0..ch {
            self.prev[c] = y[frames * ch + c];
        }
        out
    }
}

/// Mix `other` into `base` in place with independent gains and hard clipping.
pub fn mix_pcm(base: &mut [i16], other: &[i16], base_gain: f32, other_gain: f32) {
    for (i, slot) in base.iter_mut().enumerate() {
        let a = *slot as f32 * base_gain;
        let b = other.get(i).copied().unwrap_or(0) as f32 * other_gain;
        *slot = (a + b).round().clamp(i16::MIN as f32, i16::MAX as f32) as i16;
    }
}

/// Short adaptive echo canceller using normalized least-mean-squares (NLMS).
///
/// The filter models the acoustic path from the system-audio reference to the microphone and
/// subtracts its prediction. Only one adaptive filter is used on the mono mid signal and the
/// prediction is removed from all channels; this is a deliberately small, deterministic
/// implementation rather than a double-talk-aware production AEC.
pub struct EchoCanceller {
    taps: usize,
    weights: Vec<f32>,
    ref_ring: Vec<f32>,
    pos: usize,
    energy: f32,
    step_size: f32,
}

impl EchoCanceller {
    pub fn new(taps: usize) -> Self {
        let taps = taps.max(8);
        Self {
            taps,
            weights: vec![0.0; taps],
            ref_ring: vec![0.0; taps],
            pos: 0,
            energy: 1e-6,
            step_size: 0.25,
        }
    }

    pub fn taps(&self) -> usize {
        self.taps
    }

    fn mid(frame: &[i16], channels: usize) -> f32 {
        if channels == 0 {
            return 0.0;
        }
        let mut sum = 0.0f32;
        for &sample in frame.iter().take(channels) {
            sum += sample as f32;
        }
        sum / channels as f32
    }

    /// Process interleaved microphone samples using the aligned reference signal.
    pub fn process(&mut self, mic: &[i16], reference: &[i16], channels: u16, out: &mut Vec<i16>) {
        let ch = channels.max(1) as usize;
        let frames = mic.len() / ch;
        out.reserve(mic.len());
        for n in 0..frames {
            let mic_frame = &mic[n * ch..(n + 1) * ch];
            let ref_frame = &reference[(n * ch).min(reference.len())..];
            let r_now = Self::mid(ref_frame, ch);
            let mic_mid = Self::mid(mic_frame, ch);

            // Insert reference sample into ring buffer.
            let old = self.ref_ring[self.pos];
            self.ref_ring[self.pos] = r_now;
            self.pos = (self.pos + 1) % self.taps;
            self.energy = (self.energy + r_now * r_now - old * old).max(1e-6);

            // Dot product: weights[0] applies to newest sample.
            let mut pred = 0.0f32;
            let mut idx = self.pos;
            for w in &self.weights {
                // step backwards from newest: pos is write cursor, newest is pos-1.
                idx = if idx == 0 { self.taps - 1 } else { idx - 1 };
                pred += *w * self.ref_ring[idx];
            }
            let err = mic_mid - pred;
            let norm = self.energy + 1e-3;
            let scale = self.step_size * err / norm;
            let mut idx = self.pos;
            for w in self.weights.iter_mut() {
                idx = if idx == 0 { self.taps - 1 } else { idx - 1 };
                *w += scale * self.ref_ring[idx];
                // Keep weights bounded so dead references cannot blow up.
                *w = w.clamp(-4.0, 4.0);
            }
            for &sample in mic_frame.iter().take(ch) {
                let s = sample as f32 - pred;
                out.push(s.round().clamp(i16::MIN as f32, i16::MAX as f32) as i16);
            }
        }
    }
}

/// Validate audio frame alignment for tests and engine guard code.
pub fn validate_interleaved(samples: &[i16], channels: u16) -> Result<()> {
    if channels == 0 || samples.len() % channels as usize != 0 {
        return Err(RsreError::audio(
            ErrorCode::AudioFormat,
            "interleaved PCM length is not a multiple of the channel count",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(freq: f64, rate: u32, frames: usize, channels: u16) -> Vec<i16> {
        let mut out = Vec::with_capacity(frames * channels as usize);
        for n in 0..frames {
            let v = (2.0 * std::f64::consts::PI * freq * n as f64 / rate as f64).sin();
            let s = (v * 12000.0) as i16;
            for _ in 0..channels {
                out.push(s);
            }
        }
        out
    }

    #[test]
    fn channel_conversion_preserves_length() {
        let mono = vec![100i16, -100, 200];
        let stereo = ChannelConverter::convert(&mono, 1, 2);
        assert_eq!(stereo, vec![100, 100, -100, -100, 200, 200]);
        let back = ChannelConverter::convert(&stereo, 2, 1);
        assert_eq!(back, mono);
    }

    #[test]
    fn resampler_preserves_rate_and_frequency() {
        let in_rate = 44_100u32;
        let out_rate = 48_000u32;
        let frames = in_rate as usize; // 1 second
        let input = sine(1000.0, in_rate, frames, 2);
        let mut rs = Resampler::new(in_rate, out_rate, 2);
        let mut out = rs.process(&input);
        // Feed a short silent tail so the final history frame is emitted.
        let tail_frames = in_rate as usize / 10;
        out.extend(rs.process(&vec![0i16; 2 * tail_frames]));
        let out_frames = out.len() / 2;
        let expected = ((frames + tail_frames) as f64 * out_rate as f64 / in_rate as f64) as usize;
        assert!(
            (out_frames as i64 - expected as i64).abs() < 200,
            "out_frames={out_frames} expected={expected}"
        );
        // Check the first full 0.5s is dominated by 1kHz energy, not silence or aliasing.
        let check = &out[2 * 1000..2 * 20_000];
        let rms =
            (check.iter().map(|&s| (s as f64).powi(2)).sum::<f64>() / check.len() as f64).sqrt();
        assert!(rms > 5000.0, "rms={rms}");
    }

    #[test]
    fn mixer_clips_and_applies_gains() {
        let mut base = vec![25_000i16, -25_000, 0, 100];
        let other = vec![25_000i16, -25_000, 0, 100];
        mix_pcm(&mut base, &other, 1.0, 0.5);
        assert_eq!(base[0], i16::MAX);
        assert_eq!(base[1], i16::MIN);
        assert_eq!(base[2], 0);
        assert_eq!(base[3], 150);
    }

    #[test]
    fn aec_reduces_delayed_echo_energy() {
        let rate = 48_000u32;
        let frames = rate as usize; // 1 second
        let reference = sine(440.0, rate, frames, 1);
        let delay = 24usize;
        let echo_gain = 0.5f32;
        let mut mic = vec![0i16; frames];
        for n in delay..frames {
            mic[n] = ((reference[n - delay] as f32) * echo_gain) as i16;
        }
        let mut aec = EchoCanceller::new(128);
        let mut out = Vec::new();
        aec.process(&mic, &reference, 1, &mut out);
        let input_energy: f64 = mic[rate as usize / 2..]
            .iter()
            .map(|&s| (s as f64).powi(2))
            .sum();
        let output_energy: f64 = out[rate as usize / 2..]
            .iter()
            .map(|&s| (s as f64).powi(2))
            .sum();
        let reduction_db = 10.0 * (input_energy / output_energy.max(1.0)).log10();
        assert!(
            reduction_db > 10.0,
            "echo reduction only {reduction_db:.2} dB"
        );
    }
}
