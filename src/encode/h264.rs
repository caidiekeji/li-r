//! Self-developed H.264 Baseline encoder (8-bit 4:2:0, CAVLC, no B-frames, normative in-loop deblocking).
//!
//! Keyframes use I_Intra16x16 prediction with the 4x4 integer DCT/Hadamard and CAVLC. P
//! frames use multi-scale integer motion search, P_Skip and P_L0_16x16 luma/chroma motion
//! compensation, the 4x4 integer transform/quantization and CAVLC. The encoder keeps a
//! reconstructed reference frame that matches the decoder bit-exactly.

use std::collections::VecDeque;

use crate::config::{VideoCodec, VideoProfile};
use crate::convert::bgra_to_nv12;
use crate::encode::bitstream::{avcc_nalus, make_nal, BitWriter};
use crate::encode::h264_cavlc::{write_chroma_dc_residual, write_residual_block};
use crate::encode::{EncodedPacket, VideoEncoder, VideoEncoderConfig};
use crate::error::{ErrorCode, Result, RsreError};
use crate::frame::{FrameFormat, NormalizedFrame};
use crate::time::{MediaDuration, MediaTime};

const ZIGZAG: [usize; 16] = [0, 1, 4, 8, 5, 2, 3, 6, 9, 12, 13, 10, 7, 11, 14, 15];

/// Forward core transform matrix C (4x4 integer transform).
const CORE: [[i32; 4]; 4] = [[1, 1, 1, 1], [2, 1, -1, -2], [1, -1, -1, 1], [1, -2, 2, -1]];

const QUANT_COEF: [[i32; 3]; 6] = [
    [13107, 8066, 5243],
    [11916, 7490, 4660],
    [10082, 6554, 4194],
    [9362, 5825, 3647],
    [8192, 5243, 3355],
    [7282, 4559, 2893],
];

const DEQUANT_COEF: [[i32; 3]; 6] = [
    [10, 13, 16],
    [11, 14, 18],
    [13, 16, 20],
    [14, 18, 23],
    [16, 20, 25],
    [18, 23, 29],
];

fn transform_forward(block: &[i32; 16]) -> [i32; 16] {
    // temp = C * block
    let mut temp = [0i32; 16];
    for i in 0..4 {
        for j in 0..4 {
            let mut sum = 0i32;
            for k in 0..4 {
                sum += CORE[i][k] * block[k * 4 + j];
            }
            temp[i * 4 + j] = sum;
        }
    }
    // out = temp * C^T
    let mut out = [0i32; 16];
    for i in 0..4 {
        for j in 0..4 {
            let mut sum = 0i32;
            for k in 0..4 {
                sum += temp[i * 4 + k] * CORE[j][k];
            }
            out[i * 4 + j] = sum;
        }
    }
    out
}

fn mb_pos(i: usize, j: usize) -> usize {
    let mut pos = 0;
    if i & 1 != 0 {
        pos += 1;
    }
    if j & 1 != 0 {
        pos += 1;
    }
    pos
}

/// Quantize one transform coefficient using the flat scaling matrix.
fn quantize_coeff(coeff: i32, qp: i32, pos: usize) -> i32 {
    let q = qp as usize % 6;
    let qbits = 15 + qp / 6;
    let f = (1i32 << qbits) / 6;
    let abs = coeff.abs() as i64;
    let level = ((abs * QUANT_COEF[q][pos] as i64 + f as i64) >> qbits) as i32;
    if coeff < 0 {
        -level
    } else {
        level
    }
}

/// Dequantize a level; matches the standard flat scaling matrix exactly.
fn dequantize_coeff(level: i32, qp: i32, pos: usize) -> i32 {
    let q = qp as usize % 6;
    (level * DEQUANT_COEF[q][pos]) << (qp / 6)
}

/// Normative H.264 inverse 4x4 transform plus final rounding. Mirrors the decoder's
/// butterfly order and shifts so the encoder reference is bit-exact with conforming decoders.
fn idct_residual(block: &mut [i32; 16]) -> [i32; 16] {
    block[0] += 32;
    for i in 0..4 {
        let b0 = block[i];
        let b1 = block[i + 4];
        let b2 = block[i + 8];
        let b3 = block[i + 12];
        let z0 = b0 + b2;
        let z1 = b0 - b2;
        let z2 = (b1 >> 1) - b3;
        let z3 = b1 + (b3 >> 1);
        block[i] = z0 + z3;
        block[i + 4] = z1 + z2;
        block[i + 8] = z1 - z2;
        block[i + 12] = z0 - z3;
    }
    let mut out = [0i32; 16];
    for i in 0..4 {
        let b0 = block[4 * i];
        let b1 = block[4 * i + 1];
        let b2 = block[4 * i + 2];
        let b3 = block[4 * i + 3];
        let z0 = b0 + b2;
        let z1 = b0 - b2;
        let z2 = (b1 >> 1) - b3;
        let z3 = b1 + (b3 >> 1);
        out[4 * i] = (z0 + z3) >> 6;
        out[4 * i + 1] = (z1 + z2) >> 6;
        out[4 * i + 2] = (z1 - z2) >> 6;
        out[4 * i + 3] = (z0 - z3) >> 6;
    }
    out
}

fn add_residual(recon: &mut [u8], base: usize, stride: usize, residual: &[i32; 16]) {
    for y in 0..4 {
        for x in 0..4 {
            let idx = base + y * stride + x;
            let value = recon[idx] as i32 + residual[y * 4 + x];
            recon[idx] = value.clamp(0, 255) as u8;
        }
    }
}

/// Forward transform a 4x4 residual and quantize it. Returns quantized raster levels.
fn forward_quantize(
    src: &[u8],
    recon: &[u8],
    base: usize,
    stride: usize,
    qp: i32,
) -> ([i32; 16], [i32; 16]) {
    let mut residual = [0i32; 16];
    for y in 0..4 {
        for x in 0..4 {
            let idx = base + y * stride + x;
            residual[y * 4 + x] = src[idx] as i32 - recon[idx] as i32;
        }
    }
    let coeffs = transform_forward(&residual);
    let mut levels = [0i32; 16];
    for y in 0..4 {
        for x in 0..4 {
            levels[y * 4 + x] = quantize_coeff(coeffs[y * 4 + x], qp, mb_pos(y, x));
        }
    }
    (coeffs, levels)
}

/// Transform, quantize and reconstruct one luma 4x4 block. Returns zig-zag levels.
fn code_luma_block(src: &[u8], recon: &mut [u8], base: usize, stride: usize, qp: i32) -> [i32; 16] {
    let (_coeffs, levels) = forward_quantize(src, recon, base, stride, qp);
    let mut dq = [0i32; 16];
    let mut zz = [0i32; 16];
    for y in 0..4 {
        for x in 0..4 {
            let pos = y * 4 + x;
            dq[pos] = dequantize_coeff(levels[pos], qp, mb_pos(y, x));
        }
    }
    let residual = idct_residual(&mut dq);
    add_residual(recon, base, stride, &residual);
    for k in 0..16 {
        zz[k] = levels[ZIGZAG[k]];
    }
    zz
}

/// H.264 chroma QP mapping (Table 8-15) for 8-bit 4:2:0 with zero chroma_qp_index_offset.
fn chroma_qp(qp: i32) -> i32 {
    const ABOVE_29: [i32; 22] = [
        29, 30, 31, 32, 32, 33, 34, 34, 35, 35, 36, 36, 37, 37, 37, 38, 38, 38, 39, 39, 39, 39,
    ];
    if qp < 30 {
        qp
    } else {
        ABOVE_29[(qp - 30).clamp(0, 21) as usize]
    }
}

struct ChromaPlaneResidual {
    /// 2x2 Hadamard DC levels in order TL, TR, BL, BR.
    dc: [i32; 4],
    /// Four AC blocks; index 0..14 are AC coefficients in zig-zag order, index 15 is zero.
    ac_zz: [[i32; 16]; 4],
    nonzero: bool,
}

/// Transform, quantize and reconstruct one 8x8 chroma macroblock plane (four 4x4 blocks).
fn code_chroma_plane(
    src: &[u8],
    recon: &mut [u8],
    mb_base: usize,
    stride: usize,
    qp_c: i32,
) -> ChromaPlaneResidual {
    let mut ac_levels = [[0i32; 16]; 4];
    let mut dc_forward = [0i32; 4];
    for b in 0..4 {
        let bx = b & 1;
        let by = b >> 1;
        let base = mb_base + by * 4 * stride + bx * 4;
        let (w, mut levels) = forward_quantize(src, recon, base, stride, qp_c);
        levels[0] = 0; // DC is quantized separately through the 2x2 Hadamard
        dc_forward[b] = w[0];
        ac_levels[b] = levels;
    }

    // 2x2 Hadamard transform of the four DC coefficients.
    let d0 = dc_forward[0];
    let d1 = dc_forward[1];
    let d2 = dc_forward[2];
    let d3 = dc_forward[3];
    let hadamard = [
        d0 + d1 + d2 + d3,
        d0 - d1 + d2 - d3,
        d0 + d1 - d2 - d3,
        d0 - d1 - d2 + d3,
    ];
    let q = qp_c as usize % 6;
    let shift = qp_c / 6;
    let qbits_dc = 16 + shift;
    let f_dc = (1i32 << qbits_dc) / 6;
    let mut dc = [0i32; 4];
    for k in 0..4 {
        let abs = hadamard[k].abs() as i64;
        let level = ((abs * QUANT_COEF[q][0] as i64 + f_dc as i64) >> qbits_dc) as i32;
        dc[k] = if hadamard[k] < 0 { -level } else { level };
    }

    // Inverse 2x2 Hadamard and dequantization, matching conforming decoders.
    let qmul = (DEQUANT_COEF[q][0] as i64) * 64 * (1i64 << shift);
    let (l0, l1, l2, l3) = (dc[0] as i64, dc[1] as i64, dc[2] as i64, dc[3] as i64);
    let e = l0 - l1;
    let a = l0 + l1;
    let b = l2 - l3;
    let c = l2 + l3;
    let block_dc = [
        (((a + c) * qmul) >> 7) as i32,
        (((e + b) * qmul) >> 7) as i32,
        (((a - c) * qmul) >> 7) as i32,
        (((e - b) * qmul) >> 7) as i32,
    ];

    let mut ac_zz = [[0i32; 16]; 4];
    let mut nonzero = dc.iter().any(|&v| v != 0);
    for b in 0..4 {
        let bx = b & 1;
        let by = b >> 1;
        let base = mb_base + by * 4 * stride + bx * 4;
        let levels = ac_levels[b];
        if levels.iter().any(|&v| v != 0) {
            nonzero = true;
        }
        let mut dq = [0i32; 16];
        dq[0] = block_dc[b];
        for y in 0..4 {
            for x in 0..4 {
                let pos = y * 4 + x;
                if pos != 0 {
                    dq[pos] = dequantize_coeff(levels[pos], qp_c, mb_pos(y, x));
                }
            }
        }
        let residual = idct_residual(&mut dq);
        add_residual(recon, base, stride, &residual);
        for k in 1..16 {
            ac_zz[b][k - 1] = levels[ZIGZAG[k]];
        }
    }

    ChromaPlaneResidual { dc, ac_zz, nonzero }
}

