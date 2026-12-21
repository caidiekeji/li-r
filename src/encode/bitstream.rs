//! Bit-level H.264 RBSP and NAL helpers.

use crate::error::{ErrorCode, Result, RsreError};

pub(crate) struct BitWriter {
    bytes: Vec<u8>,
    current: u8,
    filled: u8,
}

impl BitWriter {
    pub fn with_capacity(bytes: usize) -> Self {
        Self {
            bytes: Vec::with_capacity(bytes),
            current: 0,
            filled: 0,
        }
    }

    /// Number of bits written so far (used for per-frame rate budgets).
    pub fn bit_len(&self) -> usize {
        self.bytes.len() * 8 + self.filled as usize
    }

    pub fn write_bit(&mut self, bit: u8) {
        self.current = (self.current << 1) | (bit & 1);
        self.filled += 1;
        if self.filled == 8 {
            self.bytes.push(self.current);
            self.current = 0;
            self.filled = 0;
        }
    }

    /// Write the `n` low-order bits of `value`, most significant bit first.
    pub fn write_bits(&mut self, value: u32, n: u8) {
        if n == 0 {
            return;
        }
        let mut remaining = n;
        while remaining > 0 {
            let take = remaining.min(8 - self.filled);
            let shift = remaining - take;
            let mask = if shift >= 32 {
                u32::MAX
            } else {
                (1u32 << take) - 1
            };
            let chunk = ((value >> shift) & mask) as u8;
            let merged = ((self.current as u16) << take) | chunk as u16;
            self.current = merged as u8;
            self.filled += take;
            remaining -= take;
            if self.filled == 8 {
                self.bytes.push(self.current);
                self.current = 0;
                self.filled = 0;
            }
        }
    }

    pub fn write_zeros(&mut self, n: usize) {
        for _ in 0..n {
            self.write_bit(0);
        }
    }

    /// Unsigned Exp-Golomb code.
    pub fn write_ue(&mut self, value: u32) {
        let code = value as u64 + 1;
        let bits = 64 - code.leading_zeros();
        self.write_zeros((bits - 1) as usize);
        if bits <= 32 {
            self.write_bits(code as u32, bits as u8);
        } else {
            // Values needing >31 significant bits are never produced by this encoder, but
            // handle them without truncation just in case.
            let n = bits as u8;
            let shift = bits - 32;
            self.write_bits((code >> shift) as u32, n - 32);
            self.write_bits((code & 0xffff_ffff) as u32, 32);
        }
    }

    /// Signed Exp-Golomb code (mapping 0,1,-1,2,-2... to 0,1,2,3,4...).
    pub fn write_se(&mut self, value: i32) {
        let code = if value <= 0 {
            (-(value as i64) * 2) as u32
        } else {
            (value as i64 * 2 - 1) as u32
        };
        self.write_ue(code);
    }

    /// Align to byte with `rbsp_trailing_bits` (stop bit + zeros).
    pub fn finish(mut self) -> Vec<u8> {
        self.write_bit(1);
        while self.filled != 0 {
            self.write_bit(0);
        }
        self.bytes
    }
}

/// Insert emulation-prevention bytes (`00 00 03`) into a NAL unit (header included).
pub(crate) fn escape_nal(raw: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(raw.len() + raw.len() / 64 + 8);
    let mut zeros = 0u8;
    for &byte in raw {
        if zeros >= 2 && byte <= 3 {
            out.push(3);
            zeros = 0;
        }
        out.push(byte);
        if byte == 0 {
            zeros += 1;
        } else {
            zeros = 0;
        }
    }
    out
}

/// Build a NAL unit: header byte + escaped RBSP.
pub(crate) fn make_nal(header: u8, rbsp: &[u8]) -> Vec<u8> {
    let mut raw = Vec::with_capacity(rbsp.len() + 1);
    raw.push(header);
    raw.extend_from_slice(rbsp);
    escape_nal(&raw)
}

/// Length-prefixed (AVCC) access unit.
pub(crate) fn avcc_nalus(nalus: &[Vec<u8>]) -> Result<Vec<u8>> {
    let total: usize = nalus.iter().map(|n| n.len() + 4).sum();
    let mut out = Vec::with_capacity(total);
    for nal in nalus {
        let len = u32::try_from(nal.len()).map_err(|_| {
            RsreError::encode(
                ErrorCode::EncoderFailed,
                "NAL unit exceeds 4 GiB AVCC limit",
            )
        })?;
        out.extend_from_slice(&len.to_be_bytes());
        out.extend_from_slice(nal);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exp_golomb_known_codes() {
        let mut w = BitWriter::with_capacity(8);
        w.write_ue(0); // 1
        w.write_ue(1); // 010
        w.write_ue(2); // 011
        w.write_se(0); // 1
        w.write_se(1); // 010
        w.write_se(-1); // 011
        let bytes = w.finish();
        // 1 010 011 1 010 011 1(trailing) + zeros = 10100111 01001110
        assert_eq!(bytes, vec![0xa7, 0x4e]);
    }

    #[test]
    fn emulation_prevention_is_inserted_after_two_zero_bytes() {
        let raw = [0x65, 0, 0, 0, 1, 0, 0, 3, 9];
        assert_eq!(escape_nal(&raw), vec![0x65, 0, 0, 3, 0, 1, 0, 0, 3, 3, 9]);
    }

    #[test]
    fn avcc_prefixes_lengths_big_endian() {
        let out = avcc_nalus(&[vec![1, 2, 3], vec![4]]).unwrap();
        assert_eq!(out, vec![0, 0, 0, 3, 1, 2, 3, 0, 0, 0, 1, 4]);
    }
}
