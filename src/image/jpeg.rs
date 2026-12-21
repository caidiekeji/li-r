//! Baseline sequential JPEG encoder (8-bit, YCbCr 4:4:4, standard Huffman tables).
//!
//! 4:4:4 keeps screenshot text and UI edges crisp compared with subsampled 4:2:0 output.

use std::f32::consts::PI;

use super::RgbImage;
use crate::error::{Result, RsreError};

const LUMA_QUANT: [u8; 64] = [
    16, 11, 10, 16, 24, 40, 51, 61, 12, 12, 14, 19, 26, 58, 60, 55, 14, 13, 16, 24, 40, 57, 69, 56,
    14, 17, 22, 29, 51, 87, 80, 62, 18, 22, 37, 56, 68, 109, 103, 77, 24, 35, 55, 64, 81, 104, 113,
    92, 49, 64, 78, 87, 103, 121, 120, 101, 72, 92, 95, 98, 112, 100, 103, 99,
];

const CHROMA_QUANT: [u8; 64] = [
    17, 18, 24, 47, 99, 99, 99, 99, 18, 21, 26, 66, 99, 99, 99, 99, 24, 26, 56, 99, 99, 99, 99, 99,
    47, 66, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99,
    99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99,
];

/// Maps zig-zag scan index to natural row-major index.
const ZIGZAG: [usize; 64] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27, 20,
    13, 6, 7, 14, 21, 28, 35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51, 58, 59,
    52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63,
];

const DC_LUMA_BITS: [u8; 16] = [0, 1, 5, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0, 0, 0];
const DC_CHROMA_BITS: [u8; 16] = [0, 3, 1, 1, 1, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0];
const DC_VALUES: [u8; 12] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11];

const AC_LUMA_BITS: [u8; 16] = [0, 2, 1, 3, 3, 2, 4, 3, 5, 5, 4, 4, 0, 0, 1, 125];
const AC_LUMA_VALUES: [u8; 162] = [
    0x01, 0x02, 0x03, 0x00, 0x04, 0x11, 0x05, 0x12, 0x21, 0x31, 0x41, 0x06, 0x13, 0x51, 0x61, 0x07,
    0x22, 0x71, 0x14, 0x32, 0x81, 0x91, 0xA1, 0x08, 0x23, 0x42, 0xB1, 0xC1, 0x15, 0x52, 0xD1, 0xF0,
    0x24, 0x33, 0x62, 0x72, 0x82, 0x09, 0x0A, 0x16, 0x17, 0x18, 0x19, 0x1A, 0x25, 0x26, 0x27, 0x28,
    0x29, 0x2A, 0x34, 0x35, 0x36, 0x37, 0x38, 0x39, 0x3A, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49,
    0x4A, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5A, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68, 0x69,
    0x6A, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7A, 0x83, 0x84, 0x85, 0x86, 0x87, 0x88, 0x89,
    0x8A, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9A, 0xA2, 0xA3, 0xA4, 0xA5, 0xA6, 0xA7,
    0xA8, 0xA9, 0xAA, 0xB2, 0xB3, 0xB4, 0xB5, 0xB6, 0xB7, 0xB8, 0xB9, 0xBA, 0xC2, 0xC3, 0xC4, 0xC5,
    0xC6, 0xC7, 0xC8, 0xC9, 0xCA, 0xD2, 0xD3, 0xD4, 0xD5, 0xD6, 0xD7, 0xD8, 0xD9, 0xDA, 0xE1, 0xE2,
    0xE3, 0xE4, 0xE5, 0xE6, 0xE7, 0xE8, 0xE9, 0xEA, 0xF1, 0xF2, 0xF3, 0xF4, 0xF5, 0xF6, 0xF7, 0xF8,
    0xF9, 0xFA,
];

