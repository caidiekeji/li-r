//! Layer 1: format unification, rotation, sequence allocation and dirty-rect metadata.

use crate::convert::{bgra_to_nv12, nv12_to_bgra, p010_to_nv12, rotate_bgra, rotate_rect};
use crate::error::{ErrorCode, Result, RsreError};
use crate::frame::{ColorMetadata, FrameFormat, FramePayload, NormalizedFrame, RawFrame, Rect};

#[derive(Debug, Clone)]
pub struct NormalizeConfig {
    /// Format expected by the encoder, typically NV12 for the self-developed H.264 encoder.
    pub output_format: FrameFormat,
    /// Rotation override in degrees clockwise; `None` uses the capture frame's rotation.
    pub rotation_override: Option<u16>,
    /// Tone-map HDR10/HLG input to SDR when converting to 8-bit NV12/BGRA8.
    pub tone_map_hdr: bool,
}

impl Default for NormalizeConfig {
    fn default() -> Self {
        Self {
            output_format: FrameFormat::Nv12,
            rotation_override: None,
            tone_map_hdr: true,
        }
    }
}

/// Owns the monotonically increasing `seq` counter and the previous geometry.
pub struct FrameNormalizer {
    config: NormalizeConfig,
    next_seq: u64,
    last_dimensions: Option<(u32, u32)>,
}

impl FrameNormalizer {
    pub fn new(config: NormalizeConfig) -> Self {
        Self {
            config,
            next_seq: 0,
            last_dimensions: None,
        }
    }

    pub fn next_seq(&self) -> u64 {
        self.next_seq
    }

    pub fn config(&self) -> &NormalizeConfig {
        &self.config
    }

    pub fn set_output_format(&mut self, format: FrameFormat) {
        self.config.output_format = format;
        self.last_dimensions = None;
    }

