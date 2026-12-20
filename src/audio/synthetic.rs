//! Deterministic synthetic audio source for tests, headless demos and AEC/mixing verification.

use std::f64::consts::PI;

use crate::audio::{AudioCapture, AudioCaptureConfig, AudioChunk};
use crate::error::{ErrorCode, Result, RsreError};
use crate::time::MediaTime;

pub struct SyntheticAudioSource {
    pub role: &'static str,
    pub frequency_hz: f64,
    sample_rate: u32,
    channels: u16,
    started: bool,
    samples_generated: u64,
    phase: f64,
}

impl SyntheticAudioSource {
    pub fn new(role: &'static str, frequency_hz: f64, sample_rate: u32, channels: u16) -> Self {
        Self {
            role,
            frequency_hz,
            sample_rate: sample_rate.max(8000),
            channels: channels.clamp(1, 2),
            started: false,
            samples_generated: 0,
            phase: 0.0,
        }
    }

    pub fn samples_generated(&self) -> u64 {
        self.samples_generated
    }
}

impl AudioCapture for SyntheticAudioSource {
    fn name(&self) -> &'static str {
        "synthetic-audio"
    }

    fn configure(&mut self, config: &AudioCaptureConfig) -> Result<()> {
        config.validate()?;
        self.sample_rate = config.sample_rate;
        self.channels = config.channels;
        Ok(())
    }

    fn start(&mut self) -> Result<()> {
        if self.started {
            return Err(RsreError::audio(
                ErrorCode::AlreadyStarted,
                "synthetic audio source already started",
            ));
        }
        self.started = true;
        self.samples_generated = 0;
        self.phase = 0.0;
        Ok(())
    }

    fn capture_chunk(&mut self, frames: usize) -> Result<Option<AudioChunk>> {
        if !self.started {
            return Ok(None);
        }
        if frames == 0 {
            return Ok(None);
        }
        let pts = MediaTime::from_nanos(
            (self.samples_generated as u128 * 1_000_000_000u128 / self.sample_rate as u128) as u64,
        );
        let mut samples = Vec::with_capacity(frames * self.channels as usize);
        let dphase = 2.0 * PI * self.frequency_hz / self.sample_rate as f64;
        for _ in 0..frames {
            self.phase += dphase;
            if self.phase > 2.0 * PI {
                self.phase -= 2.0 * PI;
            }
            let v = (self.phase.sin() * 12_000.0).round() as i16;
            for _ in 0..self.channels {
                samples.push(v);
            }
        }
        self.samples_generated = self.samples_generated.saturating_add(frames as u64);
        Ok(Some(AudioChunk {
            pts,
            sample_rate: self.sample_rate,
            channels: self.channels,
            samples,
        }))
    }

    fn stop(&mut self) -> Result<()> {
        self.started = false;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn synthetic_audio_pts_follow_sample_count() {
        let mut src = SyntheticAudioSource::new("system", 440.0, 48_000, 2);
        src.start().unwrap();
        let a = src.capture_chunk(480).unwrap().unwrap();
        let b = src.capture_chunk(480).unwrap().unwrap();
        assert_eq!(a.frames(), 480);
        assert_eq!(b.pts.as_nanos(), 10_000_000);
        assert!(a.samples.iter().any(|&s| s != 0));
        assert_eq!(a.samples.len(), 960);
    }
}