const AC_CHROMA_BITS: [u8; 16] = [0, 2, 1, 2, 4, 4, 3, 4, 7, 5, 4, 4, 0, 1, 2, 119];
const AC_CHROMA_VALUES: [u8; 162] = [
    0x00, 0x01, 0x02, 0x03, 0x11, 0x04, 0x05, 0x21, 0x31, 0x06, 0x12, 0x41, 0x51, 0x07, 0x61, 0x71,
    0x13, 0x22, 0x32, 0x81, 0x08, 0x14, 0x42, 0x91, 0xA1, 0xB1, 0xC1, 0x09, 0x23, 0x33, 0x52, 0xF0,
    0x15, 0x62, 0x72, 0xD1, 0x0A, 0x16, 0x24, 0x34, 0xE1, 0x25, 0xF1, 0x17, 0x18, 0x19, 0x1A, 0x26,
    0x27, 0x28, 0x29, 0x2A, 0x35, 0x36, 0x37, 0x38, 0x39, 0x3A, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48,
    0x49, 0x4A, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5A, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68,
    0x69, 0x6A, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7A, 0x82, 0x83, 0x84, 0x85, 0x86, 0x87,
    0x88, 0x89, 0x8A, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9A, 0xA2, 0xA3, 0xA4, 0xA5,
    0xA6, 0xA7, 0xA8, 0xA9, 0xAA, 0xB2, 0xB3, 0xB4, 0xB5, 0xB6, 0xB7, 0xB8, 0xB9, 0xBA, 0xC2, 0xC3,
    0xC4, 0xC5, 0xC6, 0xC7, 0xC8, 0xC9, 0xCA, 0xD2, 0xD3, 0xD4, 0xD5, 0xD6, 0xD7, 0xD8, 0xD9, 0xDA,
    0xE2, 0xE3, 0xE4, 0xE5, 0xE6, 0xE7, 0xE8, 0xE9, 0xEA, 0xF2, 0xF3, 0xF4, 0xF5, 0xF6, 0xF7, 0xF8,
    0xF9, 0xFA,
];

type EncodeTable = [(u32, u8); 256];

fn build_huffman(bits: &[u8; 16], values: &[u8]) -> EncodeTable {
    let mut table = [(0u32, 0u8); 256];
    let mut code = 0u32;
    let mut k = 0usize;
    for (i, &count) in bits.iter().enumerate() {
        let len = (i + 1) as u8;
        for _ in 0..count {
            let symbol = values[k] as usize;
            table[symbol] = (code, len);
            code += 1;
            k += 1;
        }
        code <<= 1;
    }
    debug_assert_eq!(k, values.len());
    table
}

struct JpegWriter {
    out: Vec<u8>,
    acc: u8,
    bits: u8,
}

impl JpegWriter {
    fn new(capacity: usize) -> Self {
        Self {
            out: Vec::with_capacity(capacity),
            acc: 0,
            bits: 0,
        }
    }

    fn write_bits(&mut self, value: u32, count: u8) {
        for i in (0..count).rev() {
            self.acc = (self.acc << 1) | ((value >> i) & 1) as u8;
            self.bits += 1;
            if self.bits == 8 {
                self.push_byte(self.acc);
                self.acc = 0;
                self.bits = 0;
            }
        }
    }

    fn push_byte(&mut self, byte: u8) {
        self.out.push(byte);
        if byte == 0xFF {
            // Byte stuffing: entropy-coded data may not contain a raw 0xFF.
            self.out.push(0x00);
        }
    }

    fn flush(&mut self) {
        if self.bits > 0 {
            let pad = 8 - self.bits;
            self.acc = (self.acc << pad) | ((1u16 << pad) - 1) as u8;
            self.push_byte(self.acc);
            self.acc = 0;
            self.bits = 0;
        }
    }
}

fn scaled_quant(base: &[u8; 64], quality: u8) -> [u8; 64] {
    let q = i32::from(quality.clamp(1, 100));
    let scale = if q < 50 { 5000 / q } else { 200 - q * 2 };
    let mut out = [0u8; 64];
    for (dst, &src) in out.iter_mut().zip(base) {
        *dst = ((i32::from(src) * scale + 50) / 100).clamp(1, 255) as u8;
    }
    out
}

