//! Normative H.264 in-loop deblocking filter (8-bit 4:2:0, frame pictures, no MBAFF).
//!
//! Implements the adaptive edge filter of ITU-T H.264 clause 8.7 for intra-coded frames:
//! every luma edge is filtered with bS = 4 on macroblock boundaries and bS = 3 on internal
//! 4x4 edges; chroma 4x4 edges reuse the intra chroma filter. Applied to the encoder's
//! reconstruction so the reference frame stays bit-exact with a conforming decoder.

const ALPHA: [u8; 52] = [
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 4, 4, 5, 6, 7, 8, 9, 10, 12, 13, 15, 17, 20,
    22, 25, 28, 32, 36, 40, 45, 50, 56, 63, 71, 80, 90, 101, 113, 127, 144, 162, 182, 203, 226,
    255, 255,
];
const BETA: [u8; 52] = [
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 6, 6, 7, 7, 8, 8,
    9, 9, 10, 10, 11, 11, 12, 12, 13, 13, 14, 14, 15, 15, 16, 16, 17, 17, 18, 18,
];
const TC0: [[u8; 3]; 52] = [
    [0, 0, 0],
    [0, 0, 0],
    [0, 0, 0],
    [0, 0, 0],
    [0, 0, 0],
    [0, 0, 0],
    [0, 0, 0],
    [0, 0, 0],
    [0, 0, 0],
    [0, 0, 0],
    [0, 0, 0],
    [0, 0, 0],
    [0, 0, 0],
    [0, 0, 0],
    [0, 0, 0],
    [0, 0, 0],
    [0, 0, 0],
    [0, 0, 1],
    [0, 0, 1],
    [0, 0, 1],
    [0, 0, 1],
    [0, 1, 1],
    [0, 1, 1],
    [1, 1, 1],
    [1, 1, 1],
    [1, 1, 1],
    [1, 1, 1],
    [1, 1, 2],
    [1, 1, 2],
    [1, 1, 2],
    [1, 1, 2],
    [1, 2, 3],
    [1, 2, 3],
    [2, 2, 3],
    [2, 2, 4],
    [2, 3, 4],
    [2, 3, 4],
    [3, 3, 5],
    [3, 4, 6],
    [3, 4, 6],
    [4, 5, 7],
    [4, 5, 8],
    [4, 6, 9],
    [5, 7, 10],
    [6, 8, 11],
    [6, 8, 13],
    [7, 10, 14],
    [8, 11, 16],
    [9, 12, 18],
    [10, 13, 20],
    [11, 15, 23],
    [13, 17, 25],
];

fn clip_i32(v: i32, lo: i32, hi: i32) -> i32 {
    v.clamp(lo, hi)
}

fn clip_u8(v: i32) -> u8 {
    v.clamp(0, 255) as u8
}

fn alpha_beta(qp: i32) -> (i32, i32) {
    let i = qp.clamp(0, 51) as usize;
    (ALPHA[i] as i32, BETA[i] as i32)
}

/// Strong intra luma filter for one line of 8 samples p3..q3 around the edge.
fn filter_luma_intra_line(p: &mut [u8], q: &mut [u8], alpha: i32, beta: i32) {
    let (p3, p2, p1, p0) = (p[0] as i32, p[1] as i32, p[2] as i32, p[3] as i32);
    let (q0, q1, q2, q3) = (q[0] as i32, q[1] as i32, q[2] as i32, q[3] as i32);
    if (p0 - q0).abs() >= alpha || (p1 - p0).abs() >= beta || (q1 - q0).abs() >= beta {
        return;
    }
    if (p0 - q0).abs() < (alpha >> 2) + 2 {
        if (p2 - p0).abs() < beta {
            p[3] = clip_u8((p2 + 2 * p1 + 2 * p0 + 2 * q0 + q1 + 4) >> 3);
            p[2] = clip_u8((p2 + p1 + p0 + q0 + 2) >> 2);
            p[1] = clip_u8((2 * p3 + 3 * p2 + p1 + p0 + q0 + 4) >> 3);
        } else {
            p[3] = clip_u8((2 * p1 + p0 + q1 + 2) >> 2);
        }
        if (q2 - q0).abs() < beta {
            q[0] = clip_u8((p1 + 2 * p0 + 2 * q0 + 2 * q1 + q2 + 4) >> 3);
            q[1] = clip_u8((p0 + q0 + q1 + q2 + 2) >> 2);
            q[2] = clip_u8((2 * q3 + 3 * q2 + q1 + q0 + p0 + 4) >> 3);
        } else {
            q[0] = clip_u8((2 * q1 + q0 + p1 + 2) >> 2);
        }
    } else {
        p[3] = clip_u8((2 * p1 + p0 + q1 + 2) >> 2);
        q[0] = clip_u8((2 * q1 + q0 + p1 + 2) >> 2);
    }
}

