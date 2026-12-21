//! CPU pixel format conversion, rotation and HDR-to-SDR tone mapping.
//!
//! All routines are written for this project. Callers validate dimensions and buffer sizes;
//! the public helpers in this module return [`Result`] instead of panicking on bad input.

use crate::error::{Result, RsreError};
use crate::frame::{ColorMetadata, FrameFormat, TransferFunction};

/// Convert packed BGRA8 (top-down, tightly or padded stride) to NV12 (BT.709 limited range).
pub fn bgra_to_nv12(src: &[u8], width: u32, height: u32, src_stride: i32) -> Result<Vec<u8>> {
    let (w, h) = (width as usize, height as usize);
    if w == 0 || h == 0 || w % 2 != 0 || h % 2 != 0 {
        return Err(RsreError::frame(
            "BGRA8 to NV12 requires non-zero even dimensions",
        ));
    }
    let stride = crate::frame::FrameFormat::Bgra8
        .byte_len(width, height, src_stride)
        .ok_or_else(|| RsreError::frame("invalid BGRA8 stride or dimensions"))?;
    if src.len() < stride {
        return Err(RsreError::frame(
            "BGRA8 buffer is shorter than its stride geometry",
        ));
    }
    let mut out = vec![0u8; w * h + w * (h / 2)];
    let s = src_stride as isize;
    let row_base = |y: usize| -> isize {
        if s >= 0 {
            y as isize * s
        } else {
            // Bottom-up buffer: the data pointer addresses the final row, and `stride`
            // runs backwards through memory toward the first row.
            (h as isize - 1) * s.unsigned_abs() as isize + y as isize * s
        }
    };
    for y in 0..h {
        let row_off = row_base(y);
        for x in 0..w {
            let p = (row_off + x as isize * 4) as usize;
            let b = src[p] as i32;
            let g = src[p + 1] as i32;
            let r = src[p + 2] as i32;
            // BT.709 luma in full range, converted to limited range [16, 235].
            let y_full = (54 * r + 183 * g + 19 * b + 128) >> 8;
            out[y * w + x] = (16 + (y_full * 219 + 127) / 255) as u8;
        }
    }
    let uv_base = w * h;
    for y in (0..h).step_by(2) {
        let row0 = row_base(y);
        let row1 = row_base(y + 1);
        for x in (0..w).step_by(2) {
            let mut rsum = 0i32;
            let mut gsum = 0i32;
            let mut bsum = 0i32;
            for (ry, row_off) in [(0isize, row0), (1, row1)] {
                let _ = ry;
                for dx in 0..2 {
                    let p = (row_off + (x + dx) as isize * 4) as usize;
                    bsum += src[p] as i32;
                    gsum += src[p + 1] as i32;
                    rsum += src[p + 2] as i32;
                }
            }
            let r = rsum >> 2;
            let g = gsum >> 2;
            let b = bsum >> 2;
            let y_full = (54 * r + 183 * g + 19 * b + 128) >> 8;
            let cb = 128 + ((b - y_full) * 121 + 128) / 256;
            let cr = 128 + ((r - y_full) * 143 + 128) / 256;
            let uv_idx = uv_base + (y / 2) * w + x;
            out[uv_idx] = cb.clamp(16, 240) as u8;
            out[uv_idx + 1] = cr.clamp(16, 240) as u8;
        }
    }
    Ok(out)
}

