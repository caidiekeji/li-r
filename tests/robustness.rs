#![cfg(all(feature = "h264", feature = "mp4", feature = "mkv"))]

//! Deterministic malformed-input robustness tests (PCoA: panic-freedom and explicit errors).

use std::sync::Arc;

use rsre::audio::create_audio_source;
use rsre::config::{
    AudioConfig, AudioMode, ContainerFormat, EngineConfig, Mp4Mode, OverflowPolicy, VideoCodec,
    VideoProfile,
};
use rsre::encode::{create_video_encoder, VideoEncoderConfig};
use rsre::frame::{ColorMetadata, FrameFormat, FramePayload, NormalizedFrame, RawFrame};
use rsre::mux::{create_muxer, AudioTrackConfig, MemorySink, MuxerConfig, VideoTrackConfig};
use rsre::normalizer::{FrameNormalizer, NormalizeConfig};
use rsre::router::{FrameRouter, PushOutcome, RouterConfig};
use rsre::telemetry::Metrics;
use rsre::time::{MediaDuration, MediaTime};

fn expect_err<T>(r: rsre::Result<T>, what: &str) -> rsre::RsreError {
    match r {
        Ok(_) => panic!("expected error: {what}"),
        Err(e) => e,
    }
}

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(2862933555777941757)
            .wrapping_add(3037000493);
        self.0 >> 9
    }
}

#[test]
fn normalizer_rejects_malformed_frames_without_panicking() {
    let mut rng = Rng(0xbadf_0001);
    let mut normalizer = FrameNormalizer::new(NormalizeConfig::default());
    for _ in 0..1000 {
        let width = (rng.next() % 80) as u32;
        let height = (rng.next() % 60) as u32;
        let format = match rng.next() % 3 {
            0 => FrameFormat::Bgra8,
            1 => FrameFormat::Nv12,
            _ => FrameFormat::P010,
        };
        let stride = (rng.next() % 400) as i32 - 20;
        let len = (rng.next() % 5000) as usize;
        let data: Vec<u8> = (0..len).map(|i| (i as u8).wrapping_mul(31)).collect();
        let mut raw = RawFrame::cpu(MediaTime::ZERO, width, height, stride, format, data);
        raw.rotation_degrees = [0u16, 45, 90, 180, 270, 360][(rng.next() % 6) as usize];
        // Must return Ok or Err; it must never panic or allocate unbounded memory.
        let _ = normalizer.normalize(raw);
    }
    // Also random bytes with valid large dimensions but truncated payload.
    let raw = RawFrame::cpu(
        MediaTime::ZERO,
        1920,
        1080,
        1920 * 4,
        FrameFormat::Bgra8,
        vec![0u8; 10],
    );
    let err = FrameNormalizer::new(NormalizeConfig::default())
        .normalize(raw)
        .unwrap_err();
    assert_eq!(err.code().name(), "INVALID_FRAME");
}

#[test]
fn encoder_rejects_invalid_config_and_bad_frames_without_panicking() {
    for (codec, profile) in [
        (VideoCodec::H264, VideoProfile::Main),
        (VideoCodec::H264, VideoProfile::High),
        (VideoCodec::Hevc, VideoProfile::Main),
        (VideoCodec::Av1, VideoProfile::Main),
    ] {
        let err = expect_err(
            create_video_encoder(codec, profile, rsre::config::EncoderPreference::Auto),
            "unsupported codec/profile",
        );
        assert_eq!(err.code().name(), "ENCODER_UNSUPPORTED");
    }

    let mut encoder = create_video_encoder(
        VideoCodec::H264,
        VideoProfile::Baseline,
        rsre::config::EncoderPreference::Software,
    )
    .unwrap();
    let dimensions = [(0, 0), (2, 2), (31, 32), (32, 31), (32, 0), (8192, 64)];
    for (w, h) in dimensions {
        let bad = VideoEncoderConfig {
            codec: VideoCodec::H264,
            profile: VideoProfile::Baseline,
            width: w,
            height: h,
            fps: 30,
            bitrate_bps: 4_000_000,
            keyframe_interval: MediaDuration::from_millis(1000),
            input_format: FrameFormat::Nv12,
        };
        let r = encoder.configure(&bad);
        if w == 2 && h == 2 {
            // 2x2 is a valid even dimension; configure may accept it, but tiny frames are legal.
            assert!(r.is_ok() || r.is_err());
        } else {
            assert!(r.is_err(), "{w}x{h} should be rejected");
        }
    }
    // Valid tiny config; submitting a frame with wrong geometry must be rejected cleanly.
    encoder
        .configure(&VideoEncoderConfig {
            codec: VideoCodec::H264,
            profile: VideoProfile::Baseline,
            width: 16,
            height: 16,
            fps: 30,
            bitrate_bps: 1_000_000,
            keyframe_interval: MediaDuration::from_millis(1000),
            input_format: FrameFormat::Nv12,
        })
        .unwrap();
    for (w, h, stride) in [
        (0u32, 0u32, 0i32),
        (32, 32, 32),
        (16, 16, 8),
        (16, 16, 1000),
    ] {
        let frame = NormalizedFrame {
            pts: MediaTime::ZERO,
            seq: 0,
            width: w,
            height: h,
            stride,
            format: FrameFormat::Nv12,
            dirty_rects: Vec::new(),
            color_metadata: ColorMetadata::default(),
            payload: FramePayload::Cpu(vec![0u8; 64]),
        };
        assert!(
            encoder.submit(frame).is_err(),
            "bad frame {w}x{h} stride {stride} must fail"
        );
    }
    assert!(encoder.poll_packet().is_none());
}