fn basis_matrix() -> [[f32; 8]; 8] {
    let mut basis = [[0f32; 8]; 8];
    for (u, row) in basis.iter_mut().enumerate() {
        let c = if u == 0 { 1.0 / 2f32.sqrt() } else { 1.0 };
        for (x, value) in row.iter_mut().enumerate() {
            *value = 0.5 * c * (((2 * x + 1) as f32 * u as f32 * PI) / 16.0).cos();
        }
    }
    basis
}

fn dct_quantize(pixels: &[f32; 64], basis: &[[f32; 8]; 8], quant: &[u8; 64]) -> [i32; 64] {
    let mut temp = [[0f32; 8]; 8];
    for y in 0..8 {
        for (u, row) in basis.iter().enumerate() {
            let mut sum = 0.0f32;
            for x in 0..8 {
                sum += row[x] * pixels[y * 8 + x];
            }
            temp[y][u] = sum;
        }
    }
    let mut coeffs = [0i32; 64];
    for (v, row) in basis.iter().enumerate() {
        for u in 0..8 {
            let mut sum = 0.0f32;
            for y in 0..8 {
                sum += row[y] * temp[y][u];
            }
            let q = f32::from(quant[v * 8 + u]);
            let value = (sum / q).round() as i32;
            coeffs[v * 8 + u] = if v == 0 && u == 0 {
                value.clamp(-2047, 2047)
            } else {
                value.clamp(-1023, 1023)
            };
        }
    }
    coeffs
}

fn magnitude_bits(value: i32) -> (u8, u32) {
    if value == 0 {
        return (0, 0);
    }
    let mag = value.unsigned_abs();
    let cat = (32 - mag.leading_zeros()) as u8;
    let bits = if value > 0 {
        value as u32
    } else {
        (value + (1 << cat) - 1) as u32
    };
    (cat, bits)
}

fn encode_block(
    writer: &mut JpegWriter,
    coeffs: &[i32; 64],
    dc_table: &EncodeTable,
    ac_table: &EncodeTable,
    prev_dc: &mut i32,
) {
    let dc = coeffs[0];
    let diff = dc - *prev_dc;
    *prev_dc = dc;
    let (cat, bits) = magnitude_bits(diff);
    let (code, len) = dc_table[cat as usize];
    writer.write_bits(code, len);
    if cat > 0 {
        writer.write_bits(bits, cat);
    }

    let mut run = 0usize;
    for &natural in ZIGZAG.iter().skip(1) {
        let coeff = coeffs[natural];
        if coeff == 0 {
            run += 1;
            continue;
        }
        while run >= 16 {
            let (c, l) = ac_table[0xF0];
            writer.write_bits(c, l);
            run -= 16;
        }
        let (cat, bits) = magnitude_bits(coeff);
        let symbol = (run << 4) | cat as usize;
        let (c, l) = ac_table[symbol];
        writer.write_bits(c, l);
        writer.write_bits(bits, cat);
        run = 0;
    }
    if run > 0 {
        let (c, l) = ac_table[0x00];
        writer.write_bits(c, l);
    }
}

fn push_marker(out: &mut Vec<u8>, marker: u8) {
    out.push(0xFF);
    out.push(marker);
}

fn push_segment(out: &mut Vec<u8>, marker: u8, payload: &[u8]) {
    push_marker(out, marker);
    out.extend_from_slice(&((payload.len() + 2) as u16).to_be_bytes());
    out.extend_from_slice(payload);
}

fn write_dqt(out: &mut Vec<u8>, id: u8, table: &[u8; 64]) {
    let mut payload = Vec::with_capacity(65);
    payload.push(id & 0x0F);
    for &natural in &ZIGZAG {
        payload.push(table[natural]);
    }
    push_segment(out, 0xDB, &payload);
}

fn write_dht(out: &mut Vec<u8>, class: u8, id: u8, bits: &[u8; 16], values: &[u8]) {
    let mut payload = Vec::with_capacity(1 + 16 + values.len());
    payload.push(((class & 0x0F) << 4) | (id & 0x0F));
    payload.extend_from_slice(bits);
    payload.extend_from_slice(values);
    push_segment(out, 0xC4, &payload);
}

