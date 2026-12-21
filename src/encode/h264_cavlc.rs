//! CAVLC residual block encoder for H.264 blocks (ITU-T H.264 9.2).
//!
//! Supports standard 4x4 luma blocks / 15-coefficient chroma AC blocks and the dedicated
//! 4-coefficient chroma DC block syntax. Numeric code tables are from ITU-T H.264.

use crate::encode::bitstream::BitWriter;
use crate::error::{ErrorCode, Result, RsreError};

struct ScanData {
    tc: usize,
    t1: usize,
    levels: [i32; 16],
    runs: [u8; 16],
    total_zeros: u32,
}

impl ScanData {
    fn build(coeff_zz: &[i32], max_coeff: usize) -> Self {
        let mut levels = [0i32; 16];
        let mut runs = [0u8; 16];
        let mut tc = 0usize;
        let mut total_zeros = 0u32;
        let mut last = max_coeff as i32 - 1;
        while last >= 0 && coeff_zz[last as usize] == 0 {
            last -= 1;
        }
        while last >= 0 {
            let level = coeff_zz[last as usize];
            last -= 1;
            let mut zeros = 0u32;
            while last >= 0 && coeff_zz[last as usize] == 0 {
                zeros += 1;
                last -= 1;
            }
            levels[tc] = level;
            runs[tc] = zeros.min(15) as u8;
            total_zeros += zeros;
            tc += 1;
        }
        let mut t1 = 0usize;
        while t1 < tc.min(3) && levels[t1].abs() == 1 {
            t1 += 1;
        }
        Self {
            tc,
            t1,
            levels,
            runs,
            total_zeros,
        }
    }
}

fn write_token_and_signs(
    w: &mut BitWriter,
    token_len: u8,
    token_bits: u8,
    data: &ScanData,
) -> Result<()> {
    if token_len == 0 || token_len > 16 {
        return Err(RsreError::encode(
            ErrorCode::EncoderFailed,
            format!(
                "invalid CAVLC coeff_token index tc={} t1={}",
                data.tc, data.t1
            ),
        ));
    }
    w.write_bits(token_bits as u32, token_len);
    for &level in data.levels.iter().take(data.t1) {
        w.write_bit(u8::from(level < 0));
    }
    Ok(())
}

fn write_levels(w: &mut BitWriter, data: &ScanData) -> Result<()> {
    if data.tc == data.t1 {
        return Ok(());
    }
    let mut suffix_length = if data.tc > 10 && data.t1 < 3 { 1 } else { 0 };
    for (i, &val) in data.levels.iter().enumerate().take(data.tc).skip(data.t1) {
        // Map signed level to the non-negative levelCode used by CAVLC.
        let mut code = (val - 1) * 2;
        let sign_mask = code >> 31;
        code = (code ^ sign_mask) + (sign_mask << 1);
        if i == data.t1 && data.t1 < 3 {
            code -= 2;
        }
        if code < 0 {
            return Err(RsreError::encode(
                ErrorCode::EncoderFailed,
                "negative CAVLC levelCode after adjustment",
            ));
        }
        let mut prefix = code >> suffix_length;
        let mut suffix_size = suffix_length;
        let mut suffix = code - (prefix << suffix_length);
        if (14..30).contains(&prefix) && suffix_length == 0 {
            prefix = 14;
            suffix = code - 14;
            suffix_size = 4;
        } else if prefix >= 15 {
            prefix = 15;
            suffix = code - (15 << suffix_length);
            if suffix_length == 0 {
                suffix -= 15;
            }
            suffix_size = 12;
            if !(0..(1 << 12)).contains(&suffix) {
                return Err(RsreError::encode(
                    ErrorCode::EncoderFailed,
                    "CAVLC level suffix exceeds the 12-bit Baseline limit",
                ));
            }
        }
        w.write_zeros(prefix as usize);
        w.write_bit(1);
        if suffix_size > 0 {
            w.write_bits(suffix as u32, suffix_size as u8);
        }
        if suffix_length == 0 {
            suffix_length = 1;
        }
        let threshold = 3 << (suffix_length - 1);
        if (val > threshold || val < -threshold) && suffix_length < 6 {
            suffix_length += 1;
        }
    }
    Ok(())
}