/// Normal luma filter for one line (bS in 1..=3).
fn filter_luma_normal_line(p: &mut [u8], q: &mut [u8], alpha: i32, beta: i32, tc0: i32) {
    let (p2, p1, p0) = (p[1] as i32, p[2] as i32, p[3] as i32);
    let (q0, q1, q2) = (q[0] as i32, q[1] as i32, q[2] as i32);
    if (p0 - q0).abs() >= alpha || (p1 - p0).abs() >= beta || (q1 - q0).abs() >= beta {
        return;
    }
    if tc0 == 0 {
        return;
    }
    let mut tc = tc0;
    if (p2 - p0).abs() < beta {
        let delta = clip_i32(((p2 + ((p0 + q0 + 1) >> 1)) >> 1) - p1, -tc0, tc0);
        p[2] = clip_u8(p1 + delta);
        tc += 1;
    }
    if (q2 - q0).abs() < beta {
        let delta = clip_i32(((q2 + ((p0 + q0 + 1) >> 1)) >> 1) - q1, -tc0, tc0);
        q[1] = clip_u8(q1 + delta);
        tc += 1;
    }
    let delta = clip_i32(((q0 - p0) * 4 + (p1 - q1) + 4) >> 3, -tc, tc);
    p[3] = clip_u8(p0 + delta);
    q[0] = clip_u8(q0 - delta);
}

/// Normal chroma filter for one line (internal intra edge with bS = 3).
fn filter_chroma_normal_line(p: &mut [u8], q: &mut [u8], alpha: i32, beta: i32, tc: i32) {
    let (p1, p0) = (p[0] as i32, p[1] as i32);
    let (q0, q1) = (q[0] as i32, q[1] as i32);
    if tc <= 0 || (p0 - q0).abs() >= alpha || (p1 - p0).abs() >= beta || (q1 - q0).abs() >= beta {
        return;
    }
    let delta = clip_i32(((q0 - p0) * 4 + (p1 - q1) + 4) >> 3, -tc, tc);
    p[1] = clip_u8(p0 + delta);
    q[0] = clip_u8(q0 - delta);
}

/// Intra chroma filter for one line (p1, p0, q0, q1).
fn filter_chroma_intra_line(p: &mut [u8], q: &mut [u8], alpha: i32, beta: i32) {
    let (p1, p0) = (p[0] as i32, p[1] as i32);
    let (q0, q1) = (q[0] as i32, q[1] as i32);
    if (p0 - q0).abs() >= alpha || (p1 - p0).abs() >= beta || (q1 - q0).abs() >= beta {
        return;
    }
    p[1] = clip_u8((2 * p1 + p0 + q1 + 2) >> 2);
    q[0] = clip_u8((2 * q1 + q0 + p1 + 2) >> 2);
}

