//! RSRE encoder benchmark harness.
//!
//! Measures the self-developed H.264 encoder (frame preparation is excluded from timing;
//! input is NV12 produced directly, matching the normalizer output consumed by the encoder).
//! Results are reported as JSON lines so they can be archived in the performance report.

use std::fs::File;
use std::io::Write;
use std::time::Instant;

use rsre::config::{EncoderPreference, VideoCodec, VideoProfile};
use rsre::encode::{create_video_encoder, VideoEncoderConfig};
use rsre::frame::{ColorMetadata, FrameFormat, FramePayload, NormalizedFrame};
use rsre::time::{MediaDuration, MediaTime};

const USAGE: &str = "rsre-bench [OPTIONS]\n\
  --resolutions LIST    Comma-separated WxH[@FPS] (default 1920x1080@60,2560x1440@60,3840x2160@60)\n\
  --frames N            Frames per resolution (default 60)\n\
  --keyframe-ms N       Keyframe interval in ms (default 2000)\n\
  --bitrate-mbps F      Target bitrate in Mbps (default 8)\n\
  --out FILE            Also write the JSON lines to FILE\n\
  --help\n";

fn make_nv12(width: u32, height: u32, frame_index: u64) -> Vec<u8> {
    let w = width as usize;
    let h = height as usize;
    let mut data = vec![0u8; w * h + w * h / 2];
    let (y_plane, uv_plane) = data.split_at_mut(w * h);
    let shift = (frame_index * 3) as usize;
    for row in 0..h {
        let base = row * w;
        for col in 0..w {
            // Moving gradient + deterministic block pattern (no randomness in measurement).
            let moving = (col + shift) & 0xFF;
            let bar = if ((col >> 5) + (row >> 5) + frame_index as usize) % 7 == 0 {
                60
            } else {
                0
            };
            y_plane[base + col] =
                (40 + ((row + shift / 2) & 0x7F) + (moving >> 1) + bar).min(235) as u8;
        }
    }
    for (i, pair) in uv_plane.chunks_exact_mut(2).enumerate() {
        let t = (i + shift / 2) & 0xFF;
        pair[0] = (100 + (t >> 2)) as u8;
        pair[1] = (140 - (t >> 2)) as u8;
    }
    data
}

fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = ((sorted.len() - 1) as f64 * p).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

