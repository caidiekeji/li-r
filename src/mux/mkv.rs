//! Self-developed Matroska (MKV) writer: streaming EBML with flushed clusters, live duration
//! patching, Cues index and PCM (A_PCM/INT/LIT) audio tracks.

use crate::config::AudioCodec;
use crate::error::{ErrorCode, Result, RsreError};
use crate::mux::{
    Interleaver, MuxPacket, MuxSummary, Muxer, MuxerConfig, OutputSink, VideoTrackConfig,
};
use crate::time::MediaDuration;

// Element IDs
const ID_EBML: &[u8] = &[0x1A, 0x45, 0xDF, 0xA3];
const ID_SEGMENT: &[u8] = &[0x18, 0x53, 0x80, 0x67];
const ID_INFO: &[u8] = &[0x15, 0x49, 0xA9, 0x66];
const ID_TRACKS: &[u8] = &[0x16, 0x54, 0xAE, 0x6B];
const ID_CLUSTER: &[u8] = &[0x1F, 0x43, 0xB6, 0x75];
const ID_CUES: &[u8] = &[0x1C, 0x53, 0xBB, 0x6B];
const ID_TRACK_ENTRY: &[u8] = &[0xAE];
const ID_VIDEO: &[u8] = &[0xE0];
const ID_AUDIO: &[u8] = &[0xE1];
const ID_COLOUR: &[u8] = &[0x55, 0xB0];
const ID_CUE_POINT: &[u8] = &[0xBB];
const ID_CUE_TRACK_POSITIONS: &[u8] = &[0xB7];

const TIMECODE_SCALE_NS: u64 = 1_000_000; // 1 ms
const CLUSTER_MAX_MS: u64 = 1_000;
const CLUSTER_MAX_BYTES: usize = 4 * 1024 * 1024;

fn encode_size(value: usize) -> Vec<u8> {
    let value = value as u64;
    for len in 1usize..=8 {
        let max = (1u64 << (7 * len)) - 2;
        if value <= max {
            let v = value | (1u64 << (7 * len));
            let bytes = v.to_be_bytes();
            return bytes[8 - len..].to_vec();
        }
    }
    // Caller never constructs payloads above 2^56-2 bytes; fall back to 8-byte max.
    vec![0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFE]
}

fn elem(id: &[u8], payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(id.len() + 8 + payload.len());
    out.extend_from_slice(id);
    out.extend_from_slice(&encode_size(payload.len()));
    out.extend_from_slice(payload);
    out
}

fn uint_payload(v: u64) -> Vec<u8> {
    if v == 0 {
        return vec![0];
    }
    let bytes = v.to_be_bytes();
    let first = bytes.iter().position(|&b| b != 0).unwrap_or(7);
    bytes[first..].to_vec()
}

fn elem_uint(id: &[u8], v: u64) -> Vec<u8> {
    elem(id, &uint_payload(v))
}

fn elem_str(id: &[u8], s: &str) -> Vec<u8> {
    elem(id, s.as_bytes())
}

fn elem_binary(id: &[u8], data: &[u8]) -> Vec<u8> {
    elem(id, data)
}

fn elem_float64(id: &[u8], v: f64) -> Vec<u8> {
    elem(id, &v.to_be_bytes())
}

fn write_ebml_header() -> Vec<u8> {
    let mut p = Vec::new();
    p.extend_from_slice(&elem_uint(&[0x42, 0x86], 1)); // EBMLVersion
    p.extend_from_slice(&elem_uint(&[0x42, 0xF7], 1)); // EBMLReadVersion
    p.extend_from_slice(&elem_uint(&[0x42, 0xF2], 4)); // EBMLMaxIDLength
    p.extend_from_slice(&elem_uint(&[0x42, 0xF3], 8)); // EBMLMaxSizeLength
    p.extend_from_slice(&elem_str(&[0x42, 0x82], "matroska"));
    p.extend_from_slice(&elem_uint(&[0x42, 0x87], 4)); // DocTypeVersion
    p.extend_from_slice(&elem_uint(&[0x42, 0x85], 2)); // DocTypeReadVersion
    elem(ID_EBML, &p)
}