/// Convert NV12 (BT.709 limited range) to packed top-down BGRA8 with opaque alpha.
pub fn nv12_to_bgra(src: &[u8], width: u32, height: u32) -> Result<Vec<u8>> {
    let (w, h) = (width as usize, height as usize);
    if w == 0 || h == 0 || w % 2 != 0 || h % 2 != 0 {
        return Err(RsreError::frame(
            "NV12 to BGRA8 requires non-zero even dimensions",
        ));
    }
    let needed = w * h + w * (h / 2);
    if src.len() < needed {
        return Err(RsreError::frame("NV12 buffer is too small"));
    }
    let mut out = vec![0u8; w * h * 4];
    let uv_base = w * h;
    for y in 0..h {
        for x in 0..w {
            let y8 = src[y * w + x] as i32;
            let uv = uv_base + (y / 2) * w + (x & !1);
            let cb = src[uv] as i32 - 128;
            let cr = src[uv + 1] as i32 - 128;
            let yl = (y8 - 16) * 298;
            let y_scaled = (yl + 128).max(0) >> 8;
            let r = (y_scaled + ((459 * cr + 128) >> 8)).clamp(0, 255);
            let g = (y_scaled - ((55 * cb + 136 * cr + 128) >> 8)).clamp(0, 255);
            let b = (y_scaled + ((541 * cb + 128) >> 8)).clamp(0, 255);
            let p = (y * w + x) * 4;
            out[p] = b as u8;
            out[p + 1] = g as u8;
            out[p + 2] = r as u8;
            out[p + 3] = 255;
        }
    }
    Ok(out)
}

/// Rotate a top-down BGRA8 image clockwise by 0/90/180/270 degrees.
pub fn rotate_bgra(src: &[u8], width: u32, height: u32, degrees: u16) -> Result<Vec<u8>> {
    let (w, h) = (width as usize, height as usize);
    if w == 0 || h == 0 || src.len() < w * h * 4 {
        return Err(RsreError::frame("invalid BGRA8 buffer for rotation"));
    }
    if degrees % 90 != 0 {
        return Err(RsreError::frame(
            "rotation must be a multiple of 90 degrees",
        ));
    }
    let degrees = degrees % 360;
    if degrees == 0 {
        return Ok(src[..w * h * 4].to_vec());
    }
    let (dw, dh) = if degrees == 180 { (w, h) } else { (h, w) };
    let mut out = vec![0u8; w * h * 4];
    for y in 0..h {
        for x in 0..w {
            let (dx, dy) = match degrees {
                // Clockwise 90: (x, y) -> (h - 1 - y, x)
                90 => (h - 1 - y, x),
                // Clockwise 180
                180 => (w - 1 - x, h - 1 - y),
                // Clockwise 270: (x, y) -> (y, w - 1 - x)
                _ => (y, w - 1 - x),
            };
            let sp = (y * w + x) * 4;
            let dp = (dy * dw + dx) * 4;
            out[dp..dp + 4].copy_from_slice(&src[sp..sp + 4]);
        }
    }
    debug_assert_eq!(out.len(), dw * dh * 4);
    Ok(out)
}

/// Rotate a dirty rectangle clockwise with the frame dimensions.
pub fn rotate_rect(
    rect: crate::frame::Rect,
    width: u32,
    height: u32,
    degrees: u16,
) -> crate::frame::Rect {
    let (w, h) = (width as i64, height as i64);
    let (x, y, rw, rh) = (
        rect.x as i64,
        rect.y as i64,
        rect.width as i64,
        rect.height as i64,
    );
    let (nx, ny, nw, nh) = match degrees % 360 {
        90 => (h - (y + rh), x, rh, rw),
        180 => (w - (x + rw), h - (y + rh), rw, rh),
        270 => (y, w - (x + rw), rh, rw),
        _ => (x, y, rw, rh),
    };
    let out_w = if degrees % 180 == 90 { height } else { width };
    let out_h = if degrees % 180 == 90 { width } else { height };
    let raw = crate::frame::Rect::new(nx as i32, ny as i32, nw as u32, nh as u32);
    raw.intersect(&crate::frame::Rect::new(0, 0, out_w, out_h))
}

