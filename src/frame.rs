//! The frame contract shared by every capture backend, encoder and test double.

use crate::error::{Result, RsreError};
use crate::time::MediaTime;

/// Rectangle in pixels. `x`/`y` may be negative for multi-monitor coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

impl Rect {
    pub const fn new(x: i32, y: i32, width: u32, height: u32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    pub const fn is_empty(&self) -> bool {
        self.width == 0 || self.height == 0
    }

    pub fn right(&self) -> i64 {
        self.x as i64 + self.width as i64
    }

    pub fn bottom(&self) -> i64 {
        self.y as i64 + self.height as i64
    }

    /// Intersection with another rectangle; an empty rectangle is returned if disjoint.
    pub fn intersect(&self, other: &Rect) -> Rect {
        if self.is_empty() || other.is_empty() {
            return Rect::default();
        }
        let x0 = self.x.max(other.x);
        let y0 = self.y.max(other.y);
        let x1 = self.right().min(other.right());
        let y1 = self.bottom().min(other.bottom());
        if x1 <= x0 as i64 || y1 <= y0 as i64 {
            Rect::default()
        } else {
            Rect::new(x0, y0, (x1 - x0 as i64) as u32, (y1 - y0 as i64) as u32)
        }
    }

    /// Clip to a `width × height` surface at origin (0, 0).
    pub fn clamp_to(&self, width: u32, height: u32) -> Rect {
        self.intersect(&Rect::new(0, 0, width, height))
    }

    /// Smallest rectangle containing both inputs.
    pub fn union(&self, other: &Rect) -> Rect {
        if self.is_empty() {
            return *other;
        }
        if other.is_empty() {
            return *self;
        }
        let x0 = self.x.min(other.x);
        let y0 = self.y.min(other.y);
        let x1 = self.right().max(other.right());
        let y1 = self.bottom().max(other.bottom());
        Rect::new(x0, y0, (x1 - x0 as i64) as u32, (y1 - y0 as i64) as u32)
    }

    pub fn area(&self) -> u64 {
        self.width as u64 * self.height as u64
    }

    /// Validate user-supplied region dimensions (coordinates may be negative).
    pub fn validate(&self) -> Result<()> {
        if self.width == 0 || self.height == 0 || self.width > 16_384 || self.height > 16_384 {
            return Err(RsreError::config(
                "region must be non-empty and at most 16384x16384",
            ));
        }
        Ok(())
    }
}

/// Pixel layout carried by a frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FrameFormat {
    /// Packed 8-bit B,G,R,A. Stride is in bytes and may be negative for bottom-up buffers.
    Bgra8,
    /// 8-bit 4:2:0 semi-planar: Y plane followed by interleaved UV with the same stride.
    Nv12,
    /// 10-bit 4:2:0 semi-planar stored as little-endian 16-bit words, value in bits 15..6.
    /// Stride is in bytes and must be positive.
    P010,
}

