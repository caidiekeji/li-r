//! RSRE (product codename Li-rp): a self-developed, zero-dependency screen recording engine.
//!
//! The crate exposes a stable, platform-neutral contract:
//! [`frame::NormalizedFrame`], [`capture::CaptureBackend`], [`encode::VideoEncoder`],
//! [`audio::AudioCapture`] and [`mux::Muxer`]. Platform APIs are confined to capture/audio
//! backends, and all encoding, container writing, routing and orchestration are implemented
//! in this crate.

pub mod annotate;
pub mod audio;
pub mod capture;
pub mod config;
pub mod convert;
pub mod encode;
pub mod engine;
pub mod error;
#[cfg(feature = "ffi")]
pub mod ffi;
pub mod frame;
pub mod image;
pub mod mux;
pub mod normalizer;
pub mod router;
pub mod screenshot;
pub mod telemetry;
pub mod time;
mod unicode_font;

pub use annotate::{render_annotations, Annotation, AnnotationEditor, Color};
pub use audio::{AudioCapture, AudioChunk, EncodedAudioPacket};
pub use config::{
    AudioCodec, AudioConfig, AudioMode, CaptureSource, ContainerFormat, CursorMode,
    EncoderPreference, EngineConfig, LogLevel, Mp4Mode, OverflowPolicy, SegmentConfig, VideoCodec,
    VideoProfile,
};
pub use encode::{EncodedPacket, VideoEncoder, VideoEncoderConfig};
pub use engine::{Engine, EngineState, ErrorSnapshot, RecordingSummary};
pub use error::{ErrorCode, ErrorKind, Result, RsreError};
pub use frame::{
    ColorMatrix, ColorMetadata, ColorPrimaries, FrameFormat, FramePayload, GpuFrameHandle,
    MasteringDisplay, NormalizedFrame, RawFrame, Rect, TransferFunction,
};
pub use image::{ImageFormat, RgbImage};
pub use mux::{MuxPacket, MuxSummary, Muxer, MuxerConfig};
pub use screenshot::{
    capture_screenshot, save_annotated_screenshot, save_screenshot, ScreenshotFrame,
    ScreenshotOptions, ScreenshotSummary,
};
pub use telemetry::{Event, EventBus, Metrics, MetricsSnapshot};
pub use time::{MediaClock, MediaDuration, MediaTime, SyntheticClock, SystemClock};

/// Crate version reported by the CLI, FFI and container metadata.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