fn build_tracks(
    video: Option<&VideoTrackConfig>,
    audio_tracks: &[crate::mux::AudioTrackConfig],
) -> Vec<u8> {
    let mut payload = Vec::new();
    if let Some(v) = video {
        let mut te = Vec::new();
        te.extend_from_slice(&elem_uint(&[0xD7], v.track_id as u64));
        te.extend_from_slice(&elem_uint(&[0x73, 0xC5], v.track_id as u64));
        te.extend_from_slice(&elem_uint(&[0x83], 1)); // TrackType video
        te.extend_from_slice(&elem_uint(&[0x9C], 0)); // FlagLacing
        te.extend_from_slice(&elem_str(&[0x86], "V_MPEG4/ISO/AVC"));
        te.extend_from_slice(&elem_binary(&[0x63, 0xA2], &v.extradata));
        te.extend_from_slice(&elem_uint(
            &[0x23, 0xE3, 0x83],
            1_000_000_000u64 / v.fps.max(1) as u64,
        ));
        let mut vid = Vec::new();
        vid.extend_from_slice(&elem_uint(&[0xB0], v.width as u64));
        vid.extend_from_slice(&elem_uint(&[0xBA], v.height as u64));
        vid.extend_from_slice(&elem_uint(&[0x9A], 2)); // progressive
        let mut colour = Vec::new();
        colour.extend_from_slice(&elem_uint(&[0x55, 0xB1], 1)); // matrix BT.709
        colour.extend_from_slice(&elem_uint(&[0x55, 0xB9], 1)); // limited range
        colour.extend_from_slice(&elem_uint(&[0x55, 0xBA], 1)); // transfer BT.709
        colour.extend_from_slice(&elem_uint(&[0x55, 0xBB], 1)); // primaries BT.709
        vid.extend_from_slice(&elem(ID_COLOUR, &colour));
        te.extend_from_slice(&elem(ID_VIDEO, &vid));
        payload.extend_from_slice(&elem(ID_TRACK_ENTRY, &te));
    }
    for a in audio_tracks {
        let mut te = Vec::new();
        te.extend_from_slice(&elem_uint(&[0xD7], a.track_id as u64));
        te.extend_from_slice(&elem_uint(&[0x73, 0xC5], a.track_id as u64));
        te.extend_from_slice(&elem_uint(&[0x83], 2)); // TrackType audio
        te.extend_from_slice(&elem_uint(&[0x9C], 0)); // FlagLacing
        te.extend_from_slice(&elem_str(&[0x86], "A_PCM/INT/LIT"));
        if let Some(name) = &a.title {
            te.extend_from_slice(&elem_str(&[0x53, 0x6E], name));
        }
        let mut aud = Vec::new();
        aud.extend_from_slice(&elem_float64(&[0xB5], a.sample_rate as f64));
        aud.extend_from_slice(&elem_uint(&[0x9F], a.channels as u64));
        aud.extend_from_slice(&elem_uint(&[0x62, 0x64], 16)); // BitDepth
        te.extend_from_slice(&elem(ID_AUDIO, &aud));
        payload.extend_from_slice(&elem(ID_TRACK_ENTRY, &te));
    }
    elem(ID_TRACKS, &payload)
}

struct ClusterBuilder {
    start_ms: u64,
    blocks: Vec<u8>,
    block_count: u64,
    has_video_keyframe: bool,
    cue_time_ms: u64,
    end_ms: u64,
}

pub struct MkvMuxer {
    sink: Box<dyn OutputSink>,
    config: Option<MuxerConfig>,
    video: Option<VideoTrackConfig>,
    video_track_id: Option<u32>,
    audio_track_ids: Vec<u32>,
    interleaver: Option<Interleaver>,
    segment_data_start: u64,
    duration_value_pos: u64,
    cluster: Option<ClusterBuilder>,
    cues: Vec<(u64, u64)>, // (cue time ms, cluster relative position)
    last_duration_ms: u64,
    finished: bool,
    summary: MuxSummary,
}

