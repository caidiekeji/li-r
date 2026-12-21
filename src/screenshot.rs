//! Single-frame screenshot capture built on the same capture backends as recording.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::annotate::render_annotations_with_font;
use crate::annotate::Annotation;
use crate::capture::create_capture;
#[cfg(windows)]
use crate::config::CaptureSource;
use crate::config::{json_string, EngineConfig};
use crate::error::{ErrorCode, ErrorKind, Result, RsreError};
use crate::frame::FrameFormat;
use crate::image::{ImageFormat, RgbImage};
use crate::normalizer::{FrameNormalizer, NormalizeConfig};
use crate::time::{MediaDuration, MediaTime, SystemClock};

/// Screenshot policy shared by CLI and FFI callers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScreenshotOptions {
    pub timeout: MediaDuration,
    pub jpeg_quality: u8,
    /// Optional Unicode font path for annotation text (None = system CJK font discovery).
    pub font_path: Option<String>,
}

impl Default for ScreenshotOptions {
    fn default() -> Self {
        Self {
            timeout: MediaDuration::from_secs(5),
            jpeg_quality: 90,
            font_path: None,
        }
    }
}

/// Captured RGB image and its capture timestamp.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScreenshotFrame {
    pub image: RgbImage,
    pub pts: MediaTime,
}

/// Result metadata of a saved screenshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScreenshotSummary {
    pub path: PathBuf,
    pub width: u32,
    pub height: u32,
    pub format: ImageFormat,
    pub bytes_written: usize,
    pub pts_ms: u64,
    pub annotations: usize,
}

impl ScreenshotSummary {
    pub fn to_json(&self) -> String {
        format!(
            "{{\"path\":{},\"width\":{},\"height\":{},\"format\":{},\"bytes_written\":{},\"pts_ms\":{},\"annotations\":{}}}",
            json_string(&self.path.to_string_lossy()),
            self.width,
            self.height,
            json_string(self.format.name()),
            self.bytes_written,
            self.pts_ms,
            self.annotations
        )
    }
}

/// Capture one frame without starting the recording/encoder/muxer pipeline.
///
/// The backend is always stopped before returning; wait loops are bounded by `timeout`.
pub fn capture_screenshot(
    config: &EngineConfig,
    timeout: MediaDuration,
) -> Result<ScreenshotFrame> {
    let timeout_ns = timeout.as_nanos();
    if timeout_ns == 0 || timeout_ns > 60_000_000_000 {
        return Err(RsreError::config("screenshot timeout must be in 1ns..=60s"));
    }
    #[cfg(windows)]
    if let CaptureSource::Region { rect, .. } = config.capture {
        if rect.width % 2 != 0 || rect.height % 2 != 0 {
            return Err(RsreError::config(
                "Windows screenshots require an even-sized region (GDI capture crops to 4:2:0-safe dimensions)",
            ));
        }
    }
    let mut backend_cfg = EngineConfig {
        capture: config.capture,
        cursor: config.cursor,
        fps: config.fps,
        x11_display: config.x11_display.clone(),
        ..EngineConfig::default()
    };
    backend_cfg.output = PathBuf::from("rsre-screenshot-mode");
    backend_cfg.validate()?;

    let mut backend = create_capture(&backend_cfg)?;
    backend.start(Arc::new(SystemClock::new()))?;
    let deadline = Instant::now() + Duration::from_nanos(timeout_ns);
    let captured = capture_from_backend(backend.as_mut(), deadline);
    let stopped = backend.stop();
    match (captured, stopped) {
        (Ok(frame), Ok(())) => Ok(frame),
        (Ok(_), Err(e)) => Err(e),
        (Err(e), _) => Err(e),
    }
}

fn capture_from_backend(
    backend: &mut dyn crate::capture::CaptureBackend,
    deadline: Instant,
) -> Result<ScreenshotFrame> {
    let mut normalizer = FrameNormalizer::new(NormalizeConfig {
        output_format: FrameFormat::Bgra8,
        rotation_override: None,
        tone_map_hdr: true,
    });
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(RsreError::new(
                ErrorKind::Capture,
                ErrorCode::Timeout,
                "timed out waiting for the first screenshot frame",
            ));
        }
        let wait = remaining.min(Duration::from_millis(100));
        if let Some(raw) = backend.next_frame(wait)? {
            let frame = normalizer.normalize(raw)?;
            let pts = frame.pts;
            let (width, height, stride) = (frame.width, frame.height, frame.stride);
            let bytes = frame.cpu_bytes().ok_or_else(|| {
                RsreError::frame("capture backend returned a GPU frame without a CPU fallback")
            })?;
            let image = RgbImage::from_bgra(width, height, bytes, stride)?;
            return Ok(ScreenshotFrame { image, pts });
        }
    }
}

/// Capture one frame and save it as PNG, JPEG or BMP (format inferred from extension).
pub fn save_screenshot(
    config: &EngineConfig,
    output: &Path,
    options: &ScreenshotOptions,
) -> Result<ScreenshotSummary> {
    save_annotated_screenshot(config, output, options, &[])
}

/// Capture one frame, rasterize `annotations` in order, and save the result.
pub fn save_annotated_screenshot(
    config: &EngineConfig,
    output: &Path,
    options: &ScreenshotOptions,
    annotations: &[Annotation],
) -> Result<ScreenshotSummary> {
    if !(1..=100).contains(&options.jpeg_quality) {
        return Err(RsreError::config("JPEG quality must be in 1..=100"));
    }
    let expected_format = ImageFormat::from_path(output).ok_or_else(|| {
        RsreError::new(
            ErrorKind::Config,
            ErrorCode::InvalidConfig,
            format!(
                "cannot infer screenshot format from '{}' (expected .png, .jpg/.jpeg or .bmp)",
                output.display()
            ),
        )
    })?;
    for op in annotations {
        op.validate()?;
    }
    let shot = capture_screenshot(config, options.timeout)?;
    let image = if annotations.is_empty() {
        shot.image
    } else {
        render_annotations_with_font(&shot.image, annotations, options.font_path.as_deref())?
    };
    let width = image.width();
    let height = image.height();
    let (format, bytes_written) = image.save(output, options.jpeg_quality)?;
    debug_assert_eq!(expected_format, format);
    Ok(ScreenshotSummary {
        path: output.to_path_buf(),
        width,
        height,
        format,
        bytes_written,
        pts_ms: shot.pts.as_millis(),
        annotations: annotations.len(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{CaptureSource, CursorMode};

    #[test]
    fn default_options_are_bounded() {
        let options = ScreenshotOptions::default();
        assert_eq!(options.timeout, MediaDuration::from_secs(5));
        assert_eq!(options.jpeg_quality, 90);
    }

    #[test]
    fn zero_timeout_is_rejected() {
        let cfg = EngineConfig::default();
        let err = capture_screenshot(&cfg, MediaDuration::from_secs(0)).unwrap_err();
        assert_eq!(err.code(), ErrorCode::InvalidConfig);
    }

    #[test]
    fn invalid_output_extension_fails_before_capture() {
        let cfg = EngineConfig {
            capture: CaptureSource::Synthetic {
                width: 32,
                height: 32,
                animated: false,
            },
            cursor: CursorMode::Hidden,
            ..EngineConfig::default()
        };
        let dir = std::env::temp_dir().join(format!("rsre_shot_ext_{}", std::process::id()));
        let err = save_screenshot(&cfg, &dir.join("shot.gif"), &ScreenshotOptions::default())
            .unwrap_err();
        assert_eq!(err.code(), ErrorCode::InvalidConfig);
    }
}
