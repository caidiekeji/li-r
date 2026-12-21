#![cfg(feature = "h264")]

//! Cross-checks the self-developed H.264 encoder against the system FFmpeg decoder.
//! FFmpeg is only a test oracle; it is never part of the engine runtime.

use std::fs;
use std::process::Command;

use rsre::config::{VideoCodec, VideoProfile};
use rsre::encode::{H264Encoder, VideoEncoder, VideoEncoderConfig};
use rsre::frame::{ColorMetadata, FrameFormat, FramePayload, NormalizedFrame};
use rsre::time::{MediaDuration, MediaTime};

fn frame_pattern(w: u32, h: u32, seed: u8, pts_ns: u64) -> NormalizedFrame {
    let (wu, hu) = (w as usize, h as usize);
    let mut payload = vec![0u8; wu * hu + 2 * (wu / 2) * (hu / 2)];
    for y in 0..hu {
        for x in 0..wu {
            let v = ((x * 3 + y * 2 + seed as usize * 17) % 200 + 28) as u8;
            payload[y * wu + x] = v;
        }
    }
    let uv_off = wu * hu;
    for y in 0..hu / 2 {
        for x in 0..wu / 2 {
            let u = ((x * 5 + y + seed as usize * 11) % 180 + 32) as u8;
            let v = ((x + y * 7 + seed as usize * 5) % 180 + 32) as u8;
            payload[uv_off + y * wu + x * 2] = u;
            payload[uv_off + y * wu + x * 2 + 1] = v;
        }
    }
    NormalizedFrame {
        pts: MediaTime::from_nanos(pts_ns),
        seq: 0,
        width: w,
        height: h,
        stride: w as i32,
        format: FrameFormat::Nv12,
        dirty_rects: Vec::new(),
        color_metadata: ColorMetadata::sdr_bt709(),
        payload: FramePayload::Cpu(payload),
    }
}

fn avcc_to_annexb(data: &[u8], out: &mut Vec<u8>) {
    let mut pos = 0;
    while pos + 4 <= data.len() {
        let len =
            u32::from_be_bytes([data[pos], data[pos + 1], data[pos + 2], data[pos + 3]]) as usize;
        pos += 4;
        out.extend_from_slice(&[0, 0, 0, 1]);
        out.extend_from_slice(&data[pos..pos + len]);
        pos += len;
    }
}