impl MkvMuxer {
    pub fn new(sink: Box<dyn OutputSink>) -> Self {
        Self {
            sink,
            config: None,
            video: None,
            video_track_id: None,
            audio_track_ids: Vec::new(),
            interleaver: None,
            segment_data_start: 0,
            duration_value_pos: 0,
            cluster: None,
            cues: Vec::new(),
            last_duration_ms: 0,
            finished: false,
            summary: MuxSummary::default(),
        }
    }

    fn start_cluster(&mut self, start_ms: u64) {
        self.cluster = Some(ClusterBuilder {
            start_ms,
            blocks: Vec::new(),
            block_count: 0,
            has_video_keyframe: false,
            cue_time_ms: start_ms,
            end_ms: start_ms,
        });
    }

    fn push_block(
        &mut self,
        track_id: u32,
        pts_ms: u64,
        duration_ms: u64,
        keyframe: bool,
        data: &[u8],
    ) -> Result<()> {
        let needs_new = match &self.cluster {
            None => true,
            Some(c) => {
                pts_ms < c.start_ms
                    || pts_ms.saturating_sub(c.start_ms) > CLUSTER_MAX_MS
                    || c.blocks.len() + data.len() + 64 > CLUSTER_MAX_BYTES
                    || (keyframe && self.video_track_id == Some(track_id) && c.block_count > 0)
            }
        };
        if needs_new {
            self.flush_cluster()?;
            self.start_cluster(pts_ms);
        }
        let cluster = self.cluster.as_mut().expect("cluster started");
        let relative = pts_ms.saturating_sub(cluster.start_ms).min(i16::MAX as u64) as i16;
        if track_id == 0 || track_id > 126 {
            return Err(RsreError::mux(
                ErrorCode::MuxInvalidTrack,
                format!("MKV track id {track_id} unsupported by SimpleBlock VINT (1..=126)"),
            ));
        }
        let mut block = Vec::with_capacity(4 + data.len());
        block.push(0x80 | track_id as u8);
        block.extend_from_slice(&relative.to_be_bytes());
        block.push(if keyframe { 0x80 } else { 0x00 });
        block.extend_from_slice(data);
        let elem_bytes = elem(&[0xA3], &block);
        cluster.blocks.extend_from_slice(&elem_bytes);
        cluster.block_count += 1;
        cluster.end_ms = cluster
            .end_ms
            .max(pts_ms.saturating_add(duration_ms.max(1)));
        if keyframe && self.video_track_id == Some(track_id) {
            if !cluster.has_video_keyframe {
                cluster.cue_time_ms = pts_ms;
            }
            cluster.has_video_keyframe = true;
        }
        Ok(())
    }

    fn flush_cluster(&mut self) -> Result<()> {
        let Some(cluster) = self.cluster.take() else {
            return Ok(());
        };
        if cluster.block_count == 0 {
            return Ok(());
        }
        let mut payload = Vec::with_capacity(16 + cluster.blocks.len());
        payload.extend_from_slice(&elem_uint(&[0xE7], cluster.start_ms));
        payload.extend_from_slice(&cluster.blocks);
        let cluster_bytes = elem(ID_CLUSTER, &payload);
        let relative_pos = self.sink.position().saturating_sub(self.segment_data_start);
        self.sink.write_all(&cluster_bytes)?;
        self.sink.flush()?;
        let end_pos = self.sink.position();
        if cluster.has_video_keyframe {
            self.cues.push((cluster.cue_time_ms, relative_pos));
        }
        self.last_duration_ms = self.last_duration_ms.max(cluster.end_ms);
        self.summary.packets_written += cluster.block_count;
        self.summary.fragments += 1;
        self.summary.bytes_written = end_pos;
        self.summary.duration = MediaDuration::from_millis(self.last_duration_ms);
        // Patch the live duration so a crash at any point leaves a sane Info/Duration.
        if self.duration_value_pos > 0 {
            self.sink.seek(self.duration_value_pos)?;
            self.sink
                .write_all(&(self.last_duration_ms as f64).to_be_bytes())?;
            self.sink.flush()?;
            self.sink.seek(end_pos)?;
        }
        Ok(())
    }