/// Pick a starting QP from the bits-per-pixel budget so high resolutions/low bitrates
/// do not spend the first frames at a low QP before feedback converges.
fn initial_qp(bitrate_bps: u32, width: u32, height: u32, fps: u32) -> i32 {
    let bpp = bitrate_bps as f64 / (width as f64 * height as f64 * fps as f64);
    if bpp >= 0.25 {
        26
    } else if bpp >= 0.12 {
        30
    } else if bpp >= 0.06 {
        34
    } else if bpp >= 0.03 {
        38
    } else if bpp >= 0.015 {
        42
    } else {
        46
    }
}

fn level_for_mb_count(mb_w: u32, mb_h: u32, fps: u32) -> u8 {
    let frame_size = mb_w as u64 * mb_h as u64;
    let mb_per_sec = frame_size * fps as u64;
    if frame_size <= 3600 && mb_per_sec <= 108_000 {
        31
    } else if frame_size <= 5120 && mb_per_sec <= 216_000 {
        32
    } else if frame_size <= 8192 && mb_per_sec <= 245_760 {
        40
    } else if frame_size <= 8704 && mb_per_sec <= 522_240 {
        42
    } else if frame_size <= 36_864 && mb_per_sec <= 983_040 {
        51
    } else if frame_size <= 36_864 && mb_per_sec <= 2_073_600 {
        52
    } else {
        62
    }
}

pub struct H264Encoder {
    config: Option<VideoEncoderConfig>,
    width: u32,
    height: u32,
    mb_w: u32,
    mb_h: u32,
    padded_w: usize,
    padded_h: usize,
    chroma_w: usize,
    chroma_h: usize,
    fps: u32,
    bitrate_bps: u32,
    rate_debt_bits: i64,
    keyframe_interval_ns: u64,
    sps: Vec<u8>,
    pps: Vec<u8>,
    avcc: Vec<u8>,
    // Source frame in padded planar YUV.
    cur_y: Vec<u8>,
    cur_u: Vec<u8>,
    cur_v: Vec<u8>,
    // Previous source luma, used for scene-cut detection independent of coding loss.
    prev_src_y: Vec<u8>,
    // Reconstructed reference frame in padded planar YUV.
    // Reconstructed current frame (also prediction scratch before residual coding).
    rec_y: Vec<u8>,
    rec_u: Vec<u8>,
    rec_v: Vec<u8>,
    // Previous reconstructed frame used as the inter reference picture.
    ref_y: Vec<u8>,
    ref_u: Vec<u8>,
    ref_v: Vec<u8>,
    // Per-macroblock motion vectors for the current P frame, in quarter-luma units.
    mvs: Vec<(i32, i32)>,
    // Previous P frame's motion vectors, used as temporal motion candidates.
    prev_mvs: Vec<(i32, i32)>,
    // Per-macroblock 4x4 luma non-zero flags for the current P frame (for deblocking bS).
    mb_nz: Vec<[u8; 16]>,
    luma_tc: Vec<u8>,
    cb_tc: Vec<u8>,
    cr_tc: Vec<u8>,
    frame_num: u32,
    frame_index: u64,
    last_keyframe_pts: Option<MediaTime>,
    qp: i32,
    force_keyframe: bool,
    sequence: u64,
    started: bool,
    pending: VecDeque<EncodedPacket>,
}

impl H264Encoder {
    pub fn new() -> Self {
        Self {
            config: None,
            width: 0,
            height: 0,
            mb_w: 0,
            mb_h: 0,
            padded_w: 0,
            padded_h: 0,
            chroma_w: 0,
            chroma_h: 0,
            fps: 30,
            bitrate_bps: 8_000_000,
            rate_debt_bits: 0,
            keyframe_interval_ns: 2_000_000_000,
            sps: Vec::new(),
            pps: Vec::new(),
            avcc: Vec::new(),
            cur_y: Vec::new(),
            cur_u: Vec::new(),
            cur_v: Vec::new(),
            prev_src_y: Vec::new(),
            rec_y: Vec::new(),
            rec_u: Vec::new(),
            rec_v: Vec::new(),
            ref_y: Vec::new(),
            ref_u: Vec::new(),
            ref_v: Vec::new(),
            mvs: Vec::new(),
            prev_mvs: Vec::new(),
            mb_nz: Vec::new(),
            luma_tc: Vec::new(),
            cb_tc: Vec::new(),
            cr_tc: Vec::new(),
            frame_num: 0,
            frame_index: 0,
            last_keyframe_pts: None,
            qp: 26,
            force_keyframe: false,
            sequence: 0,
            started: false,
            pending: VecDeque::new(),
        }
    }

    /// Encode one frame and return the produced packet(s). Used by `submit`.
    pub fn encode_frame(&mut self, frame: &NormalizedFrame) -> Result<Vec<EncodedPacket>> {
        if self.config.is_none() {
            return Err(RsreError::encode(
                ErrorCode::EncoderInit,
                "encoder must be configured before submitting frames",
            ));
        }
        frame.validate()?;
        self.load_source(frame)?;

        let interval_elapsed = match self.last_keyframe_pts {
            None => true,
            Some(last) => {
                frame.pts.as_nanos().saturating_sub(last.as_nanos()) >= self.keyframe_interval_ns
            }
        };
        // Abrupt scene changes (e.g. switching windows) must not be predicted from the old
        // scene: a P-frame at capped QP leaves long-lived block/ghost artifacts. Compare the
        // current source against the previous *source* (not the possibly rate-capped
        // reconstruction, which would otherwise trigger a self-reinforcing IDR loop).
        let scene_cut = self.started && !self.force_keyframe && self.is_scene_cut();
        let is_keyframe = self.force_keyframe || !self.started || interval_elapsed || scene_cut;
        self.force_keyframe = false;
        self.started = true;

        let packet = if is_keyframe {
            self.encode_idr(frame.pts)?
        } else {
            self.encode_p(frame.pts)?
        };
        self.prev_src_y.copy_from_slice(&self.cur_y);
        self.frame_index += 1;
        Ok(vec![packet])
    }

    /// Sample the frame on a 4x4 luma grid and treat it as a scene cut when more than a third
    /// of the samples changed by more than 24 code values. Slow motion and small UI updates
    /// stay well below both thresholds; full-window switches exceed them.
    fn is_scene_cut(&self) -> bool {
        let step = 4usize;
        let mut changed = 0usize;
        let mut total = 0usize;
        let w = self.width as usize;
        let h = self.height as usize;
        for y in (0..h).step_by(step) {
            let row = y * self.padded_w;
            for x in (0..w).step_by(step) {
                let d = (self.cur_y[row + x] as i32 - self.prev_src_y[row + x] as i32).abs();
                if d > 24 {
                    changed += 1;
                }
                total += 1;
            }
        }
        total > 0 && changed * 100 >= total * 35
    }

    fn build_parameter_sets(&mut self) -> Result<()> {
        let mb_w = self.mb_w;
        let mb_h = self.mb_h;
        let crop_right_px = self.padded_w - self.width as usize;
        let crop_bottom_px = self.padded_h - self.height as usize;
        if crop_right_px % 2 != 0 || crop_bottom_px % 2 != 0 {
            return Err(RsreError::encode(
                ErrorCode::EncoderInit,
                "H.264 4:2:0 requires even frame dimensions",
            ));
        }
        let crop_right = (crop_right_px / 2) as u32;
        let crop_bottom = (crop_bottom_px / 2) as u32;
        let level = level_for_mb_count(mb_w, mb_h, self.fps);

        let mut s = BitWriter::with_capacity(64);
        s.write_bits(66, 8); // profile_idc = Baseline
        s.write_bits(0xC0, 8); // constraint_set0_flag + constraint_set1_flag
        s.write_bits(level as u32, 8);
        s.write_ue(0); // seq_parameter_set_id
        s.write_ue(0); // log2_max_frame_num_minus4 -> 4-bit frame_num
        s.write_ue(2); // pic_order_cnt_type = 2 (no POC syntax, P only)
        s.write_ue(1); // max_num_ref_frames
        s.write_bit(0); // gaps_in_frame_num_value_allowed_flag
        s.write_ue(mb_w - 1);
        s.write_ue(mb_h - 1);
        s.write_bit(1); // frame_mbs_only_flag
        s.write_bit(1); // direct_8x8_inference_flag
        let cropping = crop_right != 0 || crop_bottom != 0;
        s.write_bit(u8::from(cropping));
        if cropping {
            s.write_ue(0); // crop_left
            s.write_ue(crop_right);
            s.write_ue(0); // crop_top
            s.write_ue(crop_bottom);
        }
        s.write_bit(1); // vui_parameters_present_flag
                        // VUI: video_signal_type + colour_description (BT.709 limited range)
        s.write_bit(0); // aspect_ratio_info_present_flag
        s.write_bit(0); // overscan_info_present_flag
        s.write_bit(1); // video_signal_type_present_flag
        s.write_bits(5, 3); // video_format = unspecified
        s.write_bit(0); // video_full_range_flag = limited
        s.write_bit(1); // colour_description_present_flag
        s.write_bits(1, 8); // colour_primaries = BT.709
        s.write_bits(1, 8); // transfer_characteristics = BT.709
        s.write_bits(1, 8); // matrix_coefficients = BT.709
        s.write_bit(0); // chroma_loc_info_present_flag
        s.write_bit(1); // timing_info_present_flag
        s.write_bits(1, 32); // num_units_in_tick
        s.write_bits(self.fps.saturating_mul(2), 32); // time_scale
        s.write_bit(1); // fixed_frame_rate_flag
        s.write_bit(0); // nal_hrd_parameters_present_flag
        s.write_bit(0); // vcl_hrd_parameters_present_flag
        s.write_bit(0); // pic_struct_present_flag
        s.write_bit(0); // bitstream_restriction_flag
        let sps = make_nal(0x67, &s.finish());

        let mut p = BitWriter::with_capacity(16);
        p.write_ue(0); // pic_parameter_set_id
        p.write_ue(0); // seq_parameter_set_id
        p.write_bit(0); // entropy_coding_mode_flag = CAVLC
        p.write_bit(0); // bottom_field_pic_order_in_frame_present_flag
        p.write_ue(0); // num_slice_groups_minus1
        p.write_ue(0); // num_ref_idx_l0_default_active_minus1
        p.write_ue(0); // num_ref_idx_l1_default_active_minus1
        p.write_bit(0); // weighted_pred_flag
        p.write_bits(0, 2); // weighted_bipred_idc
        p.write_se(0); // pic_init_qp_minus26
        p.write_se(0); // pic_init_qs_minus26
        p.write_se(0); // chroma_qp_index_offset
        p.write_bit(1); // deblocking_filter_control_present_flag
        p.write_bit(0); // constrained_intra_pred_flag
        p.write_bit(0); // redundant_pic_cnt_present_flag
        let pps = make_nal(0x68, &p.finish());

        // AVCDecoderConfigurationRecord (ISO/IEC 14496-15) for MP4 and MKV CodecPrivate.
        let mut avcc = Vec::with_capacity(11 + sps.len() + pps.len());
        avcc.push(1); // configurationVersion
        avcc.push(66); // AVCProfileIndication
        avcc.push(0xC0); // profile_compatibility
        avcc.push(level); // AVCLevelIndication
        avcc.push(0xFF); // lengthSizeMinusOne = 3 (4-byte NAL lengths)
        avcc.push(0xE1); // numOfSequenceParameterSets = 1
        avcc.extend_from_slice(&(sps.len() as u16).to_be_bytes());
        avcc.extend_from_slice(&sps);
        avcc.push(1); // numOfPictureParameterSets
        avcc.extend_from_slice(&(pps.len() as u16).to_be_bytes());
        avcc.extend_from_slice(&pps);

        self.sps = sps;
        self.pps = pps;
        self.avcc = avcc;
        Ok(())
    }

