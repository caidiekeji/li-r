//! Layer 3b: audio capture contract, PCM packets, resampling, mixing and AEC.

use std::sync::Arc;

use crate::config::{AudioConfig, AudioMode};
use crate::error::{ErrorCode, Result, RsreError};
use crate::time::{MediaDuration, MediaTime};

#[cfg(target_os = "linux")]
pub mod alsa;
pub mod pcm;
pub mod synthetic;
#[cfg(target_os = "windows")]
pub mod wasapi;

#[cfg(target_os = "linux")]
pub use alsa::AlsaCapture;
pub use pcm::{mix_pcm, ChannelConverter, EchoCanceller, Resampler};
pub use synthetic::SyntheticAudioSource;
#[cfg(target_os = "windows")]
pub use wasapi::{WasapiCapture, WasapiRole};

/// Interleaved signed 16-bit PCM samples produced by an audio source.
#[derive(Debug, Clone)]
pub struct AudioChunk {
    pub pts: MediaTime,
    pub sample_rate: u32,
    pub channels: u16,
    pub samples: Vec<i16>,
}

impl AudioChunk {
    pub fn frames(&self) -> usize {
        if self.channels == 0 {
            0
        } else {
            self.samples.len() / self.channels as usize
        }
    }

    pub fn duration(&self) -> MediaDuration {
        if self.sample_rate == 0 {
            return MediaDuration::ZERO;
        }
        MediaDuration::from_nanos(
            (self.frames() as u128 * 1_000_000_000u128 / self.sample_rate as u128) as u64,
        )
    }
}

/// Encoded packet emitted by the audio path. PCM S16LE is the only codec in this build.
#[derive(Debug, Clone)]
pub struct EncodedAudioPacket {
    pub track_id: u32,
    pub pts: MediaTime,
    pub duration: MediaDuration,
    pub sample_rate: u32,
    pub channels: u16,
    pub frames: u64,
    /// PCM S16LE little-endian interleaved bytes.
    pub data: Vec<u8>,
}

/// Audio source configuration. `device` is only interpreted by platform backends.
#[derive(Debug, Clone)]
pub struct AudioCaptureConfig {
    pub sample_rate: u32,
    pub channels: u16,
    pub device: Option<String>,
}

impl AudioCaptureConfig {
    pub fn validate(&self) -> Result<()> {
        if !(8_000..=192_000).contains(&self.sample_rate) {
            return Err(RsreError::config(
                "audio sample_rate must be in 8000..=192000",
            ));
        }
        if !(1..=2).contains(&self.channels) {
            return Err(RsreError::config("audio channels must be 1 or 2"));
        }
        Ok(())
    }
}

/// Platform-neutral audio capture contract. Implementations may be real devices or injected
/// deterministic sources for tests.
pub trait AudioCapture: Send {
    fn name(&self) -> &'static str;
    fn configure(&mut self, config: &AudioCaptureConfig) -> Result<()>;
    fn start(&mut self) -> Result<()>;
    /// Return up to `frames` frames of interleaved PCM. `Ok(None)` means no data is ready yet.
    fn capture_chunk(&mut self, frames: usize) -> Result<Option<AudioChunk>>;
    fn stop(&mut self) -> Result<()>;
}

/// Build a source for a logical audio role ("system" or "microphone") from the engine config.
pub fn create_audio_source(
    config: &AudioConfig,
    role: &'static str,
) -> Result<Box<dyn AudioCapture>> {
    match config.mode {
        AudioMode::Disabled => Err(RsreError::audio(
            ErrorCode::AudioUnavailable,
            "audio is disabled",
        )),
        AudioMode::Synthetic => {
            let freq = if role == "microphone" { 660.0 } else { 440.0 };
            Ok(Box::new(SyntheticAudioSource::new(
                role,
                freq,
                config.sample_rate,
                config.channels,
            )))
        }
        AudioMode::Microphone => {
            #[cfg(target_os = "linux")]
            {
                let mut source = AlsaCapture::new();
                source.configure(&AudioCaptureConfig {
                    sample_rate: config.sample_rate,
                    channels: config.channels,
                    device: config.microphone_device.clone(),
                })?;
                Ok(Box::new(source))
            }
            #[cfg(target_os = "windows")]
            {
                let mut source = WasapiCapture::new(WasapiRole::Microphone);
                source.configure(&AudioCaptureConfig {
                    sample_rate: config.sample_rate,
                    channels: config.channels,
                    device: config.microphone_device.clone(),
                })?;
                Ok(Box::new(source))
            }
            #[cfg(not(any(target_os = "linux", target_os = "windows")))]
            {
                Err(RsreError::audio(
                    ErrorCode::AudioUnavailable,
                    "microphone capture is only implemented with ALSA on Linux and WASAPI on Windows in this build; use Synthetic audio on this platform",
                ))
            }
        }
        AudioMode::System => {
            #[cfg(target_os = "windows")]
            {
                let mut source = WasapiCapture::new(WasapiRole::System);
                source.configure(&AudioCaptureConfig {
                    sample_rate: config.sample_rate,
                    channels: config.channels,
                    device: config.system_device.clone(),
                })?;
                Ok(Box::new(source))
            }
            #[cfg(not(target_os = "windows"))]
            {
                Err(RsreError::audio(
                    ErrorCode::AudioUnavailable,
                    "system-audio capture is only implemented on Windows via WASAPI loopback in this build; Linux requires a PulseAudio/PipeWire monitor source backend, which is not implemented",
                ))
            }
        }
        AudioMode::SystemAndMicrophone => {
            #[cfg(target_os = "windows")]
            {
                let is_mic = role == "microphone";
                let mut source = WasapiCapture::new(if is_mic {
                    WasapiRole::Microphone
                } else {
                    WasapiRole::System
                });
                source.configure(&AudioCaptureConfig {
                    sample_rate: config.sample_rate,
                    channels: config.channels,
                    device: if is_mic {
                        config.microphone_device.clone()
                    } else {
                        config.system_device.clone()
                    },
                })?;
                Ok(Box::new(source))
            }
            #[cfg(not(target_os = "windows"))]
            {
                Err(RsreError::audio(
                    ErrorCode::AudioUnavailable,
                    "SystemAndMicrophone needs system-audio loopback, which is only implemented on Windows via WASAPI in this build; use Synthetic for mixed/AEC testing or Microphone alone",
                ))
            }
        }
    }
}