#[test]
fn encoded_stream_decodes_cleanly_with_ffmpeg() {
    if Command::new("ffmpeg").arg("-version").output().is_err() {
        eprintln!("skipping: ffmpeg not available");
        return;
    }
    let (w, h) = (640u32, 360u32);
    let mut enc = H264Encoder::new();
    enc.configure(&VideoEncoderConfig {
        codec: VideoCodec::H264,
        profile: VideoProfile::Baseline,
        width: w,
        height: h,
        fps: 30,
        bitrate_bps: 3_000_000,
        keyframe_interval: MediaDuration::from_secs(2),
        input_format: FrameFormat::Nv12,
    })
    .unwrap();

    let sources = [
        frame_pattern(w, h, 1, 0),
        frame_pattern(w, h, 2, 33_333_333),
        frame_pattern(w, h, 2, 66_666_666),
        frame_pattern(w, h, 3, 100_000_000),
        frame_pattern(w, h, 4, 133_333_333),
        frame_pattern(w, h, 4, 166_666_666),
    ];
    let mut stream = Vec::new();
    let extra = enc.extradata().unwrap().to_vec();
    // Parse SPS/PPS out of the AVCC record.
    let mut p = 6;
    let sps_len = u16::from_be_bytes([extra[p], extra[p + 1]]) as usize;
    p += 2;
    let sps = &extra[p..p + sps_len];
    p += sps_len;
    let pps_count = extra[p];
    assert_eq!(pps_count, 1);
    p += 1;
    let pps_len = u16::from_be_bytes([extra[p], extra[p + 1]]) as usize;
    p += 2;
    let pps = &extra[p..p + pps_len];
    for nal in [sps, pps] {
        stream.extend_from_slice(&[0, 0, 0, 1]);
        stream.extend_from_slice(nal);
    }
    let mut keyframes = 0;
    let mut keyframe_sizes = Vec::new();
    for (i, _) in sources.iter().enumerate() {
        if i == 4 {
            enc.request_keyframe();
        }
        // Rebuild the frame to submit by value (frames are moved into the encoder).
        let src = &sources[i];
        let frame = NormalizedFrame {
            pts: src.pts,
            seq: src.seq,
            width: src.width,
            height: src.height,
            stride: src.stride,
            format: src.format,
            dirty_rects: src.dirty_rects.clone(),
            color_metadata: src.color_metadata,
            payload: FramePayload::Cpu(src.cpu_bytes().unwrap().to_vec()),
        };
        enc.submit(frame).unwrap();
        let packets: Vec<_> = std::iter::from_fn(|| enc.poll_packet()).collect();
        assert_eq!(packets.len(), 1);
        if packets[0].keyframe {
            keyframes += 1;
            keyframe_sizes.push(packets[0].data.len());
        }
        avcc_to_annexb(&packets[0].data, &mut stream);
    }
    assert_eq!(keyframes, 2);
    enc.flush().unwrap();

    let dir = std::env::temp_dir().join(format!("rsre_h264_test_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let h264_path = dir.join("stream.h264");
    fs::write(&h264_path, &stream).unwrap();

    let run = |sync_args: &[&str]| {
        Command::new("ffmpeg")
            .args(["-v", "error", "-y", "-i"])
            .arg(&h264_path)
            .args(sync_args)
            .args(["-f", "rawvideo", "-pix_fmt", "yuv420p"])
            .arg(dir.join("decoded.yuv"))
            .output()
            .unwrap()
    };
    let first = run(&["-vsync", "0"]);
    let out = if !first.status.success()
        && String::from_utf8_lossy(&first.stderr).contains("Unrecognized option 'vsync'")
    {
        run(&["-fps_mode", "passthrough"])
    } else {
        first
    };
    assert!(
        out.status.success(),
        "ffmpeg failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    // Warnings about "concealing errors" would indicate bitstream corruption.
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.trim().is_empty(),
        "ffmpeg reported decoding problems: {stderr}"
    );

    let decoded = fs::read(dir.join("decoded.yuv")).unwrap();
    let frame_bytes = (w * h + 2 * (w / 2) * (h / 2)) as usize;
    assert_eq!(
        decoded.len(),
        frame_bytes * sources.len(),
        "unexpected decoded frame count"
    );

    // Keyframes are Intra_16x16 transform-coded (not I_PCM): decoded YUV420 is
    // lossy at QP26 and must be close to the source without exceeding raw size.
    let y_size = (w * h) as usize;
    let c_size = y_size / 4;
    let raw_frame_bytes = y_size + 2 * c_size;
    for size in &keyframe_sizes {
        assert!(
            *size < raw_frame_bytes / 2,
            "keyframe is unexpectedly large ({size} bytes for raw {raw_frame_bytes})"
        );
    }
    let d0 = &decoded[..frame_bytes];
    let src0 = sources[0].cpu_bytes().unwrap();
    let mut luma_mae = 0u64;
    for y in 0..y_size {
        luma_mae += (d0[y] as i32 - src0[y] as i32).unsigned_abs() as u64;
    }
    let avg = luma_mae as f64 / y_size as f64;
    assert!(avg < 8.0, "IDR luma MAE too high: {avg:.2}");
    let mut cb_mae = 0u64;
    let mut cr_mae = 0u64;
    for i in 0..c_size {
        cb_mae += (d0[y_size + i] as i32 - src0[y_size + i * 2] as i32).unsigned_abs() as u64;
        cr_mae += (d0[y_size + c_size + i] as i32 - src0[y_size + i * 2 + 1] as i32).unsigned_abs()
            as u64;
    }
    let cb_avg = cb_mae as f64 / c_size as f64;
    let cr_avg = cr_mae as f64 / c_size as f64;
    assert!(cb_avg < 8.0, "IDR Cb MAE too high: {cb_avg:.2}");
    assert!(cr_avg < 8.0, "IDR Cr MAE too high: {cr_avg:.2}");

    // All frames are transform-coded; compare mean absolute luma error against the source.
    for (idx, src) in sources.iter().enumerate() {
        let frame = &decoded[idx * frame_bytes..(idx + 1) * frame_bytes];
        let src_bytes = src.cpu_bytes().unwrap();
        let mut mae = 0u64;
        for y in 0..y_size {
            mae += (frame[y] as i32 - src_bytes[y] as i32).unsigned_abs() as u64;
        }
        let avg = mae as f64 / y_size as f64;
        assert!(avg < 8.0, "frame {idx} luma MAE too high: {avg:.2}");
    }

    // ffprobe should report a valid Baseline stream with 6 frames.
    let probe = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-count_frames",
            "-show_entries",
        ])
        .arg("stream=codec_name,profile,width,height,pix_fmt,nb_read_frames")
        .arg("-of")
        .arg("default=noprint_wrappers=1")
        .arg(&h264_path)
        .output()
        .unwrap();
    assert!(
        probe.status.success(),
        "ffprobe failed: {}",
        String::from_utf8_lossy(&probe.stderr)
    );
    let text = String::from_utf8_lossy(&probe.stdout);
    assert!(text.contains("codec_name=h264"), "{text}");
    assert!(
        text.contains("profile=Constrained Baseline") || text.contains("profile=Baseline"),
        "{text}"
    );
    assert!(text.contains("width=640"), "{text}");
    assert!(text.contains("height=360"), "{text}");
    assert!(text.contains("pix_fmt=yuv420p"), "{text}");
    assert!(text.contains("nb_read_frames=6"), "{text}");
    let _ = fs::remove_dir_all(&dir);
}

