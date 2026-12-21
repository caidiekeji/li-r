//! Deterministic property-style tests: seeded pseudo-random inputs assert invariants across
//! normalizer, converters, router back-pressure, resampler and configuration serialization.

use std::sync::Arc;

use rsre::audio::pcm::{ChannelConverter, Resampler};
use rsre::config::{json_string, EngineConfig, OverflowPolicy};
use rsre::convert::{bgra_to_nv12, nv12_to_bgra, rotate_bgra};
use rsre::frame::{ColorMetadata, FrameFormat, FramePayload, NormalizedFrame, RawFrame};
use rsre::normalizer::{FrameNormalizer, NormalizeConfig};
use rsre::router::{FrameRouter, PopOutcome, PushOutcome, RouterConfig};
use rsre::telemetry::Metrics;
use rsre::time::MediaTime;

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        self.0 >> 11
    }
    fn range(&mut self, lo: u64, hi: u64) -> u64 {
        lo + self.next() % (hi - lo)
    }
}

fn synthetic_frame(width: u32, height: u32, pts: u64) -> NormalizedFrame {
    NormalizedFrame {
        pts: MediaTime::from_nanos(pts),
        seq: pts / 1_000_000,
        width,
        height,
        stride: width as i32,
        format: FrameFormat::Nv12,
        dirty_rects: Vec::new(),
        color_metadata: ColorMetadata::default(),
        payload: FramePayload::Cpu(vec![0u8; (width * height + width * height / 2) as usize]),
    }
}

#[test]
fn normalizer_random_geometry_rotation_stride_invariants() {
    let mut rng = Rng(0x5eed_0001);
    let rotations = [0u16, 90, 180, 270];
    for case in 0..120 {
        let width = 2 * rng.range(1, 60) as u32;
        let height = 2 * rng.range(1, 45) as u32;
        let rotation = rotations[(rng.next() % 4) as usize];
        let padding = rng.range(0, 5) as usize * 4;
        let stride = width as usize * 4 + padding;
        let mut data = vec![0u8; stride * height as usize];
        for (i, b) in data.iter_mut().enumerate() {
            *b = ((i * 13 + case as usize * 7) & 0xFF) as u8;
        }
        let mut raw = RawFrame::cpu(
            MediaTime::from_nanos(case as u64 * 16_666_667),
            width,
            height,
            stride as i32,
            FrameFormat::Bgra8,
            data,
        );
        raw.rotation_degrees = rotation;
        let mut normalizer = FrameNormalizer::new(NormalizeConfig {
            output_format: FrameFormat::Nv12,
            rotation_override: None,
            tone_map_hdr: false,
        });
        let frame = normalizer
            .normalize(raw)
            .expect("valid BGRA frame normalizes");
        let (ew, eh) = if rotation == 90 || rotation == 270 {
            (height, width)
        } else {
            (width, height)
        };
        assert_eq!((frame.width, frame.height), (ew, eh), "case {case}");
        assert_eq!(frame.format, FrameFormat::Nv12);
        assert_eq!(frame.stride, ew as i32);
        match &frame.payload {
            FramePayload::Cpu(bytes) => {
                assert_eq!(bytes.len(), (ew * eh + ew * eh / 2) as usize, "case {case}");
            }
            _ => panic!("expected CPU payload"),
        }
        assert!(frame
            .dirty_rects
            .iter()
            .all(|r| r.x >= 0 && r.y >= 0 && r.width <= ew && r.height <= eh));
    }
}