/// Filter every edge of an all-intra picture in macroblock raster order.
/// `width`/`height` are padded (macroblock-aligned) luma dimensions.
#[allow(clippy::too_many_arguments)]
pub(crate) fn filter_intra_frame(
    y: &mut [u8],
    u: &mut [u8],
    v: &mut [u8],
    width: usize,
    height: usize,
    stride_y: usize,
    stride_c: usize,
    qp: i32,
    qp_c: i32,
) {
    let (alpha_y, beta_y) = alpha_beta(qp);
    let (alpha_c, beta_c) = alpha_beta(qp_c);
    let qp_idx = qp.clamp(0, 51) as usize;
    let qp_c_idx = qp_c.clamp(0, 51) as usize;
    let mb_w = width / 16;
    let mb_h = height / 16;
    let cw = stride_c;
    for mb_y in 0..mb_h {
        for mb_x in 0..mb_w {
            let x0 = mb_x * 16;
            let y0 = mb_y * 16;
            // Luma vertical edges: macroblock left boundary first, then internal 4-pixel edges.
            for e in 0..4 {
                let ex = x0 + e * 4;
                if e == 0 && mb_x == 0 {
                    continue;
                }
                let (bs, tc) = if e == 0 {
                    (4u8, 0i32)
                } else {
                    (3u8, TC0[qp_idx][2] as i32)
                };
                for row in y0..y0 + 16 {
                    let base = row * stride_y + ex;
                    let mut p = [0u8; 4];
                    let mut q = [0u8; 4];
                    p.copy_from_slice(&y[base - 4..base]);
                    q.copy_from_slice(&y[base..base + 4]);
                    if bs == 4 {
                        filter_luma_intra_line(&mut p, &mut q, alpha_y, beta_y);
                    } else {
                        filter_luma_normal_line(&mut p, &mut q, alpha_y, beta_y, tc);
                    }
                    y[base - 4..base].copy_from_slice(&p);
                    y[base..base + 4].copy_from_slice(&q);
                }
            }
            // Luma horizontal edges.
            for e in 0..4 {
                let ey = y0 + e * 4;
                if e == 0 && mb_y == 0 {
                    continue;
                }
                let (bs, tc) = if e == 0 {
                    (4u8, 0i32)
                } else {
                    (3u8, TC0[qp_idx][2] as i32)
                };
                for col in x0..x0 + 16 {
                    let mut p = [0u8; 4];
                    let mut q = [0u8; 4];
                    for i in 0..4 {
                        p[i] = y[(ey - 4 + i) * stride_y + col];
                        q[i] = y[(ey + i) * stride_y + col];
                    }
                    if bs == 4 {
                        filter_luma_intra_line(&mut p, &mut q, alpha_y, beta_y);
                    } else {
                        filter_luma_normal_line(&mut p, &mut q, alpha_y, beta_y, tc);
                    }
                    for i in 0..4 {
                        y[(ey - 4 + i) * stride_y + col] = p[i];
                        y[(ey + i) * stride_y + col] = q[i];
                    }
                }
            }
            // Chroma vertical then horizontal edges for both planes (4:2:0 8x8 per MB).
            for plane in 0..2 {
                let buf = if plane == 0 { &mut *u } else { &mut *v };
                let cx0 = mb_x * 8;
                let cy0 = mb_y * 8;
                for e in 0..2 {
                    let ex = cx0 + e * 4;
                    if e == 0 && mb_x == 0 {
                        continue;
                    }
                    for row in cy0..cy0 + 8 {
                        let base = row * cw + ex;
                        let mut p = [0u8; 2];
                        let mut q = [0u8; 2];
                        p.copy_from_slice(&buf[base - 2..base]);
                        q.copy_from_slice(&buf[base..base + 2]);
                        if e == 0 {
                            filter_chroma_intra_line(&mut p, &mut q, alpha_c, beta_c);
                        } else {
                            filter_chroma_normal_line(
                                &mut p,
                                &mut q,
                                alpha_c,
                                beta_c,
                                TC0[qp_c_idx][2] as i32 + 1,
                            );
                        }
                        buf[base - 2..base].copy_from_slice(&p);
                        buf[base..base + 2].copy_from_slice(&q);
                    }
                }
                for e in 0..2 {
                    let ey = cy0 + e * 4;
                    if e == 0 && mb_y == 0 {
                        continue;
                    }
                    for col in cx0..cx0 + 8 {
                        let mut p = [0u8; 2];
                        let mut q = [0u8; 2];
                        for i in 0..2 {
                            p[i] = buf[(ey - 2 + i) * cw + col];
                            q[i] = buf[(ey + i) * cw + col];
                        }
                        if e == 0 {
                            filter_chroma_intra_line(&mut p, &mut q, alpha_c, beta_c);
                        } else {
                            filter_chroma_normal_line(
                                &mut p,
                                &mut q,
                                alpha_c,
                                beta_c,
                                TC0[qp_c_idx][2] as i32 + 1,
                            );
                        }
                        for i in 0..2 {
                            buf[(ey - 2 + i) * cw + col] = p[i];
                            buf[(ey + i) * cw + col] = q[i];
                        }
                    }
                }
            }
        }
    }
}
fn mv_differs(a: (i32, i32), b: (i32, i32)) -> bool {
    (a.0 - b.0).abs() >= 4 || (a.1 - b.1).abs() >= 4
}