    fn clear_tc(&mut self) {
        self.luma_tc.fill(0);
        self.cb_tc.fill(0);
        self.cr_tc.fill(0);
    }

    /// Copy the input frame into the padded planar YUV source buffers.
    fn load_source(&mut self, frame: &NormalizedFrame) -> Result<()> {
        if frame.width != self.width || frame.height != self.height {
            return Err(RsreError::encode(
                ErrorCode::EncoderFailed,
                format!(
                    "frame size {}x{} differs from configured {}x{}",
                    frame.width, frame.height, self.width, self.height
                ),
            ));
        }
        let bytes = frame.cpu_bytes().ok_or_else(|| {
            RsreError::encode(
                ErrorCode::EncoderUnsupported,
                "H.264 encoder requires CPU frames",
            )
        })?;
        let nv12_owned: Vec<u8>;
        let (data, src_stride): (&[u8], usize) = match frame.format {
            FrameFormat::Nv12 => (bytes, frame.stride as usize),
            FrameFormat::Bgra8 => {
                let w = frame.width as usize;
                let h = frame.height as usize;
                if w % 2 == 0 && h % 2 == 0 {
                    nv12_owned = bgra_to_nv12(bytes, frame.width, frame.height, frame.stride)?;
                    (&nv12_owned, w)
                } else {
                    // H.264 4:2:0 macroblocks have even dimensions; replicate the edge pixel
                    // into a 1-pixel border and encode the rounded-up even frame.
                    let pw = (w + 1) & !1;
                    let ph = (h + 1) & !1;
                    let s = frame.stride as isize;
                    let abs_s = s.unsigned_abs();
                    let mut padded_bgra = vec![0u8; pw * ph * 4];
                    for y in 0..ph {
                        let sy = y.min(h - 1);
                        let row_off: isize = if s >= 0 {
                            (sy as isize) * s
                        } else {
                            (h as isize - 1) * abs_s as isize - (sy as isize) * abs_s as isize
                        };
                        for x in 0..pw {
                            let sx = x.min(w - 1);
                            let src_idx = (row_off + (sx * 4) as isize) as usize;
                            let dst_idx = (y * pw + x) * 4;
                            padded_bgra[dst_idx..dst_idx + 4]
                                .copy_from_slice(&bytes[src_idx..src_idx + 4]);
                        }
                    }
                    nv12_owned = bgra_to_nv12(&padded_bgra, pw as u32, ph as u32, (pw * 4) as i32)?;
                    (&nv12_owned, pw)
                }
            }
            FrameFormat::P010 => {
                return Err(RsreError::encode(
                    ErrorCode::EncoderUnsupported,
                    "P010 must be normalized to NV12 before encoding",
                ));
            }
        };

        let w = self.width as usize;
        let h = self.height as usize;
        // Copy Y with edge replication into the 16-aligned padded plane.
        for y in 0..self.padded_h {
            let sy = y.min(h - 1);
            let src_row = &data[sy * src_stride..sy * src_stride + w];
            let dst_row = &mut self.cur_y[y * self.padded_w..y * self.padded_w + w];
            dst_row.copy_from_slice(src_row);
            let edge = src_row[w - 1];
            self.cur_y[y * self.padded_w + w..(y + 1) * self.padded_w].fill(edge);
        }
        // NV12 chroma: interleaved UV with the same stride, height/2 rows.
        let cw = w / 2;
        let ch = h / 2;
        let uv_base = src_stride * h;
        for y in 0..self.chroma_h {
            let sy = y.min(ch - 1);
            let row = &data[uv_base + sy * src_stride..uv_base + sy * src_stride + w];
            for x in 0..self.chroma_w {
                let sx = x.min(cw - 1);
                self.cur_u[y * self.chroma_w + x] = row[sx * 2];
                self.cur_v[y * self.chroma_w + x] = row[sx * 2 + 1];
            }
        }
        Ok(())
    }

