//! PNG encoder: RGB8, 8-bit, PNG scanline filters + dependency-free DEFLATE.

use super::deflate::{crc32, zlib_compress};
use super::RgbImage;

fn paeth(a: i32, b: i32, c: i32) -> i32 {
    let p = a + b - c;
    let pa = (p - a).abs();
    let pb = (p - b).abs();
    let pc = (p - c).abs();
    if pa <= pb && pa <= pc {
        a
    } else if pb <= pc {
        b
    } else {
        c
    }
}

fn filter_into(filter: u8, raw: &[u8], prev: Option<&[u8]>, bpp: usize, out: &mut Vec<u8>) -> u32 {
    out.clear();
    out.resize(raw.len(), 0);
    let mut score = 0u32;
    for i in 0..raw.len() {
        let left = if i >= bpp { i32::from(raw[i - bpp]) } else { 0 };
        let up = prev.map_or(0, |p| i32::from(p[i]));
        let up_left = prev.map_or(0, |p| if i >= bpp { i32::from(p[i - bpp]) } else { 0 });
        let predictor = match filter {
            0 => 0,
            1 => left,
            2 => up,
            3 => (left + up) / 2,
            _ => paeth(left, up, up_left),
        };
        let value = i32::from(raw[i]) - predictor;
        let byte = (value & 0xFF) as u8;
        out[i] = byte;
        score += u32::from((value as i8).unsigned_abs());
    }
    score
}

fn encode_scanlines(image: &RgbImage) -> Vec<u8> {
    let width = image.width() as usize;
    let height = image.height() as usize;
    let row_bytes = width * 3;
    let data = image.data();
    let mut filtered = Vec::with_capacity(height * (row_bytes + 1));
    let mut previous: Option<&[u8]> = None;
    let mut best = Vec::with_capacity(row_bytes);
    let mut candidate = Vec::with_capacity(row_bytes);
    for y in 0..height {
        let raw = &data[y * row_bytes..(y + 1) * row_bytes];
        let mut best_filter = 0u8;
        let mut best_score = u32::MAX;
        for filter in 0..=4u8 {
            let score = filter_into(filter, raw, previous, 3, &mut candidate);
            if score < best_score {
                best_score = score;
                best_filter = filter;
                std::mem::swap(&mut best, &mut candidate);
            }
        }
        filtered.push(best_filter);
        filtered.extend_from_slice(&best);
        previous = Some(raw);
    }
    filtered
}

fn write_chunk(out: &mut Vec<u8>, kind: &[u8; 4], payload: &[u8]) {
    out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    let mut crc_input = Vec::with_capacity(4 + payload.len());
    crc_input.extend_from_slice(kind);
    crc_input.extend_from_slice(payload);
    out.extend_from_slice(kind);
    out.extend_from_slice(payload);
    out.extend_from_slice(&crc32(&crc_input).to_be_bytes());
}

pub(super) fn encode(image: &RgbImage) -> Vec<u8> {
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&image.width().to_be_bytes());
    ihdr.extend_from_slice(&image.height().to_be_bytes());
    ihdr.push(8); // bit depth
    ihdr.push(2); // color type: truecolor RGB
    ihdr.push(0); // compression method: DEFLATE
    ihdr.push(0); // filter method: adaptive
    ihdr.push(0); // interlace: none

    let scanlines = encode_scanlines(image);
    let idat = zlib_compress(&scanlines);

    let mut out = Vec::with_capacity(idat.len() + 128);
    out.extend_from_slice(b"\x89PNG\r\n\x1a\n");
    write_chunk(&mut out, b"IHDR", &ihdr);
    write_chunk(&mut out, b"IDAT", &idat);
    write_chunk(&mut out, b"IEND", &[]);
    out
}