    pub fn normalize(&mut self, raw: RawFrame) -> Result<NormalizedFrame> {
        raw.validate()?;
        let rotation = self
            .config
            .rotation_override
            .unwrap_or(raw.rotation_degrees)
            % 360;
        let target_format = self.config.output_format;
        let src_format = raw.format;
        let src_w = raw.width;
        let src_h = raw.height;
        let mut dirty: Vec<Rect> = raw.dirty_rects.clone();

        if matches!(raw.payload, FramePayload::Gpu(_)) {
            if src_format != target_format || rotation != 0 {
                return Err(RsreError::encode(
                    ErrorCode::EncoderUnsupported,
                    "GPU frame requires format/rotation conversion; backend must supply a CPU fallback frame",
                ));
            }
            let seq = self.take_seq();
            return Ok(NormalizedFrame {
                pts: raw.pts,
                seq,
                width: src_w,
                height: src_h,
                stride: raw.stride,
                format: src_format,
                dirty_rects: dirty,
                color_metadata: raw.color_metadata,
                payload: raw.payload,
            });
        }

        let mut data = match raw.payload {
            FramePayload::Cpu(bytes) => bytes,
            FramePayload::Gpu(_) => unreachable!("GPU handled above"),
        };
        let mut w = src_w;
        let mut h = src_h;
        let mut format = src_format;
        let mut stride = raw.stride;
        let mut color = raw.color_metadata;
        let mut tone_mapped = false;

        // Step 1: bring the image to top-down, tightly packed BGRA8 if rotation is needed.
        if rotation != 0 {
            if format != FrameFormat::Bgra8 {
                if format == FrameFormat::Nv12 {
                    data = nv12_to_bgra(&data, w, h)?;
                } else {
                    let nv12 = p010_to_nv12(&data, w, h, stride, &color, self.config.tone_map_hdr)?;
                    data = nv12_to_bgra(&nv12, w, h)?;
                    tone_mapped = self.config.tone_map_hdr && color.is_hdr();
                }
                format = FrameFormat::Bgra8;
                if color.is_hdr() {
                    color = ColorMetadata::sdr_bt709();
                }
            } else if stride != (w * 4) as i32 {
                data = repack_bgra(&data, w, h, stride)?;
            }
            data = rotate_bgra(&data, w, h, rotation)?;
            if rotation == 90 || rotation == 270 {
                std::mem::swap(&mut w, &mut h);
            }
            stride = (w * 4) as i32;
            dirty = dirty
                .into_iter()
                .filter(|r| !r.is_empty())
                .map(|r| rotate_rect(r, src_w, src_h, rotation))
                .filter(|r| !r.is_empty())
                .collect();
        }

        // Step 2: convert from the current layout to the encoder-requested layout.
        match (format, target_format) {
            (FrameFormat::Bgra8, FrameFormat::Nv12) => {
                data = bgra_to_nv12(&data, w, h, stride)?;
                format = FrameFormat::Nv12;
                stride = w as i32;
                color = ColorMetadata::sdr_bt709();
            }
            (FrameFormat::Bgra8, FrameFormat::Bgra8) => {
                if stride != (w * 4) as i32 {
                    data = repack_bgra(&data, w, h, stride)?;
                } else {
                    data.truncate(w as usize * h as usize * 4);
                }
                stride = (w * 4) as i32;
            }
            (FrameFormat::Nv12, FrameFormat::Nv12) => {
                if stride != w as i32 {
                    data = repack_nv12(&data, w, h, stride)?;
                } else {
                    data.truncate(nv12_len(w, h));
                }
                stride = w as i32;
            }
            (FrameFormat::Nv12, FrameFormat::Bgra8) => {
                data = nv12_to_bgra(&data, w, h)?;
                format = FrameFormat::Bgra8;
                stride = (w * 4) as i32;
                color = ColorMetadata::sdr_bt709();
            }
            (FrameFormat::P010, FrameFormat::Nv12) => {
                data = p010_to_nv12(&data, w, h, stride, &color, self.config.tone_map_hdr)?;
                format = FrameFormat::Nv12;
                stride = w as i32;
                if color.is_hdr() {
                    if self.config.tone_map_hdr {
                        tone_mapped = true;
                    } else {
                        return Err(RsreError::encode(
                            ErrorCode::EncoderUnsupported,
                            "HDR metadata cannot be represented in 8-bit NV12; enable tone mapping",
                        ));
                    }
                }
                if tone_mapped {
                    color = ColorMetadata::sdr_bt709();
                }
            }
            (FrameFormat::P010, FrameFormat::P010) => {
                let needed = FrameFormat::P010
                    .byte_len(w, h, stride)
                    .ok_or_else(|| RsreError::frame("invalid P010 geometry"))?;
                data.truncate(needed);
            }
            (FrameFormat::P010, FrameFormat::Bgra8) => {
                let nv12 = p010_to_nv12(&data, w, h, stride, &color, self.config.tone_map_hdr)?;
                data = nv12_to_bgra(&nv12, w, h)?;
                format = FrameFormat::Bgra8;
                stride = (w * 4) as i32;
                color = ColorMetadata::sdr_bt709();
            }
            (FrameFormat::Nv12, FrameFormat::P010) => {
                return Err(RsreError::encode(
                    ErrorCode::EncoderUnsupported,
                    "NV12 to P010 up-conversion is not implemented",
                ));
            }
            (FrameFormat::Bgra8, FrameFormat::P010) => {
                return Err(RsreError::encode(
                    ErrorCode::EncoderUnsupported,
                    "BGRA8 to P010 conversion is not implemented",
                ));
            }
        }

        let full = Rect::new(0, 0, w, h);
        dirty = dirty
            .into_iter()
            .filter_map(|r| {
                let c = r.clamp_to(w, h);
                if c.is_empty() {
                    None
                } else {
                    Some(c)
                }
            })
            .collect();
        if self.last_dimensions != Some((w, h)) {
            dirty = vec![full];
            self.last_dimensions = Some((w, h));
        }

        let frame = NormalizedFrame {
            pts: raw.pts,
            seq: self.take_seq(),
            width: w,
            height: h,
            stride,
            format,
            dirty_rects: dirty,
            color_metadata: color,
            payload: FramePayload::Cpu(data),
        };
        frame.validate()?;
        Ok(frame)
    }

    fn take_seq(&mut self) -> u64 {
        let seq = self.next_seq;
        self.next_seq = self.next_seq.saturating_add(1);
        seq
    }
}

fn nv12_len(w: u32, h: u32) -> usize {
    w as usize * h as usize + w as usize * (h as usize / 2)
}

/// Convert any signed-stride top-down/bottom-up BGRA8 buffer into tight top-down rows.
fn repack_bgra(data: &[u8], width: u32, height: u32, src_stride: i32) -> Result<Vec<u8>> {
    let (w, h) = (width as usize, height as usize);
    let row_bytes = w * 4;
    let needed = FrameFormat::Bgra8
        .byte_len(width, height, src_stride)
        .ok_or_else(|| RsreError::frame("invalid BGRA8 geometry for repack"))?;
    if data.len() < needed {
        return Err(RsreError::frame("BGRA8 buffer is too small for repack"));
    }
    let s = src_stride as isize;
    let abs = s.unsigned_abs() as isize;
    let mut out = vec![0u8; row_bytes * h];
    for y in 0..h {
        let src_index = if s >= 0 {
            (y as isize * s) as usize
        } else {
            ((h as isize - 1 - y as isize) * abs) as usize
        };
        let dst_start = y * row_bytes;
        out[dst_start..dst_start + row_bytes]
            .copy_from_slice(&data[src_index..src_index + row_bytes]);
    }
    Ok(out)
}