fn write_runs(w: &mut BitWriter, data: &ScanData) -> Result<()> {
    let mut zeros_left = data.total_zeros;
    for &raw_run in data.runs.iter().take(data.tc.saturating_sub(1)) {
        if zeros_left == 0 {
            break;
        }
        let run = raw_run as usize;
        if run > zeros_left as usize {
            return Err(RsreError::encode(
                ErrorCode::EncoderFailed,
                "CAVLC run_before exceeds zeros_left",
            ));
        }
        let table_row = if zeros_left <= 6 {
            (zeros_left as usize).saturating_sub(1)
        } else {
            6
        };
        let run_len = RUN_LEN[table_row][run];
        let run_bits = RUN_BITS[table_row][run];
        if run_len == 0 {
            return Err(RsreError::encode(
                ErrorCode::EncoderFailed,
                format!("invalid CAVLC run table index zeros_left={zeros_left} run={run}"),
            ));
        }
        w.write_bits(run_bits as u32, run_len);
        zeros_left -= run as u32;
    }
    // Any zeros_left that remains belongs to the lowest-frequency coefficient, whose
    // run_before value is implied and not coded in the bitstream.
    let _ = zeros_left;
    Ok(())
}

/// Encode a standard CAVLC block: luma (max_coeff = 16) or chroma AC (max_coeff = 15).
/// `coeff_zz` holds coefficients in zig-zag scan order. `nc` is the predicted neighbour
/// non-zero coefficient count. Returns TotalCoeffs.
pub(crate) fn write_residual_block(
    w: &mut BitWriter,
    coeff_zz: &[i32; 16],
    nc: i32,
    max_coeff: u8,
) -> Result<u8> {
    if max_coeff != 15 && max_coeff != 16 {
        return Err(RsreError::encode(
            ErrorCode::Internal,
            "standard CAVLC block max_coeff must be 15 or 16",
        ));
    }
    let data = ScanData::build(coeff_zz, max_coeff as usize);
    let table = if nc < 2 {
        0
    } else if nc < 4 {
        1
    } else if nc < 8 {
        2
    } else {
        3
    };
    let token_index = data.tc * 4 + data.t1;
    write_token_and_signs(
        w,
        COEFF_TOKEN_LEN[table][token_index],
        COEFF_TOKEN_BITS[table][token_index],
        &data,
    )?;
    if data.tc == 0 {
        return Ok(0);
    }
    write_levels(w, &data)?;
    if data.tc < max_coeff as usize {
        let tz_len = TOTAL_ZEROS_LEN[data.tc][data.total_zeros.min(15) as usize];
        let tz_bits = TOTAL_ZEROS_BITS[data.tc][data.total_zeros.min(15) as usize];
        if tz_len == 0 {
            return Err(RsreError::encode(
                ErrorCode::EncoderFailed,
                format!(
                    "invalid CAVLC total_zeros tc={} tz={}",
                    data.tc, data.total_zeros
                ),
            ));
        }
        w.write_bits(tz_bits as u32, tz_len);
    }
    write_runs(w, &data)?;
    Ok(data.tc as u8)
}

/// Encode a 4:2:0 chroma DC block (2x2 Hadamard coefficients, 4 entries in scan order).
pub(crate) fn write_chroma_dc_residual(w: &mut BitWriter, coeff_zz: &[i32; 4]) -> Result<u8> {
    let data = ScanData::build(coeff_zz, 4);
    let token_index = data.tc * 4 + data.t1;
    write_token_and_signs(
        w,
        CHROMA_DC_COEFF_TOKEN_LEN[token_index],
        CHROMA_DC_COEFF_TOKEN_BITS[token_index],
        &data,
    )?;
    if data.tc == 0 {
        return Ok(0);
    }
    write_levels(w, &data)?;
    if data.tc < 4 {
        let tz_len = CHROMA_DC_TOTAL_ZEROS_LEN[data.tc - 1][data.total_zeros.min(3) as usize];
        let tz_bits = CHROMA_DC_TOTAL_ZEROS_BITS[data.tc - 1][data.total_zeros.min(3) as usize];
        if tz_len == 0 {
            return Err(RsreError::encode(
                ErrorCode::EncoderFailed,
                format!(
                    "invalid chroma DC total_zeros tc={} tz={}",
                    data.tc, data.total_zeros
                ),
            ));
        }
        w.write_bits(tz_bits as u32, tz_len);
    }
    write_runs(w, &data)?;
    Ok(data.tc as u8)
}