    fn encode_idr(&mut self, pts: MediaTime) -> Result<EncodedPacket> {
        self.clear_tc();
        let qp = self.qp;
        let qp_c = chroma_qp(qp);
        let pw = self.padded_w;
        let cw = self.chroma_w;
        let mb_w = self.mb_w as usize;
        let mb_h = self.mb_h as usize;
        let luma_cols = mb_w * 4;
        let chroma_cols = mb_w * 2;
        let mut w = BitWriter::with_capacity(pw * self.padded_h / 4);

        // Slice header (IDR). Every macroblock is Intra_16x16 with CAVLC residuals.
        w.write_ue(0); // first_mb_in_slice
        w.write_ue(7); // slice_type = I (all slices)
        w.write_ue(0); // pic_parameter_set_id
        w.write_bits(0, 4); // frame_num = 0
        w.write_ue(0); // idr_pic_id
        w.write_bit(0); // no_output_of_prior_pics_flag
        w.write_bit(0); // long_term_reference_flag
        w.write_se(qp - 26); // slice_qp_delta
        w.write_ue(0); // disable_deblocking_filter_idc = 0 (in-loop deblocking enabled)
        w.write_se(0); // slice_alpha_c0_offset_div2
        w.write_se(0); // slice_beta_offset_div2

        for mb_y in 0..mb_h {
            for mb_x in 0..mb_w {
                let x = mb_x * 16;
                let y = mb_y * 16;
                let luma_base = y * pw + x;
                let chroma_base = mb_y * 8 * cw + mb_x * 8;
                let cx = mb_x * 8;
                let cy = mb_y * 8;

                // Luma Intra_16x16 mode selection (only modes legal for available neighbours).
                let mut best_mode = 2u32;
                let mut best_pred = [0u8; 256];
                let mut best_sad = u32::MAX;
                let top_avail = mb_y > 0;
                let left_avail = mb_x > 0;
                for mode in 0..3u32 {
                    if (mode == 0 && !top_avail) || (mode == 1 && !left_avail) {
                        continue;
                    }
                    if mode == 2 || mode == 0 || mode == 1 {
                        let mut pred = [0u8; 256];
                        luma_intra_predict(&self.rec_y, pw, mb_x, mb_y, mode, &mut pred);
                        let sad = sad_region(&self.cur_y, pw, x, y, &pred, 16, 16);
                        if sad < best_sad {
                            best_sad = sad;
                            best_mode = mode;
                            best_pred = pred;
                        }
                    }
                }
                for r in 0..16 {
                    self.rec_y[(y + r) * pw + x..(y + r) * pw + x + 16]
                        .copy_from_slice(&best_pred[r * 16..r * 16 + 16]);
                }

                // Chroma prediction mode (shared by Cb and Cr): 0 DC, 1 H, 2 V.
                let ctop = mb_y > 0;
                let cleft = mb_x > 0;
                let mut best_cmode = 0u32;
                let mut best_csad = u32::MAX;
                let mut best_cb = [0u8; 64];
                let mut best_cr = [0u8; 64];
                for mode in 0..3u32 {
                    if (mode == 1 && !cleft) || (mode == 2 && !ctop) {
                        continue;
                    }
                    let mut pb = [0u8; 64];
                    let mut pr = [0u8; 64];
                    chroma_intra_predict(&self.rec_u, cw, mb_x, mb_y, mode, &mut pb);
                    chroma_intra_predict(&self.rec_v, cw, mb_x, mb_y, mode, &mut pr);
                    let sad = sad_region(&self.cur_u, cw, cx, cy, &pb, 8, 8)
                        + sad_region(&self.cur_v, cw, cx, cy, &pr, 8, 8);
                    if sad < best_csad {
                        best_csad = sad;
                        best_cmode = mode;
                        best_cb = pb;
                        best_cr = pr;
                    }
                }
                for r in 0..8 {
                    self.rec_u[(cy + r) * cw + cx..(cy + r) * cw + cx + 8]
                        .copy_from_slice(&best_cb[r * 8..r * 8 + 8]);
                    self.rec_v[(cy + r) * cw + cx..(cy + r) * cw + cx + 8]
                        .copy_from_slice(&best_cr[r * 8..r * 8 + 8]);
                }

                // Luma residual: 16 4x4 transforms, collect DC, quantize AC.
                let mut wdc = [0i32; 16];
                let mut luma_ac = [[0i32; 16]; 16];
                let mut luma_zz = [[0i32; 16]; 16];
                let mut any_luma_ac = false;
                for by in 0..4 {
                    for bx in 0..4 {
                        let b = by * 4 + bx;
                        let base = luma_base + by * 4 * pw + bx * 4;
                        let mut residual = [0i32; 16];
                        for r in 0..4 {
                            for c in 0..4 {
                                let idx = base + r * pw + c;
                                residual[r * 4 + c] =
                                    self.cur_y[idx] as i32 - self.rec_y[idx] as i32;
                            }
                        }
                        let coeffs = transform_forward(&residual);
                        wdc[b] = coeffs[0];
                        for k in 1..16 {
                            let pos = ZIGZAG[k];
                            let py = pos / 4;
                            let px = pos % 4;
                            let level = quantize_coeff(coeffs[pos], qp, mb_pos(py, px));
                            luma_ac[b][pos] = level;
                            luma_zz[b][k - 1] = level;
                            if level != 0 {
                                any_luma_ac = true;
                            }
                        }
                    }
                }

                // 4x4 luma DC Hadamard + special Intra16x16 DC quantization (qbits + 2).
                let ydc = hadamard4x4(&wdc);
                let q = qp as usize % 6;
                let qbits = 15 + qp / 6;
                let f_dc = 1i64 << (qbits + 1);
                let shift_dc = qbits + 2;
                let mut dc_levels = [0i32; 16];
                for k in 0..16 {
                    let v = ydc[k] as i64;
                    let abs = v.abs();
                    let lvl = ((abs * QUANT_COEF[q][0] as i64 + f_dc) >> shift_dc) as i32;
                    dc_levels[k] = if v < 0 { -lvl } else { lvl };
                }
                let inv_dc = hadamard4x4(&dc_levels);
                // Matches FFmpeg's dequant4_coeff: shared dequant table scaled by the flat
                // scaling matrix (16) and the Intra16x16 DC shift (+2).
                let qmul = DEQUANT_COEF[q][0] as i64 * 64 * (1i64 << (qp / 6));
                let mut block_dc = [0i32; 16];
                for k in 0..16 {
                    block_dc[k] = ((inv_dc[k] as i64 * qmul + 128) >> 8) as i32;
                }

                // Reconstruct luma blocks (prediction is already in rec_y).
                for by in 0..4 {
                    for bx in 0..4 {
                        let b = by * 4 + bx;
                        let base = luma_base + by * 4 * pw + bx * 4;
                        let mut dq = [0i32; 16];
                        dq[0] = block_dc[b];
                        for py in 0..4 {
                            for px in 0..4 {
                                let pos = py * 4 + px;
                                if pos != 0 {
                                    dq[pos] = dequantize_coeff(luma_ac[b][pos], qp, mb_pos(py, px));
                                }
                            }
                        }
                        let residual = idct_residual(&mut dq);
                        add_residual(&mut self.rec_y, base, pw, &residual);
                    }
                }

                // Chroma residual: prediction is already in rec_u/rec_v.
                let cb = code_chroma_plane(&self.cur_u, &mut self.rec_u, chroma_base, cw, qp_c);
                let cr = code_chroma_plane(&self.cur_v, &mut self.rec_v, chroma_base, cw, qp_c);
                let cb_dc_nz = cb.dc.iter().any(|&v| v != 0);
                let cr_dc_nz = cr.dc.iter().any(|&v| v != 0);
                let cb_ac_nz = cb.ac_zz.iter().any(|blk| blk.iter().any(|&v| v != 0));
                let cr_ac_nz = cr.ac_zz.iter().any(|blk| blk.iter().any(|&v| v != 0));
                let cbp_chroma = if cb_ac_nz || cr_ac_nz {
                    2
                } else if cb_dc_nz || cr_dc_nz {
                    1
                } else {
                    0
                };
                let cbp_luma: u32 = if any_luma_ac { 1 } else { 0 };

                // Macroblock syntax: I_16x16 mb_type, chroma mode, mb_qp_delta.
                let mb_type = 1 + best_mode + 4 * cbp_chroma + 12 * cbp_luma;
                w.write_ue(mb_type);
                w.write_ue(best_cmode);
                w.write_se(0); // mb_qp_delta

                // Luma DC block (4x4, max 16 coefficients).
                let mut dc_zz = [0i32; 16];
                for k in 0..16 {
                    dc_zz[k] = dc_levels[ZIGZAG[k]];
                }
                let nc_dc = neighbor_nc(&self.luma_tc, luma_cols, mb_y * 4, mb_x * 4);
                write_residual_block(&mut w, &dc_zz, nc_dc, 16)?;

                // Luma AC blocks (15 coefficients each) when cbp_luma == 1.
                if cbp_luma == 1 {
                    for i8x8 in 0..4usize {
                        for i4x4 in 0..4usize {
                            let bx = (i8x8 & 1) * 2 + (i4x4 & 1);
                            let by = (i8x8 >> 1) * 2 + (i4x4 >> 1);
                            let gy = mb_y * 4 + by;
                            let gx = mb_x * 4 + bx;
                            let nc = neighbor_nc(&self.luma_tc, luma_cols, gy, gx);
                            let tc = write_residual_block(&mut w, &luma_zz[by * 4 + bx], nc, 15)?;
                            self.luma_tc[gy * luma_cols + gx] = tc;
                        }
                    }
                }

                // Chroma DC then AC.
                if cbp_chroma != 0 {
                    write_chroma_dc_residual(&mut w, &cb.dc)?;
                    write_chroma_dc_residual(&mut w, &cr.dc)?;
                }
                if cbp_chroma == 2 {
                    for plane in 0..2usize {
                        let (ac_zz, tc_grid) = if plane == 0 {
                            (&cb.ac_zz, &mut self.cb_tc)
                        } else {
                            (&cr.ac_zz, &mut self.cr_tc)
                        };
                        for (b, block) in ac_zz.iter().enumerate() {
                            let bx = b & 1;
                            let by = b >> 1;
                            let gy = mb_y * 2 + by;
                            let gx = mb_x * 2 + bx;
                            let nc = neighbor_nc(tc_grid, chroma_cols, gy, gx);
                            let tc = write_residual_block(&mut w, block, nc, 15)?;
                            tc_grid[gy * chroma_cols + gx] = tc;
                        }
                    }
                }
            }
        }

        // In-loop deblocking runs on the reconstructed IDR before it becomes the reference,
        // matching conforming decoders bit-exactly (verified against FFmpeg in unit tests).
        super::h264_deblock::filter_intra_frame(
            &mut self.rec_y,
            &mut self.rec_u,
            &mut self.rec_v,
            self.padded_w,
            self.padded_h,
            pw,
            cw,
            qp,
            qp_c,
        );

        let rbsp = w.finish();
        let nal = make_nal(0x65, &rbsp);
        let data = avcc_nalus(&[nal])?;
        self.update_rate_debt((data.len() as i64) * 8);
        // Reconstructed frame becomes the reference for subsequent P frames.
        self.ref_y.copy_from_slice(&self.rec_y);
        self.ref_u.copy_from_slice(&self.rec_u);
        self.ref_v.copy_from_slice(&self.rec_v);
        self.frame_num = 1;
        self.mvs.fill((0, 0));
        self.prev_mvs.fill((0, 0));
        self.last_keyframe_pts = Some(pts);
        self.sequence += 1;
        Ok(EncodedPacket {
            track_id: 1,
            pts,
            dts: pts,
            duration: MediaDuration(1_000_000_000 / self.fps as u64),
            keyframe: true,
            data,
            sequence: self.sequence - 1,
        })
    }

    fn target_frame_bits(&self) -> i64 {
        (self.bitrate_bps as i64 / self.fps.max(1) as i64).max(1)
    }

    /// Update the token-bucket debt after a frame: positive means we have spare budget,
    /// negative means an oversized keyframe must be repaid by subsequent P frames.
    fn update_rate_debt(&mut self, actual_bits: i64) {
        let target = self.target_frame_bits();
        self.rate_debt_bits =
            (self.rate_debt_bits + target - actual_bits).clamp(-target * 8, target * 2);
    }

    /// Bit budget available to the current frame given accumulated debt.
    fn frame_budget_bits(&self) -> i64 {
        let target = self.target_frame_bits();
        (target + self.rate_debt_bits).clamp((target / 2).max(256), target * 2)
    }