fn scene_frame(w: u32, h: u32, invert: bool, pts_ns: u64) -> NormalizedFrame {
    let (wu, hu) = (w as usize, h as usize);
    let mut payload = vec![0u8; wu * hu + 2 * (wu / 2) * (hu / 2)];
    for y in 0..hu {
        for x in 0..wu {
            let ramp = ((x * 3 + y * 2) % 200 + 28) as u8;
            payload[y * wu + x] = if invert { 235 - ramp } else { ramp };
        }
    }
    let uv_off = wu * hu;
    for y in 0..hu / 2 {
        for x in 0..wu / 2 {
            let u = ((x * 5 + y) % 180 + 32) as u8;
            let v = ((x + y * 7) % 180 + 32) as u8;
            payload[uv_off + y * wu + x * 2] = if invert { 255 - u } else { u };
            payload[uv_off + y * wu + x * 2 + 1] = if invert { 255 - v } else { v };
        }
    }
    NormalizedFrame {
        pts: MediaTime::from_nanos(pts_ns),
        seq: 0,
        width: w,
        height: h,
        stride: w as i32,
        format: FrameFormat::Nv12,
        dirty_rects: Vec::new(),
        color_metadata: ColorMetadata::sdr_bt709(),
        payload: FramePayload::Cpu(payload),
    }
}