const CHROMA_DC_COEFF_TOKEN_LEN: [u8; 20] =
    [2, 0, 0, 0, 6, 1, 0, 0, 6, 6, 3, 0, 6, 7, 7, 6, 6, 8, 8, 7];
const CHROMA_DC_COEFF_TOKEN_BITS: [u8; 20] =
    [1, 0, 0, 0, 7, 1, 0, 0, 4, 6, 1, 0, 3, 3, 2, 5, 2, 3, 2, 0];
const CHROMA_DC_TOTAL_ZEROS_LEN: [[u8; 4]; 3] = [[1, 2, 3, 3], [1, 2, 2, 0], [1, 1, 0, 0]];
const CHROMA_DC_TOTAL_ZEROS_BITS: [[u8; 4]; 3] = [[1, 1, 1, 0], [1, 1, 0, 0], [1, 0, 0, 0]];

const COEFF_TOKEN_LEN: [[u8; 68]; 4] = [
    [
        1, 0, 0, 0, 6, 2, 0, 0, 8, 6, 3, 0, 9, 8, 7, 5, 10, 9, 8, 6, 11, 10, 9, 7, 13, 11, 10, 8,
        13, 13, 11, 9, 13, 13, 13, 10, 14, 14, 13, 11, 14, 14, 14, 13, 15, 15, 14, 14, 15, 15, 15,
        14, 16, 15, 15, 15, 16, 16, 16, 15, 16, 16, 16, 16, 16, 16, 16, 16,
    ],
    [
        2, 0, 0, 0, 6, 2, 0, 0, 6, 5, 3, 0, 7, 6, 6, 4, 8, 6, 6, 4, 8, 7, 7, 5, 9, 8, 8, 6, 11, 9,
        9, 6, 11, 11, 11, 7, 12, 11, 11, 9, 12, 12, 12, 11, 12, 12, 12, 11, 13, 13, 13, 12, 13, 13,
        13, 13, 13, 14, 13, 13, 14, 14, 14, 13, 14, 14, 14, 14,
    ],
    [
        4, 0, 0, 0, 6, 4, 0, 0, 6, 5, 4, 0, 6, 5, 5, 4, 7, 5, 5, 4, 7, 5, 5, 4, 7, 6, 6, 4, 7, 6,
        6, 4, 8, 7, 7, 5, 8, 8, 7, 6, 9, 8, 8, 7, 9, 9, 8, 8, 9, 9, 9, 8, 10, 9, 9, 9, 10, 10, 10,
        10, 10, 10, 10, 10, 10, 10, 10, 10,
    ],
    [
        6, 0, 0, 0, 6, 6, 0, 0, 6, 6, 6, 0, 6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 6,
        6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 6,
        6, 6, 6, 6, 6, 6, 6, 6,
    ],
];
const COEFF_TOKEN_BITS: [[u8; 68]; 4] = [
    [
        1, 0, 0, 0, 5, 1, 0, 0, 7, 4, 1, 0, 7, 6, 5, 3, 7, 6, 5, 3, 7, 6, 5, 4, 15, 6, 5, 4, 11,
        14, 5, 4, 8, 10, 13, 4, 15, 14, 9, 4, 11, 10, 13, 12, 15, 14, 9, 12, 11, 10, 13, 8, 15, 1,
        9, 12, 11, 14, 13, 8, 7, 10, 9, 12, 4, 6, 5, 8,
    ],
    [
        3, 0, 0, 0, 11, 2, 0, 0, 7, 7, 3, 0, 7, 10, 9, 5, 7, 6, 5, 4, 4, 6, 5, 6, 7, 6, 5, 8, 15,
        6, 5, 4, 11, 14, 13, 4, 15, 10, 9, 4, 11, 14, 13, 12, 8, 10, 9, 8, 15, 14, 13, 12, 11, 10,
        9, 12, 7, 11, 6, 8, 9, 8, 10, 1, 7, 6, 5, 4,
    ],
    [
        15, 0, 0, 0, 15, 14, 0, 0, 11, 15, 13, 0, 8, 12, 14, 12, 15, 10, 11, 11, 11, 8, 9, 10, 9,
        14, 13, 9, 8, 10, 9, 8, 15, 14, 13, 13, 11, 14, 10, 12, 15, 10, 13, 12, 11, 14, 9, 12, 8,
        10, 13, 8, 13, 7, 9, 12, 9, 12, 11, 10, 5, 8, 7, 6, 1, 4, 3, 2,
    ],
    [
        3, 0, 0, 0, 0, 1, 0, 0, 4, 5, 6, 0, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21,
        22, 23, 24, 25, 26, 27, 28, 29, 30, 31, 32, 33, 34, 35, 36, 37, 38, 39, 40, 41, 42, 43, 44,
        45, 46, 47, 48, 49, 50, 51, 52, 53, 54, 55, 56, 57, 58, 59, 60, 61, 62, 63,
    ],
];
const TOTAL_ZEROS_LEN: [[u8; 16]; 16] = [
    [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    [1, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 9],
    [3, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 6, 6, 6, 6, 0],
    [4, 3, 3, 3, 4, 4, 3, 3, 4, 5, 5, 6, 5, 6, 0, 0],
    [5, 3, 4, 4, 3, 3, 3, 4, 3, 4, 5, 5, 5, 0, 0, 0],
    [4, 4, 4, 3, 3, 3, 3, 3, 4, 5, 4, 5, 0, 0, 0, 0],
    [6, 5, 3, 3, 3, 3, 3, 3, 4, 3, 6, 0, 0, 0, 0, 0],
    [6, 5, 3, 3, 3, 2, 3, 4, 3, 6, 0, 0, 0, 0, 0, 0],
    [6, 4, 5, 3, 2, 2, 3, 3, 6, 0, 0, 0, 0, 0, 0, 0],
    [6, 6, 4, 2, 2, 3, 2, 5, 0, 0, 0, 0, 0, 0, 0, 0],
    [5, 5, 3, 2, 2, 2, 4, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    [4, 4, 3, 3, 1, 3, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    [4, 4, 2, 1, 3, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    [3, 3, 1, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    [2, 2, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    [1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
];
const TOTAL_ZEROS_BITS: [[u8; 16]; 16] = [
    [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    [1, 3, 2, 3, 2, 3, 2, 3, 2, 3, 2, 3, 2, 3, 2, 1],
    [7, 6, 5, 4, 3, 5, 4, 3, 2, 3, 2, 3, 2, 1, 0, 0],
    [5, 7, 6, 5, 4, 3, 4, 3, 2, 3, 2, 1, 1, 0, 0, 0],
    [3, 7, 5, 4, 6, 5, 4, 3, 3, 2, 2, 1, 0, 0, 0, 0],
    [5, 4, 3, 7, 6, 5, 4, 3, 2, 1, 1, 0, 0, 0, 0, 0],
    [1, 1, 7, 6, 5, 4, 3, 2, 1, 1, 0, 0, 0, 0, 0, 0],
    [1, 1, 5, 4, 3, 3, 2, 1, 1, 0, 0, 0, 0, 0, 0, 0],
    [1, 1, 1, 3, 3, 2, 2, 1, 0, 0, 0, 0, 0, 0, 0, 0],
    [1, 0, 1, 3, 2, 1, 1, 1, 0, 0, 0, 0, 0, 0, 0, 0],
    [1, 0, 1, 3, 2, 1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    [0, 1, 1, 2, 1, 3, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    [0, 1, 1, 1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    [0, 1, 1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    [0, 1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    [0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
];
const RUN_LEN: [[u8; 16]; 7] = [
    [1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    [1, 2, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    [2, 2, 2, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    [2, 2, 2, 3, 3, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    [2, 2, 3, 3, 3, 3, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    [2, 3, 3, 3, 3, 3, 3, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    [3, 3, 3, 3, 3, 3, 3, 4, 5, 6, 7, 8, 9, 10, 11, 0],
];
const RUN_BITS: [[u8; 16]; 7] = [
    [1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    [1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    [3, 2, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    [3, 2, 1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    [3, 2, 3, 2, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    [3, 0, 1, 3, 2, 5, 4, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    [7, 6, 5, 4, 3, 2, 1, 1, 1, 1, 1, 1, 1, 1, 1, 0],
];
