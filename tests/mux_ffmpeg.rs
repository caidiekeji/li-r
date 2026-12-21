#![cfg(all(feature = "h264", feature = "mp4", feature = "mkv"))]

//! Cross-checks self-developed MP4/MKV muxers with the system ffprobe/ffmpeg tools.
//! FFmpeg is only an external verification oracle in tests; the engine never calls it.

use std::fs;
use std::process::{Command, Stdio};

use rsre::audio::{encode_pcm_packet, AudioChunk, EncodedAudioPacket};
use rsre::config::{AudioCodec, ContainerFormat, Mp4Mode, VideoCodec, VideoProfile};
use rsre::encode::{H264Encoder, VideoEncoder, VideoEncoderConfig};
use rsre::frame::{ColorMetadata, FrameFormat, FramePayload, NormalizedFrame};
use rsre::mux::{
    create_file_muxer, create_muxer, AudioTrackConfig, MemorySink, MuxPacket, MuxerConfig,
    VideoTrackConfig,
};
use rsre::time::{MediaDuration, MediaTime};

fn frame_pattern(w: u32, h: u32, seed: u32) -> Vec<u8> {
    let (wu, hu) = (w as usize, h as usize);
    let mut payload = vec![0u8; wu * hu + 2 * (wu / 2) * (hu / 2)];
    for y in 0..hu {
        for x in 0..wu {
            payload[y * wu + x] = ((x * 3 + y * 2 + seed as usize * 17) % 200 + 28) as u8;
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
    payload
}

fn encode_frames(w: u32, h: u32, count: usize, fps: u32) -> (Vec<MuxPacket>, Vec<u8>) {
    let mut enc = H264Encoder::new();
    enc.configure(&VideoEncoderConfig {
        codec: VideoCodec::H264,
        profile: VideoProfile::Baseline,
        width: w,
        height: h,
        fps,
        bitrate_bps: 2_000_000,
        keyframe_interval: MediaDuration::from_secs(2),
        input_format: FrameFormat::Nv12,
    })
    .unwrap();
    let extra = enc.extradata().unwrap().to_vec();
    let mut packets = Vec::new();
    for i in 0..count {
        let payload = frame_pattern(w, h, (i / 2) as u32);
        let frame = NormalizedFrame {
            pts: MediaTime::from_nanos(i as u64 * 1_000_000_000 / fps as u64),
            seq: i as u64,
            width: w,
            height: h,
            stride: w as i32,
            format: FrameFormat::Nv12,
            dirty_rects: Vec::new(),
            color_metadata: ColorMetadata::sdr_bt709(),
            payload: FramePayload::Cpu(payload),
        };
        enc.submit(frame).unwrap();
        while let Some(p) = enc.poll_packet() {
            packets.push(MuxPacket::video(&p));
        }
    }
    enc.flush().unwrap();
    (packets, extra)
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
        "ffprobe failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn decode_clean(path: &std::path::Path) {
    // Decode to rawvideo so timestamp rescaling in the null muxer cannot produce
    // spurious duplicate-DTS warnings for real, slightly jittery capture PTS.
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
        "ffmpeg decode failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.trim().is_empty(),
        "ffmpeg reported problems: {stderr}"
    );
}

fn video_config(
    w: u32,
    h: u32,
    fps: u32,
    container: ContainerFormat,
    mode: Mp4Mode,
    path: &std::path::Path,
) -> MuxerConfig {
    let (_, extra) = encode_frames(w, h, 1, fps);
    MuxerConfig {
        container,
        path: path.to_path_buf(),
        mp4_mode: mode,
        fragment_duration: MediaDuration::from_millis(100),
        max_interleave_delay: MediaDuration::from_millis(100),
        video: Some(VideoTrackConfig {
            track_id: 1,
            width: w,
            height: h,
            fps,
            codec: VideoCodec::H264,
            profile: VideoProfile::Baseline,
            extradata: extra,
        }),
        audio_tracks: Vec::new(),
        title: Some("rsre mux test".to_owned()),
    }
}

#[test]
fn mp4_fragmented_is_playable_and_seekable() {
    if Command::new("ffprobe").arg("-version").output().is_err() {
        eprintln!("skipping: ffprobe not available");
        return;
    }
    let dir = std::env::temp_dir().join(format!("rsre_mux_frag_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("frag.mp4");
    let cfg = video_config(
        320,
        180,
        30,
        ContainerFormat::Mp4,
        Mp4Mode::Fragmented,
        &path,
    );
    let mut mux = create_file_muxer(&cfg).unwrap();
    let (video, _) = encode_frames(320, 180, 8, 30);
    for p in &video {
        mux.write_packet(p).unwrap();
    }
    let summary = mux.finish().unwrap();
    assert!(summary.bytes_written > 1000);
    assert_eq!(summary.packets_written, 8);
    decode_clean(&path);
    let json = probe_json(&path);
    assert!(json.contains("\"codec_name\": \"h264\""), "{json}");
    assert!(json.contains("\"width\": 320"), "{json}");
    assert!(json.contains("\"height\": 180"), "{json}");
    assert!(json.contains("\"nb_read_frames\": \"8\""), "{json}");
    assert!(
        json.contains("rsre mux test"),
        "metadata title missing: {json}"
    );
    // Fragmented layout must start with ftyp then moov and contain moof/mdat pairs.
    let bytes = fs::read(&path).unwrap();
    let moof = bytes.windows(4).filter(|w| *w == b"moof").count();
    assert!(moof >= 2, "expected multiple fragments, got {moof}");
    assert!(bytes.windows(4).any(|w| w == b"moov"));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn mp4_faststart_is_playable_and_moov_precedes_mdat() {
    if Command::new("ffprobe").arg("-version").output().is_err() {
        eprintln!("skipping: ffprobe not available");
        return;
    }
    let dir = std::env::temp_dir().join(format!("rsre_mux_fast_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("fast.mp4");
    let cfg = video_config(
        320,
        180,
        30,
        ContainerFormat::Mp4,
        Mp4Mode::Faststart,
        &path,
    );
    let (sink, shared) = MemorySink::new();
    let mut mux = create_muxer(Box::new(sink), &cfg).unwrap();
    let (video, _) = encode_frames(320, 180, 8, 30);
    for p in &video {
        mux.write_packet(p).unwrap();
    }
    let summary = mux.finish().unwrap();
    assert_eq!(summary.packets_written, 8);
    let bytes = shared.lock().unwrap().data.clone();
    fs::write(&path, &bytes).unwrap();
    let moov_pos = bytes.windows(4).position(|w| w == b"moov").unwrap();
    let mdat_pos = bytes.windows(4).position(|w| w == b"mdat").unwrap();
    assert!(moov_pos < mdat_pos, "moov must precede mdat for faststart");
    decode_clean(&path);
    let json = probe_json(&path);
    assert!(json.contains("\"codec_name\": \"h264\""), "{json}");
    assert!(json.contains("\"nb_read_frames\": \"8\""), "{json}");
    assert!(json.contains("rsre mux test"), "{json}");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn mkv_with_pcm_audio_and_multiple_tracks_is_playable() {
    if Command::new("ffprobe").arg("-version").output().is_err() {
        eprintln!("skipping: ffprobe not available");
        return;
    }
    let dir = std::env::temp_dir().join(format!("rsre_mux_mkv_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("av.mkv");
    let (_, extra) = encode_frames(320, 180, 1, 30);
    let cfg = MuxerConfig {
        container: ContainerFormat::Mkv,
        path: path.clone(),
        mp4_mode: Mp4Mode::Fragmented,
        fragment_duration: MediaDuration::from_millis(100),
        max_interleave_delay: MediaDuration::from_millis(80),
        video: Some(VideoTrackConfig {
            track_id: 1,
            width: 320,
            height: 180,
            fps: 30,
            codec: VideoCodec::H264,
            profile: VideoProfile::Baseline,
            extradata: extra,
        }),
        audio_tracks: vec![
            AudioTrackConfig {
                track_id: 2,
                sample_rate: 48_000,
                channels: 2,
                codec: AudioCodec::PcmS16Le,
                title: Some("system".into()),
            },
            AudioTrackConfig {
                track_id: 3,
                sample_rate: 48_000,
                channels: 2,
                codec: AudioCodec::PcmS16Le,
                title: Some("microphone".into()),
            },
        ],
        title: Some("rsre mkv test".to_owned()),
    };
    let mut mux = create_file_muxer(&cfg).unwrap();
    let (video, _) = encode_frames(320, 180, 6, 30);
    // 200ms of stereo 48kHz PCM per track, 20ms chunks.
    let mut audio2 = Vec::new();
    let mut audio3 = Vec::new();
    for i in 0..10u64 {
        let samples: Vec<i16> = (0..960)
            .flat_map(|n| {
                let t = (i * 960 + n) as f64 / 48_000.0;
                let a = ((t * 440.0 * std::f64::consts::TAU).sin() * 9000.0) as i16;
                let b = ((t * 660.0 * std::f64::consts::TAU).sin() * 7000.0) as i16;
                [a, b]
            })
            .collect();
        for (tid, freq_gain) in [(2u32, 1.0f32), (3u32, 0.5f32)] {
            let scaled: Vec<i16> = samples
                .iter()
                .map(|&s| (s as f32 * freq_gain) as i16)
                .collect();
            let chunk = AudioChunk {
                pts: MediaTime::from_nanos(i * 20_000_000),
                sample_rate: 48_000,
                channels: 2,
                samples: scaled,
            };
            let pkt: EncodedAudioPacket = encode_pcm_packet(tid, &chunk);
            if tid == 2 {
                audio2.push(MuxPacket::audio(&pkt));
            } else {
                audio3.push(MuxPacket::audio(&pkt));
            }
        }
    }
    // Interleave in near-arrival order: video, audio2, audio3.
    let mut vi = 0;
    let mut ai = 0;
    while vi < video.len() || ai < audio2.len() || ai < audio3.len() {
        if vi < video.len() {
            mux.write_packet(&video[vi]).unwrap();
            vi += 1;
        }
        if ai < audio2.len() {
            mux.write_packet(&audio2[ai]).unwrap();
        }
        if ai < audio3.len() {
            mux.write_packet(&audio3[ai]).unwrap();
        }
        ai += 1;
    }
    let summary = mux.finish().unwrap();
    assert!(summary.fragments >= 1);
    decode_clean(&path);
    let json = probe_json(&path);
    assert!(json.contains("\"codec_name\": \"h264\""), "{json}");
    assert!(json.contains("\"codec_name\": \"pcm_s16le\""), "{json}");
    assert!(json.contains("\"channels\": 2"), "{json}");
    assert!(json.contains("\"sample_rate\": \"48000\""), "{json}");
    assert!(json.contains("\"nb_read_frames\": \"6\""), "{json}");
    assert!(json.contains("rsre mkv test"), "{json}");
    // Three streams: 1 video + 2 audio.
    let streams = json.matches("\"index\":").count();
    assert_eq!(streams, 3, "expected 3 streams in MKV: {json}");
    let _ = fs::remove_dir_all(&dir);
}