fn peak_rss_kb() -> u64 {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| {
            s.lines()
                .find(|l| l.starts_with("VmHWM:"))
                .and_then(|l| l.split_whitespace().nth(1).and_then(|v| v.parse().ok()))
        })
        .unwrap_or(0)
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut specs = vec![
        (1920u32, 1080u32, 60u32),
        (2560, 1440, 60),
        (3840, 2160, 60),
    ];
    let mut frames: u64 = 60;
    let mut keyframe_ms: u64 = 2000;
    let mut bitrate_mbps: f64 = 8.0;
    let mut out_path: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        let need = |i: usize| -> String {
            args.get(i + 1).cloned().unwrap_or_else(|| {
                eprintln!("missing value for {}", args[i]);
                std::process::exit(2);
            })
        };
        match args[i].as_str() {
            "--help" | "-h" => {
                print!("{USAGE}");
                return;
            }
            "--resolutions" => {
                let list = need(i);
                specs.clear();
                for item in list.split(',') {
                    let (dims, fps) = item.split_once('@').unwrap_or((item, "60"));
                    let (w, h) = dims.split_once('x').unwrap_or_else(|| {
                        eprintln!("bad resolution '{item}'");
                        std::process::exit(2);
                    });
                    specs.push((
                        w.parse().unwrap_or_else(|_| std::process::exit(2)),
                        h.parse().unwrap_or_else(|_| std::process::exit(2)),
                        fps.parse().unwrap_or_else(|_| std::process::exit(2)),
                    ));
                }
                i += 2;
            }
            "--frames" => {
                frames = need(i).parse().unwrap_or_else(|_| std::process::exit(2));
                i += 2;
            }
            "--keyframe-ms" => {
                keyframe_ms = need(i).parse().unwrap_or_else(|_| std::process::exit(2));
                i += 2;
            }
            "--bitrate-mbps" => {
                bitrate_mbps = need(i).parse().unwrap_or_else(|_| std::process::exit(2));
                i += 2;
            }
            "--out" => {
                out_path = Some(need(i));
                i += 2;
            }
            other => {
                eprintln!("unknown option '{other}'\n{USAGE}");
                std::process::exit(2);
            }
        }
    }
    let mut out_file = out_path.as_ref().map(|p| {
        File::create(p).unwrap_or_else(|e| {
            eprintln!("cannot create {p}: {e}");
            std::process::exit(1);
        })
    });
    let mut failures = false;
    for (width, height, fps) in specs {
        let cfg = VideoEncoderConfig {
            codec: VideoCodec::H264,
            profile: VideoProfile::Baseline,
            width,
            height,
            fps,
            bitrate_bps: (bitrate_mbps * 1_000_000.0) as u32,
            keyframe_interval: MediaDuration::from_millis(keyframe_ms),
            input_format: FrameFormat::Nv12,
        };
        let mut encoder = match create_video_encoder(
            VideoCodec::H264,
            VideoProfile::Baseline,
            EncoderPreference::Software,
        ) {
            Ok(e) => e,
            Err(e) => {
                eprintln!("error: {e}");
                std::process::exit(1);
            }
        };
        if let Err(e) = encoder.configure(&cfg) {
            eprintln!("configure failed for {width}x{height}: {e}");
            failures = true;
            continue;
        }
        let stride = (width as i32) * 1;
        let mut latencies_ms: Vec<f64> = Vec::with_capacity(frames as usize);
        let mut total_bytes: u64 = 0;
        let mut keyframes: u64 = 0;
        let mut packets: u64 = 0;
        let mut first_frame_bytes: u64 = 0;
        let mut encode_ns_total: u128 = 0;
        let wall_start = Instant::now();
        for n in 0..frames {
            let data = make_nv12(width, height, n);
            let frame = NormalizedFrame {
                pts: MediaTime::from_nanos((n * 1_000_000_000) / fps as u64),
                seq: n,
                width,
                height,
                stride,
                format: FrameFormat::Nv12,
                dirty_rects: Vec::new(),
                color_metadata: ColorMetadata::default(),
                payload: FramePayload::Cpu(data),
            };
            let t0 = Instant::now();
            if let Err(e) = encoder.submit(frame) {
                eprintln!("submit failed at frame {n}: {e}");
                failures = true;
                break;
            }
            while let Some(pkt) = encoder.poll_packet() {
                if n == 0 && packets == 0 {
                    first_frame_bytes = pkt.data.len() as u64;
                }
                total_bytes += pkt.data.len() as u64;
                if pkt.keyframe {
                    keyframes += 1;
                }
                packets += 1;
            }
            let dt = t0.elapsed().as_nanos();
            encode_ns_total += dt;
            latencies_ms.push(dt as f64 / 1_000_000.0);
        }
        match encoder.flush() {
            Ok(rest) => {
                for pkt in rest {
                    total_bytes += pkt.data.len() as u64;
                    if pkt.keyframe {
                        keyframes += 1;
                    }
                    packets += 1;
                }
            }
            Err(e) => {
                eprintln!("flush failed: {e}");
                failures = true;
            }
        }
        let wall = wall_start.elapsed().as_secs_f64();
        latencies_ms.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        let avg_ms = if latencies_ms.is_empty() {
            0.0
        } else {
            encode_ns_total as f64 / 1_000_000.0 / latencies_ms.len() as f64
        };
        let media_secs = frames as f64 / fps as f64;
        let json = format!(
            "{{\"benchmark\":\"h264-encode\",\"implementation\":\"{}\",\"width\":{},\"height\":{},\"target_fps\":{},\"requested_frames\":{},\"encoded_packets\":{},\"wall_secs\":{:.3},\"encode_fps\":{:.2},\"realtime_x\":{:.2},\"frame_ms\":{{\"avg\":{:.2},\"p50\":{:.2},\"p95\":{:.2},\"max\":{:.2}}},\"output_bytes\":{},\"first_frame_bytes\":{},\"keyframes\":{},\"avg_bitrate_mbps\":{:.2},\"peak_rss_kb\":{},\"ok\":{}}}",
            encoder.name(),
            width,
            height,
            fps,
            frames,
            packets,
            wall,
            if wall > 0.0 { packets as f64 / wall } else { 0.0 },
            if media_secs > 0.0 && wall > 0.0 { media_secs / wall } else { 0.0 },
            avg_ms,
            percentile(&latencies_ms, 0.50),
            percentile(&latencies_ms, 0.95),
            latencies_ms.last().copied().unwrap_or(0.0),
            total_bytes,
            first_frame_bytes,
            keyframes,
            if media_secs > 0.0 { total_bytes as f64 * 8.0 / media_secs / 1_000_000.0 } else { 0.0 },
            peak_rss_kb(),
            !failures && packets >= frames,
        );
        println!("{json}");
        if let Some(file) = out_file.as_mut() {
            let _ = writeln!(file, "{json}");
        }
    }
    if failures {
        std::process::exit(1);
    }
}