#[test]
fn hard_scene_cut_triggers_idr_and_decodes_cleanly() {
    if Command::new("ffmpeg").arg("-version").output().is_err() {
        eprintln!("skipping: ffmpeg not available");
        return;
    }
    let (w, h) = (640u32, 360u32);
    let mut enc = H264Encoder::new();
    enc.configure(&VideoEncoderConfig {
        codec: VideoCodec::H264,
        profile: VideoProfile::Baseline,
        width: w,
        height: h,
        fps: 30,
        bitrate_bps: 3_000_000,
        keyframe_interval: MediaDuration::from_secs(10),
        input_format: FrameFormat::Nv12,
    })
    .unwrap();
    let extra = enc.extradata().unwrap().to_vec();
    let mut stream = Vec::new();
    let mut p = 6;
    let sps_len = u16::from_be_bytes([extra[p], extra[p + 1]]) as usize;
    p += 2;
    let sps = extra[p..p + sps_len].to_vec();
    p += sps_len;
    p += 1;
    let pps_len = u16::from_be_bytes([extra[p], extra[p + 1]]) as usize;
    p += 2;
    let pps = extra[p..p + pps_len].to_vec();
    for nal in [sps, pps] {
        stream.extend_from_slice(&[0, 0, 0, 1]);
        stream.extend_from_slice(&nal);
    }

    let sources = [
        scene_frame(w, h, false, 0),
        scene_frame(w, h, false, 33_333_333),
        scene_frame(w, h, true, 66_666_666),
        scene_frame(w, h, true, 100_000_000),
    ];
    let mut keyframe_flags = Vec::new();
    for src in &sources {
        enc.submit(NormalizedFrame {
            pts: src.pts,
            seq: 0,
            width: w,
            height: h,
            stride: w as i32,
            format: FrameFormat::Nv12,
            dirty_rects: Vec::new(),
            color_metadata: ColorMetadata::sdr_bt709(),
            payload: FramePayload::Cpu(src.cpu_bytes().unwrap().to_vec()),
        })
        .unwrap();
        let packets: Vec<_> = std::iter::from_fn(|| enc.poll_packet()).collect();
        assert_eq!(packets.len(), 1);
        keyframe_flags.push(packets[0].keyframe);
        avcc_to_annexb(&packets[0].data, &mut stream);
    }
    assert_eq!(
        keyframe_flags,
        vec![true, false, true, false],
        "hard scene cut must be promoted to IDR; frames after each IDR stay P frames"
    );

    let dir = std::env::temp_dir().join(format!("rsre_scene_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let h264_path = dir.join("scene.h264");
    fs::write(&h264_path, &stream).unwrap();
    let run = |sync_args: &[&str]| {
        Command::new("ffmpeg")
            .args(["-hide_banner", "-loglevel", "warning", "-y", "-i"])
            .arg(&h264_path)
            .args(sync_args)
            .args(["-f", "rawvideo", "-pix_fmt", "yuv420p", "-"])
            .output()
            .unwrap()
    };
    let first = run(&["-vsync", "0"]);
    let out = if !first.status.success()
        && String::from_utf8_lossy(&first.stderr).contains("Unrecognized option 'vsync'")
    {
        run(&["-fps_mode", "passthrough"])
    } else {
        first
    };
    assert!(
        out.status.success(),
        "ffmpeg failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        !stderr.to_lowercase().contains("error") && !stderr.to_lowercase().contains("corrupt"),
        "ffmpeg reported bitstream errors: {stderr}"
    );
    let frame_bytes = (w * h + 2 * (w / 2) * (h / 2)) as usize;
    let y_size = (w * h) as usize;
    assert!(out.stdout.len() >= frame_bytes * sources.len());
    for idx in [2usize, 3usize] {
        let frame = &out.stdout[idx * frame_bytes..(idx + 1) * frame_bytes];
        let src_bytes = sources[idx].cpu_bytes().unwrap();
        let mut mae = 0u64;
        for y in 0..y_size {
            mae += (frame[y] as i32 - src_bytes[y] as i32).unsigned_abs() as u64;
        }
        let avg = mae as f64 / y_size as f64;
        assert!(
            avg < 8.0,
            "post-scene-cut frame {idx} luma MAE too high: {avg:.2}"
        );
    }
    let _ = fs::remove_dir_all(&dir);
}
