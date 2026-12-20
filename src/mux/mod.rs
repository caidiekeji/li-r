//! Layer 4: container muxers (MP4 fragmented/faststart and Matroska/MKV).
//!
//! All box/EBML writers are implemented in this crate with no third-party dependencies.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{File, OpenOptions};
#[cfg(feature = "mp4")]
use std::io::Read;
use std::io::{Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use crate::config::{AudioCodec, ContainerFormat, Mp4Mode, VideoCodec, VideoProfile};
use crate::error::{ErrorCode, Result, RsreError};
use crate::time::{MediaDuration, MediaTime};

#[cfg(feature = "mkv")]
pub mod mkv;
#[cfg(feature = "mp4")]
pub mod mp4;

#[cfg(feature = "mkv")]
pub use mkv::MkvMuxer;
#[cfg(feature = "mp4")]
pub use mp4::Mp4Muxer;

/// Bytes sink used by muxers. Implementations map OS failures to `RsreError` with `DiskFull`
/// preserved for ENOSPC.
pub trait OutputSink: Send {
    fn write_all(&mut self, data: &[u8]) -> Result<()>;
    fn flush(&mut self) -> Result<()>;
    fn position(&self) -> u64;
    /// Seek to an absolute position. Only called for MKV duration patching or fixed fields.
    fn seek(&mut self, pos: u64) -> Result<()>;
}

/// File-backed sink. Creates/truncates the output file on construction.
pub struct FileSink {
    file: File,
    pos: u64,
    path: PathBuf,
}

impl FileSink {
    pub fn create(path: &std::path::Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| RsreError::from_mux_io("create output directory", e))?;
            }
        }
        let file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(path)
            .map_err(|e| RsreError::from_mux_io("create output file", e))?;
        Ok(Self {
            file,
            pos: 0,
            path: path.to_path_buf(),
        })
    }

    pub fn path(&self) -> &std::path::Path {
        &self.path
    }
}

impl OutputSink for FileSink {
    fn write_all(&mut self, data: &[u8]) -> Result<()> {
        self.file
            .write_all(data)
            .map_err(|e| RsreError::from_mux_io("write output", e))?;
        self.pos = self.pos.saturating_add(data.len() as u64);
        Ok(())
    }

    fn flush(&mut self) -> Result<()> {
        self.file
            .flush()
            .map_err(|e| RsreError::from_mux_io("flush output", e))
    }

    fn position(&self) -> u64 {
        self.pos
    }

    fn seek(&mut self, pos: u64) -> Result<()> {
        self.file
            .seek(SeekFrom::Start(pos))
            .map_err(|e| RsreError::from_mux_io("seek output", e))?;
        self.pos = pos;
        Ok(())
    }
}

/// In-memory sink for tests and deterministic verifications.
#[derive(Default)]
pub struct SharedMemory {
    pub data: Vec<u8>,
    pub pos: usize,
}

pub struct MemorySink {
    shared: Arc<Mutex<SharedMemory>>,
}

impl MemorySink {
    pub fn new() -> (Self, Arc<Mutex<SharedMemory>>) {
        let shared = Arc::new(Mutex::new(SharedMemory::default()));
        (
            Self {
                shared: Arc::clone(&shared),
            },
            shared,
        )
    }
}

impl OutputSink for MemorySink {
    fn write_all(&mut self, data: &[u8]) -> Result<()> {
        let mut mem = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        let end = mem.pos + data.len();
        if end > mem.data.len() {
            mem.data.resize(end, 0);
        }
        let pos = mem.pos;
        mem.data[pos..end].copy_from_slice(data);
        mem.pos = end;
        Ok(())
    }

    fn flush(&mut self) -> Result<()> {
        Ok(())
    }

    fn position(&self) -> u64 {
        self.shared.lock().unwrap_or_else(|e| e.into_inner()).pos as u64
    }

    fn seek(&mut self, pos: u64) -> Result<()> {
        let mut mem = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        let pos = pos as usize;
        if pos > mem.data.len() {
            return Err(RsreError::mux(
                ErrorCode::MuxIo,
                "seek beyond end of memory sink",
            ));
        }
        mem.pos = pos;
        Ok(())
    }
}

/// Unified packet passed to muxers.
#[derive(Debug, Clone)]
pub struct MuxPacket {
    pub track_id: u32,
    pub pts: MediaTime,
    pub dts: MediaTime,
    pub duration: MediaDuration,
    pub keyframe: bool,
    pub data: Vec<u8>,
}

