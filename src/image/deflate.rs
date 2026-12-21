//! Minimal DEFLATE (fixed Huffman + LZ77), zlib wrapper, CRC-32 and Adler-32.
//!
//! PNG only needs a zlib stream; implementing it here keeps the crate dependency-free and
//! deterministic while still compressing real screenshots.

const WINDOW_SIZE: usize = 32_768;
const WINDOW_MASK: usize = WINDOW_SIZE - 1;
const HASH_SIZE: usize = 32_768;
const HASH_MASK: usize = HASH_SIZE - 1;
const MIN_MATCH: usize = 3;
const MAX_MATCH: usize = 258;
const MAX_CHAIN: usize = 32;

const LEN_BASE: [u16; 29] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131,
    163, 195, 227, 258,
];
const LEN_EXTRA: [u8; 29] = [
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
];
const DIST_BASE: [u16; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
    2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
];
const DIST_EXTRA: [u8; 30] = [
    0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13,
    13,
];

struct BitWriter {
    out: Vec<u8>,
    buffer: u32,
    bits: u8,
}

impl BitWriter {
    fn with_capacity(cap: usize) -> Self {
        Self {
            out: Vec::with_capacity(cap),
            buffer: 0,
            bits: 0,
        }
    }

    fn write_bit(&mut self, bit: u8) {
        if bit != 0 {
            self.buffer |= 1u32 << self.bits;
        }
        self.bits += 1;
        if self.bits == 8 {
            self.out.push(self.buffer as u8);
            self.buffer = 0;
            self.bits = 0;
        }
    }

    /// Write a raw integer bit field least-significant bit first (DEFLATE extra bits).
    fn write_bits(&mut self, value: u32, count: u8) {
        for i in 0..count {
            self.write_bit(((value >> i) & 1) as u8);
        }
    }

    /// Write a canonical Huffman code most-significant bit first.
    fn write_huffman(&mut self, code: u32, count: u8) {
        for i in (0..count).rev() {
            self.write_bit(((code >> i) & 1) as u8);
        }
    }

    fn finish(mut self) -> Vec<u8> {
        if self.bits > 0 {
            self.out.push(self.buffer as u8);
        }
        self.out
    }
}

fn fixed_code(symbol: u16) -> (u32, u8) {
    match symbol {
        0..=143 => (0x30 + u32::from(symbol), 8),
        144..=255 => (0x190 + u32::from(symbol - 144), 9),
        256..=279 => (u32::from(symbol - 256), 7),
        280..=287 => (0xC0 + u32::from(symbol - 280), 8),
        _ => unreachable!("fixed Huffman symbol out of range"),
    }
}

fn emit_literal(writer: &mut BitWriter, byte: u8) {
    let (code, len) = fixed_code(u16::from(byte));
    writer.write_huffman(code, len);
}

fn emit_length_distance(writer: &mut BitWriter, length: usize, distance: usize) {
    let li = LEN_BASE
        .iter()
        .rposition(|&base| usize::from(base) <= length)
        .expect("length >= 3");
    let (code, len) = fixed_code(257 + li as u16);
    writer.write_huffman(code, len);
    writer.write_bits((length - usize::from(LEN_BASE[li])) as u32, LEN_EXTRA[li]);

    let di = DIST_BASE
        .iter()
        .rposition(|&base| usize::from(base) <= distance)
        .expect("distance >= 1");
    writer.write_huffman(di as u32, 5);
    writer.write_bits(
        (distance - usize::from(DIST_BASE[di])) as u32,
        DIST_EXTRA[di],
    );
}

fn hash3(data: &[u8], pos: usize) -> usize {
    let h = (data[pos] as usize).wrapping_mul(251)
        ^ (data[pos + 1] as usize).wrapping_mul(17)
        ^ (data[pos + 2] as usize);
    (h.wrapping_mul(0x9E37_79B1) >> 17) & HASH_MASK
}

fn insert_position(data: &[u8], pos: usize, head: &mut [u32], prev: &mut [u32]) {
    if pos + 2 >= data.len() {
        return;
    }
    let h = hash3(data, pos);
    prev[pos & WINDOW_MASK] = head[h];
    head[h] = pos as u32;
}