/// Convert P010 (HDR10/HLG or SDR) to SDR NV12 BT.709. HDR is tone-mapped when `tone_map`.
pub fn p010_to_nv12(
    src: &[u8],
    width: u32,
    height: u32,
    src_stride: i32,
    meta: &ColorMetadata,
    tone_map: bool,
) -> Result<Vec<u8>> {
    let (w, h) = (width as usize, height as usize);
    if w == 0 || h == 0 || w % 2 != 0 || h % 2 != 0 {
        return Err(RsreError::frame("P010 requires non-zero even dimensions"));
    }
    let s = src_stride as usize;
    let needed = FrameFormat::P010
        .byte_len(width, height, src_stride)
        .ok_or_else(|| RsreError::frame("invalid P010 stride or dimensions"))?;
    if src.len() < needed || s < w * 2 {
        return Err(RsreError::frame("P010 buffer is too small"));
    }
    let read10 = |off: usize| -> u16 {
        let word = u16::from_le_bytes([src[off], src[off + 1]]);
        word >> 6
    };
    let hdr = meta.is_hdr() && tone_map;
    let mut out = vec![0u8; w * h + w * (h / 2)];
    let uv_base_src = s * h;

    if !hdr {
        // Simple bit-depth reduction; valid for SDR P010.
        for y in 0..h {
            for x in 0..w {
                let y10 = read10(y * s + x * 2) as i32;
                out[y * w + x] = (16 + ((y10 - 64) * 219 + 438) / 876).clamp(16, 235) as u8;
            }
        }
        let uv_base_dst = w * h;
        for y in (0..h).step_by(2) {
            for x in (0..w).step_by(2) {
                let uv_off = uv_base_src + y * s + x * 2;
                let u10 = read10(uv_off) as i32;
                let v10 = read10(uv_off + 2) as i32;
                let dst = uv_base_dst + (y / 2) * w + x;
                out[dst] = (128 + ((u10 - 512) * 224 + 448) / 896).clamp(16, 240) as u8;
                out[dst + 1] = (128 + ((v10 - 512) * 224 + 448) / 896).clamp(16, 240) as u8;
            }
        }
        return Ok(out);
    }

    let pq = meta.transfer == TransferFunction::Smpte2084;
    let map_pixel = |y10: f32, u10: f32, v10: f32| -> (u8, u8, u8) {
        // BT.2020 non-constant-luminance Y'CbCr (limited range) -> non-linear RGB.
        let yn = (y10 - 64.0) / 876.0;
        let cb = (u10 - 512.0) / 896.0;
        let cr = (v10 - 512.0) / 896.0;
        let rp = yn + 1.4746 * cr;
        let gp = yn - 0.16455 * cb - 0.57135 * cr;
        let bp = yn + 1.8814 * cb;
        // Decode transfer to linear light (normalised so reference white is ~1.0).
        let mut lin = [rp.clamp(0.0, 1.0), gp.clamp(0.0, 1.0), bp.clamp(0.0, 1.0)];
        if pq {
            for c in &mut lin {
                *c = pq_eotf(*c) / 100.0; // 10000 nits / 100 -> reference diffuse white 100 nits
            }
        } else {
            for c in &mut lin {
                *c = hlg_inverse_oetf(*c);
            }
            let y = 0.2627 * lin[0] + 0.6780 * lin[1] + 0.0593 * lin[2];
            let gain = y.max(1e-6).powf(0.2); // HLG OOTF, system gamma 1.2
            for c in &mut lin {
                *c *= gain;
            }
        }
        // Luminance-preserving Reinhard tone map into display linear SDR.
        let y = (0.2627 * lin[0] + 0.6780 * lin[1] + 0.0593 * lin[2]).max(1e-6);
        let y_tm = y / (1.0 + y);
        let scale = y_tm / y;
        let r2020 = lin[0] * scale;
        let g2020 = lin[1] * scale;
        let b2020 = lin[2] * scale;
        // Linear BT.2020 -> BT.709.
        let r709 = (1.6605 * r2020 - 0.5876 * g2020 - 0.0728 * b2020).clamp(0.0, 1.0);
        let g709 = (-0.1246 * r2020 + 1.1329 * g2020 - 0.0083 * b2020).clamp(0.0, 1.0);
        let b709 = (-0.0182 * r2020 - 0.1006 * g2020 + 1.1189 * b2020).clamp(0.0, 1.0);
        // BT.709 OETF.
        let enc = |c: f32| -> f32 {
            if c < 0.018 {
                4.5 * c
            } else {
                1.099 * c.powf(0.45) - 0.099
            }
        };
        let r = enc(r709);
        let g = enc(g709);
        let b = enc(b709);
        let y_sdr = (0.2126 * r + 0.7152 * g + 0.0722 * b).clamp(0.0, 1.0);
        let r8 = 16.0 + 219.0 * y_sdr + 224.0 * 1.5748 * (r - y_sdr);
        let g8 = 16.0 + 219.0 * y_sdr - 224.0 * (0.1873 * (b - y_sdr) + 0.4681 * (r - y_sdr));
        let b8 = 16.0 + 219.0 * y_sdr + 224.0 * 1.8556 * (b - y_sdr);
        (
            r8.round().clamp(16.0, 235.0) as u8,
            g8.round().clamp(16.0, 235.0) as u8,
            b8.round().clamp(16.0, 235.0) as u8,
        )
    };

    for y in 0..h {
        for x in 0..w {
            let y10 = read10(y * s + x * 2) as f32;
            let uv_off = uv_base_src + (y / 2) * s + (x & !1) * 2;
            let u10 = read10(uv_off) as f32;
            let v10 = read10(uv_off + 2) as f32;
            let (_, g8, _) = map_pixel(y10, u10, v10);
            out[y * w + x] = g8;
        }
    }
    let uv_base_dst = w * h;
    for y in (0..h).step_by(2) {
        for x in (0..w).step_by(2) {
            let uv_off = uv_base_src + y * s + x * 2;
            let u10 = read10(uv_off) as f32;
            let v10 = read10(uv_off + 2) as f32;
            let y10 = read10(y * s + x * 2) as f32;
            let (r8, g8, b8) = map_pixel(y10, u10, v10);
            let y_full = (54 * r8 as i32 + 183 * g8 as i32 + 19 * b8 as i32 + 128) >> 8;
            let cb = 128 + ((b8 as i32 - y_full) * 121 + 128) / 256;
            let cr = 128 + ((r8 as i32 - y_full) * 143 + 128) / 256;
            let dst = uv_base_dst + (y / 2) * w + x;
            out[dst] = cb.clamp(16, 240) as u8;
            out[dst + 1] = cr.clamp(16, 240) as u8;
        }
    }
    Ok(out)
}

