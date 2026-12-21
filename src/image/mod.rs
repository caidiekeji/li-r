//! Dependency-free raster image encoding for the screenshot pipeline.
//!
//! The engine speaks raw pixel formats; this module turns RGB8 screenshots into PNG, JPEG or
//! BMP without pulling in external image crates or runtime libraries.

mod bmp;
mod deflate;
mod jpeg;
mod png;

use std::fs;
use std::path::Path;

use crate::error::{ErrorCode, Result, RsreError};
use crate::frame::FrameFormat;

/// Output image container supported by the screenshot API.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageFormat {
    Png,
    Jpeg,
    Bmp,
}

impl ImageFormat {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jpeg => "jpeg",
            Self::Bmp => "bmp",
        }
    }

    pub fn from_extension(ext: &str) -> Option<Self> {
        match ext.trim_start_matches('.').to_ascii_lowercase().as_str() {
            "png" => Some(Self::Png),
            "jpg" | "jpeg" | "jpe" => Some(Self::Jpeg),
            "bmp" => Some(Self::Bmp),
            _ => None,
        }
    }

    pub fn from_path(path: &Path) -> Option<Self> {
        path.extension()
            .and_then(|e| e.to_str())
            .and_then(Self::from_extension)
    }
}

/// Packed top-down 8-bit RGB image (three bytes per pixel).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RgbImage {
    width: u32,
    height: u32,
    data: Vec<u8>,
}

impl RgbImage {
    pub fn new(width: u32, height: u32, data: Vec<u8>) -> Result<Self> {
        if width == 0 || height == 0 || width > 16_384 || height > 16_384 {
            return Err(RsreError::frame(
                "image dimensions must be non-zero and at most 16384x16384",
            ));
        }
        let expected = (width as usize)
            .checked_mul(height as usize)
            .and_then(|n| n.checked_mul(3))
            .ok_or_else(|| RsreError::frame("image dimensions overflow"))?;
        if data.len() != expected {
            return Err(RsreError::frame(format!(
                "RGB buffer has {} bytes, expected {expected}",
                data.len()
            )));
        }
        Ok(Self {
            width,
            height,
            data,
        })
    }

    /// Convert BGRA8 (any signed stride, including bottom-up buffers) to packed RGB8.
    pub fn from_bgra(width: u32, height: u32, bgra: &[u8], stride: i32) -> Result<Self> {
        let needed = FrameFormat::Bgra8
            .byte_len(width, height, stride)
            .ok_or_else(|| RsreError::frame("invalid BGRA8 geometry for screenshot"))?;
        if bgra.len() < needed {
            return Err(RsreError::frame(
                "BGRA8 buffer is shorter than its stride geometry",
            ));
        }
        let (w, h) = (width as usize, height as usize);
        let abs_stride = stride.unsigned_abs() as usize;
        let mut rgb = Vec::with_capacity(w * h * 3);
        for y in 0..h {
            let row = if stride >= 0 {
                y * abs_stride
            } else {
                (h - 1 - y) * abs_stride
            };
            for x in 0..w {
                let p = row + x * 4;
                rgb.push(bgra[p + 2]);
                rgb.push(bgra[p + 1]);
                rgb.push(bgra[p]);
            }
        }
        Self::new(width, height, rgb)
    }

    pub const fn width(&self) -> u32 {
        self.width
    }

    pub const fn height(&self) -> u32 {
        self.height
    }

    pub fn data(&self) -> &[u8] {
        &self.data
    }

    pub(crate) fn data_mut(&mut self) -> &mut [u8] {
        &mut self.data
    }

    /// Pixel at `(x, y)` as `[r, g, b]`.
    pub fn pixel(&self, x: u32, y: u32) -> Option<[u8; 3]> {
        if x >= self.width || y >= self.height {
            return None;
        }
        let p = (y as usize * self.width as usize + x as usize) * 3;
        Some([self.data[p], self.data[p + 1], self.data[p + 2]])
    }

    pub fn encode(&self, format: ImageFormat, jpeg_quality: u8) -> Result<Vec<u8>> {
        match format {
            ImageFormat::Png => Ok(png::encode(self)),
            ImageFormat::Bmp => Ok(bmp::encode(self)),
            ImageFormat::Jpeg => {
                if !(1..=100).contains(&jpeg_quality) {
                    return Err(RsreError::config("JPEG quality must be in 1..=100"));
                }
                jpeg::encode(self, jpeg_quality)
            }
        }
    }

