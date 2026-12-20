//! Layer 0: capture backends behind a platform-neutral contract.

use std::sync::Arc;
use std::time::Duration;

use crate::config::{CaptureSource, EngineConfig};
use crate::error::Result;
#[cfg(not(target_os = "windows"))]
use crate::error::{ErrorCode, RsreError};
#[cfg(all(feature = "x11", target_os = "linux"))]
use crate::frame::Rect;
use crate::frame::{FrameFormat, RawFrame};
use crate::time::MediaClock;

pub mod synthetic;
#[cfg(target_os = "windows")]
pub mod windows;
#[cfg(all(feature = "x11", target_os = "linux"))]
pub mod x11;

pub use synthetic::{SyntheticBackend, SyntheticFault};

/// A monitor exposed by the capture backend. Coordinates are in the root desktop space.
#[derive(Debug, Clone, PartialEq)]
pub struct DisplayInfo {
    pub id: u32,
    pub name: String,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub primary: bool,
    pub scale_factor: f32,
    pub rotation: u16,
}

/// A capturable top-level window. Titles are populated only by explicit enumeration APIs.
#[derive(Debug, Clone, PartialEq)]
pub struct WindowInfo {
    pub id: u64,
    pub title: String,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub mapped: bool,
}

/// Runtime-discoverable backend capabilities (CAP-008).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaptureCapabilities {
    pub backend: String,
    pub gpu_payload: bool,
    pub dirty_rects: bool,
    pub max_fps: u32,
    pub native_formats: Vec<FrameFormat>,
    pub hdr10: bool,
    pub hlg: bool,
    pub cursor_compositing: bool,
    pub window_capture: bool,
    pub region_capture: bool,
    pub multi_monitor: bool,
    pub max_width: u32,
    pub max_height: u32,
    pub platform: &'static str,
}

impl CaptureCapabilities {
    pub fn basic(backend: &str, platform: &'static str) -> Self {
        Self {
            backend: backend.to_owned(),
            gpu_payload: false,
            dirty_rects: false,
            max_fps: 120,
            native_formats: vec![FrameFormat::Bgra8],
            hdr10: false,
            hlg: false,
            cursor_compositing: false,
            window_capture: false,
            region_capture: false,
            multi_monitor: false,
            max_width: 16_384,
            max_height: 16_384,
            platform,
        }
    }
}

/// Capture layer contract. Layer 0 is the only layer allowed to know platform APIs.
pub trait CaptureBackend: Send {
    fn name(&self) -> &'static str;
    fn capabilities(&self) -> CaptureCapabilities;
    fn start(&mut self, clock: Arc<dyn MediaClock>) -> Result<()>;
    /// Wait up to `wait` for the next frame. Returns `Ok(None)` if none became ready.
    fn next_frame(&mut self, wait: Duration) -> Result<Option<RawFrame>>;
    fn stop(&mut self) -> Result<()>;
    /// Runtime frame-rate adaptation used by the overload degradation path.
    fn set_target_fps(&mut self, fps: u32) -> Result<()>;
}

/// Create the appropriate capture backend for the current platform and config.
pub fn create_capture(config: &EngineConfig) -> Result<Box<dyn CaptureBackend>> {
    match config.capture {
        CaptureSource::Synthetic {
            width,
            height,
            animated,
        } => Ok(Box::new(SyntheticBackend::new(
            width, height, config.fps, animated,
        ))),
        other => platform_create(other, config),
    }
}

#[cfg(target_os = "linux")]
fn platform_create(
    source: CaptureSource,
    config: &EngineConfig,
) -> Result<Box<dyn CaptureBackend>> {
    #[cfg(feature = "x11")]
    {
        let display = config
            .x11_display
            .clone()
            .or_else(|| std::env::var("DISPLAY").ok());
        if let Some(display) = display {
            if !display.trim().is_empty() {
                let backend = x11::X11Backend::open(&display, source, config.cursor, config.fps)?;
                return Ok(Box::new(backend));
            }
        }
        if std::env::var("WAYLAND_DISPLAY").is_ok() {
            return Err(RsreError::capture(
                ErrorCode::BackendUnsupported,
                "Wayland session detected, but the xdg-desktop-portal + PipeWire capture protocol is not implemented in this build; run under XWayland with DISPLAY set",
            ));
        }
        Err(RsreError::capture(
            ErrorCode::CaptureUnavailable,
            "no DISPLAY is available; start an X11 session or use CaptureSource::Synthetic",
        ))
    }
    #[cfg(not(feature = "x11"))]
    {
        let _ = (source, config);
        Err(RsreError::capture(
            ErrorCode::BackendUnsupported,
            "X11 capture is not compiled into this build (enable the `x11` feature); use CaptureSource::Synthetic",
        ))
    }
}

#[cfg(target_os = "windows")]
fn platform_create(
    source: CaptureSource,
    config: &EngineConfig,
) -> Result<Box<dyn CaptureBackend>> {
    Ok(Box::new(windows::WindowsBackend::open(
        source,
        config.cursor,
        config.fps,
    )?))
}

#[cfg(not(any(target_os = "linux", target_os = "windows")))]
fn platform_create(
    _source: CaptureSource,
    _config: &EngineConfig,
) -> Result<Box<dyn CaptureBackend>> {
    Err(RsreError::capture(
        ErrorCode::BackendUnsupported,
        "native screen capture backend is not implemented for this target OS in this build",
    ))
}