fn pq_eotf(n: f32) -> f32 {
    let m1 = 2610.0 / 16384.0;
    let m2 = 2523.0 / 4096.0 * 128.0;
    let c1 = 3424.0 / 4096.0;
    let c2 = 2413.0 / 4096.0 * 32.0;
    let c3 = 2392.0 / 4096.0 * 32.0;
    let n_pow = n.clamp(0.0, 1.0).powf(1.0 / m2);
    let num = (n_pow - c1).max(0.0);
    let den = (c2 - c3 * n_pow).max(1e-6);
    (num / den).powf(1.0 / m1) * 10000.0
}

fn hlg_inverse_oetf(v: f32) -> f32 {
    let a = 0.178_832_77;
    let b = 0.284_668_92;
    let c = 0.559_910_7;
    let v = v.clamp(0.0, 1.0);
    if v <= 0.5 {
        v * v / 3.0
    } else {
        (((v - c) / a).exp() / 12.0) + b / 12.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::{ColorMetadata, Rect};

    #[test]
    fn bgra_nv12_bgra_roundtrip_is_close() {
        let (w, h) = (16u32, 8u32);
        let mut bgra = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let p = ((y * w + x) * 4) as usize;
                bgra[p] = (x * 15) as u8;
                bgra[p + 1] = (y * 30) as u8;
                bgra[p + 2] = ((x * 7 + y * 11) % 256) as u8;
                bgra[p + 3] = 255;
            }
        }
        let nv12 = bgra_to_nv12(&bgra, w, h, (w * 4) as i32).unwrap();
        assert_eq!(nv12.len(), (w * h * 3 / 2) as usize);
        let back = nv12_to_bgra(&nv12, w, h).unwrap();
        let mut max_diff = 0i32;
        for y in 0..h {
            for x in 0..w {
                let p = ((y * w + x) * 4) as usize;
                for c in 0..3 {
                    max_diff = max_diff.max((bgra[p + c] as i32 - back[p + c] as i32).abs());
                }
                assert_eq!(back[p + 3], 255);
            }
        }
        // 4:2:0 chroma subsampling and integer rounding account for small differences.
        // 4:2:0 chroma subsampling introduces edge error on a per-pixel gradient.
        assert!(max_diff <= 24, "max_diff={max_diff}");
    }

    #[test]
    fn negative_stride_bottom_up_bgra_is_supported() {
        let (w, h) = (4u32, 4u32);
        let stride = -16i32;
        let mut buf = vec![0u8; 64];
        // Top row in memory corresponds to bottom row of the image.
        for x in 0..4 {
            let p = x * 4;
            buf[p] = 255; // blue
            buf[p + 3] = 255;
        }
        let nv12 = bgra_to_nv12(&buf, w, h, stride).unwrap();
        // With a negative stride the memory row addresses the bottom image row, so the
        // blue strip lands in the last output row; the first output row is black.
        assert!(nv12[0] <= 20);
        assert!(
            nv12[3 * 4] > 28 && nv12[3 * 4] < 45,
            "bottom row of image is blue"
        );
    }

    #[test]
    fn rotation_moves_pixels_clockwise() {
        // 2x2 image: top-left red, top-right green, bottom-left blue, bottom-right white.
        let (w, h) = (2u32, 2u32);
        let pixels: [[u8; 4]; 4] = [
            [0, 0, 255, 255],
            [0, 255, 0, 255],
            [255, 0, 0, 255],
            [255, 255, 255, 255],
        ];
        let src: Vec<u8> = pixels.iter().flatten().copied().collect();
        let rot = rotate_bgra(&src, w, h, 90).unwrap();
        // Clockwise: bottom-left (blue) -> top-left, top-left (red) -> top-right,
        // bottom-right (white) -> bottom-left, top-right (green) -> bottom-right.
        let expected: Vec<u8> = [pixels[2], pixels[0], pixels[3], pixels[1]]
            .iter()
            .flatten()
            .copied()
            .collect();
        assert_eq!(rot, expected);
        let back = rotate_bgra(&rot, 2, 2, 270).unwrap();
        assert_eq!(back, src);
        assert_eq!(
            rotate_rect(Rect::new(0, 0, 2, 1), 10, 6, 90),
            Rect::new(5, 0, 1, 2)
        );
    }

    #[test]
    fn p010_tone_mapping_accepts_limited_range_and_sdr() {
        let w = 4u32;
        let h = 2u32;
        let mut p010 = vec![0u8; (w * h * 3) as usize];
        let put = |buf: &mut [u8], idx: usize, v10: u16| {
            let word = v10 << 6;
            buf[idx] = word as u8;
            buf[idx + 1] = (word >> 8) as u8;
        };
        // Mid-gray HDR10: Y=512, C=512 -> neutral after tone mapping.
        for i in 0..8 {
            put(&mut p010, i * 2, 512);
        }
        for i in 0..4 {
            let off = 16 + i * 2;
            put(&mut p010, off, 512);
        }
        let out = p010_to_nv12(&p010, w, h, 8, &ColorMetadata::hdr10(), true).unwrap();
        assert_eq!(out.len(), 12);
        let y = out[0];
        assert!((120..=210).contains(&y), "neutral mid-gray yielded Y={y}");
        let sdr = p010_to_nv12(&p010, w, h, 8, &ColorMetadata::sdr_bt709(), false).unwrap();
        assert_eq!(sdr[0], 128);
        assert_eq!(sdr[8], 128);
        assert_eq!(sdr[9], 128);
    }
}