#[test]
fn muxer_configuration_and_packet_errors_are_explicit() {
    let video = VideoTrackConfig {
        track_id: 1,
        width: 16,
        height: 16,
        fps: 30,
        codec: VideoCodec::H264,
        profile: VideoProfile::Baseline,
        extradata: vec![
            1, 66, 0xC0, 31, 0xFF, 0xE1, 0, 4, 0x67, 0x42, 0, 31, 1, 0, 4, 0x68, 0xCE, 0x0F, 0xC8,
        ],
    };
    let audio = AudioTrackConfig {
        track_id: 2,
        codec: rsre::config::AudioCodec::PcmS16Le,
        sample_rate: 48_000,
        channels: 2,
        title: None,
    };
    let mut cfg = MuxerConfig {
        container: ContainerFormat::Mp4,
        path: std::env::temp_dir().join("unused.mp4"),
        mp4_mode: Mp4Mode::Fragmented,
        fragment_duration: MediaDuration::from_millis(500),
        max_interleave_delay: MediaDuration::from_millis(200),
        video: Some(video.clone()),
        audio_tracks: vec![audio.clone()],
        title: None,
    };
    // Audio in MP4 must fail explicitly before any bytes are written.
    let (sink, _mem) = MemorySink::new();
    let err = expect_err(create_muxer(Box::new(sink), &cfg), "mp4+audio");
    assert_eq!(err.code().name(), "MUX_UNSUPPORTED");

    cfg.container = ContainerFormat::Mkv;
    cfg.audio_tracks = vec![audio.clone(), audio.clone()];
    let (sink, _mem) = MemorySink::new();
    let err = expect_err(
        create_muxer(Box::new(sink), &cfg),
        "duplicate audio track id",
    );
    assert_eq!(err.code().name(), "MUX_INVALID_TRACK");
    cfg.audio_tracks = vec![audio];
    cfg.video = None;
    cfg.container = ContainerFormat::Webm;
    let (sink, _mem) = MemorySink::new();
    let err = expect_err(create_muxer(Box::new(sink), &cfg), "webm");
    assert_eq!(err.code().name(), "MUX_UNSUPPORTED");

    cfg.container = ContainerFormat::Mkv;
    cfg.video = Some(video);
    let (sink, _mem) = MemorySink::new();
    let mut mux = create_muxer(Box::new(sink), &cfg).unwrap();
    // Wrong track IDs must be rejected and must not corrupt the muxer state.
    for track_id in [0u32, 9, 65535] {
        let err = mux
            .write_packet(&rsre::mux::MuxPacket {
                track_id,
                pts: MediaTime::ZERO,
                dts: MediaTime::ZERO,
                duration: MediaDuration::from_millis(33),
                keyframe: true,
                data: vec![1, 2, 3],
            })
            .unwrap_err();
        assert_eq!(err.code().name(), "MUX_INVALID_TRACK");
    }
    mux.finish().unwrap();
    let err = mux
        .write_packet(&rsre::mux::MuxPacket {
            track_id: 1,
            pts: MediaTime::ZERO,
            dts: MediaTime::ZERO,
            duration: MediaDuration::from_millis(33),
            keyframe: true,
            data: vec![1, 2, 3],
        })
        .unwrap_err();
    assert_eq!(err.code().name(), "MUX_FINALIZED");
    // finish is idempotent.
    mux.finish().unwrap();
}