    /// Save the image using the format inferred from the file extension.
    pub fn save(&self, path: &Path, jpeg_quality: u8) -> Result<(ImageFormat, usize)> {
        let format = ImageFormat::from_path(path).ok_or_else(|| {
            RsreError::new(
                crate::error::ErrorKind::Config,
                ErrorCode::InvalidConfig,
                format!(
                    "cannot infer image format from '{}' (expected .png, .jpg/.jpeg or .bmp)",
                    path.display()
                ),
            )
        })?;
        let encoded = self.encode(format, jpeg_quality)?;
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent).map_err(|e| {
                    RsreError::io(format!(
                        "create screenshot directory '{}': {e}",
                        parent.display()
                    ))
                })?;
            }
        }
        fs::write(path, &encoded).map_err(|e| {
            RsreError::new(
                crate::error::ErrorKind::Io,
                ErrorCode::Io,
                format!("write screenshot '{}': {e}", path.display()),
            )
        })?;
        Ok((format, encoded.len()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gradient(w: u32, h: u32) -> RgbImage {
        let mut data = Vec::with_capacity((w * h * 3) as usize);
        for y in 0..h {
            for x in 0..w {
                data.push(((x * 17 + y * 3) % 256) as u8);
                data.push(((x * 5 + y * 11) % 256) as u8);
                data.push(((x * 3 + y * 7 + 40) % 256) as u8);
            }
        }
        RgbImage::new(w, h, data).unwrap()
    }

    #[test]
    fn format_inference_handles_common_extensions() {
        assert_eq!(ImageFormat::from_extension("PNG"), Some(ImageFormat::Png));
        assert_eq!(ImageFormat::from_extension(".jpg"), Some(ImageFormat::Jpeg));
        assert_eq!(ImageFormat::from_extension("jpeg"), Some(ImageFormat::Jpeg));
        assert_eq!(ImageFormat::from_extension("bmp"), Some(ImageFormat::Bmp));
        assert_eq!(ImageFormat::from_extension("gif"), None);
    }

    #[test]
    fn from_bgra_handles_negative_stride_and_padding() {
        // Two rows, 2x2 pixels, bottom-up with 8-byte padding per row.
        let stride = 16i32;
        let mut buf = vec![0u8; 32];
        // memory row 0 = image bottom row y=1, row 1 = image top row y=0
        buf[0..4].copy_from_slice(&[10, 20, 30, 255]); // B,G,R,A
        buf[4..8].copy_from_slice(&[40, 50, 60, 255]);
        buf[16..20].copy_from_slice(&[70, 80, 90, 255]);
        buf[20..24].copy_from_slice(&[100, 110, 120, 255]);
        let img = RgbImage::from_bgra(2, 2, &buf, -stride).unwrap();
        assert_eq!(img.pixel(0, 0), Some([90, 80, 70]));
        assert_eq!(img.pixel(1, 1), Some([60, 50, 40]));
    }

    #[test]
    fn encoders_emit_valid_signatures_and_dimensions() {
        let img = gradient(23, 17);
        let png = img.encode(ImageFormat::Png, 90).unwrap();
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
        assert_eq!(u32::from_be_bytes([png[16], png[17], png[18], png[19]]), 23);
        assert_eq!(u32::from_be_bytes([png[20], png[21], png[22], png[23]]), 17);

        let bmp = img.encode(ImageFormat::Bmp, 90).unwrap();
        assert_eq!(&bmp[..2], b"BM");
        assert_eq!(u32::from_le_bytes([bmp[18], bmp[19], bmp[20], bmp[21]]), 23);
        assert_eq!(u32::from_le_bytes([bmp[22], bmp[23], bmp[24], bmp[25]]), 17);

        let jpg = img.encode(ImageFormat::Jpeg, 85).unwrap();
        assert_eq!(&jpg[..2], &[0xFF, 0xD8]);
        assert_eq!(&jpg[jpg.len() - 2..], &[0xFF, 0xD9]);
        assert!(jpg.windows(2).any(|w| w == [0xFF, 0xC0]));
    }

    #[test]
    fn rejects_bad_dimensions_quality_and_geometry() {
        assert!(RgbImage::new(0, 4, vec![]).is_err());
        assert!(RgbImage::new(2, 2, vec![0; 11]).is_err());
        let img = gradient(4, 4);
        assert!(img.encode(ImageFormat::Jpeg, 0).is_err());
        assert!(img.encode(ImageFormat::Jpeg, 101).is_err());
        assert!(RgbImage::from_bgra(4, 4, &[0; 4], 16).is_err());
    }
}