/// Pack a PCM chunk as S16LE bytes into an audio packet.
pub fn encode_pcm_packet(track_id: u32, chunk: &AudioChunk) -> EncodedAudioPacket {
    let mut data = Vec::with_capacity(chunk.samples.len() * 2);
    for sample in &chunk.samples {
        data.extend_from_slice(&sample.to_le_bytes());
    }
    EncodedAudioPacket {
        track_id,
        pts: chunk.pts,
        duration: chunk.duration(),
        sample_rate: chunk.sample_rate,
        channels: chunk.channels,
        frames: chunk.frames() as u64,
        data,
    }
}

/// Shared helper used by engine threads to convert a source chunk to the target format.
pub fn conform_chunk(
    chunk: &AudioChunk,
    target_rate: u32,
    target_channels: u16,
    resampler_cache: &mut Option<(u32, u32, u16, Resampler)>,
) -> Result<AudioChunk> {
    let mut samples = chunk.samples.clone();
    let mut rate = chunk.sample_rate;
    let mut channels = chunk.channels;
    if channels != target_channels {
        samples = ChannelConverter::convert(&samples, channels, target_channels);
        channels = target_channels;
    }
    if rate != target_rate {
        let need_new = match resampler_cache {
            Some((ir, out_r, ch, _)) => *ir != rate || *out_r != target_rate || *ch != channels,
            None => true,
        };
        if need_new {
            *resampler_cache = Some((
                rate,
                target_rate,
                channels,
                Resampler::new(rate, target_rate, channels),
            ));
        }
        let resampler = &mut resampler_cache.as_mut().expect("resampler initialized").3;
        samples = resampler.process(&samples);
        rate = target_rate;
    } else if resampler_cache.is_some() {
        // Rate returned to the target: the old history is no longer meaningful.
        *resampler_cache = None;
    }
    Ok(AudioChunk {
        pts: chunk.pts,
        sample_rate: rate,
        channels,
        samples,
    })
}

/// Compute the PTS of an audio chunk from sample counting: `base + samples / rate`.
pub fn sample_clock_pts(base: MediaTime, samples_before: u64, sample_rate: u32) -> MediaTime {
    let ns = (samples_before as u128 * 1_000_000_000u128) / sample_rate.max(1) as u128;
    MediaTime::from_nanos(base.as_nanos().saturating_add(ns as u64))
}

/// Convenience helper for engine metrics: total interleaved samples as i16 count.
pub fn sample_count(chunk: &AudioChunk) -> usize {
    chunk.samples.len()
}

/// Exposed for integration tests that need to build a synthetic stereo buffer.
pub fn stereo_buffer(frames: usize, left: f32, right: f32) -> Vec<i16> {
    let mut out = Vec::with_capacity(frames * 2);
    let l = (left.clamp(-1.0, 1.0) * 32767.0) as i16;
    let r = (right.clamp(-1.0, 1.0) * 32767.0) as i16;
    for _ in 0..frames {
        out.push(l);
        out.push(r);
    }
    out
}

/// Used by callers that hold an `Arc<dyn AudioCapture>` factory in tests.
pub type AudioSourceFactory =
    Arc<dyn Fn(&AudioConfig, &'static str) -> Result<Box<dyn AudioCapture>> + Send + Sync>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pcm_packet_is_little_endian_and_timed() {
        let chunk = AudioChunk {
            pts: MediaTime::from_millis(10),
            sample_rate: 48_000,
            channels: 2,
            samples: vec![1, -2, 300, -400],
        };
        assert_eq!(chunk.frames(), 2);
        let pkt = encode_pcm_packet(2, &chunk);
        assert_eq!(pkt.frames, 2);
        assert_eq!(pkt.track_id, 2);
        assert_eq!(&pkt.data[0..2], &1i16.to_le_bytes());
        assert_eq!(&pkt.data[2..4], &(-2i16).to_le_bytes());
        assert_eq!(pkt.duration.as_nanos(), 41_666);
    }

    #[test]
    fn sample_counting_clock_advances_exactly() {
        let base = MediaTime::from_millis(100);
        assert_eq!(
            sample_clock_pts(base, 48_000, 48_000),
            MediaTime::from_millis(1_100)
        );
        assert_eq!(
            sample_clock_pts(base, 24_000, 48_000),
            MediaTime::from_millis(600)
        );
    }
}