    fn handle_packet(&mut self, packet: &MuxPacket) -> Result<()> {
        let pts_ms = packet.pts.as_millis();
        let duration_ms = ((packet.duration.as_nanos() as u128 + 500_000) / 1_000_000) as u64;
        if self.video_track_id == Some(packet.track_id) {
            self.push_block(
                packet.track_id,
                pts_ms,
                duration_ms,
                packet.keyframe,
                &packet.data,
            )
        } else if self.audio_track_ids.contains(&packet.track_id) {
            self.push_block(packet.track_id, pts_ms, duration_ms, false, &packet.data)
        } else {
            Err(RsreError::mux(
                ErrorCode::MuxInvalidTrack,
                format!("unknown MKV track id {}", packet.track_id),
            ))
        }
    }

    fn write_cues(&mut self) -> Result<()> {
        if self.cues.is_empty() {
            return Ok(());
        }
        let cues = std::mem::take(&mut self.cues);
        let mut payload = Vec::new();
        for (cue_time, pos) in cues {
            let mut positions = Vec::new();
            positions
                .extend_from_slice(&elem_uint(&[0xF7], self.video_track_id.unwrap_or(1) as u64));
            positions.extend_from_slice(&elem_uint(&[0xF1], pos));
            let mut point = Vec::new();
            point.extend_from_slice(&elem_uint(&[0xB3], cue_time));
            point.extend_from_slice(&elem(ID_CUE_TRACK_POSITIONS, &positions));
            payload.extend_from_slice(&elem(ID_CUE_POINT, &point));
        }
        let bytes = elem(ID_CUES, &payload);
        self.sink.write_all(&bytes)?;
        self.sink.flush()?;
        self.summary.bytes_written = self.sink.position();
        Ok(())
    }
}

impl Muxer for MkvMuxer {
    fn configure(&mut self, config: &MuxerConfig) -> Result<()> {
        config.validate()?;
        if config.container != crate::config::ContainerFormat::Mkv {
            return Err(RsreError::mux(
                ErrorCode::MuxUnsupported,
                "MkvMuxer requires container Mkv",
            ));
        }
        for a in &config.audio_tracks {
            if a.codec != AudioCodec::PcmS16Le {
                return Err(RsreError::mux(
                    ErrorCode::MuxUnsupported,
                    "MKV writer supports only PCM S16LE audio in this build",
                ));
            }
        }
        self.video = config.video.clone();
        self.video_track_id = config.video.as_ref().map(|v| v.track_id);
        self.audio_track_ids = config.audio_tracks.iter().map(|a| a.track_id).collect();
        let mut tracks: Vec<u32> = Vec::new();
        if let Some(id) = self.video_track_id {
            tracks.push(id);
        }
        tracks.extend(self.audio_track_ids.iter().copied());
        self.interleaver = Some(Interleaver::new(tracks, config.max_interleave_delay));
        self.cluster = None;
        self.cues.clear();
        self.last_duration_ms = 0;
        self.finished = false;
        self.summary = MuxSummary::default();

        let header = write_ebml_header();
        self.sink.write_all(&header)?;
        // Segment with unknown 8-byte size so streaming files remain valid after crash.
        self.sink.write_all(ID_SEGMENT)?;
        self.sink
            .write_all(&[0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF])?;
        self.segment_data_start = self.sink.position();

        // Info with a placeholder Duration patched after every cluster.
        let mut info_payload = Vec::new();
        info_payload.extend_from_slice(&elem_uint(&[0x2A, 0xD7, 0xB1], TIMECODE_SCALE_NS));
        let app = concat!("rsre ", env!("CARGO_PKG_VERSION"));
        info_payload.extend_from_slice(&elem_str(&[0x4D, 0x80], app));
        info_payload.extend_from_slice(&elem_str(&[0x57, 0x41], app));
        if let Some(title) = &config.title {
            info_payload.extend_from_slice(&elem_str(&[0x7B, 0xA9], title));
        }
        let duration_payload_offset = info_payload.len();
        info_payload.extend_from_slice(&[0x44, 0x89, 0x88]); // Duration, 8-byte float
        info_payload.extend_from_slice(&0.0f64.to_be_bytes());
        let info_start = self.sink.position();
        let size_len = encode_size(info_payload.len()).len() as u64;
        let info_bytes = elem(ID_INFO, &info_payload);
        self.sink.write_all(&info_bytes)?;
        // 4-byte ID + size VINT + offset within payload + 2-byte Duration ID + 1-byte size.
        self.duration_value_pos = info_start + 4 + size_len + duration_payload_offset as u64 + 3;

        let tracks_bytes = build_tracks(config.video.as_ref(), &config.audio_tracks);
        self.sink.write_all(&tracks_bytes)?;
        self.sink.flush()?;
        self.summary.bytes_written = self.sink.position();
        self.config = Some(config.clone());
        Ok(())
    }