    fn encode_p(&mut self, pts: MediaTime) -> Result<EncodedPacket> {
        self.clear_tc();
        self.mvs.fill((0, 0));
        for nz in &mut self.mb_nz {
            nz.fill(0);
        }
        let qp = self.qp;
        let qp_c = chroma_qp(qp);
        let pw = self.padded_w;
        let ph = self.padded_h;
        let cw = self.chroma_w;
        let luma_cols = self.mb_w as usize * 4;
        let chroma_cols = self.mb_w as usize * 2;
        let mut w = BitWriter::with_capacity(pw * ph / 16);

        // Slice header (P).
        w.write_ue(0); // first_mb_in_slice
        w.write_ue(5); // slice_type = P (all slices)
        w.write_ue(0); // pic_parameter_set_id
        w.write_bits(self.frame_num & 0xF, 4);
        w.write_bit(0); // num_ref_idx_active_override_flag
        w.write_bit(0); // ref_pic_list_modification_flag_l0
        w.write_bit(0); // adaptive_ref_pic_marking_mode_flag
        w.write_se(qp - 26); // slice_qp_delta
        w.write_ue(0); // disable_deblocking_filter_idc = 0 (in-loop deblocking enabled)
        w.write_se(0); // slice_alpha_c0_offset_div2
        w.write_se(0); // slice_beta_offset_div2

        let mut skip_run: u32 = 0;
        let mut cand: Vec<(i32, i32)> = Vec::with_capacity(3);
        let target_bits = self.target_frame_bits();
        // At low QP allow a modest overshoot so a short clip or a complex P frame keeps
        // visual detail; once QP feedback climbs, enforce the nominal per-frame budget.
        let frame_budget_bits = if self.qp <= 32 {
            target_bits * 2
        } else if self.qp <= 45 {
            target_bits * 5 / 4
        } else {
            self.frame_budget_bits()
        };
        let mut force_skip = false;
        for mb_y in 0..self.mb_h as usize {
            for mb_x in 0..self.mb_w as usize {
                let luma_base = mb_y * 16 * pw + mb_x * 16;
                let chroma_base = mb_y * 8 * cw + mb_x * 8;
                let idx = mb_y * self.mb_w as usize + mb_x;
                let x = mb_x * 16;
                let y = mb_y * 16;
                let cx = mb_x * 8;
                let cy = mb_y * 8;

                let max_x = self.padded_w as i32;
                let max_y = self.padded_h as i32;

                // Predicted MV (quarter-pel units); stored MVs are always integer-luma
                // multiples of 4, so the median predictor is integer-pixel as well.
                let pred_mv_q = mv_predictor(&self.mvs, self.mb_w as usize, mb_x, mb_y);
                if force_skip {
                    // Hard rate cap: once this frame has spent its bit budget, remaining
                    // macroblocks are coded as P_Skip (copy reference at the derived MV).
                    let smv = (pred_mv_q.0 / 4, pred_mv_q.1 / 4);
                    predict_luma(&self.ref_y, &mut self.rec_y, pw, x, y, smv.0, smv.1);
                    predict_chroma(&self.ref_u, &mut self.rec_u, cw, cx, cy, smv.0, smv.1);
                    predict_chroma(&self.ref_v, &mut self.rec_v, cw, cx, cy, smv.0, smv.1);
                    self.mvs[idx] = pred_mv_q;
                    skip_run += 1;
                    continue;
                }
                let pred_mv = (pred_mv_q.0 / 4, pred_mv_q.1 / 4);
                // Multi-scale integer-pixel motion search around the median predictor,
                // the temporal predictor and zero.
                let prev_mv = (self.prev_mvs[idx].0 / 4, self.prev_mvs[idx].1 / 4);
                cand.clear();
                cand.push(pred_mv);
                if prev_mv != pred_mv {
                    cand.push(prev_mv);
                }
                if (0, 0) != pred_mv && (0, 0) != prev_mv {
                    cand.push((0, 0));
                }
                let mut best = pred_mv;
                let mut best_sad = u32::MAX;
                for &(mvx, mvy) in &cand {
                    let mvx = clamp_mv(mvx, x as i32, 16, max_x);
                    let mvy = clamp_mv(mvy, y as i32, 16, max_y);
                    let sad =
                        luma_sad_limited(&self.cur_y, &self.ref_y, pw, x, y, mvx, mvy, best_sad);
                    if sad < best_sad {
                        best_sad = sad;
                        best = (mvx, mvy);
                    }
                }
                if best_sad > 0 {
                    for step in [4i32, 2, 1] {
                        for _ in 0..2 {
                            let mut improved = false;
                            let mut local_best = best;
                            let mut local_sad = best_sad;
                            for (dx, dy) in [(step, 0), (-step, 0), (0, step), (0, -step)] {
                                let mvx = clamp_mv(best.0 + dx, x as i32, 16, max_x);
                                let mvy = clamp_mv(best.1 + dy, y as i32, 16, max_y);
                                if (mvx, mvy) == best {
                                    continue;
                                }
                                let sad = luma_sad_limited(
                                    &self.cur_y,
                                    &self.ref_y,
                                    pw,
                                    x,
                                    y,
                                    mvx,
                                    mvy,
                                    local_sad,
                                );
                                if sad < local_sad {
                                    local_sad = sad;
                                    local_best = (mvx, mvy);
                                    improved = true;
                                }
                            }
                            if !improved || local_sad == 0 {
                                break;
                            }
                            best = local_best;
                            best_sad = local_sad;
                            if best_sad == 0 {
                                break;
                            }
                        }
                        if best_sad == 0 {
                            break;
                        }
                    }
                }
                let chosen_q = (best.0 * 4, best.1 * 4);

                // Motion compensation into the current reconstruction buffers. The reference
                // buffers stay untouched until the entire P frame has been coded.
                predict_luma(&self.ref_y, &mut self.rec_y, pw, x, y, best.0, best.1);
                predict_chroma(&self.ref_u, &mut self.rec_u, cw, cx, cy, best.0, best.1);
                predict_chroma(&self.ref_v, &mut self.rec_v, cw, cx, cy, best.0, best.1);

                let identical = mb_matches(
                    &self.cur_y,
                    &self.cur_u,
                    &self.cur_v,
                    &self.rec_y,
                    &self.rec_u,
                    &self.rec_v,
                    pw,
                    cw,
                    x,
                    y,
                );
                if identical && chosen_q == pred_mv_q {
                    // Exact match with the derived skip MV: P_Skip.
                    self.mvs[idx] = pred_mv_q;
                    skip_run += 1;
                    continue;
                }

                let mut luma_zz = [[0i32; 16]; 16];
                let mut nonzero = false;
                if !identical {
                    // Transform/quantize/reconstruct all 16 luma + 8 chroma blocks.
                    for by in 0..4 {
                        for bx in 0..4 {
                            let base = luma_base + by * 4 * pw + bx * 4;
                            let zz = code_luma_block(&self.cur_y, &mut self.rec_y, base, pw, qp);
                            if zz.iter().any(|&v| v != 0) {
                                nonzero = true;
                            }
                            luma_zz[by * 4 + bx] = zz;
                        }
                    }
                    let cb = code_chroma_plane(&self.cur_u, &mut self.rec_u, chroma_base, cw, qp_c);
                    let cr = code_chroma_plane(&self.cur_v, &mut self.rec_v, chroma_base, cw, qp_c);
                    nonzero |= cb.nonzero | cr.nonzero;

                    if !nonzero && chosen_q == pred_mv_q {
                        // Quantization zeroed every coefficient: decoder reconstructs the
                        // prediction exactly, so P_Skip is bit-exact and cheaper.
                        self.mvs[idx] = pred_mv_q;
                        skip_run += 1;
                        continue;
                    }

                    if nonzero {
                        for b in 0..16usize {
                            self.mb_nz[idx][b] = u8::from(luma_zz[b].iter().any(|&v| v != 0));
                        }
                        // mb_skip_run precedes every non-skipped macroblock.
                        w.write_ue(skip_run);
                        skip_run = 0;
                        // P_L0_16x16 with chosen MV, CBP = 47 (all block groups present).
                        w.write_ue(0); // mb_type
                        w.write_se(chosen_q.0 - pred_mv_q.0); // mvd_l0[0][0]
                        w.write_se(chosen_q.1 - pred_mv_q.1); // mvd_l0[0][1]
                        w.write_ue(12); // coded_block_pattern codeNum for inter CBP 47
                        w.write_se(0); // mb_qp_delta

                        // Luma blocks are coded by 8x8 quadrant: within each quadrant the four
                        // 4x4 blocks are ordered TL, TR, BL, BR.
                        for i8x8 in 0..4usize {
                            for i4x4 in 0..4usize {
                                let bx = (i8x8 & 1) * 2 + (i4x4 & 1);
                                let by = (i8x8 >> 1) * 2 + (i4x4 >> 1);
                                let gy = mb_y * 4 + by;
                                let gx = mb_x * 4 + bx;
                                let nc = neighbor_nc(&self.luma_tc, luma_cols, gy, gx);
                                let tc =
                                    write_residual_block(&mut w, &luma_zz[by * 4 + bx], nc, 16)?;
                                self.luma_tc[gy * luma_cols + gx] = tc;
                            }
                        }
                        // Chroma DC blocks come first: Cb then Cr.
                        write_chroma_dc_residual(&mut w, &cb.dc)?;
                        write_chroma_dc_residual(&mut w, &cr.dc)?;
                        // Then chroma AC blocks: four Cb blocks followed by four Cr blocks.
                        for plane in 0..2usize {
                            let (ac_zz, tc_grid) = if plane == 0 {
                                (&cb.ac_zz, &mut self.cb_tc)
                            } else {
                                (&cr.ac_zz, &mut self.cr_tc)
                            };
                            for (b, block) in ac_zz.iter().enumerate() {
                                let bx = b & 1;
                                let by = b >> 1;
                                let gy = mb_y * 2 + by;
                                let gx = mb_x * 2 + bx;
                                let nc = neighbor_nc(tc_grid, chroma_cols, gy, gx);
                                let tc = write_residual_block(&mut w, block, nc, 15)?;
                                tc_grid[gy * chroma_cols + gx] = tc;
                            }
                        }
                    } else {
                        // Residual is zero after rounding but the chosen MV differs from the
                        // skip-derived MV: signal the MV explicitly with CBP = 0.
                        w.write_ue(skip_run);
                        skip_run = 0;
                        w.write_ue(0); // mb_type
                        w.write_se(chosen_q.0 - pred_mv_q.0);
                        w.write_se(chosen_q.1 - pred_mv_q.1);
                        w.write_ue(0); // coded_block_pattern codeNum for inter CBP 0
                    }
                } else {
                    // Prediction matches the source exactly, but the chosen MV differs from
                    // the skip-derived MV: signal the MV, CBP = 0, no residual.
                    w.write_ue(skip_run);
                    skip_run = 0;
                    w.write_ue(0); // mb_type
                    w.write_se(chosen_q.0 - pred_mv_q.0);
                    w.write_se(chosen_q.1 - pred_mv_q.1);
                    w.write_ue(0); // coded_block_pattern codeNum for inter CBP 0
                }
                self.mvs[idx] = chosen_q;
                // Hard cap only near max QP: at lower QP the normal QP feedback should
                // handle bitrate without throwing away visually important residual detail.
                // Leave room for the final skip_run code of remaining macroblocks.
                if w.bit_len() as i64 >= frame_budget_bits - 64 {
                    force_skip = true;
                }
            }
        }
        if skip_run > 0 {
            w.write_ue(skip_run);
        }

        super::h264_deblock::filter_inter_frame(
            &mut self.rec_y,
            &mut self.rec_u,
            &mut self.rec_v,
            self.padded_w,
            self.padded_h,
            pw,
            cw,
            qp,
            qp_c,
            &self.mb_nz,
            &self.mvs,
        );

        let rbsp = w.finish();
        let nal = make_nal(0x41, &rbsp);
        let data = avcc_nalus(&[nal])?;
        self.frame_num = (self.frame_num + 1) & 0xF;
        self.sequence += 1;

        // The current reconstruction becomes the reference for the next P frame.
        self.ref_y.copy_from_slice(&self.rec_y);
        self.ref_u.copy_from_slice(&self.rec_u);
        self.ref_v.copy_from_slice(&self.rec_v);
        self.prev_mvs.copy_from_slice(&self.mvs);

        // Bitrate feedback for the next frame: converge rapidly when a frame overshoots
        // the per-frame budget, then fine-tune around the target.
        self.update_rate_debt((data.len() as i64) * 8);
        let target_bits = self.bitrate_bps as f64 / self.fps as f64;
        let actual_bits = (data.len() as f64) * 8.0;
        let ratio = actual_bits / target_bits.max(1.0);
        if ratio > 1.10 {
            let step = ((ratio.log2() * 4.0).ceil() as i32).clamp(1, 8);
            self.qp = (self.qp + step).min(51);
        } else if ratio > 1.02 {
            self.qp = (self.qp + 1).min(51);
        } else if ratio < 0.60 {
            self.qp = (self.qp - 1).max(18);
        }

        Ok(EncodedPacket {
            track_id: 1,
            pts,
            dts: pts,
            duration: MediaDuration(1_000_000_000 / self.fps as u64),
            keyframe: false,
            data,
            sequence: self.sequence - 1,
        })
    }
}