#[test]
fn converter_roundtrip_is_bounded_and_invalid_sizes_are_rejected() {
    let mut rng = Rng(0x5eed_0002);
    for case in 0..40 {
        let w = 2 * rng.range(2, 40) as u32;
        let h = 2 * rng.range(2, 30) as u32;
        let mut bgra = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let i = ((y * w + x) * 4) as usize;
                // Smooth image avoids pathological chroma errors; still varies per case.
                let luma = (40 + (x * 3 + y * 2 + case) % 160) as u8;
                bgra[i] = luma.saturating_sub(10);
                bgra[i + 1] = luma;
                bgra[i + 2] = luma.saturating_add(10);
                bgra[i + 3] = 0xFF;
            }
        }
        let nv12 = bgra_to_nv12(&bgra, w, h, (w * 4) as i32).unwrap();
        assert_eq!(nv12.len(), (w * h + w * h / 2) as usize);
        let back = nv12_to_bgra(&nv12, w, h).unwrap();
        assert_eq!(back.len(), bgra.len());
        let max_diff = bgra
            .iter()
            .zip(back.iter())
            .enumerate()
            .filter(|(i, _)| i % 4 != 3)
            .map(|(_, (a, b))| (*a as i32 - *b as i32).abs())
            .max()
            .unwrap_or(0);
        assert!(max_diff <= 48, "roundtrip drift {max_diff} for {w}x{h}");
        for deg in [0u16, 90, 180, 270] {
            let rotated = rotate_bgra(&bgra, w, h, deg).unwrap();
            let (ew, eh) = if deg == 90 || deg == 270 {
                (h, w)
            } else {
                (w, h)
            };
            assert_eq!(rotated.len(), (ew * eh * 4) as usize);
            assert_eq!(
                rotate_bgra(&bgra, w, h, deg + 45)
                    .unwrap_err()
                    .code()
                    .name(),
                "INVALID_FRAME"
            );
        }
        // Truncated buffers must return an error, never panic.
        assert!(bgra_to_nv12(&bgra[..bgra.len() - 4], w, h, (w * 4) as i32).is_err());
        assert!(nv12_to_bgra(&nv12[..nv12.len() - 1], w, h).is_err());
    }
}

#[test]
fn router_under_random_push_pop_never_exceeds_capacity_or_reorders() {
    let mut rng = Rng(0x5eed_0003);
    let policies = [
        OverflowPolicy::DropOldest,
        OverflowPolicy::CoalesceDirty,
        OverflowPolicy::Backpressure,
    ];
    for (p_idx, policy) in policies.iter().enumerate() {
        let capacity = 1 + (rng.range(1, 6) as usize);
        let router = FrameRouter::new(
            RouterConfig {
                capacity,
                policy: *policy,
                max_frame_age_ns: 1_000_000_000,
                overload_threshold: 4,
            },
            Arc::new(Metrics::new()),
        );
        let mut now = 0u64;
        let mut popped_pts: Vec<u64> = Vec::new();
        let mut last_pushed_seq: i64 = -1;
        for step in 0..300 {
            now += rng.range(1, 12) * 1_000_000;
            if rng.next() % 10 < 7 {
                let seq = step as u64;
                let frame = synthetic_frame(4, 4, seq * 5_000_000);
                let outcome = router.push(frame, now);
                match (policy, outcome) {
                    (OverflowPolicy::Backpressure, PushOutcome::DroppedNewest) => {
                        // Backpressure never waits or replaces: the new frame is rejected.
                        assert_eq!(router.stats().depth, capacity);
                    }
                    (
                        _,
                        PushOutcome::Queued
                        | PushOutcome::ReplacedOldest { .. }
                        | PushOutcome::Coalesced { .. }
                        | PushOutcome::DroppedNewest
                        | PushOutcome::SustainedOverload { .. }
                        | PushOutcome::Closed,
                    ) => {}
                }
                last_pushed_seq = seq as i64;
                let depth = router.stats().depth;
                assert!(
                    depth <= capacity,
                    "policy {p_idx:?} depth {depth} > {capacity}"
                );
            } else {
                match router.pop(now, std::time::Duration::from_millis(0)) {
                    PopOutcome::Frame(f) => {
                        assert_eq!(f.seq, f.pts.as_nanos() / 1_000_000);
                        popped_pts.push(f.pts.as_nanos());
                    }
                    PopOutcome::Timeout { .. } => {}
                    PopOutcome::Closed => panic!("router not closed"),
                }
            }
        }
        let _ = last_pushed_seq;
        // Draining must preserve strict PTS ordering and end with Closed after close().
        while let PopOutcome::Frame(f) =
            router.pop(now + 100_000_000_000, std::time::Duration::from_millis(0))
        {
            popped_pts.push(f.pts.as_nanos());
        }
        assert!(
            popped_pts.windows(2).all(|w| w[0] < w[1]),
            "PTS reordered under {policy:?}"
        );
        router.close();
        assert!(matches!(
            router.pop(now, std::time::Duration::from_millis(0)),
            PopOutcome::Closed
        ));
    }
}