    fn write_packet(&mut self, packet: &MuxPacket) -> Result<()> {
        if self.finished {
            return Err(RsreError::mux(
                ErrorCode::MuxFinalized,
                "MKV muxer already finished",
            ));
        }
        if self.config.is_none() {
            return Err(RsreError::mux(
                ErrorCode::InvalidState,
                "MKV muxer not configured",
            ));
        }
        if packet.data.is_empty() {
            return Err(RsreError::mux(
                ErrorCode::MuxIo,
                "refusing to mux an empty packet",
            ));
        }
        let ready = match self.interleaver.as_mut() {
            Some(il) => il.push(packet.clone()),
            None => vec![packet.clone()],
        };
        for p in ready {
            self.handle_packet(&p)?;
        }
        Ok(())
    }

    fn finish(&mut self) -> Result<MuxSummary> {
        if self.finished {
            return Ok(self.summary);
        }
        self.finished = true;
        if self.config.is_none() {
            return Ok(self.summary);
        }
        let pending = self
            .interleaver
            .as_mut()
            .map(|il| il.drain_all())
            .unwrap_or_default();
        let mut first_err: Option<RsreError> = None;
        for p in pending {
            if let Err(e) = self.handle_packet(&p) {
                first_err = Some(e);
                break;
            }
        }
        if let Err(e) = self.flush_cluster() {
            first_err.get_or_insert(e);
        }
        if let Err(e) = self.write_cues() {
            first_err.get_or_insert(e);
        }
        if let Err(e) = self.sink.flush() {
            first_err.get_or_insert(e);
        }
        self.summary.bytes_written = self.summary.bytes_written.max(self.sink.position());
        if let Some(e) = first_err {
            return Err(e);
        }
        Ok(self.summary)
    }

    fn is_finished(&self) -> bool {
        self.finished
    }

    fn bytes_written(&self) -> u64 {
        self.summary.bytes_written
    }

    fn duration(&self) -> MediaDuration {
        self.summary.duration
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ebml_size_encodes_known_lengths() {
        assert_eq!(encode_size(0), vec![0x80]);
        assert_eq!(encode_size(1), vec![0x81]);
        assert_eq!(encode_size(126), vec![0xFE]);
        assert_eq!(encode_size(127), vec![0x40, 0x7F]);
        assert_eq!(encode_size(16382), vec![0x7F, 0xFE]);
        assert_eq!(encode_size(16383), vec![0x20, 0x3F, 0xFF]);
        assert_eq!(encode_size(16384), vec![0x20, 0x40, 0x00]);
    }

    #[test]
    fn uint_payload_is_minimal_big_endian() {
        assert_eq!(uint_payload(0), vec![0]);
        assert_eq!(uint_payload(255), vec![0xFF]);
        assert_eq!(uint_payload(256), vec![0x01, 0x00]);
        assert_eq!(uint_payload(1_000_000), vec![0x0F, 0x42, 0x40]);
    }

    #[test]
    fn ebml_header_contains_matroska_doctype() {
        let h = write_ebml_header();
        assert_eq!(&h[0..4], ID_EBML);
        assert!(h.windows(8).any(|w| w == b"matroska"));
    }
}