/// 2-D 4x4 Hadamard transform (H * X * H^T) used for Intra16x16 luma DC coefficients.
/// The matrix is symmetric and orthogonal up to a factor of 16, so the same routine is used
/// for forward and inverse transforms.
fn hadamard4x4(input: &[i32; 16]) -> [i32; 16] {
    let mut tmp = [0i32; 16];
    for r in 0..4 {
        let a = input[r * 4];
        let b = input[r * 4 + 1];
        let c = input[r * 4 + 2];
        let d = input[r * 4 + 3];
        tmp[r * 4] = a + b + c + d;
        tmp[r * 4 + 1] = a + b - c - d;
        tmp[r * 4 + 2] = a - b - c + d;
        tmp[r * 4 + 3] = a - b + c - d;
    }
    let mut out = [0i32; 16];
    for c in 0..4 {
        let a = tmp[c];
        let b = tmp[4 + c];
        let cc = tmp[8 + c];
        let d = tmp[12 + c];
        out[c] = a + b + cc + d;
        out[4 + c] = a + b - cc - d;
        out[8 + c] = a - b - cc + d;
        out[12 + c] = a - b + cc - d;
    }
    out
}

fn luma_intra_predict(
    reference: &[u8],
    width: usize,
    mb_x: usize,
    mb_y: usize,
    mode: u32,
    out: &mut [u8; 256],
) {
    let x = mb_x * 16;
    let y = mb_y * 16;
    let top_avail = mb_y > 0;
    let left_avail = mb_x > 0;
    let mut top = [128u8; 16];
    let mut left = [128u8; 16];
    if top_avail {
        top.copy_from_slice(&reference[(y - 1) * width + x..(y - 1) * width + x + 16]);
    }
    if left_avail {
        for i in 0..16 {
            left[i] = reference[(y + i) * width + x - 1];
        }
    }
    match mode {
        0 => {
            // Vertical: only selected when the top row is available.
            for r in 0..16 {
                out[r * 16..r * 16 + 16].copy_from_slice(&top);
            }
        }
        1 => {
            // Horizontal: only selected when the left column is available.
            for r in 0..16 {
                for c in 0..16 {
                    out[r * 16 + c] = left[r];
                }
            }
        }
        _ => {
            let dc = if top_avail && left_avail {
                let st: i32 = top.iter().map(|&v| v as i32).sum();
                let sl: i32 = left.iter().map(|&v| v as i32).sum();
                ((st + sl + 16) >> 5) as u8
            } else if top_avail {
                let st: i32 = top.iter().map(|&v| v as i32).sum();
                ((st + 8) >> 4) as u8
            } else if left_avail {
                let sl: i32 = left.iter().map(|&v| v as i32).sum();
                ((sl + 8) >> 4) as u8
            } else {
                128
            };
            out.fill(dc);
        }
    }
}

fn chroma_intra_predict(
    reference: &[u8],
    width: usize,
    mb_x: usize,
    mb_y: usize,
    mode: u32,
    out: &mut [u8; 64],
) {
    let x = mb_x * 8;
    let y = mb_y * 8;
    let top_avail = mb_y > 0;
    let left_avail = mb_x > 0;
    let mut top = [128u8; 8];
    let mut left = [128u8; 8];
    if top_avail {
        top.copy_from_slice(&reference[(y - 1) * width + x..(y - 1) * width + x + 8]);
    }
    if left_avail {
        for i in 0..8 {
            left[i] = reference[(y + i) * width + x - 1];
        }
    }
    match mode {
        1 => {
            // Horizontal
            for r in 0..8 {
                for c in 0..8 {
                    out[r * 8 + c] = left[r];
                }
            }
        }
        2 => {
            // Vertical
            for r in 0..8 {
                out[r * 8..r * 8 + 8].copy_from_slice(&top);
            }
        }
        _ => {
            // Chroma DC is predicted per 4x4 quadrant (H.264 8.3.4.1).
            let mut tl = 128i32;
            let mut tr = 128i32;
            let mut bl = 128i32;
            let mut br = 128i32;
            let st0: i32 = top[0..4].iter().map(|&v| v as i32).sum();
            let st1: i32 = top[4..8].iter().map(|&v| v as i32).sum();
            let sl0: i32 = left[0..4].iter().map(|&v| v as i32).sum();
            let sl1: i32 = left[4..8].iter().map(|&v| v as i32).sum();
            if top_avail && left_avail {
                tl = (st0 + sl0 + 4) >> 3;
                tr = (st1 + 2) >> 2;
                bl = (sl1 + 2) >> 2;
                br = (st1 + sl1 + 4) >> 3;
            } else if top_avail {
                tl = (st0 + 2) >> 2;
                bl = tl;
                tr = (st1 + 2) >> 2;
                br = tr;
            } else if left_avail {
                tl = (sl0 + 2) >> 2;
                tr = tl;
                bl = (sl1 + 2) >> 2;
                br = bl;
            }
            for r in 0..8 {
                for c in 0..8 {
                    out[r * 8 + c] = if r < 4 {
                        if c < 4 {
                            tl
                        } else {
                            tr
                        }
                    } else if c < 4 {
                        bl
                    } else {
                        br
                    } as u8;
                }
            }
        }
    }
}

fn sad_region(
    cur: &[u8],
    cur_w: usize,
    x: usize,
    y: usize,
    pred: &[u8],
    w: usize,
    h: usize,
) -> u32 {
    if w == 16 {
        let mut sad = 0u32;
        for r in 0..h {
            let o = (y + r) * cur_w + x;
            sad += sad16_row(&cur[o..o + 16], &pred[r * 16..r * 16 + 16]);
        }
        return sad;
    }
    let mut sad = 0u32;
    for r in 0..h {
        for c in 0..w {
            sad += (cur[(y + r) * cur_w + x + c] as i32 - pred[r * w + c] as i32).unsigned_abs();
        }
    }
    sad
}

/// SAD of one 16-byte row; SSE2 on x86_64, scalar elsewhere.
#[cfg(target_arch = "x86_64")]
#[inline(always)]
fn sad16_row(a: &[u8], b: &[u8]) -> u32 {
    debug_assert!(a.len() >= 16 && b.len() >= 16);
    // SAFETY: both loads read exactly 16 bytes from slices asserted by the caller's
    // invariant and the length checks above; _mm_loadu_si128 allows unaligned pointers.
    unsafe {
        use std::arch::x86_64::*;
        let va = _mm_loadu_si128(a.as_ptr() as *const __m128i);
        let vb = _mm_loadu_si128(b.as_ptr() as *const __m128i);
        let sum = _mm_sad_epu8(va, vb);
        let lanes: [u64; 2] = std::mem::transmute(sum);
        (lanes[0] + lanes[1]) as u32
    }
}

#[cfg(not(target_arch = "x86_64"))]
#[inline(always)]
fn sad16_row(a: &[u8], b: &[u8]) -> u32 {
    let mut sad = 0u32;
    for i in 0..16 {
        sad += a[i].abs_diff(b[i]) as u32;
    }
    sad
}

fn clamp_mv(mv: i32, mb_coord: i32, mb_size: i32, plane_size: i32) -> i32 {
    // Restrict motion vectors so the entire macroblock references inside the padded frame.
    let lo = -mb_coord;
    let hi = plane_size - mb_size - mb_coord;
    mv.clamp(lo, hi.max(lo))
}

fn median3(a: i32, b: i32, c: i32) -> i32 {
    a + b + c - a.min(b).min(c) - a.max(b).max(c)
}

/// Derive the luma motion vector predictor for the current macroblock (H.264 8.4.1.3.1).
/// When only one of A/B/C is available the predictor is that vector rather than a median
/// with zero-filled unavailable neighbours.
fn mv_predictor(mvs: &[(i32, i32)], mb_w: usize, mb_x: usize, mb_y: usize) -> (i32, i32) {
    let zero = (0i32, 0i32);
    let a_avail = mb_x > 0;
    let b_avail = mb_y > 0;
    let c_avail = mb_y > 0 && !(mb_x == 0 && mb_w == 1);
    let a = if a_avail {
        mvs[mb_y * mb_w + mb_x - 1]
    } else {
        zero
    };
    let b = if b_avail {
        mvs[(mb_y - 1) * mb_w + mb_x]
    } else {
        zero
    };
    let c = if !c_avail {
        zero
    } else if mb_x + 1 < mb_w {
        mvs[(mb_y - 1) * mb_w + mb_x + 1]
    } else {
        // Top-right is outside the picture: the decoder substitutes the top-left MB (D).
        mvs[(mb_y - 1) * mb_w + mb_x - 1]
    };
    let available = u8::from(a_avail) + u8::from(b_avail) + u8::from(c_avail);
    if available == 0 {
        zero
    } else if available == 1 {
        if a_avail {
            a
        } else if b_avail {
            b
        } else {
            c
        }
    } else {
        (median3(a.0, b.0, c.0), median3(a.1, b.1, c.1))
    }
}

