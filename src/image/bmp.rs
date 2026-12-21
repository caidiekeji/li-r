//! Uncompressed 24-bit Windows BMP encoder (bottom-up BGR, 4-byte aligned rows).

use super::RgbImage;

pub(super) fn encode(image: &RgbImage) -> Vec<u8> {
    let width = image.width();
    let height = image.height();
    let row_bytes = (width as usize * 3 + 3) & !3;
    let pixel_bytes = row_bytes * height as usize;
    let file_size = 54 + pixel_bytes;
    let mut out = Vec::with_capacity(file_size);

    // BITMAPFILEHEADER (14 bytes)
    out.extend_from_slice(b"BM");
    out.extend_from_slice(&(file_size as u32).to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // reserved
    out.extend_from_slice(&54u32.to_le_bytes()); // pixel data offset

    // BITMAPINFOHEADER (40 bytes)
    out.extend_from_slice(&40u32.to_le_bytes());
    out.extend_from_slice(&(width as i32).to_le_bytes());
    out.extend_from_slice(&(height as i32).to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // planes
    out.extend_from_slice(&24u16.to_le_bytes()); // bits per pixel
    out.extend_from_slice(&0u32.to_le_bytes()); // BI_RGB
    out.extend_from_slice(&(pixel_bytes as u32).to_le_bytes());
    out.extend_from_slice(&2835i32.to_le_bytes()); // 72 DPI
    out.extend_from_slice(&2835i32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // palette colors
    out.extend_from_slice(&0u32.to_le_bytes()); // important colors

    let data = image.data();
    let src_row = width as usize * 3;
    for y in (0..height as usize).rev() {
        let row = &data[y * src_row..(y + 1) * src_row];
        for pixel in row.chunks_exact(3) {
            out.push(pixel[2]);
            out.push(pixel[1]);
            out.push(pixel[0]);
        }
        out.resize(out.len() + (row_bytes - src_row), 0);
    }
    debug_assert_eq!(out.len(), file_size);
    out
}