impl FrameFormat {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Bgra8 => "bgra8",
            Self::Nv12 => "nv12",
            Self::P010 => "p010",
        }
    }

    pub const fn supports_negative_stride(self) -> bool {
        matches!(self, Self::Bgra8)
    }

    /// Bytes needed for one frame with `width`, `height`, and signed `stride`.
    pub fn byte_len(self, width: u32, height: u32, stride: i32) -> Option<usize> {
        if width == 0 || height == 0 || width > 16_384 || height > 16_384 {
            return None;
        }
        let abs_stride = stride.unsigned_abs() as usize;
        let w = width as usize;
        let h = height as usize;
        match self {
            Self::Bgra8 => {
                if abs_stride < w.checked_mul(4)? {
                    return None;
                }
                abs_stride.checked_mul(h)
            }
            Self::Nv12 => {
                if stride <= 0 || height % 2 != 0 || abs_stride < w {
                    return None;
                }
                abs_stride
                    .checked_mul(h)?
                    .checked_add(abs_stride.checked_mul(h / 2)?)
            }
            Self::P010 => {
                if stride <= 0 || height % 2 != 0 || abs_stride < w.checked_mul(2)? {
                    return None;
                }
                abs_stride
                    .checked_mul(h)?
                    .checked_add(abs_stride.checked_mul(h / 2)?)
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ColorPrimaries {
    #[default]
    Bt709,
    Bt2020,
    DisplayP3,
    Unspecified,
}

impl ColorPrimaries {
    pub const fn h264_code(self) -> u8 {
        match self {
            Self::Bt709 => 1,
            Self::Bt2020 => 9,
            Self::DisplayP3 => 12,
            Self::Unspecified => 2,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum TransferFunction {
    #[default]
    Bt709,
    Smpte2084,
    Hlg,
    Linear,
    Unspecified,
}

impl TransferFunction {
    pub const fn h264_code(self) -> u8 {
        match self {
            Self::Bt709 => 1,
            Self::Smpte2084 => 16,
            Self::Hlg => 18,
            Self::Linear => 8,
            Self::Unspecified => 2,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ColorMatrix {
    #[default]
    Bt709,
    Bt2020Ncl,
    Unspecified,
}

impl ColorMatrix {
    pub const fn h264_code(self) -> u8 {
        match self {
            Self::Bt709 => 1,
            Self::Bt2020Ncl => 9,
            Self::Unspecified => 2,
        }
    }
}

/// Mastering display metadata in 0.0001 nit units per SMPTE ST 2086 (simplified).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct MasteringDisplay {
    pub max_luminance: u32,
    pub min_luminance: u32,
}

/// Colour signalling passed unchanged through normalizer, encoder and muxer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ColorMetadata {
    pub primaries: ColorPrimaries,
    pub transfer: TransferFunction,
    pub matrix: ColorMatrix,
    /// `true` for full-range YUV, `false` for limited (16..235 / 16..240) range.
    pub full_range: bool,
    /// Content light level (MaxCLL / MaxFALL), in nits.
    pub max_cll: Option<u16>,
    pub max_fall: Option<u16>,
    pub mastering_display: Option<MasteringDisplay>,
}

impl ColorMetadata {
    pub const fn sdr_bt709() -> Self {
        Self {
            primaries: ColorPrimaries::Bt709,
            transfer: TransferFunction::Bt709,
            matrix: ColorMatrix::Bt709,
            full_range: false,
            max_cll: None,
            max_fall: None,
            mastering_display: None,
        }
    }

    pub const fn hdr10() -> Self {
        Self {
            primaries: ColorPrimaries::Bt2020,
            transfer: TransferFunction::Smpte2084,
            matrix: ColorMatrix::Bt2020Ncl,
            full_range: false,
            max_cll: Some(1000),
            max_fall: Some(400),
            mastering_display: None,
        }
    }

    pub const fn hlg() -> Self {
        Self {
            primaries: ColorPrimaries::Bt2020,
            transfer: TransferFunction::Hlg,
            matrix: ColorMatrix::Bt2020Ncl,
            full_range: false,
            max_cll: Some(1000),
            max_fall: Some(400),
            mastering_display: None,
        }
    }

    pub const fn is_hdr(&self) -> bool {
        matches!(
            self.transfer,
            TransferFunction::Smpte2084 | TransferFunction::Hlg
        )
    }
}

impl Default for ColorMetadata {
    fn default() -> Self {
        Self::sdr_bt709()
    }
}

/// Opaque GPU texture ownership token. Dropping it invokes the backend release callback.
pub struct GpuFrameHandle {
    id: u64,
    backend: &'static str,
    release: Option<Box<dyn FnOnce(u64) + Send>>,
}

impl GpuFrameHandle {
    pub fn new(id: u64, backend: &'static str, release: impl FnOnce(u64) + Send + 'static) -> Self {
        Self {
            id,
            backend,
            release: Some(Box::new(release)),
        }
    }

    pub const fn id(&self) -> u64 {
        self.id
    }

    pub const fn backend(&self) -> &'static str {
        self.backend
    }
}

impl std::fmt::Debug for GpuFrameHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GpuFrameHandle")
            .field("id", &self.id)
            .field("backend", &self.backend)
            .finish()
    }
}

impl Drop for GpuFrameHandle {
    fn drop(&mut self) {
        if let Some(release) = self.release.take() {
            release(self.id);
        }
    }
}

/// Frame payload: owned CPU bytes or an owned GPU texture handle.
pub enum FramePayload {
    Cpu(Vec<u8>),
    Gpu(GpuFrameHandle),
}

impl std::fmt::Debug for FramePayload {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Cpu(bytes) => f.debug_tuple("Cpu").field(&bytes.len()).finish(),
            Self::Gpu(handle) => f.debug_tuple("Gpu").field(handle).finish(),
        }
    }
}

/// Output of a capture backend before normalization. May carry rotation/DPI metadata.
#[derive(Debug)]
pub struct RawFrame {
    pub pts: MediaTime,
    pub width: u32,
    pub height: u32,
    pub stride: i32,
    pub format: FrameFormat,
    pub rotation_degrees: u16,
    pub pixel_density: f32,
    pub dirty_rects: Vec<Rect>,
    pub color_metadata: ColorMetadata,
    pub payload: FramePayload,
}

impl RawFrame {
    pub fn cpu(
        pts: MediaTime,
        width: u32,
        height: u32,
        stride: i32,
        format: FrameFormat,
        data: Vec<u8>,
    ) -> Self {
        Self {
            pts,
            width,
            height,
            stride,
            format,
            rotation_degrees: 0,
            pixel_density: 1.0,
            dirty_rects: Vec::new(),
            color_metadata: ColorMetadata::default(),
            payload: FramePayload::Cpu(data),
        }
    }

    pub fn validate(&self) -> Result<()> {
        validate_frame_fields(
            self.width,
            self.height,
            self.stride,
            self.format,
            &self.payload,
            self.rotation_degrees,
            &self.dirty_rects,
        )
    }
}

/// Frozen frame contract. It deliberately contains no platform-specific types.
pub struct NormalizedFrame {
    /// Monotonic nanoseconds since the start of recording (paused time excluded).
    pub pts: MediaTime,
    /// Monotonically increasing sequence allocated only by the normalizer.
    pub seq: u64,
    pub width: u32,
    pub height: u32,
    /// Row stride in bytes; negative only for `Bgra8` bottom-up buffers.
    pub stride: i32,
    pub format: FrameFormat,
    pub dirty_rects: Vec<Rect>,
    pub color_metadata: ColorMetadata,
    pub payload: FramePayload,
}

impl std::fmt::Debug for NormalizedFrame {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NormalizedFrame")
            .field("pts", &self.pts)
            .field("seq", &self.seq)
            .field("width", &self.width)
            .field("height", &self.height)
            .field("stride", &self.stride)
            .field("format", &self.format)
            .field("dirty_rects", &self.dirty_rects)
            .field("color_metadata", &self.color_metadata)
            .field("payload", &self.payload)
            .finish()
    }
}

impl NormalizedFrame {
    pub fn validate(&self) -> Result<()> {
        validate_frame_fields(
            self.width,
            self.height,
            self.stride,
            self.format,
            &self.payload,
            self.rotation_degrees_hint(),
            &self.dirty_rects,
        )
    }

    const fn rotation_degrees_hint(&self) -> u16 {
        0
    }

    pub fn cpu_bytes(&self) -> Option<&[u8]> {
        match &self.payload {
            FramePayload::Cpu(bytes) => Some(bytes),
            FramePayload::Gpu(_) => None,
        }
    }

    pub fn into_cpu(self) -> Result<Vec<u8>> {
        match self.payload {
            FramePayload::Cpu(bytes) => Ok(bytes),
            FramePayload::Gpu(handle) => Err(RsreError::encode(
                crate::error::ErrorCode::EncoderUnsupported,
                format!(
                    "encoder requires CPU frame but received GPU texture {}",
                    handle.id()
                ),
            )),
        }
    }
}

fn validate_frame_fields(
    width: u32,
    height: u32,
    stride: i32,
    format: FrameFormat,
    payload: &FramePayload,
    rotation_degrees: u16,
    dirty_rects: &[Rect],
) -> Result<()> {
    if width == 0 || height == 0 || width > 16_384 || height > 16_384 {
        return Err(RsreError::frame(format!(
            "invalid frame dimensions {width}x{height}; expected 1..=16384"
        )));
    }
    if stride == 0 {
        return Err(RsreError::frame("stride must be non-zero"));
    }
    if stride < 0 && !format.supports_negative_stride() {
        return Err(RsreError::frame(format!(
            "{} does not support negative stride",
            format.name()
        )));
    }
    if matches!(format, FrameFormat::Nv12 | FrameFormat::P010)
        && (width % 2 != 0 || height % 2 != 0)
    {
        return Err(RsreError::frame(format!(
            "{} requires even width and height, got {width}x{height}",
            format.name()
        )));
    }
    if rotation_degrees % 90 != 0 || rotation_degrees >= 360 {
        return Err(RsreError::frame(format!(
            "rotation must be 0, 90, 180 or 270, got {rotation_degrees}"
        )));
    }
    let needed = format.byte_len(width, height, stride).ok_or_else(|| {
        RsreError::frame(format!(
            "stride {} is too small or invalid for {} {width}x{height}",
            stride,
            format.name()
        ))
    })?;
    if let FramePayload::Cpu(bytes) = payload {
        if bytes.len() < needed {
            return Err(RsreError::frame(format!(
                "{} payload has {} bytes, needs at least {needed}",
                format.name(),
                bytes.len()
            )));
        }
    }
    for rect in dirty_rects {
        let clipped = rect.clamp_to(width, height);
        if !rect.is_empty() && clipped != *rect {
            return Err(RsreError::frame(format!(
                "dirty rect ({},{} {}x{}) exceeds frame {width}x{height}",
                rect.x, rect.y, rect.width, rect.height
            )));
        }
    }
    Ok(())
}

/// Merge a list of dirty rectangles into their bounding box. Empty input yields `None`.
pub fn merge_dirty_rects(rects: &[Rect]) -> Option<Rect> {
    let mut result: Option<Rect> = None;
    for rect in rects.iter().filter(|r| !r.is_empty()) {
        result = Some(match result {
            Some(acc) => acc.union(rect),
            None => *rect,
        });
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rect_intersection_and_clamping() {
        let a = Rect::new(-10, 5, 30, 20);
        let b = Rect::new(0, 0, 100, 15);
        assert_eq!(a.intersect(&b), Rect::new(0, 5, 20, 10));
        assert_eq!(a.clamp_to(50, 50), Rect::new(0, 5, 20, 20));
        assert!(Rect::new(10, 10, 0, 5).is_empty());
    }

    #[test]
    fn dirty_rects_union_is_bounding_box() {
        let rects = [Rect::new(0, 0, 4, 4), Rect::new(10, 20, 5, 5)];
        assert_eq!(merge_dirty_rects(&rects), Some(Rect::new(0, 0, 15, 25)));
        assert_eq!(merge_dirty_rects(&[]), None);
    }

    #[test]
    fn bgra_supports_negative_stride_but_yuv_does_not() {
        let len = FrameFormat::Bgra8.byte_len(4, 2, -20).unwrap();
        assert_eq!(len, 40);
        assert!(FrameFormat::Nv12.byte_len(4, 2, -4).is_none());
        assert_eq!(FrameFormat::Nv12.byte_len(4, 2, 4), Some(12));
        assert_eq!(FrameFormat::P010.byte_len(4, 2, 8), Some(24));
    }

    #[test]
    fn frame_validation_rejects_bad_payload() {
        let frame = NormalizedFrame {
            pts: MediaTime::ZERO,
            seq: 1,
            width: 4,
            height: 4,
            stride: 4,
            format: FrameFormat::Nv12,
            dirty_rects: vec![],
            color_metadata: ColorMetadata::default(),
            payload: FramePayload::Cpu(vec![0; 10]),
        };
        let err = frame.validate().unwrap_err();
        assert_eq!(err.code().number(), 6000);
    }
}