/// Enumerate displays. On Linux this speaks the XRandR protocol directly over X11.
pub fn list_displays(display_override: Option<&str>) -> Result<Vec<DisplayInfo>> {
    #[cfg(all(feature = "x11", target_os = "linux"))]
    {
        let display = display_override
            .map(ToOwned::to_owned)
            .or_else(|| std::env::var("DISPLAY").ok())
            .ok_or_else(|| {
                RsreError::capture(ErrorCode::CaptureUnavailable, "DISPLAY is not set")
            })?;
        x11::list_displays(&display)
    }
    #[cfg(target_os = "windows")]
    {
        let _ = display_override;
        windows::list_displays()
    }
    #[cfg(not(any(all(feature = "x11", target_os = "linux"), target_os = "windows")))]
    {
        let _ = display_override;
        Err(RsreError::capture(
            ErrorCode::BackendUnsupported,
            "display enumeration is unavailable: requires Linux X11 support (`x11` feature) or Windows",
        ))
    }
}

/// Enumerate top-level windows with their titles. Call only from explicit user-facing listing.
pub fn list_windows(display_override: Option<&str>) -> Result<Vec<WindowInfo>> {
    #[cfg(all(feature = "x11", target_os = "linux"))]
    {
        let display = display_override
            .map(ToOwned::to_owned)
            .or_else(|| std::env::var("DISPLAY").ok())
            .ok_or_else(|| {
                RsreError::capture(ErrorCode::CaptureUnavailable, "DISPLAY is not set")
            })?;
        x11::list_windows(&display)
    }
    #[cfg(target_os = "windows")]
    {
        let _ = display_override;
        windows::list_windows()
    }
    #[cfg(not(any(all(feature = "x11", target_os = "linux"), target_os = "windows")))]
    {
        let _ = display_override;
        Err(RsreError::capture(
            ErrorCode::BackendUnsupported,
            "window enumeration is unavailable: requires Linux X11 support (`x11` feature) or Windows",
        ))
    }
}

/// Compute software dirty rectangles on a grid for backends without native damage events.
/// Returns an empty vector when the frame is identical to its predecessor.
#[cfg(all(feature = "x11", target_os = "linux"))]
pub(crate) fn software_dirty_rects(
    width: u32,
    height: u32,
    stride: usize,
    prev: Option<&[u8]>,
    current: &[u8],
    grid: u32,
) -> Vec<Rect> {
    let Some(prev) = prev else {
        return vec![Rect::new(0, 0, width, height)];
    };
    if prev.len() != current.len() || prev.len() < stride * height as usize {
        return vec![Rect::new(0, 0, width, height)];
    }
    let grid = grid.max(16);
    let mut tiles: Vec<(u32, u32)> = Vec::new();
    let mut y = 0;
    while y < height {
        let th = grid.min(height - y);
        let mut x = 0;
        while x < width {
            let tw = grid.min(width - x);
            let mut changed = false;
            for row in y..y + th {
                let start = row as usize * stride + x as usize * 4;
                let end = start + tw as usize * 4;
                if prev[start..end] != current[start..end] {
                    changed = true;
                    break;
                }
            }
            if changed {
                tiles.push((x, y));
            }
            x += tw;
        }
        y += th;
    }
    if tiles.is_empty() {
        return Vec::new();
    }
    // Merge horizontally adjacent tiles in each row and then identical adjacent runs vertically.
    let mut rects: Vec<Rect> = Vec::new();
    let mut row_runs: Vec<Rect> = Vec::new();
    let mut i = 0;
    while i < tiles.len() {
        let (x, y) = tiles[i];
        let mut w = grid.min(width - x);
        let mut j = i + 1;
        while j < tiles.len() && tiles[j].1 == y && tiles[j].0 == x + w {
            w += grid.min(width - tiles[j].0);
            j += 1;
        }
        row_runs.push(Rect::new(x as i32, y as i32, w, grid.min(height - y)));
        i = j;
    }
    let mut k = 0;
    while k < row_runs.len() {
        let mut r = row_runs[k];
        let mut m = k + 1;
        while m < row_runs.len()
            && row_runs[m].x == r.x
            && row_runs[m].width == r.width
            && row_runs[m].y == r.y + r.height as i32
        {
            r.height += row_runs[m].height;
            m += 1;
        }
        rects.push(r);
        k = m;
    }
    rects
}

#[cfg(all(test, feature = "x11", target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn software_dirty_rects_finds_only_changed_region() {
        let w = 64u32;
        let h = 64u32;
        let mut a = vec![0u8; (w * h * 4) as usize];
        let mut b = a.clone();
        assert_eq!(
            software_dirty_rects(w, h, w as usize * 4, Some(&a), &a, 16),
            vec![]
        );
        for y in 20..30 {
            for x in 40..50 {
                let p = ((y * w + x) * 4) as usize;
                b[p] = 255;
            }
        }
        let rects = software_dirty_rects(w, h, w as usize * 4, Some(&a), &b, 16);
        assert_eq!(rects, vec![Rect::new(32, 16, 32, 16)]);
        a[0] = 1;
        assert_eq!(
            software_dirty_rects(w, h, w as usize * 4, Some(&a), &b, 16)[0],
            Rect::new(0, 0, 16, 16)
        );
    }
}
#[cfg(all(
    test,
    not(any(all(feature = "x11", target_os = "linux"), target_os = "windows"))
))]
mod disabled_tests {
    use super::*;

    #[test]
    fn disabled_x11_enumerators_return_explicit_error() {
        let err = list_displays(None).err().unwrap();
        assert_eq!(err.code(), ErrorCode::BackendUnsupported);
        let err = list_windows(None).err().unwrap();
        assert_eq!(err.code(), ErrorCode::BackendUnsupported);
    }
}
