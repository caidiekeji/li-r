//! Engine configuration with validated, dependency-free defaults.

use std::path::PathBuf;

use crate::error::{ErrorCode, Result, RsreError};
use crate::frame::{FrameFormat, Rect};
use crate::time::MediaDuration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureSource {
    PrimaryDisplay,
    Display {
        id: u32,
    },
    Window {
        id: u64,
    },
    Region {
        display: Option<u32>,
        rect: Rect,
    },
    Synthetic {
        width: u32,
        height: u32,
        animated: bool,
    },
}

impl Default for CaptureSource {
    fn default() -> Self {
        Self::PrimaryDisplay
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CursorMode {
    Visible,
    Hidden,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContainerFormat {
    Mp4,
    Mkv,
    Webm,
}

impl ContainerFormat {
    pub fn extension(self) -> &'static str {
        match self {
            Self::Mp4 => "mp4",
            Self::Mkv => "mkv",
            Self::Webm => "webm",
        }
    }

    pub fn from_extension(ext: &str) -> Option<Self> {
        match ext.to_ascii_lowercase().as_str() {
            "mp4" | "m4v" | "mov" => Some(Self::Mp4),
            "mkv" => Some(Self::Mkv),
            "webm" => Some(Self::Webm),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoCodec {
    H264,
    Hevc,
    Av1,
}

impl VideoCodec {
    pub fn name(self) -> &'static str {
        match self {
            Self::H264 => "h264",
            Self::Hevc => "hevc",
            Self::Av1 => "av1",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoProfile {
    Baseline,
    Main,
    High,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EncoderPreference {
    Auto,
    Software,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverflowPolicy {
    DropOldest,
    CoalesceDirty,
    Backpressure,
}

impl OverflowPolicy {
    pub fn name(self) -> &'static str {
        match self {
            Self::DropOldest => "drop-oldest",
            Self::CoalesceDirty => "coalesce-dirty",
            Self::Backpressure => "backpressure",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mp4Mode {
    Fragmented,
    Faststart,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioMode {
    Disabled,
    System,
    Microphone,
    SystemAndMicrophone,
    /// Deterministic two-tone sources (440 Hz "system" + 660 Hz "mic") for tests and demos.
    Synthetic,
}

impl AudioMode {
    pub fn system_enabled(self) -> bool {
        matches!(
            self,
            Self::System | Self::SystemAndMicrophone | Self::Synthetic
        )
    }

    pub fn microphone_enabled(self) -> bool {
        matches!(
            self,
            Self::Microphone | Self::SystemAndMicrophone | Self::Synthetic
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioCodec {
    PcmS16Le,
    Aac,
    Opus,
}

impl AudioCodec {
    pub fn name(self) -> &'static str {
        match self {
            Self::PcmS16Le => "pcm_s16le",
            Self::Aac => "aac",
            Self::Opus => "opus",
        }
    }
}

#[derive(Debug, Clone)]
pub struct AudioConfig {
    pub mode: AudioMode,
    pub codec: AudioCodec,
    pub sample_rate: u32,
    pub channels: u16,
    pub system_gain: f32,
    pub microphone_gain: f32,
    pub aec: bool,
    /// Write system audio and microphone as independent tracks instead of mixing them.
    pub separate_tracks: bool,
    pub system_device: Option<String>,
    pub microphone_device: Option<String>,
}

impl Default for AudioConfig {
    fn default() -> Self {
        Self {
            mode: AudioMode::Disabled,
            codec: AudioCodec::PcmS16Le,
            sample_rate: 48_000,
            channels: 2,
            system_gain: 1.0,
            microphone_gain: 1.0,
            aec: false,
            separate_tracks: false,
            system_device: None,
            microphone_device: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SegmentConfig {
    pub enabled: bool,
    pub max_duration: Option<MediaDuration>,
    pub max_bytes: Option<u64>,
}

impl Default for SegmentConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            max_duration: None,
            max_bytes: None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct EngineConfig {
    pub output: PathBuf,
    pub container: ContainerFormat,
    pub capture: CaptureSource,
    /// 1..=120 frames per second.
    pub fps: u32,
    pub cursor: CursorMode,
    /// Force normalizer output format. `None` selects the encoder's preferred format.
    pub normalize_format: Option<FrameFormat>,
    pub video_codec: VideoCodec,
    pub profile: VideoProfile,
    pub encoder: EncoderPreference,
    /// Target bitrate in bits per second (2–20 Mbps within the PRD range).
    pub bitrate_bps: u32,
    pub keyframe_interval: MediaDuration,
    pub queue_capacity: usize,
    pub overflow_policy: OverflowPolicy,
    pub max_frame_age: MediaDuration,
    pub mp4_mode: Mp4Mode,
    /// Periodic fMP4 fragment / flush interval. Smaller values lose less on crash.
    pub fragment_duration: MediaDuration,
    /// Maximum PTS hold-back when interleaving audio and video packets in a muxer.
    pub max_interleave_delay: MediaDuration,
    pub segment: SegmentConfig,
    pub audio: AudioConfig,
    pub title: Option<String>,
    /// Tone-map HDR10/HLG inputs to SDR when SDR encoding is selected.
    pub tone_map_hdr: bool,
    /// `DISPLAY` override for X11, e.g. `:99` or `:99.0`.
    pub x11_display: Option<String>,
    pub log_level: LogLevel,
    /// Enables paths/window titles in logs and diagnostics. Off by default (SEC-003).
    pub log_sensitive: bool,
    pub log_file: Option<PathBuf>,
    /// Directory used to collect a diagnostics bundle automatically on stop.
    pub diagnostics_dir: Option<PathBuf>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum LogLevel {
    Error = 1,
    Warn = 2,
    Info = 3,
    Debug = 4,
    Trace = 5,
}

impl Default for LogLevel {
    fn default() -> Self {
        Self::Info
    }
}

impl EngineConfig {
    pub fn with_output(mut self, path: impl Into<PathBuf>) -> Self {
        self.output = path.into();
        self
    }

    /// Validate value ranges. Capability mismatches are reported separately by the engine so
    /// that callers can query capabilities before starting.
    pub fn validate(&self) -> Result<()> {
        if self.output.as_os_str().is_empty() {
            return Err(RsreError::config("output path must not be empty"));
        }
        if self.output.is_dir() {
            return Err(RsreError::config("output path points to a directory"));
        }
        if !(1..=120).contains(&self.fps) {
            return Err(RsreError::config(format!(
                "fps {} out of range 1..=120",
                self.fps
            )));
        }
        if !(100_000..=100_000_000).contains(&self.bitrate_bps) {
            return Err(RsreError::config(format!(
                "bitrate {} bps out of range 100000..=100000000",
                self.bitrate_bps
            )));
        }
        if !(1..=64).contains(&self.queue_capacity) {
            return Err(RsreError::config("queue_capacity must be in 1..=64"));
        }
        if self.max_frame_age.as_nanos() == 0 || self.max_frame_age.as_nanos() > 10_000_000_000 {
            return Err(RsreError::config(
                "max_frame_age must be in 1ns..=10s; zero would discard every frame",
            ));
        }
        if self.keyframe_interval.as_nanos() == 0
            || self.keyframe_interval.as_nanos() > 60_000_000_000
        {
            return Err(RsreError::config("keyframe_interval must be in 1ns..=60s"));
        }
        if self.fragment_duration.as_nanos() < 20_000_000
            || self.fragment_duration.as_nanos() > 10_000_000_000
        {
            return Err(RsreError::config("fragment_duration must be in 20ms..=10s"));
        }
        if self.max_interleave_delay.as_nanos() > 2_000_000_000 {
            return Err(RsreError::config("max_interleave_delay must be in 0..=2s"));
        }
        match self.capture {
            CaptureSource::Region { rect, .. } => rect.validate()?,
            CaptureSource::Synthetic { width, height, .. } => {
                if width == 0 || height == 0 || width > 16_384 || height > 16_384 {
                    return Err(RsreError::config(
                        "synthetic capture dimensions must be in 1..=16384",
                    ));
                }
                if width % 2 != 0 || height % 2 != 0 {
                    return Err(RsreError::config(
                        "synthetic capture dimensions must be even for 4:2:0 video",
                    ));
                }
            }
            CaptureSource::Window { id } if id == 0 => {
                return Err(RsreError::config("window id must be non-zero"));
            }
            _ => {}
        }
        if self.segment.enabled {
            let duration_ok = self
                .segment
                .max_duration
                .map(|d| d.as_nanos() >= 100_000_000)
                .unwrap_or(false);
            let bytes_ok = self.segment.max_bytes.map(|b| b > 0).unwrap_or(false);
            if !duration_ok && !bytes_ok {
                return Err(RsreError::config(
                    "segmentation requires max_duration >= 100ms or max_bytes > 0",
                ));
            }
        }
        if self.audio.mode != AudioMode::Disabled {
            if !(8_000..=192_000).contains(&self.audio.sample_rate) {
                return Err(RsreError::config(
                    "audio.sample_rate must be in 8000..=192000",
                ));
            }
            if !(1..=2).contains(&self.audio.channels) {
                return Err(RsreError::config("audio.channels must be 1 or 2"));
            }
            if !(0.0..=4.0).contains(&self.audio.system_gain)
                || !(0.0..=4.0).contains(&self.audio.microphone_gain)
            {
                return Err(RsreError::config("audio gain must be in 0.0..=4.0"));
            }
        }
        Ok(())
    }

    /// Return a clear error for feature combinations that this build cannot honour.
    pub fn compatibility_error(&self) -> Option<RsreError> {
        match self.video_codec {
            VideoCodec::H264 => {}
            VideoCodec::Hevc => {
                return Some(RsreError::encode(
                    ErrorCode::EncoderUnsupported,
                    "HEVC encoding is not implemented in this self-developed build; use H.264",
                ));
            }
            VideoCodec::Av1 => {
                return Some(RsreError::encode(
                    ErrorCode::EncoderUnsupported,
                    "AV1 encoding is not implemented in this self-developed build; use H.264",
                ));
            }
        }
        if self.profile != VideoProfile::Baseline {
            return Some(RsreError::encode(
                ErrorCode::EncoderUnsupported,
                "this H.264 encoder implements Baseline profile only",
            ));
        }
        if self.normalize_format == Some(FrameFormat::P010) {
            return Some(RsreError::encode(
                ErrorCode::EncoderUnsupported,
                "10-bit P010 encoding is not implemented; P010 inputs can be tone-mapped to SDR NV12",
            ));
        }
        if self.container == ContainerFormat::Webm {
            return Some(RsreError::mux(
                ErrorCode::MuxUnsupported,
                "WebM requires VP8/VP9/AV1 + Opus/Vorbis, which are not implemented; choose MP4 or MKV",
            ));
        }
        if self.audio.mode != AudioMode::Disabled {
            if self.audio.codec != AudioCodec::PcmS16Le {
                return Some(RsreError::audio(
                    ErrorCode::AudioFormat,
                    format!(
                        "audio codec {} is not implemented; PCM S16LE is available",
                        self.audio.codec.name()
                    ),
                ));
            }
            if self.container != ContainerFormat::Mkv {
                return Some(RsreError::mux(
                    ErrorCode::MuxUnsupported,
                    "audio tracks are currently supported only in MKV; choose MKV when audio is enabled",
                ));
            }
        }
        None
    }

    /// Sanitised JSON used by diagnostics bundles. Paths and titles are redacted by default.
    pub fn to_diagnostic_json(&self) -> String {
        let output = if self.log_sensitive {
            json_string(&self.output.to_string_lossy())
        } else {
            "\"<redacted>\"".to_owned()
        };
        let title = if self.log_sensitive {
            self.title
                .as_deref()
                .map(json_string)
                .unwrap_or_else(|| "null".to_owned())
        } else if self.title.is_some() {
            "\"<redacted>\"".to_owned()
        } else {
            "null".to_owned()
        };
        let capture = match self.capture {
            CaptureSource::PrimaryDisplay => "\"primary-display\"".to_owned(),
            CaptureSource::Display { id } => format!("{{\"type\":\"display\",\"id\":{id}}}"),
            CaptureSource::Window { id } => format!(
                "{{\"type\":\"window\",\"id\":{}}}",
                if self.log_sensitive { id.to_string() } else { "\"<redacted>\"".to_owned() }
            ),
            CaptureSource::Region { display, rect } => format!(
                "{{\"type\":\"region\",\"display\":{},\"rect\":[{},{},{},{}]}}",
                display.map(|d| d.to_string()).unwrap_or_else(|| "null".to_owned()),
                rect.x,
                rect.y,
                rect.width,
                rect.height
            ),
            CaptureSource::Synthetic { width, height, animated } => format!(
                "{{\"type\":\"synthetic\",\"width\":{width},\"height\":{height},\"animated\":{animated}}}"
            ),
        };
        format!(
            concat!(
                "{{",
                "\"output\":{},\"container\":\"{}\",\"capture\":{},",
                "\"fps\":{},\"cursor\":\"{}\",\"video_codec\":\"{}\",\"profile\":\"{}\",",
                "\"encoder\":\"{}\",\"bitrate_bps\":{},\"keyframe_interval_ms\":{},",
                "\"queue_capacity\":{},\"overflow_policy\":\"{}\",\"max_frame_age_ms\":{},",
                "\"mp4_mode\":\"{}\",\"fragment_duration_ms\":{},\"max_interleave_delay_ms\":{},",
                "\"segment\":{{\"enabled\":{},\"max_duration_ms\":{},\"max_bytes\":{}}},",
                "\"audio\":{{\"mode\":\"{}\",\"codec\":\"{}\",\"sample_rate\":{},\"channels\":{},\"aec\":{},\"separate_tracks\":{}}},",
                "\"title\":{},\"tone_map_hdr\":{},\"log_level\":\"{:?}\",\"log_sensitive\":{}",
                "}}"
            ),
            output,
            self.container.extension(),
            capture,
            self.fps,
            if self.cursor == CursorMode::Visible { "visible" } else { "hidden" },
            self.video_codec.name(),
            match self.profile { VideoProfile::Baseline => "baseline", VideoProfile::Main => "main", VideoProfile::High => "high" },
            if self.encoder == EncoderPreference::Auto { "auto" } else { "software" },
            self.bitrate_bps,
            self.keyframe_interval.as_millis(),
            self.queue_capacity,
            self.overflow_policy.name(),
            self.max_frame_age.as_millis(),
            if self.mp4_mode == Mp4Mode::Fragmented { "fragmented" } else { "faststart" },
            self.fragment_duration.as_millis(),
            self.max_interleave_delay.as_millis(),
            self.segment.enabled,
            self.segment.max_duration.map(|d| d.as_millis().to_string()).unwrap_or_else(|| "null".to_owned()),
            self.segment.max_bytes.map(|b| b.to_string()).unwrap_or_else(|| "null".to_owned()),
            match self.audio.mode { AudioMode::Disabled => "disabled", AudioMode::System => "system", AudioMode::Microphone => "microphone", AudioMode::SystemAndMicrophone => "system+microphone", AudioMode::Synthetic => "synthetic" },
            self.audio.codec.name(),
            self.audio.sample_rate,
            self.audio.channels,
            self.audio.aec,
            self.audio.separate_tracks,
            title,
            self.tone_map_hdr,
            self.log_level,
            self.log_sensitive
        )
    }
}

impl Default for EngineConfig {
    fn default() -> Self {
        Self {
            output: PathBuf::from("recording.mp4"),
            container: ContainerFormat::Mp4,
            capture: CaptureSource::PrimaryDisplay,
            fps: 60,
            cursor: CursorMode::Visible,
            normalize_format: None,
            video_codec: VideoCodec::H264,
            profile: VideoProfile::Baseline,
            encoder: EncoderPreference::Auto,
            bitrate_bps: 8_000_000,
            keyframe_interval: MediaDuration::from_secs(2),
            queue_capacity: 3,
            overflow_policy: OverflowPolicy::DropOldest,
            max_frame_age: MediaDuration::from_millis(100),
            mp4_mode: Mp4Mode::Fragmented,
            fragment_duration: MediaDuration::from_millis(500),
            max_interleave_delay: MediaDuration::from_millis(200),
            segment: SegmentConfig::default(),
            audio: AudioConfig::default(),
            title: None,
            tone_map_hdr: true,
            x11_display: None,
            log_level: LogLevel::Info,
            log_sensitive: false,
            log_file: None,
            diagnostics_dir: None,
        }
    }
}

/// Escape a string as a JSON literal (no third-party serialiser required).
pub fn json_string(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 2);
    out.push('"');
    for ch in input.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_is_valid_and_compatible() {
        let cfg = EngineConfig::default();
        cfg.validate().unwrap();
        assert!(cfg.compatibility_error().is_none());
        assert!(cfg
            .to_diagnostic_json()
            .contains("\"output\":\"<redacted>\""));
    }

    #[test]
    fn invalid_ranges_are_rejected() {
        let mut cfg = EngineConfig::default();
        cfg.fps = 0;
        assert!(cfg.validate().is_err());
        cfg.fps = 60;
        cfg.queue_capacity = 100;
        assert!(cfg.validate().is_err());
        cfg.queue_capacity = 3;
        cfg.capture = CaptureSource::Region {
            display: None,
            rect: Rect::new(0, 0, 0, 10),
        };
        assert!(cfg.validate().is_err());
    }

    #[test]
    fn incompatible_audio_container_is_explicit() {
        let mut cfg = EngineConfig::default();
        cfg.audio.mode = AudioMode::Synthetic;
        let err = cfg.compatibility_error().unwrap();
        assert_eq!(err.code(), ErrorCode::MuxUnsupported);
        cfg.container = ContainerFormat::Mkv;
        assert!(cfg.compatibility_error().is_none());
    }

    #[test]
    fn json_escapes_control_characters() {
        assert_eq!(json_string("a\"b\n"), "\"a\\\"b\\n\"");
    }
}