/// Filter one P picture (all macroblocks are P_L0_16x16 or P_Skip) in macroblock raster
/// order. `mb_nz` holds 16 per-4x4-block luma non-zero flags per macroblock and `mb_mv`
/// holds the coded macroblock motion vector in quarter-luma units.
#[allow(clippy::too_many_arguments)]
pub(crate) fn filter_inter_frame(
    y: &mut [u8],
    u: &mut [u8],
    v: &mut [u8],
    width: usize,
    height: usize,
    stride_y: usize,
    stride_c: usize,
    qp: i32,
    qp_c: i32,
    mb_nz: &[[u8; 16]],
    mb_mv: &[(i32, i32)],
) {
    let (alpha_y, beta_y) = alpha_beta(qp);
    let (alpha_c, beta_c) = alpha_beta(qp_c);
    let qp_idx = qp.clamp(0, 51) as usize;
    let qp_c_idx = qp_c.clamp(0, 51) as usize;
    let mb_w = width / 16;
    let mb_h = height / 16;
    let cw = stride_c;
    let luma_tc = |bs: i32| -> i32 {
        if (1..=3).contains(&bs) {
            TC0[qp_idx][(bs - 1) as usize] as i32
        } else {
            0
        }
    };
    let chroma_tc = |bs: i32| -> i32 {
        if (1..=3).contains(&bs) {
            TC0[qp_c_idx][(bs - 1) as usize] as i32 + 1
        } else {
            0
        }
    };
    for mb_y in 0..mb_h {
        for mb_x in 0..mb_w {
            let idx = mb_y * mb_w + mb_x;
            let x0 = mb_x * 16;
            let y0 = mb_y * 16;
            let cx0 = mb_x * 8;
            let cy0 = mb_y * 8;
            // Vertical edges: left macroblock boundary, then internal edges at x+4/8/12.
            for e in 0..4usize {
                if e == 0 && mb_x == 0 {
                    continue;
                }
                let mut bs = [0i32; 4];
                if e == 0 {
                    let left = idx - 1;
                    for (i, slot) in bs.iter_mut().enumerate() {
                        if mb_nz[left][i * 4 + 3] != 0 || mb_nz[idx][i * 4] != 0 {
                            *slot = 2;
                        } else if mv_differs(mb_mv[left], mb_mv[idx]) {
                            *slot = 1;
                        }
                    }
                } else {
                    for (i, slot) in bs.iter_mut().enumerate() {
                        if mb_nz[idx][i * 4 + (e - 1)] != 0 || mb_nz[idx][i * 4 + e] != 0 {
                            *slot = 2;
                        }
                    }
                }
                if bs.iter().all(|&b| b == 0) {
                    continue;
                }
                for (i, &b) in bs.iter().enumerate() {
                    if b == 0 {
                        continue;
                    }
                    let tc = luma_tc(b);
                    if tc <= 0 {
                        continue;
                    }
                    for row in y0 + i * 4..y0 + i * 4 + 4 {
                        let base = row * stride_y + x0 + e * 4;
                        let mut p = [0u8; 4];
                        let mut q = [0u8; 4];
                        p.copy_from_slice(&y[base - 4..base]);
                        q.copy_from_slice(&y[base..base + 4]);
                        filter_luma_normal_line(&mut p, &mut q, alpha_y, beta_y, tc);
                        y[base - 4..base].copy_from_slice(&p);
                        y[base..base + 4].copy_from_slice(&q);
                    }
                }
                // Chroma edges exist at luma edge positions 0 (MB edge) and 2 (x+8).
                if e == 0 || e == 2 {
                    for plane in 0..2 {
                        let buf = if plane == 0 { &mut *u } else { &mut *v };
                        for (i, &b) in bs.iter().enumerate() {
                            let tc = chroma_tc(b);
                            if tc <= 0 {
                                continue;
                            }
                            for row in cy0 + i * 2..cy0 + i * 2 + 2 {
                                let base = row * cw + cx0 + e * 2;
                                let mut p = [0u8; 2];
                                let mut q = [0u8; 2];
                                p.copy_from_slice(&buf[base - 2..base]);
                                q.copy_from_slice(&buf[base..base + 2]);
                                filter_chroma_normal_line(&mut p, &mut q, alpha_c, beta_c, tc);
                                buf[base - 2..base].copy_from_slice(&p);
                                buf[base..base + 2].copy_from_slice(&q);
                            }
                        }
                    }
                }
            }
            // Horizontal edges: top macroblock boundary, then internal edges at y+4/8/12.
            for e in 0..4usize {
                if e == 0 && mb_y == 0 {
                    continue;
                }
                let mut bs = [0i32; 4];
                if e == 0 {
                    let top = idx - mb_w;
                    for (i, slot) in bs.iter_mut().enumerate() {
                        if mb_nz[top][3 * 4 + i] != 0 || mb_nz[idx][i] != 0 {
                            *slot = 2;
                        } else if mv_differs(mb_mv[top], mb_mv[idx]) {
                            *slot = 1;
                        }
                    }
                } else {
                    for (i, slot) in bs.iter_mut().enumerate() {
                        if mb_nz[idx][(e - 1) * 4 + i] != 0 || mb_nz[idx][e * 4 + i] != 0 {
                            *slot = 2;
                        }
                    }
                }
                if bs.iter().all(|&b| b == 0) {
                    continue;
                }
                for (i, &b) in bs.iter().enumerate() {
                    if b == 0 {
                        continue;
                    }
                    let tc = luma_tc(b);
                    if tc <= 0 {
                        continue;
                    }
                    let ey = y0 + e * 4;
                    for col in x0 + i * 4..x0 + i * 4 + 4 {
                        let mut p = [0u8; 4];
                        let mut q = [0u8; 4];
                        for k in 0..4 {
                            p[k] = y[(ey - 4 + k) * stride_y + col];
                            q[k] = y[(ey + k) * stride_y + col];
                        }
                        filter_luma_normal_line(&mut p, &mut q, alpha_y, beta_y, tc);
                        for k in 0..4 {
                            y[(ey - 4 + k) * stride_y + col] = p[k];
                            y[(ey + k) * stride_y + col] = q[k];
                        }
                    }
                }
                if e == 0 || e == 2 {
                    for plane in 0..2 {
                        let buf = if plane == 0 { &mut *u } else { &mut *v };
                        for (i, &b) in bs.iter().enumerate() {
                            let tc = chroma_tc(b);
                            if tc <= 0 {
                                continue;
                            }
                            let ey = cy0 + e * 2;
                            for col in cx0 + i * 2..cx0 + i * 2 + 2 {
                                let mut p = [0u8; 2];
                                let mut q = [0u8; 2];
                                for k in 0..2 {
                                    p[k] = buf[(ey - 2 + k) * cw + col];
                                    q[k] = buf[(ey + k) * cw + col];
                                }
                                filter_chroma_normal_line(&mut p, &mut q, alpha_c, beta_c, tc);
                                for k in 0..2 {
                                    buf[(ey - 2 + k) * cw + col] = p[k];
                                    buf[(ey + k) * cw + col] = q[k];
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}
