#![cfg(all(feature = "h264", feature = "mp4", feature = "mkv"))]

//! Integration tests for the multi-threaded engine using deterministic synthetic sources.

use std::fs;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use rsre::config::{
    AudioCodec, AudioConfig, AudioMode, CaptureSource, ContainerFormat, CursorMode, EngineConfig,
    Mp4Mode, OverflowPolicy, SegmentConfig, VideoCodec, VideoProfile,
};
use rsre::engine::{Engine, EngineState};
use rsre::error::ErrorCode;
use rsre::mux::{AudioTrackConfig, MuxPacket, MuxerConfig, OutputSink, VideoTrackConfig};
use rsre::telemetry::Event;
use rsre::time::{MediaDuration, MediaTime};

// Global resource counters span all engine instances, so tests in this file run serially.
static ENGINE_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn synth_config(path: &std::path::Path, w: u32, h: u32, fps: u32) -> EngineConfig {
    let mut cfg = EngineConfig {
        output: path.to_path_buf(),
        container: ContainerFormat::Mp4,
        capture: CaptureSource::Synthetic {
            width: w,
            height: h,
            animated: true,
        },
        fps,
        cursor: CursorMode::Hidden,
        video_codec: VideoCodec::H264,
        profile: VideoProfile::Baseline,
        bitrate_bps: 2_000_000,
        keyframe_interval: MediaDuration::from_millis(400),
        queue_capacity: 4,
        overflow_policy: OverflowPolicy::DropOldest,
        max_frame_age: MediaDuration::from_millis(200),
        mp4_mode: Mp4Mode::Fragmented,
        fragment_duration: MediaDuration::from_millis(150),
        ..EngineConfig::default()
    };
    cfg.output = path.to_path_buf();
    cfg
}