fn find_match(data: &[u8], pos: usize, head: &[u32], prev: &[u32]) -> (usize, usize) {
    if pos + MIN_MATCH > data.len() {
        return (0, 0);
    }
    let max_len = (data.len() - pos).min(MAX_MATCH);
    let mut candidate = head[hash3(data, pos)];
    let mut best_len = 0usize;
    let mut best_dist = 0usize;
    let mut chain = 0usize;
    while candidate != u32::MAX && chain < MAX_CHAIN {
        let c = candidate as usize;
        if c >= pos {
            break;
        }
        let dist = pos - c;
        if dist > WINDOW_SIZE {
            break;
        }
        if data[c] == data[pos] && data[c + 1] == data[pos + 1] && data[c + 2] == data[pos + 2] {
            let mut len = 3;
            while len < max_len && data[c + len] == data[pos + len] {
                len += 1;
            }
            if len > best_len {
                best_len = len;
                best_dist = dist;
                if len == max_len {
                    break;
                }
            }
        }
        candidate = prev[c & WINDOW_MASK];
        chain += 1;
    }
    (best_len, best_dist)
}

/// Compress `data` as a single final fixed-Huffman DEFLATE block.
fn deflate(data: &[u8]) -> Vec<u8> {
    let mut writer = BitWriter::with_capacity(data.len() / 2 + 16);
    // BFINAL=1, BTYPE=01 (fixed Huffman).
    writer.write_bits(0b011, 3);
    if data.len() > u32::MAX as usize {
        // The caller limits image sizes far below 4 GiB; still keep the invariant explicit.
        emit_literal(&mut writer, 0);
        let (code, len) = fixed_code(256);
        writer.write_huffman(code, len);
        return writer.finish();
    }
    let mut head = vec![u32::MAX; HASH_SIZE];
    let mut prev = vec![u32::MAX; WINDOW_SIZE];
    let mut pos = 0usize;
    while pos < data.len() {
        let (len, dist) = find_match(data, pos, &head, &prev);
        if len >= MIN_MATCH {
            emit_length_distance(&mut writer, len, dist);
            let end = (pos + len).min(data.len());
            for p in pos..end {
                insert_position(data, p, &mut head, &mut prev);
            }
            pos = end;
        } else {
            emit_literal(&mut writer, data[pos]);
            insert_position(data, pos, &mut head, &mut prev);
            pos += 1;
        }
    }
    let (end_code, end_len) = fixed_code(256);
    writer.write_huffman(end_code, end_len);
    writer.finish()
}

/// Wrap raw DEFLATE data in a valid zlib stream (CMF/FLG + payload + Adler-32).
pub(crate) fn zlib_compress(data: &[u8]) -> Vec<u8> {
    let compressed = deflate(data);
    let mut out = Vec::with_capacity(compressed.len() + 6);
    out.extend_from_slice(&[0x78, 0x01]);
    out.extend_from_slice(&compressed);
    out.extend_from_slice(&adler32(data).to_be_bytes());
    out
}

pub(crate) fn crc32(data: &[u8]) -> u32 {
    let mut table = [0u32; 256];
    for (i, slot) in table.iter_mut().enumerate() {
        let mut c = i as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 {
                0xEDB8_8320 ^ (c >> 1)
            } else {
                c >> 1
            };
        }
        *slot = c;
    }
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc = table[((crc ^ u32::from(b)) & 0xFF) as usize] ^ (crc >> 8);
    }
    crc ^ 0xFFFF_FFFF
}

pub(crate) fn adler32(data: &[u8]) -> u32 {
    const MOD: u32 = 65_521;
    let mut a = 1u32;
    let mut b = 0u32;
    for chunk in data.chunks(5552) {
        for &byte in chunk {
            a += u32::from(byte);
            b += a;
        }
        a %= MOD;
        b %= MOD;
    }
    (b << 16) | a
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checksum_reference_vectors() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        assert_eq!(adler32(b"Wikipedia"), 0x11E6_0398);
    }

    #[test]
    fn zlib_wrapper_has_valid_header_and_trailer() {
        let src = b"abcabcabcabc-rsre-screenshot";
        let z = zlib_compress(src);
        assert_eq!(z[0], 0x78);
        assert_eq!(z[1], 0x01);
        assert_eq!(
            u32::from_be_bytes(z[z.len() - 4..].try_into().unwrap()),
            adler32(src)
        );
        // Re-run with repeated bytes to exercise LZ77 matches and fixed Huffman codes.
        let repeated = vec![0x5Au8; 4096];
        let rz = zlib_compress(&repeated);
        assert!(rz.len() < repeated.len());
    }
}