/// Sum of absolute differences between the current 16x16 luma macroblock and a reference
/// block at an integer-pixel displacement.
#[allow(clippy::too_many_arguments)] // hot-path SAD helper; explicit coordinates avoid struct churn
fn luma_sad_limited(
    cur: &[u8],
    reference: &[u8],
    width: usize,
    x: usize,
    y: usize,
    mv_x: i32,
    mv_y: i32,
    limit: u32,
) -> u32 {
    let rx = (x as i32 + mv_x) as usize;
    let ry = (y as i32 + mv_y) as usize;
    let mut sad = 0u32;
    for row in 0..16 {
        let co = (y + row) * width + x;
        let ro = (ry + row) * width + rx;
        sad += sad16_row(&cur[co..co + 16], &reference[ro..ro + 16]);
        // Search only needs to know whether this candidate beats the current best.
        if sad >= limit {
            return sad;
        }
    }
    sad
}

/// Copy an integer-pixel luma prediction for one macroblock into `dst` (current reconstruction).
fn predict_luma(
    reference: &[u8],
    dst: &mut [u8],
    width: usize,
    x: usize,
    y: usize,
    mv_x: i32,
    mv_y: i32,
) {
    let raw_x = x as i32 + mv_x;
    let raw_y = y as i32 + mv_y;
    let height = reference.len() / width;
    if raw_x >= 0 && raw_y >= 0 && (raw_x as usize) + 16 <= width && (raw_y as usize) + 16 <= height
    {
        let rx = raw_x as usize;
        let ry = raw_y as usize;
        for row in 0..16 {
            let src = &reference[(ry + row) * width + rx..(ry + row) * width + rx + 16];
            dst[(y + row) * width + x..(y + row) * width + x + 16].copy_from_slice(src);
        }
        return;
    }
    // P_Skip can derive motion vectors pointing outside the picture; H.264 motion
    // compensation pads edge samples instead of reading out of bounds.
    let max_x = width.saturating_sub(1) as i32;
    let max_y = height.saturating_sub(1) as i32;
    for row in 0..16 {
        for col in 0..16 {
            let sx = (raw_x + col as i32).clamp(0, max_x) as usize;
            let sy = (raw_y + row as i32).clamp(0, max_y) as usize;
            dst[(y + row) * width + x + col] = reference[sy * width + sx];
        }
    }
}

fn chroma_sample(reference: &[u8], width: usize, x: i32, y: i32) -> i32 {
    let height = (reference.len() / width.max(1)).max(1);
    let sx = x.clamp(0, width.saturating_sub(1) as i32) as usize;
    let sy = y.clamp(0, height.saturating_sub(1) as i32) as usize;
    reference[sy * width + sx] as i32
}

/// Chroma prediction for one macroblock. Luma vectors are integer-pixel; in 4:2:0 an odd
/// luma vector lands on a half-chroma-sample and uses bilinear interpolation (H.264 8.4.2.2.2).
fn predict_chroma(
    reference: &[u8],
    dst: &mut [u8],
    width: usize,
    mb_cx: usize,
    mb_cy: usize,
    mv_x: i32,
    mv_y: i32,
) {
    let bx = mv_x.div_euclid(2);
    let by = mv_y.div_euclid(2);
    let fx = mv_x.rem_euclid(2) == 1;
    let fy = mv_y.rem_euclid(2) == 1;
    let base_x = mb_cx as i32 + bx;
    let base_y = mb_cy as i32 + by;
    for row in 0..8 {
        for col in 0..8 {
            let sx = base_x + col as i32;
            let sy = base_y + row as i32;
            let v = match (fx, fy) {
                (false, false) => chroma_sample(reference, width, sx, sy),
                (true, false) => {
                    let a = chroma_sample(reference, width, sx, sy);
                    let b = chroma_sample(reference, width, sx + 1, sy);
                    (a + b + 1) >> 1
                }
                (false, true) => {
                    let a = chroma_sample(reference, width, sx, sy);
                    let c = chroma_sample(reference, width, sx, sy + 1);
                    (a + c + 1) >> 1
                }
                (true, true) => {
                    let a = chroma_sample(reference, width, sx, sy);
                    let b = chroma_sample(reference, width, sx + 1, sy);
                    let c = chroma_sample(reference, width, sx, sy + 1);
                    let d = chroma_sample(reference, width, sx + 1, sy + 1);
                    (a + b + c + d + 2) >> 2
                }
            };
            dst[(mb_cy + row) * width + mb_cx + col] = v as u8;
        }
    }
}

fn block_matches(a: &[u8], b: &[u8], width: usize, x: usize, y: usize, w: usize, h: usize) -> bool {
    for row in 0..h {
        let o = (y + row) * width + x;
        if a[o..o + w] != b[o..o + w] {
            return false;
        }
    }
    true
}

#[allow(clippy::too_many_arguments)] // compares all three planes; explicit slices keep it allocation-free
fn mb_matches(
    cur_y: &[u8],
    cur_u: &[u8],
    cur_v: &[u8],
    rec_y: &[u8],
    rec_u: &[u8],
    rec_v: &[u8],
    width: usize,
    chroma_w: usize,
    x: usize,
    y: usize,
) -> bool {
    if !block_matches(cur_y, rec_y, width, x, y, 16, 16) {
        return false;
    }
    let cx = x / 2;
    let cy = y / 2;
    block_matches(cur_u, rec_u, chroma_w, cx, cy, 8, 8)
        && block_matches(cur_v, rec_v, chroma_w, cx, cy, 8, 8)
}

fn neighbor_nc(tc: &[u8], cols: usize, row: usize, col: usize) -> i32 {
    let left = if col > 0 {
        Some(tc[row * cols + col - 1] as i32)
    } else {
        None
    };
    let top = if row > 0 {
        Some(tc[(row - 1) * cols + col] as i32)
    } else {
        None
    };
    match (left, top) {
        (None, None) => 0,
        (Some(a), None) | (None, Some(a)) => a,
        (Some(a), Some(b)) => (a + b + 1) >> 1,
    }
}

impl VideoEncoder for H264Encoder {
    fn configure(&mut self, config: &VideoEncoderConfig) -> Result<()> {
        if config.codec != VideoCodec::H264 {
            return Err(RsreError::encode(
                ErrorCode::EncoderUnsupported,
                format!("H264Encoder cannot encode {:?}", config.codec),
            ));
        }
        if config.profile != VideoProfile::Baseline {
            return Err(RsreError::encode(
                ErrorCode::EncoderUnsupported,
                "H.264 encoder supports Baseline profile only",
            ));
        }
        if config.width == 0
            || config.height == 0
            || config.width % 2 != 0
            || config.height % 2 != 0
            || config.width > 7680
            || config.height > 4320
        {
            return Err(RsreError::encode(
                ErrorCode::EncoderInit,
                format!(
                    "unsupported H.264 dimensions {}x{}; width/height must be even and fit 7680x4320",
                    config.width, config.height
                ),
            ));
        }
        if !(1..=120).contains(&config.fps) {
            return Err(RsreError::encode(
                ErrorCode::EncoderInit,
                "fps must be in 1..=120",
            ));
        }
        let mb_w = config.width.div_ceil(16);
        let mb_h = config.height.div_ceil(16);
        let frame_mbs = mb_w as u64 * mb_h as u64;
        if frame_mbs > 36_864 {
            return Err(RsreError::encode(
                ErrorCode::EncoderInit,
                format!("frame has {frame_mbs} macroblocks, exceeding H.264 Level 5.x limits"),
            ));
        }
        self.width = config.width;
        self.height = config.height;
        self.mb_w = mb_w;
        self.mb_h = mb_h;
        self.padded_w = mb_w as usize * 16;
        self.padded_h = mb_h as usize * 16;
        self.chroma_w = self.padded_w / 2;
        self.chroma_h = self.padded_h / 2;
        self.fps = config.fps;
        self.bitrate_bps = config.bitrate_bps.max(100_000);
        self.rate_debt_bits = 0;
        self.keyframe_interval_ns = config.keyframe_interval.as_nanos();
        let luma_cols = mb_w as usize * 4;
        let chroma_cols = mb_w as usize * 2;
        self.cur_y = vec![0; self.padded_w * self.padded_h];
        self.prev_src_y = vec![0; self.padded_w * self.padded_h];
        self.cur_u = vec![0; self.chroma_w * self.chroma_h];
        self.cur_v = vec![0; self.chroma_w * self.chroma_h];
        self.rec_y = vec![0; self.padded_w * self.padded_h];
        self.rec_u = vec![0; self.chroma_w * self.chroma_h];
        self.rec_v = vec![0; self.chroma_w * self.chroma_h];
        self.ref_y = vec![0; self.padded_w * self.padded_h];
        self.ref_u = vec![0; self.chroma_w * self.chroma_h];
        self.ref_v = vec![0; self.chroma_w * self.chroma_h];
        self.mvs = vec![(0, 0); mb_w as usize * mb_h as usize];
        self.prev_mvs = vec![(0, 0); mb_w as usize * mb_h as usize];
        self.mb_nz = vec![[0u8; 16]; mb_w as usize * mb_h as usize];
        self.luma_tc = vec![0; luma_cols * mb_h as usize * 4];
        self.cb_tc = vec![0; chroma_cols * mb_h as usize * 2];
        self.cr_tc = vec![0; chroma_cols * mb_h as usize * 2];
        self.frame_num = 0;
        self.frame_index = 0;
        self.last_keyframe_pts = None;
        self.qp = initial_qp(self.bitrate_bps, config.width, config.height, self.fps);
        self.force_keyframe = false;
        self.sequence = 0;
        self.started = false;
        self.pending.clear();
        self.build_parameter_sets()?;
        self.config = Some(config.clone());
        Ok(())
    }

    fn submit(&mut self, frame: NormalizedFrame) -> Result<()> {
        let packets = self.encode_frame(&frame)?;
        self.pending.extend(packets);
        Ok(())
    }

    fn poll_packet(&mut self) -> Option<EncodedPacket> {
        self.pending.pop_front()
    }

    fn request_keyframe(&mut self) {
        self.force_keyframe = true;
    }

    fn flush(&mut self) -> Result<Vec<EncodedPacket>> {
        // No B frames or delayed pictures: every submitted frame is already queued.
        Ok(self.pending.drain(..).collect())
    }

    fn extradata(&self) -> Option<&[u8]> {
        if self.avcc.is_empty() {
            None
        } else {
            Some(&self.avcc)
        }
    }

    fn name(&self) -> &'static str {
        "rsre-native-h264-baseline"
    }
}