fn probe_json(path: &std::path::Path) -> String {
    let out = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-count_frames",
            "-print_format",
            "json",
            "-show_format",
            "-show_streams",
        ])
        .arg(path)
        .output()
        .expect("run ffprobe");
    assert!(
        out.status.success(),
        "ffprobe failed on {}: {}",
        path.display(),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn decode_clean(path: &std::path::Path) {
    // Decode every frame to rawvideo instead of the null muxer: the null muxer
    // rescales to a coarse 1/fps timebase, which can emit spurious duplicate-DTS
    // warnings when capture timestamps jitter slightly.
    let run = |sync_args: &[&str]| {
        Command::new("ffmpeg")
            .args(["-v", "error", "-i"])
            .arg(path)
            .args(sync_args)
            .args([
                "-map", "0:v:0", "-f", "rawvideo", "-pix_fmt", "yuv420p", "-",
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .expect("run ffmpeg")
            .wait_with_output()
            .expect("wait ffmpeg")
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
        "ffmpeg failed on {}: {}",
        path.display(),
        String::from_utf8_lossy(&out.stderr)
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.trim().is_empty(),
        "ffmpeg problems on {}: {stderr}",
        path.display()
    );
}

#[test]
fn synthetic_mp4_recording_is_playable_and_stops_quickly() {
    let _test_guard = ENGINE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if Command::new("ffprobe").arg("-version").output().is_err() {
        eprintln!("skipping: ffprobe not available");
        return;
    }
    let dir = std::env::temp_dir().join(format!("rsre_eng_basic_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("out.mp4");
    let cfg = synth_config(&path, 320, 180, 30);
    let mut engine = Engine::new(cfg).unwrap();
    assert_eq!(engine.state(), EngineState::Idle);
    let events = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let events2 = std::sync::Arc::clone(&events);
    engine.subscribe(move |e| {
        events2.lock().unwrap().push(e.to_json());
    });

    engine.start().unwrap();
    assert_eq!(engine.state(), EngineState::Recording);
    let err = engine.start().unwrap_err();
    assert_eq!(err.code(), ErrorCode::AlreadyStarted);
    std::thread::sleep(Duration::from_millis(800));
    let t0 = Instant::now();
    let summary = engine.stop().unwrap();
    let stop_elapsed = t0.elapsed();
    assert!(
        stop_elapsed < Duration::from_secs(2),
        "stop took {stop_elapsed:?}"
    );
    assert_eq!(engine.state(), EngineState::Idle);
    assert!(
        summary.frames_encoded >= 8,
        "frames_encoded={}",
        summary.frames_encoded
    );
    assert!(
        summary.bytes_written > 5000,
        "bytes={}",
        summary.bytes_written
    );
    assert_eq!(summary.segments, 1);
    assert_eq!(summary.segment_paths, vec![path.clone()]);
    assert!(
        summary.duration.as_millis() >= 500,
        "duration={:?}",
        summary.duration
    );
    assert!(
        summary.duration.as_millis() <= 1500,
        "duration={:?}",
        summary.duration
    );
    let snap = summary.metrics.as_ref().unwrap();
    assert!(
        snap.active_threads == 0,
        "threads leaked: {}",
        snap.active_threads
    );
    assert_eq!(snap.active_buffers, 0);
    assert_eq!(snap.file_handles, 0);
    assert!(snap.fps > 1.0, "fps={}", snap.fps);

    let json = probe_json(&path);
    assert!(json.contains("\"codec_name\": \"h264\""), "{json}");
    assert!(json.contains("\"width\": 320"), "{json}");
    assert!(json.contains("\"height\": 180"), "{json}");
    decode_clean(&path);
    // Repeated stop is safe and returns the same summary.
    let again = engine.stop().unwrap();
    assert_eq!(again.frames_encoded, summary.frames_encoded);
    let ev = events.lock().unwrap().clone();
    assert!(
        ev.iter()
            .any(|e| e.contains("state_changed") && e.contains("recording")),
        "{ev:?}"
    );
    assert!(
        ev.iter()
            .any(|e| e.contains("state_changed") && e.contains("stopping")),
        "{ev:?}"
    );
    drop(engine);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn pause_excludes_time_from_media_timeline() {
    let _test_guard = ENGINE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if Command::new("ffprobe").arg("-version").output().is_err() {
        eprintln!("skipping: ffprobe not available");
        return;
    }
    let dir = std::env::temp_dir().join(format!("rsre_eng_pause_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("pause.mp4");
    let mut cfg = synth_config(&path, 320, 180, 20);
    cfg.keyframe_interval = MediaDuration::from_millis(300);
    let mut engine = Engine::new(cfg).unwrap();
    engine.start().unwrap();
    std::thread::sleep(Duration::from_millis(450));
    engine.pause().unwrap();
    assert_eq!(engine.state(), EngineState::Paused);
    // Pausing twice is idempotent per lifecycle contract.
    engine.pause().unwrap();
    std::thread::sleep(Duration::from_millis(700));
    engine.resume().unwrap();
    assert_eq!(engine.state(), EngineState::Recording);
    std::thread::sleep(Duration::from_millis(450));
    let summary = engine.stop().unwrap();
    assert!(
        summary.frames_encoded >= 8,
        "frames={}",
        summary.frames_encoded
    );
    let ms = summary.duration.as_millis();
    assert!(
        (500..=1100).contains(&ms),
        "paused duration should exclude the 700ms pause: {ms}ms"
    );
    decode_clean(&path);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn segmented_recording_rotates_on_keyframes_and_each_segment_plays() {
    let _test_guard = ENGINE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if Command::new("ffprobe").arg("-version").output().is_err() {
        eprintln!("skipping: ffprobe not available");
        return;
    }
    let dir = std::env::temp_dir().join(format!("rsre_eng_seg_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("seg.mp4");
    let mut cfg = synth_config(&path, 320, 180, 20);
    cfg.keyframe_interval = MediaDuration::from_millis(300);
    cfg.fragment_duration = MediaDuration::from_millis(150);
    cfg.segment = SegmentConfig {
        enabled: true,
        max_duration: Some(MediaDuration::from_millis(500)),
        max_bytes: None,
    };
    let mut engine = Engine::new(cfg).unwrap();
    engine.start().unwrap();
    std::thread::sleep(Duration::from_millis(1600));
    let summary = engine.stop().unwrap();
    assert!(
        summary.segments >= 2,
        "expected multiple segments, got {}",
        summary.segments
    );
    assert_eq!(summary.segment_paths.len() as u64, summary.segments);
    for p in &summary.segment_paths {
        assert!(p.exists(), "missing segment {}", p.display());
        decode_clean(p);
        let json = probe_json(p);
        assert!(json.contains("\"codec_name\": \"h264\""), "{json}");
        // Every segment starts with a keyframe (checked through ffprobe key_frame side data).
        let kf = Command::new("ffprobe")
            .args([
                "-v",
                "error",
                "-select_streams",
                "v:0",
                "-show_entries",
                "frame=key_frame",
                "-of",
                "csv=p=0",
            ])
            .arg(p)
            .output()
            .unwrap();
        let first = String::from_utf8_lossy(&kf.stdout)
            .lines()
            .next()
            .unwrap_or("")
            .trim()
            .to_owned();
        assert_eq!(
            first,
            "1",
            "segment {} does not start with keyframe",
            p.display()
        );
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn synthetic_mkv_with_separate_audio_tracks_is_playable() {
    let _test_guard = ENGINE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if Command::new("ffprobe").arg("-version").output().is_err() {
        eprintln!("skipping: ffprobe not available");
        return;
    }
    let dir = std::env::temp_dir().join(format!("rsre_eng_audio_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("av.mkv");
    let mut cfg = synth_config(&path, 320, 180, 20);
    cfg.container = ContainerFormat::Mkv;
    cfg.audio = AudioConfig {
        mode: AudioMode::Synthetic,
        codec: AudioCodec::PcmS16Le,
        sample_rate: 48_000,
        channels: 2,
        system_gain: 0.8,
        microphone_gain: 0.6,
        aec: true,
        separate_tracks: true,
        system_device: None,
        microphone_device: None,
    };
    let mut engine = Engine::new(cfg).unwrap();
    engine.start().unwrap();
    std::thread::sleep(Duration::from_millis(800));
    let summary = engine.stop().unwrap();
    assert!(
        summary.frames_encoded >= 8,
        "frames={}",
        summary.frames_encoded
    );
    let snap = summary.metrics.as_ref().unwrap();
    assert!(
        snap.audio_chunks >= 20,
        "audio chunks={}",
        snap.audio_chunks
    );
    assert!(
        snap.audio_samples > 20_000,
        "audio samples={}",
        snap.audio_samples
    );
    assert!(
        snap.audio_video_drift_peak_ns < 100_000_000,
        "drift={}",
        snap.audio_video_drift_peak_ns
    );
    decode_clean(&path);
    let json = probe_json(&path);
    assert!(json.contains("\"codec_name\": \"h264\""), "{json}");
    let pcm_count = json.matches("\"codec_name\": \"pcm_s16le\"").count();
    assert_eq!(pcm_count, 2, "expected two PCM audio tracks: {json}");
    assert_eq!(json.matches("\"index\":").count(), 3, "{json}");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn capture_fault_finalizes_and_reports_error() {
    let _test_guard = ENGINE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if Command::new("ffprobe").arg("-version").output().is_err() {
        eprintln!("skipping: ffprobe not available");
        return;
    }
    let dir = std::env::temp_dir().join(format!("rsre_eng_fault_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("fault.mp4");
    let cfg = synth_config(&path, 320, 180, 20);
    // Invalid config is rejected before any thread starts.
    let bad_cfg = synth_config(&dir, 320, 180, 20);
    let err = Engine::new(bad_cfg).unwrap_err();
    assert_eq!(err.code(), ErrorCode::InvalidConfig);

    // Inject a synthetic backend that loses its source after 4 frames.
    let factory: rsre::engine::CaptureFactory = std::sync::Arc::new(|cfg| {
        let (w, h) = match cfg.capture {
            CaptureSource::Synthetic { width, height, .. } => (width, height),
            _ => (320, 180),
        };
        Ok(Box::new(
            rsre::capture::SyntheticBackend::new(w, h, cfg.fps, true)
                .with_fault(rsre::capture::SyntheticFault::DeviceLostAt(4)),
        ))
    });
    let mut engine = Engine::with_capture_factory(cfg, factory).unwrap();
    let error_events = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let ev = std::sync::Arc::clone(&error_events);
    engine.subscribe(move |e| {
        if matches!(e, Event::Error { .. }) {
            ev.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
    });
    engine.start().unwrap();
    std::thread::sleep(Duration::from_millis(700));
    let err = engine.stop().unwrap_err();
    assert_eq!(err.code(), ErrorCode::DeviceLost, "err={err}");
    assert_eq!(engine.state(), EngineState::Idle);
    assert!(error_events.load(std::sync::atomic::Ordering::Relaxed) >= 1);
    let snap = engine.metrics_snapshot();
    assert!(
        snap.frames_encoded >= 1,
        "fatal path should still encode prior frames"
    );
    assert_eq!(snap.active_threads, 0);
    assert_eq!(snap.active_buffers, 0);
    assert_eq!(snap.file_handles, 0);
    // Error-path finish must leave a valid, playable container.
    assert!(path.exists());
    let json = probe_json(&path);
    assert!(json.contains("\"codec_name\": \"h264\""), "{json}");
    decode_clean(&path);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn hundred_pause_resume_cycles_and_restarts_keep_resources_bounded() {
    let _test_guard = ENGINE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if Command::new("ffprobe").arg("-version").output().is_err() {
        eprintln!("skipping: ffprobe not available");
        return;
    }
    let dir = std::env::temp_dir().join(format!("rsre_eng_cycles_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("cycles.mp4");
    let cfg = synth_config(&path, 160, 96, 20);
    let mut engine = Engine::new(cfg).unwrap();
    for cycle in 0..3 {
        engine.start().unwrap();
        assert_eq!(engine.state(), EngineState::Recording);
        for n in 0..100 {
            engine.pause().unwrap();
            assert_eq!(
                engine.state(),
                EngineState::Paused,
                "cycle {cycle} pause {n}"
            );
            // Pausing while paused is idempotent and must not error.
            if n % 25 == 0 {
                engine.pause().unwrap();
            }
            engine.resume().unwrap();
            assert_eq!(
                engine.state(),
                EngineState::Recording,
                "cycle {cycle} resume {n}"
            );
            if n % 25 == 0 {
                engine.resume().unwrap();
            }
        }
        std::thread::sleep(Duration::from_millis(220));
        let summary = engine.stop().unwrap();
        assert!(
            summary.frames_encoded >= 1,
            "cycle {cycle} encoded no frames"
        );
        assert_eq!(engine.state(), EngineState::Idle, "cycle {cycle}");
        let snap = engine.metrics_snapshot();
        assert_eq!(snap.active_threads, 0, "cycle {cycle}");
        assert_eq!(snap.active_buffers, 0, "cycle {cycle}");
        assert_eq!(snap.file_handles, 0, "cycle {cycle}");
        // Stopping again is idempotent and returns the same summary.
        let again = engine.stop().unwrap();
        assert_eq!(again.frames_encoded, summary.frames_encoded);
    }
    assert!(path.exists());
    let json = probe_json(&path);
    assert!(json.contains("\"codec_name\": \"h264\""), "{json}");
    decode_clean(&path);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn two_engines_record_independently_and_resources_are_released() {
    let _test_guard = ENGINE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if Command::new("ffprobe").arg("-version").output().is_err() {
        eprintln!("skipping: ffprobe not available");
        return;
    }
    let dir = std::env::temp_dir().join(format!("rsre_eng_multi_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let p1 = dir.join("one.mp4");
    let p2 = dir.join("two.mkv");
    let mut c1 = synth_config(&p1, 256, 144, 20);
    c1.container = ContainerFormat::Mp4;
    let mut c2 = synth_config(&p2, 320, 180, 20);
    c2.container = ContainerFormat::Mkv;
    let mut e1 = Engine::new(c1).unwrap();
    let mut e2 = Engine::new(c2).unwrap();
    let before = e1.metrics_snapshot();
    e1.start().unwrap();
    e2.start().unwrap();
    let events = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let ev2 = std::sync::Arc::clone(&events);
    e1.subscribe(move |e| {
        if matches!(e, Event::StateChanged { .. }) {
            ev2.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
    });
    std::thread::sleep(Duration::from_millis(650));
    let s1 = e1.stop().unwrap();
    let s2 = e2.stop().unwrap();
    assert!(s1.frames_encoded >= 5 && s2.frames_encoded >= 5);
    decode_clean(&p1);
    decode_clean(&p2);
    assert!(e1.metrics_snapshot().active_threads == 0);
    assert!(e2.metrics_snapshot().active_threads == 0);
    let after = e2.metrics_snapshot();
    assert_eq!(after.active_instances, before.active_instances);
    assert_eq!(after.active_buffers, 0);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn diagnostics_bundle_redacts_sensitive_fields() {
    let _test_guard = ENGINE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = std::env::temp_dir().join(format!("rsre_eng_diag_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let out = dir.join("rec.mp4");
    let cfg = synth_config(&out, 160, 96, 10);
    let engine = Engine::new(cfg).unwrap();
    let bundle = dir.join("bundle");
    engine.export_diagnostics(&bundle).unwrap();
    let cfg_text = fs::read_to_string(bundle.join("config.json")).unwrap();
    assert!(cfg_text.contains("<redacted>"), "{cfg_text}");
    assert!(!cfg_text.contains("rec.mp4"), "path leaked: {cfg_text}");
    assert!(bundle.join("logs.jsonl").exists());
    assert!(bundle.join("metrics.json").exists());
    assert!(bundle.join("system.json").exists());
    let _ = fs::remove_dir_all(&dir);
}

/// Minimal failing sink with an armable budget, to verify disk-full propagation mid-stream.
struct FailingSink {
    written: std::sync::Arc<std::sync::atomic::AtomicU64>,
    fail_after: std::sync::Arc<std::sync::atomic::AtomicU64>,
}
impl OutputSink for FailingSink {
    fn write_all(&mut self, data: &[u8]) -> rsre::Result<()> {
        let written = self.written.load(std::sync::atomic::Ordering::Relaxed);
        if written + data.len() as u64 > self.fail_after.load(std::sync::atomic::Ordering::Relaxed)
        {
            return Err(rsre::RsreError::mux(
                ErrorCode::DiskFull,
                "injected disk full",
            ));
        }
        self.written
            .fetch_add(data.len() as u64, std::sync::atomic::Ordering::Relaxed);
        Ok(())
    }
    fn flush(&mut self) -> rsre::Result<()> {
        Ok(())
    }
    fn position(&self) -> u64 {
        self.written.load(std::sync::atomic::Ordering::Relaxed)
    }
    fn seek(&mut self, pos: u64) -> rsre::Result<()> {
        self.written
            .store(pos, std::sync::atomic::Ordering::Relaxed);
        Ok(())
    }
}

#[test]
fn muxer_disk_full_is_reported_and_finish_stays_safe() {
    let _test_guard = ENGINE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let cfg = MuxerConfig {
        container: ContainerFormat::Mp4,
        path: std::env::temp_dir().join("unused.mp4"),
        mp4_mode: Mp4Mode::Fragmented,
        fragment_duration: MediaDuration::from_millis(50),
        max_interleave_delay: MediaDuration::from_millis(50),
        video: Some(VideoTrackConfig {
            track_id: 1,
            width: 160,
            height: 96,
            fps: 10,
            codec: VideoCodec::H264,
            profile: VideoProfile::Baseline,
            extradata: vec![
                1, 66, 0xC0, 31, 0xFF, 0xE1, 0, 4, 0x67, 0x42, 0, 31, 1, 0, 4, 0x68, 0xCE, 0x0F,
                0xC8,
            ],
        }),
        audio_tracks: Vec::<AudioTrackConfig>::new(),
        title: None,
    };
    let written = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
    let fail_after = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(u64::MAX));
    let sink = FailingSink {
        written: std::sync::Arc::clone(&written),
        fail_after: std::sync::Arc::clone(&fail_after),
    };
    let mut mux = rsre::mux::create_muxer(Box::new(sink), &cfg).unwrap();
    // Arm the disk-full fault right after header creation succeeds.
    let header_bytes = written.load(std::sync::atomic::Ordering::Relaxed);
    assert!(header_bytes > 20);
    fail_after.store(header_bytes, std::sync::atomic::Ordering::Relaxed);
    let err = mux
        .write_packet(&MuxPacket {
            track_id: 1,
            pts: MediaTime::ZERO,
            dts: MediaTime::ZERO,
            duration: MediaDuration::from_millis(100),
            keyframe: true,
            data: vec![0u8; 1000],
        })
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::DiskFull);
    // Finalize must never panic; it may succeed (nothing pending) or return the error again.
    let _ = mux.finish();
    assert!(mux.is_finished());
    let _ = mux.finish();
}