pub(super) fn encode(image: &RgbImage, quality: u8) -> Result<Vec<u8>> {
    if image.width() > 65_535 || image.height() > 65_535 {
        return Err(RsreError::frame(
            "JPEG baseline supports dimensions up to 65535x65535",
        ));
    }
    let luma_q = scaled_quant(&LUMA_QUANT, quality);
    let chroma_q = scaled_quant(&CHROMA_QUANT, quality);
    let dc_luma = build_huffman(&DC_LUMA_BITS, &DC_VALUES);
    let dc_chroma = build_huffman(&DC_CHROMA_BITS, &DC_VALUES);
    let ac_luma = build_huffman(&AC_LUMA_BITS, &AC_LUMA_VALUES);
    let ac_chroma = build_huffman(&AC_CHROMA_BITS, &AC_CHROMA_VALUES);
    let basis = basis_matrix();

    let mut out = Vec::with_capacity(image.data().len() / 4 + 1024);
    push_marker(&mut out, 0xD8); // SOI
    push_segment(
        &mut out,
        0xE0,
        b"JFIF\0\x01\x01\x00\x00\x01\x00\x01\x00\x00",
    );
    write_dqt(&mut out, 0, &luma_q);
    write_dqt(&mut out, 1, &chroma_q);

    let mut sof = Vec::with_capacity(15);
    sof.push(8); // sample precision
    sof.extend_from_slice(&(image.height() as u16).to_be_bytes());
    sof.extend_from_slice(&(image.width() as u16).to_be_bytes());
    sof.push(3); // components
    sof.extend_from_slice(&[1, 0x11, 0]);
    sof.extend_from_slice(&[2, 0x11, 1]);
    sof.extend_from_slice(&[3, 0x11, 1]);
    push_segment(&mut out, 0xC0, &sof);

    write_dht(&mut out, 0, 0, &DC_LUMA_BITS, &DC_VALUES);
    write_dht(&mut out, 1, 0, &AC_LUMA_BITS, &AC_LUMA_VALUES);
    write_dht(&mut out, 0, 1, &DC_CHROMA_BITS, &DC_VALUES);
    write_dht(&mut out, 1, 1, &AC_CHROMA_BITS, &AC_CHROMA_VALUES);

    let sos = [3u8, 1, 0x00, 2, 0x11, 3, 0x11, 0, 63, 0];
    push_segment(&mut out, 0xDA, &sos);

    let width = image.width() as usize;
    let height = image.height() as usize;
    let data = image.data();
    let blocks_x = width.div_ceil(8);
    let blocks_y = height.div_ceil(8);
    let mut writer = JpegWriter::new(width * height / 3);
    let mut prev_dc = [0i32; 3];
    let mut pixels = [0f32; 64];

    for by in 0..blocks_y {
        for bx in 0..blocks_x {
            for (component, prev) in prev_dc.iter_mut().enumerate() {
                for py in 0..8 {
                    let y = (by * 8 + py).min(height - 1);
                    for px in 0..8 {
                        let x = (bx * 8 + px).min(width - 1);
                        let p = (y * width + x) * 3;
                        let r = i32::from(data[p]);
                        let g = i32::from(data[p + 1]);
                        let b = i32::from(data[p + 2]);
                        let value = match component {
                            0 => (77 * r + 150 * g + 29 * b + 128) >> 8,
                            1 => ((-43 * r - 85 * g + 128 * b + 128) >> 8) + 128,
                            _ => ((128 * r - 107 * g - 21 * b + 128) >> 8) + 128,
                        };
                        pixels[py * 8 + px] = (value - 128) as f32;
                    }
                }
                let quant = if component == 0 { &luma_q } else { &chroma_q };
                let coeffs = dct_quantize(&pixels, &basis, quant);
                let (dc, ac) = if component == 0 {
                    (&dc_luma, &ac_luma)
                } else {
                    (&dc_chroma, &ac_chroma)
                };
                encode_block(&mut writer, &coeffs, dc, ac, prev);
            }
        }
    }
    writer.flush();
    out.extend_from_slice(&writer.out);
    push_marker(&mut out, 0xD9); // EOI
    Ok(out)
}