impl Default for H264Encoder {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::{ColorMetadata, FrameFormat, FramePayload};
    use crate::time::MediaTime;

    fn encode_one(enc: &mut H264Encoder, frame: NormalizedFrame) -> Vec<EncodedPacket> {
        enc.submit(frame).unwrap();
        let mut out = Vec::new();
        while let Some(p) = enc.poll_packet() {
            out.push(p);
        }
        out
    }

    fn nv12_frame(width: u32, height: u32, y: u8, uv: u8, pts_ns: u64) -> NormalizedFrame {
        let mut payload = vec![y; (width * height) as usize];
        let uv_count = (width * height / 2) as usize;
        payload.extend(std::iter::repeat(uv).take(uv_count));
        NormalizedFrame {
            pts: MediaTime::from_nanos(pts_ns),
            seq: 0,
            width,
            height,
            stride: width as i32,
            format: FrameFormat::Nv12,
            dirty_rects: Vec::new(),
            color_metadata: ColorMetadata::sdr_bt709(),
            payload: FramePayload::Cpu(payload),
        }
    }

    #[test]
    fn parameter_sets_are_built() {
        let mut enc = H264Encoder::new();
        let config = VideoEncoderConfig {
            codec: VideoCodec::H264,
            profile: VideoProfile::Baseline,
            width: 1280,
            height: 720,
            fps: 30,
            bitrate_bps: 4_000_000,
            keyframe_interval: MediaDuration::from_secs(2),
            input_format: FrameFormat::Nv12,
        };
        enc.configure(&config).unwrap();
        assert_eq!(enc.sps[0], 0x67);
        assert_eq!(enc.pps[0], 0x68);
        let extra = enc.extradata().unwrap();
        assert_eq!(extra[0], 1);
        assert_eq!(extra[1], 66);
        assert_eq!(extra[3], 31); // 720p30 -> Level 3.1
        assert_eq!(extra[4], 0xFF);
    }

    #[test]
    fn keyframe_then_pskip_is_small() {
        let mut enc = H264Encoder::new();
        let config = VideoEncoderConfig {
            codec: VideoCodec::H264,
            profile: VideoProfile::Baseline,
            width: 64,
            height: 64,
            fps: 30,
            bitrate_bps: 2_000_000,
            keyframe_interval: MediaDuration::from_secs(2),
            input_format: FrameFormat::Nv12,
        };
        enc.configure(&config).unwrap();
        let f0 = nv12_frame(64, 64, 100, 128, 0);
        let p0 = encode_one(&mut enc, f0);
        assert!(p0[0].keyframe);
        assert_eq!(p0[0].data[4], 0x65);
        assert_eq!(
            u32::from_be_bytes([p0[0].data[0], p0[0].data[1], p0[0].data[2], p0[0].data[3]])
                as usize,
            p0[0].data.len() - 4
        );
        // A flat 64x64 frame is Intra_16x16 transform-coded and compresses to a few dozen bytes.
        assert!(
            (16..=512).contains(&p0[0].data.len()),
            "unexpected IDR size {}",
            p0[0].data.len()
        );
        let f1 = nv12_frame(64, 64, 100, 128, 33_333_333);
        let p1 = encode_one(&mut enc, f1);
        assert!(!p1[0].keyframe);
        // 4x4 macroblocks, all skipped: header + skip_run(16) + trailing.
        assert!(
            p1[0].data.len() < 16,
            "p-skip frame too large: {}",
            p1[0].data.len()
        );
    }

    #[test]
    fn sad16_row_matches_scalar_reference() {
        let a: Vec<u8> = (0..40).map(|i| (i * 7 + 3) as u8).collect();
        let b: Vec<u8> = (0..40).map(|i| (250 - i * 5) as u8).collect();
        for off in 0..8 {
            let got = sad16_row(&a[off..off + 16], &b[off + 1..off + 17]);
            let want: u32 = (0..16)
                .map(|i| a[off + i].abs_diff(b[off + 1 + i]) as u32)
                .sum();
            assert_eq!(got, want);
        }
    }

    #[test]
    fn initial_qp_scales_with_bits_per_pixel() {
        assert_eq!(initial_qp(8_000_000, 640, 360, 60), 26);
        assert_eq!(initial_qp(8_000_000, 1920, 1080, 60), 34);
        assert_eq!(initial_qp(8_000_000, 2560, 1440, 60), 38);
        assert_eq!(initial_qp(8_000_000, 3840, 2160, 60), 42);
    }

    #[test]
    fn changed_frame_is_not_skipped() {
        let mut enc = H264Encoder::new();
        let config = VideoEncoderConfig {
            codec: VideoCodec::H264,
            profile: VideoProfile::Baseline,
            width: 64,
            height: 64,
            fps: 30,
            bitrate_bps: 2_000_000,
            keyframe_interval: MediaDuration::from_secs(2),
            input_format: FrameFormat::Nv12,
        };
        enc.configure(&config).unwrap();
        encode_one(&mut enc, nv12_frame(64, 64, 100, 128, 0));
        // Small brightness drift stays below the scene-cut threshold and must take the P path.
        let p1 = encode_one(&mut enc, nv12_frame(64, 64, 112, 128, 33_333_333));
        assert!(!p1[0].keyframe);
        assert!(p1[0].data.len() > 16);
    }

    #[test]
    fn deblocking_matches_ffmpeg_reconstruction() {
        if std::process::Command::new("ffmpeg")
            .arg("-version")
            .output()
            .is_err()
        {
            eprintln!("skipping: ffmpeg not available");
            return;
        }
        let (w, h) = (128u32, 96u32);
        let make_payload = |shift: i32, seed: usize| -> Vec<u8> {
            let mut payload = vec![0u8; (w * h) as usize + (w * h / 2) as usize];
            for y in 0..h as usize {
                for x in 0..w as usize {
                    let sx = (x as i32 + shift).rem_euclid(w as i32) as usize;
                    payload[y * w as usize + x] = ((((sx * 7 + y * 5 + seed * 13) % 64) as i32
                        + seed as i32 * 19)
                        % 200
                        + 40) as u8;
                }
            }
            let uv_off = (w * h) as usize;
            for y in 0..(h / 2) as usize {
                for x in 0..(w / 2) as usize {
                    let i = uv_off + y * w as usize + x * 2;
                    payload[i] = ((((x * 3 + y * 5 + seed) % 48) + 100) % 256) as u8;
                    payload[i + 1] = ((((x * 5 + y + seed * 3) % 48) + 110) % 256) as u8;
                }
            }
            payload
        };
        let mut enc = H264Encoder::new();
        enc.configure(&VideoEncoderConfig {
            codec: VideoCodec::H264,
            profile: VideoProfile::Baseline,
            width: w,
            height: h,
            fps: 30,
            bitrate_bps: 2_000_000,
            keyframe_interval: MediaDuration::from_secs(2),
            input_format: FrameFormat::Nv12,
        })
        .unwrap();
        let mut stream = Vec::new();
        for nal in [&enc.sps, &enc.pps] {
            stream.extend_from_slice(&[0, 0, 0, 1]);
            stream.extend_from_slice(nal);
        }
        let mut recons = Vec::new();
        for (i, shift) in [(0usize, 0i32), (1usize, 1i32)].into_iter() {
            let frame = NormalizedFrame {
                pts: MediaTime::from_nanos(i as u64 * 33_333_333),
                seq: 0,
                width: w,
                height: h,
                stride: w as i32,
                format: FrameFormat::Nv12,
                dirty_rects: Vec::new(),
                color_metadata: ColorMetadata::sdr_bt709(),
                payload: FramePayload::Cpu(make_payload(shift, 0)),
            };
            let packets = encode_one(&mut enc, frame);
            assert_eq!(packets.len(), 1);
            assert_eq!(packets[0].keyframe, i == 0);
            let data = &packets[0].data;
            let mut pos = 0;
            while pos + 4 <= data.len() {
                let len =
                    u32::from_be_bytes([data[pos], data[pos + 1], data[pos + 2], data[pos + 3]])
                        as usize;
                pos += 4;
                stream.extend_from_slice(&[0, 0, 0, 1]);
                stream.extend_from_slice(&data[pos..pos + len]);
                pos += len;
            }
            recons.push((enc.rec_y.clone(), enc.rec_u.clone(), enc.rec_v.clone()));
        }
        let dir = std::env::temp_dir().join(format!("rsre_deblock_unit_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("in.h264"), &stream).unwrap();
        let out = std::process::Command::new("ffmpeg")
            .args(["-v", "error", "-y", "-i"])
            .arg(dir.join("in.h264"))
            .args(["-f", "rawvideo", "-pix_fmt", "yuv420p"])
            .arg(dir.join("out.yuv"))
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            String::from_utf8_lossy(&out.stderr).trim().is_empty(),
            "ffmpeg reported decoding problems: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let decoded = std::fs::read(dir.join("out.yuv")).unwrap();
        let pw = enc.padded_w;
        let cw = enc.chroma_w;
        let plane_y = (w * h) as usize;
        let plane_c = plane_y / 4;
        let frame_size = plane_y + 2 * plane_c;
        assert_eq!(decoded.len(), frame_size * recons.len());
        for (fi, (ry, ru, rv)) in recons.iter().enumerate() {
            let base = fi * frame_size;
            let mut diff_y = 0usize;
            let mut max_y = 0i32;
            for y in 0..h as usize {
                for x in 0..w as usize {
                    let d =
                        (ry[y * pw + x] as i32 - decoded[base + y * w as usize + x] as i32).abs();
                    if d != 0 {
                        diff_y += 1;
                        max_y = max_y.max(d);
                    }
                }
            }
            let mut diff_c = 0usize;
            for y in 0..(h / 2) as usize {
                for x in 0..(w / 2) as usize {
                    let u = decoded[base + plane_y + y * (w as usize / 2) + x] as i32;
                    let v = decoded[base + plane_y + plane_c + y * (w as usize / 2) + x] as i32;
                    let du = (ru[y * cw + x] as i32 - u).abs();
                    let dv = (rv[y * cw + x] as i32 - v).abs();
                    if du != 0 || dv != 0 {
                        diff_c += 1;
                    }
                }
            }
            assert_eq!(
                (diff_y, diff_c),
                (0, 0),
                "frame {fi}: encoder reconstruction differs from FFmpeg (max_y={max_y})"
            );
        }
        let _ = dir;
    }
}