fn repack_nv12(data: &[u8], width: u32, height: u32, src_stride: i32) -> Result<Vec<u8>> {
    let s = src_stride as usize;
    let w = width as usize;
    let h = height as usize;
    if src_stride <= 0 || s < w {
        return Err(RsreError::frame(
            "NV12 repack requires positive stride >= width",
        ));
    }
    let needed = s * h + s * (h / 2);
    if data.len() < needed {
        return Err(RsreError::frame("NV12 buffer is too small for repack"));
    }
    let mut out = vec![0u8; nv12_len(width, height)];
    for y in 0..h {
        out[y * w..(y + 1) * w].copy_from_slice(&data[y * s..y * s + w]);
    }
    let src_uv = s * h;
    let dst_uv = w * h;
    for y in 0..h / 2 {
        out[dst_uv + y * w..dst_uv + (y + 1) * w]
            .copy_from_slice(&data[src_uv + y * s..src_uv + y * s + w]);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::FrameFormat;
    use crate::time::MediaTime;

    fn bgra_frame(w: u32, h: u32, value: u8) -> RawFrame {
        let stride = w * 4;
        let mut data = vec![value; (stride * h) as usize];
        for p in data.chunks_exact_mut(4) {
            p[3] = 255;
        }
        let mut f = RawFrame::cpu(
            MediaTime::from_millis(10),
            w,
            h,
            stride as i32,
            FrameFormat::Bgra8,
            data,
        );
        f.dirty_rects = vec![Rect::new(0, 0, w, h)];
        f
    }

    #[test]
    fn assigns_monotonic_seq_and_converts_to_nv12() {
        let mut n = FrameNormalizer::new(NormalizeConfig::default());
        let a = n.normalize(bgra_frame(8, 6, 50)).unwrap();
        let b = n.normalize(bgra_frame(8, 6, 50)).unwrap();
        assert_eq!(a.seq, 0);
        assert_eq!(b.seq, 1);
        assert_eq!(a.format, FrameFormat::Nv12);
        assert_eq!(a.stride, 8);
        assert_eq!(a.cpu_bytes().unwrap().len(), 72);
        assert_eq!(a.dirty_rects, vec![Rect::new(0, 0, 8, 6)]);
        assert_eq!(b.dirty_rects, vec![Rect::new(0, 0, 8, 6)]);
    }

    #[test]
    fn dirty_rects_are_rotated_and_clamped() {
        let mut n = FrameNormalizer::new(NormalizeConfig {
            output_format: FrameFormat::Bgra8,
            rotation_override: Some(90),
            tone_map_hdr: true,
        });
        n.normalize(bgra_frame(8, 4, 100)).unwrap();
        let mut f = bgra_frame(8, 4, 100);
        f.dirty_rects = vec![Rect::new(0, 0, 2, 1)];
        let out = n.normalize(f).unwrap();
        assert_eq!((out.width, out.height), (4, 8));
        assert_eq!(out.dirty_rects, vec![Rect::new(3, 0, 1, 2)]);
    }

    #[test]
    fn geometry_change_marks_full_frame_dirty() {
        let mut n = FrameNormalizer::new(NormalizeConfig::default());
        n.normalize(bgra_frame(8, 4, 20)).unwrap();
        let mut f = bgra_frame(8, 6, 20);
        f.dirty_rects.clear();
        let out = n.normalize(f).unwrap();
        assert_eq!(out.dirty_rects, vec![Rect::new(0, 0, 8, 6)]);
    }

    #[test]
    fn bottom_up_negative_stride_is_normalized_to_top_down() {
        let mut n = FrameNormalizer::new(NormalizeConfig {
            output_format: FrameFormat::Bgra8,
            ..Default::default()
        });
        let mut data = vec![0u8; 4 * 2 * 4];
        // Row 0 (last in memory) is red; row 1 (first in memory) is blue.
        for x in 0..4 {
            let p_bottom = x * 4;
            data[p_bottom] = 0;
            data[p_bottom + 2] = 255;
            let p_top = 16 + x * 4;
            data[p_top] = 255;
            data[p_top + 2] = 0;
            for p in [p_bottom, p_top] {
                data[p + 3] = 255;
            }
        }
        let f = RawFrame::cpu(MediaTime::ZERO, 4, 2, -16, FrameFormat::Bgra8, data);
        let out = n.normalize(f).unwrap();
        let bytes = out.cpu_bytes().unwrap();
        assert_eq!(&bytes[0..4], &[255, 0, 0, 255], "top row is blue");
        assert_eq!(&bytes[16..20], &[0, 0, 255, 255], "bottom row is red");
    }
}