impl MuxPacket {
    pub fn video(packet: &crate::encode::EncodedPacket) -> Self {
        Self {
            track_id: packet.track_id,
            pts: packet.pts,
            dts: packet.dts,
            duration: packet.duration,
            keyframe: packet.keyframe,
            data: packet.data.clone(),
        }
    }

    pub fn audio(packet: &crate::audio::EncodedAudioPacket) -> Self {
        Self {
            track_id: packet.track_id,
            pts: packet.pts,
            dts: packet.pts,
            duration: packet.duration,
            keyframe: false,
            data: packet.data.clone(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct VideoTrackConfig {
    pub track_id: u32,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub codec: VideoCodec,
    pub profile: VideoProfile,
    /// AVCDecoderConfigurationRecord (avcC) for H.264.
    pub extradata: Vec<u8>,
}

#[derive(Debug, Clone)]
pub struct AudioTrackConfig {
    pub track_id: u32,
    pub sample_rate: u32,
    pub channels: u16,
    pub codec: AudioCodec,
    pub title: Option<String>,
}

#[derive(Debug, Clone)]
pub struct MuxerConfig {
    pub container: ContainerFormat,
    /// Output path; also used to derive temporary files in faststart mode.
    pub path: PathBuf,
    pub mp4_mode: Mp4Mode,
    pub fragment_duration: MediaDuration,
    pub max_interleave_delay: MediaDuration,
    pub video: Option<VideoTrackConfig>,
    pub audio_tracks: Vec<AudioTrackConfig>,
    pub title: Option<String>,
}

impl MuxerConfig {
    pub fn video_track_ids(&self) -> Vec<u32> {
        self.video.iter().map(|v| v.track_id).collect()
    }

    pub fn audio_track_ids(&self) -> Vec<u32> {
        self.audio_tracks.iter().map(|a| a.track_id).collect()
    }

    pub fn validate(&self) -> Result<()> {
        if self.video.is_none() && self.audio_tracks.is_empty() {
            return Err(RsreError::config("muxer needs at least one track"));
        }
        let mut ids = BTreeSet::new();
        if let Some(v) = &self.video {
            if v.codec != VideoCodec::H264 {
                return Err(RsreError::mux(
                    ErrorCode::MuxUnsupported,
                    "only H.264 video is muxable in this build",
                ));
            }
            if v.extradata.is_empty() {
                return Err(RsreError::mux(
                    ErrorCode::MuxUnsupported,
                    "H.264 video track requires avcC extradata",
                ));
            }
            if v.width == 0 || v.height == 0 || v.fps == 0 {
                return Err(RsreError::config(
                    "video track dimensions and fps must be non-zero",
                ));
            }
            if !ids.insert(v.track_id) {
                return Err(RsreError::mux(
                    ErrorCode::MuxInvalidTrack,
                    "duplicate track id",
                ));
            }
        }
        for a in &self.audio_tracks {
            if a.codec != AudioCodec::PcmS16Le {
                return Err(RsreError::mux(
                    ErrorCode::MuxUnsupported,
                    format!(
                        "audio codec {} is not implemented; only PCM S16LE is muxable",
                        a.codec.name()
                    ),
                ));
            }
            if a.sample_rate == 0 || !(1..=2).contains(&a.channels) {
                return Err(RsreError::config(
                    "audio track requires sample_rate>0 and channels in 1..=2",
                ));
            }
            if !ids.insert(a.track_id) {
                return Err(RsreError::mux(
                    ErrorCode::MuxInvalidTrack,
                    "duplicate track id",
                ));
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MuxSummary {
    pub bytes_written: u64,
    pub packets_written: u64,
    pub fragments: u64,
    pub duration: MediaDuration,
}

/// Container muxer contract. Configuration must complete before writing; any error path should
/// still call `finish()` so partially written container state is closed cleanly.
pub trait Muxer: Send {
    fn configure(&mut self, config: &MuxerConfig) -> Result<()>;
    fn write_packet(&mut self, packet: &MuxPacket) -> Result<()>;
    /// Flush all buffered output and finalize the container. Idempotent and safe on error paths.
    fn finish(&mut self) -> Result<MuxSummary>;
    fn is_finished(&self) -> bool;
    fn bytes_written(&self) -> u64;
    fn duration(&self) -> MediaDuration;
}

/// Create a file-backed muxer for the container selected in `config`.
pub fn create_file_muxer(config: &MuxerConfig) -> Result<Box<dyn Muxer>> {
    let sink = Box::new(FileSink::create(&config.path)?);
    create_muxer(sink, config)
}

/// Create a muxer writing into an arbitrary sink (used by fault-injection tests).
pub fn create_muxer(sink: Box<dyn OutputSink>, config: &MuxerConfig) -> Result<Box<dyn Muxer>> {
    config.validate()?;
    match config.container {
        ContainerFormat::Mp4 => {
            #[cfg(feature = "mp4")]
            {
                if !config.audio_tracks.is_empty() {
                    return Err(RsreError::mux(
                        ErrorCode::MuxUnsupported,
                        "MP4 audio muxing requires AAC, which is not implemented; use MKV for PCM audio",
                    ));
                }
                let mut muxer = Mp4Muxer::new(sink);
                muxer.configure(config)?;
                Ok(Box::new(muxer))
            }
            #[cfg(not(feature = "mp4"))]
            {
                let _ = (sink, config);
                Err(RsreError::mux(
                    ErrorCode::MuxUnsupported,
                    "MP4 muxer is not compiled into this build (enable the `mp4` feature)",
                ))
            }
        }
        ContainerFormat::Mkv => {
            #[cfg(feature = "mkv")]
            {
                let mut muxer = MkvMuxer::new(sink);
                muxer.configure(config)?;
                Ok(Box::new(muxer))
            }
            #[cfg(not(feature = "mkv"))]
            {
                let _ = (sink, config);
                Err(RsreError::mux(
                    ErrorCode::MuxUnsupported,
                    "MKV muxer is not compiled into this build (enable the `mkv` feature)",
                ))
            }
        }
        ContainerFormat::Webm => Err(RsreError::mux(
            ErrorCode::MuxUnsupported,
            "WebM is not implemented (it requires VP8/VP9/AV1 + Opus); use MP4 or MKV",
        )),
    }
}

/// Simple PTS-sorted interleaver with a bounded hold-back delay. It guarantees non-decreasing
/// PTS across tracks while never waiting indefinitely: `finish()` drains everything.
pub struct Interleaver {
    delay_ns: u64,
    tracks: BTreeSet<u32>,
    pending: BTreeMap<(u64, u64), MuxPacket>,
    seq: u64,
    latest_pts_ns: u64,
    any: bool,
}

impl Interleaver {
    pub fn new(track_ids: impl IntoIterator<Item = u32>, max_delay: MediaDuration) -> Self {
        Self {
            delay_ns: max_delay.as_nanos(),
            tracks: track_ids.into_iter().collect(),
            pending: BTreeMap::new(),
            seq: 0,
            latest_pts_ns: 0,
            any: false,
        }
    }

    pub fn push(&mut self, packet: MuxPacket) -> Vec<MuxPacket> {
        let pts = packet.pts.as_nanos();
        if !self.any || pts > self.latest_pts_ns {
            self.latest_pts_ns = pts;
            self.any = true;
        }
        self.tracks.insert(packet.track_id);
        let seq = self.seq;
        self.seq += 1;
        self.pending.insert((pts, seq), packet);
        self.drain_ready()
    }

    fn drain_ready(&mut self) -> Vec<MuxPacket> {
        if self.pending.is_empty() {
            return Vec::new();
        }
        if self.tracks.len() <= 1 {
            return self.drain_all();
        }
        let cutoff = self.latest_pts_ns.saturating_sub(self.delay_ns);
        let keys: Vec<(u64, u64)> = self
            .pending
            .keys()
            .take_while(|(pts, _)| *pts <= cutoff)
            .cloned()
            .collect();
        keys.into_iter()
            .filter_map(|k| self.pending.remove(&k))
            .collect()
    }

    pub fn drain_all(&mut self) -> Vec<MuxPacket> {
        std::mem::take(&mut self.pending).into_values().collect()
    }
}

/// Copy a readable file to a sink in 1 MiB chunks (used by MP4 faststart).
#[cfg(feature = "mp4")]
pub(crate) fn copy_file_to_sink(path: &std::path::Path, sink: &mut dyn OutputSink) -> Result<u64> {
    let mut file = File::open(path).map_err(|e| RsreError::from_mux_io("open mdat temp", e))?;
    let mut buf = vec![0u8; 1024 * 1024];
    let mut total = 0u64;
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|e| RsreError::from_mux_io("read mdat temp", e))?;
        if n == 0 {
            break;
        }
        sink.write_all(&buf[..n])?;
        total += n as u64;
    }
    Ok(total)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pkt(track: u32, pts_ms: u64, key: bool) -> MuxPacket {
        MuxPacket {
            track_id: track,
            pts: MediaTime::from_millis(pts_ms),
            dts: MediaTime::from_millis(pts_ms),
            duration: MediaDuration::from_millis(20),
            keyframe: key,
            data: vec![1, 2, 3],
        }
    }

    #[test]
    fn interleaver_sorts_without_deadlock() {
        let mut il = Interleaver::new([1, 2], MediaDuration::from_millis(100));
        let mut out = Vec::new();
        out.extend(il.push(pkt(1, 0, true)));
        out.extend(il.push(pkt(2, 20, false)));
        out.extend(il.push(pkt(1, 33, true)));
        out.extend(il.push(pkt(2, 40, false)));
        out.extend(il.push(pkt(1, 66, true)));
        out.extend(il.push(pkt(2, 60, false)));
        out.extend(il.push(pkt(2, 100, false)));
        out.extend(il.push(pkt(1, 130, true)));
        out.extend(il.drain_all());
        let pts: Vec<u64> = out.iter().map(|p| p.pts.as_millis()).collect();
        let mut sorted = pts.clone();
        sorted.sort();
        assert_eq!(pts, sorted);
        assert_eq!(out.len(), 8);
    }

    #[test]
    fn memory_sink_supports_overwrite_seek() {
        let (mut sink, shared) = MemorySink::new();
        sink.write_all(&[1, 2, 3, 4]).unwrap();
        sink.seek(1).unwrap();
        sink.write_all(&[9, 8]).unwrap();
        assert_eq!(shared.lock().unwrap().data, vec![1, 9, 8, 4]);
    }
    #[cfg(not(feature = "mp4"))]
    #[test]
    fn disabled_mp4_feature_returns_explicit_error() {
        use crate::config::{AudioCodec, ContainerFormat, Mp4Mode, VideoCodec, VideoProfile};

        let cfg = MuxerConfig {
            container: ContainerFormat::Mp4,
            path: PathBuf::from("unused.mp4"),
            mp4_mode: Mp4Mode::Fragmented,
            fragment_duration: MediaDuration::from_millis(500),
            max_interleave_delay: MediaDuration::from_millis(200),
            video: Some(VideoTrackConfig {
                track_id: 1,
                width: 64,
                height: 64,
                fps: 30,
                codec: VideoCodec::H264,
                profile: VideoProfile::Baseline,
                extradata: vec![1],
            }),
            audio_tracks: vec![AudioTrackConfig {
                track_id: 2,
                sample_rate: 48_000,
                channels: 2,
                codec: AudioCodec::PcmS16Le,
                title: None,
            }],
            title: None,
        };
        let (sink, _) = MemorySink::new();
        let err = create_muxer(Box::new(sink), &cfg).err().unwrap();
        assert_eq!(err.code(), ErrorCode::MuxUnsupported);
        assert!(err.to_string().contains("mp4"));
    }

    #[cfg(not(feature = "mkv"))]
    #[test]
    fn disabled_mkv_feature_returns_explicit_error() {
        use crate::config::{AudioCodec, ContainerFormat, Mp4Mode, VideoCodec, VideoProfile};

        let cfg = MuxerConfig {
            container: ContainerFormat::Mkv,
            path: PathBuf::from("unused.mkv"),
            mp4_mode: Mp4Mode::Fragmented,
            fragment_duration: MediaDuration::from_millis(500),
            max_interleave_delay: MediaDuration::from_millis(200),
            video: Some(VideoTrackConfig {
                track_id: 1,
                width: 64,
                height: 64,
                fps: 30,
                codec: VideoCodec::H264,
                profile: VideoProfile::Baseline,
                extradata: vec![1],
            }),
            audio_tracks: vec![AudioTrackConfig {
                track_id: 2,
                sample_rate: 48_000,
                channels: 2,
                codec: AudioCodec::PcmS16Le,
                title: None,
            }],
            title: None,
        };
        let (sink, _) = MemorySink::new();
        let err = create_muxer(Box::new(sink), &cfg).err().unwrap();
        assert_eq!(err.code(), ErrorCode::MuxUnsupported);
        assert!(err.to_string().contains("mkv"));
    }
}