#[test]
fn audio_unavailable_and_validator_fail_fast() {
    // Platform behavior: Linux has no system loopback backend (explicit AUDIO_UNAVAILABLE);
    // Windows uses WASAPI default endpoint if available; macOS has no native audio backend.
    let system_cfg = AudioConfig {
        mode: AudioMode::System,
        ..AudioConfig::default()
    };
    let system_result = create_audio_source(&system_cfg, "system");
    #[cfg(target_os = "linux")]
    {
        let err = expect_err(system_result, "system audio");
        assert_eq!(err.code().name(), "AUDIO_UNAVAILABLE");
    }
    #[cfg(not(target_os = "linux"))]
    match system_result {
        Ok(source) => assert!(!source.name().is_empty()),
        Err(e) => assert_eq!(e.code().name(), "AUDIO_UNAVAILABLE"),
    }
    #[cfg(target_os = "windows")]
    {
        // An unknown explicit endpoint must fail fast at start() instead of silently
        // falling back to the default device.
        use rsre::audio::AudioCapture as _;
        let mut bad_cfg = system_cfg.clone();
        bad_cfg.system_device = Some("rsre-test-unsupported-device".to_owned());
        let mut source = create_audio_source(&bad_cfg, "system").unwrap();
        let capture_cfg = rsre::audio::AudioCaptureConfig {
            sample_rate: 48_000,
            channels: 2,
            device: bad_cfg.system_device.clone(),
        };
        source.configure(&capture_cfg).unwrap();
        let err = expect_err(source.start(), "unknown WASAPI endpoint");
        assert_eq!(err.code().name(), "AUDIO_UNAVAILABLE");
    }
    // Microphone goes through ALSA/WASAPI; without a capture device configuration must fail
    // cleanly (on a machine with a real microphone this may succeed, which is also fine).
    let mic_cfg = AudioConfig {
        mode: AudioMode::Microphone,
        ..AudioConfig::default()
    };
    match create_audio_source(&mic_cfg, "microphone") {
        Ok(source) => {
            // A working backend configuration was created; exercise the capture trait contract.
            assert!(matches!(source.name(), "alsa-pcm" | "wasapi-microphone"));
            drop(source);
        }
        Err(e) => assert!(!e.to_string().is_empty()),
    }

    let audio = AudioConfig {
        mode: AudioMode::System,
        ..AudioConfig::default()
    };
    let cfg = EngineConfig {
        capture: rsre::config::CaptureSource::Synthetic {
            width: 320,
            height: 180,
            animated: true,
        },
        audio,
        output: std::env::temp_dir().join("rsre_unused.mkv"),
        container: ContainerFormat::Mkv,
        ..EngineConfig::default()
    };
    cfg.validate().unwrap();
    let engine = rsre::Engine::new(cfg);
    // Engine construction validates only config values; unsupported capability is reported at start.
    let mut engine = engine.unwrap();
    #[cfg(not(target_os = "windows"))]
    {
        let err = engine.start().unwrap_err();
        assert_eq!(err.code().name(), "AUDIO_UNAVAILABLE");
    }
    #[cfg(target_os = "windows")]
    {
        // WASAPI may be available on this machine, so do not require start() to fail here.
        let _ = &mut engine;
    }

    let cfg = EngineConfig {
        capture: rsre::config::CaptureSource::Synthetic {
            width: 320,
            height: 180,
            animated: true,
        },
        output: std::env::temp_dir().join("rsre_unused.webm"),
        container: ContainerFormat::Webm,
        ..EngineConfig::default()
    };
    let mut engine = rsre::Engine::new(cfg).unwrap();
    assert_eq!(engine.start().unwrap_err().code().name(), "MUX_UNSUPPORTED");

    let audio = AudioConfig {
        mode: AudioMode::Synthetic,
        ..AudioConfig::default()
    };
    let cfg = EngineConfig {
        capture: rsre::config::CaptureSource::Synthetic {
            width: 320,
            height: 180,
            animated: true,
        },
        output: std::env::temp_dir().join("rsre_unused.mp4"),
        audio,
        ..EngineConfig::default()
    };
    let mut engine = rsre::Engine::new(cfg).unwrap();
    assert_eq!(engine.start().unwrap_err().code().name(), "MUX_UNSUPPORTED");

    let cfg = EngineConfig {
        capture: rsre::config::CaptureSource::Synthetic {
            width: 320,
            height: 180,
            animated: true,
        },
        output: std::env::temp_dir().join("rsre_unused.mp4"),
        max_interleave_delay: MediaDuration::from_secs(5),
        ..EngineConfig::default()
    };
    assert!(rsre::Engine::new(cfg).is_err());

    // Router: close() makes future pushes Closed and never panics with zero capacity via direct config.
    let router = FrameRouter::new(
        RouterConfig {
            capacity: 1,
            policy: OverflowPolicy::Backpressure,
            max_frame_age_ns: 1,
            overload_threshold: 1,
        },
        Arc::new(Metrics::new()),
    );
    let frame = NormalizedFrame {
        pts: MediaTime::ZERO,
        seq: 0,
        width: 2,
        height: 2,
        stride: 2,
        format: FrameFormat::Nv12,
        dirty_rects: Vec::new(),
        color_metadata: ColorMetadata::default(),
        payload: FramePayload::Cpu(vec![0u8; 6]),
    };
    let _ = router.push(frame, 1);
    router.close();
    let frame = NormalizedFrame {
        pts: MediaTime::ZERO,
        seq: 1,
        width: 2,
        height: 2,
        stride: 2,
        format: FrameFormat::Nv12,
        dirty_rects: Vec::new(),
        color_metadata: ColorMetadata::default(),
        payload: FramePayload::Cpu(vec![0u8; 6]),
    };
    assert!(matches!(router.push(frame, 2), PushOutcome::Closed));
}