#[test]
fn resampler_random_rate_pairs_keep_length_and_bounded_samples() {
    let mut rng = Rng(0x5eed_0004);
    let rates = [8_000u32, 16_000, 22_050, 32_000, 44_100, 48_000, 96_000];
    for _ in 0..60 {
        let in_rate = rates[rng.range(0, rates.len() as u64) as usize];
        let out_rate = rates[rng.range(0, rates.len() as u64) as usize];
        let channels = if rng.next() % 2 == 0 { 1u16 } else { 2u16 };
        let input_frames = rng.range(80, 1500) as usize;
        let mut input = Vec::with_capacity(input_frames * channels as usize);
        for n in 0..input_frames * channels as usize {
            let v = ((n as f64 * 0.11).sin() * 20_000.0) as i16;
            input.push(v);
        }
        let mut resampler = Resampler::new(in_rate, out_rate, channels);
        let mut output = Vec::new();
        let chunk_frames = 64usize;
        for chunk in input.chunks(chunk_frames * channels as usize) {
            output.extend(resampler.process(chunk));
        }
        let out_frames = output.len() / channels as usize;
        let expected = input_frames as f64 * out_rate as f64 / in_rate as f64;
        assert!(
            (out_frames as f64 - expected).abs() <= 8.0 + input_frames as f64 * 0.01,
            "resample {in_rate}->{out_rate} frames {out_frames} expected ~{expected}"
        );
        assert!(!output.is_empty());
        assert!(output.len() % channels as usize == 0);
        // Channel down-mix/up-mix preserves exact frame count.
        let target = if channels == 1 { 2 } else { 1 };
        let converted = ChannelConverter::convert(&output, channels, target);
        assert_eq!(converted.len() % target as usize, 0);
        let expected_frames = if target == 1 {
            output.len() / 2
        } else {
            output.len() * 2
        };
        assert_eq!(converted.len(), expected_frames);
    }
}

#[test]
fn config_validation_and_json_escaping_hold_for_random_values() {
    let mut rng = Rng(0x5eed_0005);
    for _ in 0..100 {
        let mut cfg = EngineConfig {
            output: std::env::temp_dir().join("rsre_property_out.mp4"),
            capture: rsre::config::CaptureSource::Synthetic {
                width: 320,
                height: 180,
                animated: true,
            },
            ..EngineConfig::default()
        };
        cfg.fps = rng.range(1, 121) as u32;
        cfg.bitrate_bps = rng.range(100_000, 100_000_001) as u32;
        assert!(
            cfg.validate().is_ok(),
            "valid config rejected: fps={} bitrate={}",
            cfg.fps,
            cfg.bitrate_bps
        );
        let bad_fps = if rng.next() % 2 == 0 {
            0
        } else {
            121 + rng.range(0, 500) as u32
        };
        cfg.fps = bad_fps;
        assert_eq!(cfg.validate().unwrap_err().code().name(), "INVALID_CONFIG");
        cfg.fps = 30;
        cfg.queue_capacity = 0;
        assert!(cfg.validate().is_err());
        cfg.queue_capacity = 3;
        cfg.keyframe_interval = rsre::time::MediaDuration::from_millis(0);
        assert!(cfg.validate().is_err());
    }
    let nasty = "quote\" slash\\ newline\n tab\t nul\u{0001} 中文 😀";
    let escaped = json_string(nasty);
    assert!(escaped.starts_with('"') && escaped.ends_with('"'));
    assert!(
        escaped.contains("\\\"")
            && escaped.contains("\\\\")
            && escaped.contains("\\n")
            && escaped.contains("\\t")
    );
    assert!(escaped.contains("中文") && escaped.contains("😀"));
    let mut cfg = EngineConfig {
        output: std::path::PathBuf::from("/home/alice/secret/private.mp4"),
        title: Some("Alice's private window — 机密".into()),
        log_sensitive: false,
        ..EngineConfig::default()
    };
    let diag = cfg.to_diagnostic_json();
    assert!(
        !diag.contains("alice"),
        "sensitive path leaked in diagnostics: {diag}"
    );
    assert!(
        !diag.contains("机密"),
        "sensitive title leaked in diagnostics: {diag}"
    );
    cfg.log_sensitive = true;
    let diag_sensitive = cfg.to_diagnostic_json();
    assert!(diag_sensitive.contains("alice"));
}
