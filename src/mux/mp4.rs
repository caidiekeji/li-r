//! Self-developed ISO BMFF (MP4) writer: fragmented (crash-safe) and faststart modes.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::PathBuf;

use crate::config::{Mp4Mode, VideoCodec};
use crate::error::{ErrorCode, Result, RsreError};
use crate::mux::{
    copy_file_to_sink, Interleaver, MuxPacket, MuxSummary, Muxer, MuxerConfig, OutputSink,
    VideoTrackConfig,
};
use crate::time::{MediaDuration, MediaTime};

const MOVIE_TIMESCALE: u32 = 1_000;
const SAMPLE_FLAGS_KEY: u32 = 0x0200_0000;
const SAMPLE_FLAGS_DELTA: u32 = 0x0101_0000;

// ---------- box helpers ----------

fn be16(out: &mut Vec<u8>, v: u16) {
    out.extend_from_slice(&v.to_be_bytes());
}
fn be32(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_be_bytes());
}
fn be64(out: &mut Vec<u8>, v: u64) {
    out.extend_from_slice(&v.to_be_bytes());
}
fn fourcc(out: &mut Vec<u8>, s: &[u8; 4]) {
    out.extend_from_slice(s);
}

fn box_bytes(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(8 + payload.len());
    be32(&mut out, (8 + payload.len()) as u32);
    fourcc(&mut out, kind);
    out.extend_from_slice(payload);
    out
}

fn full_box(kind: &[u8; 4], version: u8, flags: u32, payload: &[u8]) -> Vec<u8> {
    let mut body = Vec::with_capacity(4 + payload.len());
    body.push(version);
    body.extend_from_slice(&flags.to_be_bytes()[1..4]);
    body.extend_from_slice(payload);
    box_bytes(kind, &body)
}

fn identity_matrix(out: &mut Vec<u8>) {
    for v in [0x0001_0000u32, 0, 0, 0, 0x0001_0000, 0, 0, 0, 0x4000_0000] {
        be32(out, v);
    }
}

fn build_ftyp() -> Vec<u8> {
    let mut p = Vec::new();
    fourcc(&mut p, b"isom");
    be32(&mut p, 512);
    for brand in [b"isom", b"iso5", b"iso6", b"avc1", b"mp41"] {
        fourcc(&mut p, brand);
    }
    box_bytes(b"ftyp", &p)
}

fn build_metadata(title: Option<&str>) -> Vec<u8> {
    let mut items = Vec::new();
    let mut push_item = |key: &[u8; 4], value: &str| {
        let mut data = Vec::new();
        be32(&mut data, 1); // UTF-8 type indicator
        be32(&mut data, 0); // locale
        data.extend_from_slice(value.as_bytes());
        let data_box = box_bytes(b"data", &data);
        items.extend_from_slice(&box_bytes(key, &data_box));
    };
    if let Some(t) = title {
        push_item(b"\xA9nam", t);
    }
    push_item(b"\xA9too", concat!("rsre ", env!("CARGO_PKG_VERSION")));
    let ilst = box_bytes(b"ilst", &items);
    let mut hdlr_payload = Vec::new();
    be32(&mut hdlr_payload, 0);
    fourcc(&mut hdlr_payload, b"mdir");
    hdlr_payload.extend_from_slice(&[0u8; 12]);
    hdlr_payload.push(0); // empty name
    let hdlr = full_box(b"hdlr", 0, 0, &hdlr_payload);
    let mut meta_payload = Vec::new();
    meta_payload.extend_from_slice(&hdlr);
    meta_payload.extend_from_slice(&ilst);
    let meta = full_box(b"meta", 0, 0, &meta_payload);
    box_bytes(b"udta", &meta)
}

fn build_avc1(video: &VideoTrackConfig) -> Vec<u8> {
    let mut p = Vec::new();
    p.extend_from_slice(&[0u8; 6]); // reserved
    be16(&mut p, 1); // data_reference_index
    be16(&mut p, 0); // pre_defined
    be16(&mut p, 0); // reserved
    p.extend_from_slice(&[0u8; 12]); // pre_defined[3]
    be16(&mut p, video.width as u16);
    be16(&mut p, video.height as u16);
    be32(&mut p, 0x0048_0000); // 72 dpi
    be32(&mut p, 0x0048_0000);
    be32(&mut p, 0);
    be16(&mut p, 1); // frame_count
    let mut cname = [0u8; 32];
    cname[0] = 0;
    p.extend_from_slice(&cname);
    be16(&mut p, 0x0018); // depth
    be16(&mut p, 0xFFFF); // pre_defined = -1
    let avcc = box_bytes(b"avcC", &video.extradata);
    p.extend_from_slice(&avcc);
    box_bytes(b"avc1", &p)
}

#[derive(Debug, Clone)]
struct SampleMeta {
    size: u32,
    keyframe: bool,
    pts_ticks: u64,
    duration_ticks: u32,
}

struct SampleTables<'a> {
    samples: &'a [SampleMeta],
    chunk_offset: u64,
}

fn sample_duration(samples: &[SampleMeta], i: usize) -> u32 {
    if i + 1 < samples.len() {
        samples[i + 1]
            .pts_ticks
            .saturating_sub(samples[i].pts_ticks)
            .max(1)
            .min(u32::MAX as u64) as u32
    } else {
        samples[i].duration_ticks.max(1)
    }
}

fn build_moov(
    video: &VideoTrackConfig,
    fragmented: bool,
    tables: Option<&SampleTables<'_>>,
    total_duration_ms: u64,
    title: Option<&str>,
    use_co64: bool,
) -> Vec<u8> {
    let media_timescale = video.fps.saturating_mul(1000).max(1);
    let sample_count = tables.map(|t| t.samples.len()).unwrap_or(0);
    let media_duration: u64 = tables
        .map(|t| {
            (0..t.samples.len())
                .map(|i| sample_duration(t.samples, i) as u64)
                .sum()
        })
        .unwrap_or(0);

    // mvhd
    let mut mvhd_p = Vec::new();
    be32(&mut mvhd_p, 0); // creation_time
    be32(&mut mvhd_p, 0); // modification_time
    be32(&mut mvhd_p, MOVIE_TIMESCALE);
    be32(&mut mvhd_p, total_duration_ms.min(u32::MAX as u64) as u32);
    be32(&mut mvhd_p, 0x0001_0000); // rate 1.0
    be16(&mut mvhd_p, 0x0100); // volume 1.0
    mvhd_p.extend_from_slice(&[0u8; 10]);
    identity_matrix(&mut mvhd_p);
    mvhd_p.extend_from_slice(&[0u8; 24]); // pre_defined
    be32(&mut mvhd_p, 2); // next_track_ID
    let mvhd = full_box(b"mvhd", 0, 0, &mvhd_p);

    // tkhd
    let mut tkhd_p = Vec::new();
    be32(&mut tkhd_p, 0);
    be32(&mut tkhd_p, 0);
    be32(&mut tkhd_p, video.track_id);
    be32(&mut tkhd_p, 0);
    be32(&mut tkhd_p, total_duration_ms.min(u32::MAX as u64) as u32);
    tkhd_p.extend_from_slice(&[0u8; 8]);
    be16(&mut tkhd_p, 0); // layer
    be16(&mut tkhd_p, 0); // alternate_group
    be16(&mut tkhd_p, 0); // volume
    be16(&mut tkhd_p, 0); // reserved
    identity_matrix(&mut tkhd_p);
    be32(&mut tkhd_p, video.width << 16);
    be32(&mut tkhd_p, video.height << 16);
    let tkhd = full_box(b"tkhd", 0, 0x000007, &tkhd_p);

    // mdhd
    let mut mdhd_p = Vec::new();
    be32(&mut mdhd_p, 0);
    be32(&mut mdhd_p, 0);
    be32(&mut mdhd_p, media_timescale);
    be32(&mut mdhd_p, media_duration.min(u32::MAX as u64) as u32);
    be16(&mut mdhd_p, 0x55C4); // "und"
    be16(&mut mdhd_p, 0);
    let mdhd = full_box(b"mdhd", 0, 0, &mdhd_p);

    // hdlr
    let mut hdlr_p = Vec::new();
    be32(&mut hdlr_p, 0);
    fourcc(&mut hdlr_p, b"vide");
    hdlr_p.extend_from_slice(&[0u8; 12]);
    hdlr_p.extend_from_slice(b"VideoHandler\0");
    let hdlr = full_box(b"hdlr", 0, 0, &hdlr_p);

    // minf
    let mut vmhd_p = Vec::new();
    be16(&mut vmhd_p, 0);
    vmhd_p.extend_from_slice(&[0u8; 6]);
    let vmhd = full_box(b"vmhd", 0, 1, &vmhd_p);

    let mut url_p = Vec::new();
    let url = full_box(b"url ", 0, 1, &url_p);
    url_p.clear();
    let mut dref_p = Vec::new();
    be32(&mut dref_p, 1);
    dref_p.extend_from_slice(&url);
    let dref = full_box(b"dref", 0, 0, &dref_p);
    let dinf = box_bytes(b"dinf", &dref);

    // stsd
    let avc1 = build_avc1(video);
    let mut stsd_p = Vec::new();
    be32(&mut stsd_p, 1);
    stsd_p.extend_from_slice(&avc1);
    let stsd = full_box(b"stsd", 0, 0, &stsd_p);

    // stts aggregated
    let mut stts_entries: Vec<(u32, u32)> = Vec::new();
    if let Some(t) = tables {
        for i in 0..t.samples.len() {
            let d = sample_duration(t.samples, i);
            if let Some(last) = stts_entries.last_mut() {
                if last.1 == d {
                    last.0 = last.0.saturating_add(1);
                    continue;
                }
            }
            stts_entries.push((1, d));
        }
    }
    let mut stts_p = Vec::new();
    be32(&mut stts_p, stts_entries.len() as u32);
    for (count, delta) in &stts_entries {
        be32(&mut stts_p, *count);
        be32(&mut stts_p, *delta);
    }
    let stts = full_box(b"stts", 0, 0, &stts_p);

    // stsc
    let mut stsc_p = Vec::new();
    if sample_count > 0 {
        be32(&mut stsc_p, 1);
        be32(&mut stsc_p, 1); // first_chunk
        be32(&mut stsc_p, sample_count as u32); // samples_per_chunk
        be32(&mut stsc_p, 1); // sample_description_index
    } else {
        be32(&mut stsc_p, 0);
    }
    let stsc = full_box(b"stsc", 0, 0, &stsc_p);

    // stsz
    let mut stsz_p = Vec::new();
    be32(&mut stsz_p, 0); // sample_size = 0 -> per-sample sizes
    be32(&mut stsz_p, sample_count as u32);
    if let Some(t) = tables {
        for s in t.samples {
            be32(&mut stsz_p, s.size);
        }
    }
    let stsz = full_box(b"stsz", 0, 0, &stsz_p);

    // stco / co64: 32-bit chunk offsets by default, 64-bit when a faststart
    // file exceeds 4 GiB (H.264 sample payloads can otherwise overflow stco).
    let mut chunk_p = Vec::new();
    if let Some(t) = tables {
        if !t.samples.is_empty() {
            be32(&mut chunk_p, 1);
            if use_co64 {
                chunk_p.extend_from_slice(&t.chunk_offset.to_be_bytes());
            } else {
                be32(&mut chunk_p, t.chunk_offset as u32);
            }
        } else {
            be32(&mut chunk_p, 0);
        }
    } else {
        be32(&mut chunk_p, 0);
    }
    let chunk_box = if use_co64 {
        full_box(b"co64", 0, 0, &chunk_p)
    } else {
        full_box(b"stco", 0, 0, &chunk_p)
    };

    // stss (sync sample table)
    let mut sync_samples: Vec<u32> = Vec::new();
    if let Some(t) = tables {
        for (i, s) in t.samples.iter().enumerate() {
            if s.keyframe {
                sync_samples.push(i as u32 + 1);
            }
        }
    }
    let mut stss_p = Vec::new();
    be32(&mut stss_p, sync_samples.len() as u32);
    for n in &sync_samples {
        be32(&mut stss_p, *n);
    }
    let stss = full_box(b"stss", 0, 0, &stss_p);

    let mut stbl_payload = Vec::new();
    for b in [stsd, stts, stsc, stsz, chunk_box, stss] {
        stbl_payload.extend_from_slice(&b);
    }
    let stbl = box_bytes(b"stbl", &stbl_payload);
    let mut minf_payload = Vec::new();
    for b in [vmhd, dinf, stbl] {
        minf_payload.extend_from_slice(&b);
    }
    let minf = box_bytes(b"minf", &minf_payload);
    let mut mdia_payload = Vec::new();
    for b in [mdhd, hdlr, minf] {
        mdia_payload.extend_from_slice(&b);
    }
    let mdia = box_bytes(b"mdia", &mdia_payload);
    let mut trak_payload = Vec::new();
    for b in [tkhd, mdia] {
        trak_payload.extend_from_slice(&b);
    }
    let trak = box_bytes(b"trak", &trak_payload);

    let mut moov_payload = Vec::new();
    moov_payload.extend_from_slice(&mvhd);
    moov_payload.extend_from_slice(&trak);
    if fragmented {
        let mut trex_p = Vec::new();
        be32(&mut trex_p, video.track_id);
        be32(&mut trex_p, 1); // default_sample_description_index
        be32(&mut trex_p, 0);
        be32(&mut trex_p, 0);
        be32(&mut trex_p, 0);
        let trex = full_box(b"trex", 0, 0, &trex_p);
        let mvex = box_bytes(b"mvex", &trex);
        moov_payload.extend_from_slice(&mvex);
    }
    moov_payload.extend_from_slice(&build_metadata(title));
    box_bytes(b"moov", &moov_payload)
}

// ---------- fragmented mode ----------

struct FragSample {
    data: Vec<u8>,
    pts_ticks: u64,
    duration_ticks: u32,
    keyframe: bool,
}

struct FragState {
    seq: u32,
    pending: Vec<FragSample>,
    first_pts_ns: Option<u64>,
    end_ns: u64,
}

// ---------- faststart mode ----------

struct FastState {
    temp_path: PathBuf,
    temp: File,
    samples: Vec<SampleMeta>,
    payload_bytes: u64,
}

pub struct Mp4Muxer {
    sink: Box<dyn OutputSink>,
    config: Option<MuxerConfig>,
    video: Option<VideoTrackConfig>,
    interleaver: Option<Interleaver>,
    frag: Option<FragState>,
    fast: Option<FastState>,
    finished: bool,
    summary: MuxSummary,
}

impl Mp4Muxer {
    pub fn new(sink: Box<dyn OutputSink>) -> Self {
        Self {
            sink,
            config: None,
            video: None,
            interleaver: None,
            frag: None,
            fast: None,
            finished: false,
            summary: MuxSummary::default(),
        }
    }

    fn timescale(&self) -> u32 {
        self.video
            .as_ref()
            .map(|v| v.fps.saturating_mul(1000).max(1))
            .unwrap_or(1000)
    }

    fn handle_packet(&mut self, packet: &MuxPacket) -> Result<()> {
        let video = self.video.clone().ok_or_else(|| {
            RsreError::mux(
                ErrorCode::MuxInvalidTrack,
                "MP4 muxer has no track configured",
            )
        })?;
        if packet.track_id != video.track_id {
            return Err(RsreError::mux(
                ErrorCode::MuxInvalidTrack,
                format!("unknown track id {}", packet.track_id),
            ));
        }
        if packet.data.is_empty() {
            return Err(RsreError::mux(
                ErrorCode::MuxIo,
                "refusing to mux an empty video packet",
            ));
        }
        if packet.data.len() > u32::MAX as usize {
            return Err(RsreError::mux(
                ErrorCode::MuxIo,
                "video packet exceeds 4 GiB sample limit",
            ));
        }
        let ts = self.timescale();
        let pts_ticks = packet.pts.to_ticks(ts).unwrap_or(0);
        let dur_ns = packet.duration.as_nanos().max(1);
        let duration_ticks = ((dur_ns as u128 * ts as u128 + 500_000_000) / 1_000_000_000)
            .max(1)
            .min(u32::MAX as u128) as u32;
        if let Some(frag) = self.frag.as_mut() {
            if packet.keyframe && !frag.pending.is_empty() {
                self.flush_fragment()?;
            }
            let frag = self.frag.as_mut().expect("fragment state");
            frag.pending.push(FragSample {
                data: packet.data.clone(),
                pts_ticks,
                duration_ticks,
                keyframe: packet.keyframe,
            });
            let span_ticks = {
                let first = frag
                    .pending
                    .first()
                    .map(|s| s.pts_ticks)
                    .unwrap_or(pts_ticks);
                pts_ticks
                    .saturating_add(duration_ticks as u64)
                    .saturating_sub(first)
            };
            let frag_dur_ticks = (self
                .config
                .as_ref()
                .map(|c| c.fragment_duration.as_nanos())
                .unwrap_or(500_000_000) as u128
                * ts as u128
                / 1_000_000_000) as u64;
            if span_ticks >= frag_dur_ticks.max(1) || frag.pending.len() >= 256 {
                self.flush_fragment()?;
            }
            Ok(())
        } else if let Some(fast) = self.fast.as_mut() {
            use std::io::Write as _;
            fast.temp
                .write_all(&packet.data)
                .map_err(|e| RsreError::from_mux_io("write faststart mdat temp", e))?;
            fast.payload_bytes += packet.data.len() as u64;
            fast.samples.push(SampleMeta {
                size: packet.data.len() as u32,
                keyframe: packet.keyframe,
                pts_ticks,
                duration_ticks,
            });
            Ok(())
        } else {
            Err(RsreError::mux(
                ErrorCode::InvalidState,
                "MP4 muxer is not configured",
            ))
        }
    }

    fn flush_fragment(&mut self) -> Result<()> {
        if self
            .frag
            .as_ref()
            .map(|f| f.pending.is_empty())
            .unwrap_or(true)
        {
            return Ok(());
        }
        let ts = self.timescale();
        let video = self.video.clone().expect("video configured");
        let samples: Vec<FragSample> = {
            let frag = self.frag.as_mut().expect("fragment state");
            std::mem::take(&mut frag.pending)
        };
        let seq = self.frag.as_ref().expect("fragment state").seq;
        let first_pts = samples.first().map(|s| s.pts_ticks).unwrap_or(0);
        let mut payload = Vec::new();
        let mut trun_entries: Vec<(u32, u32, u32)> = Vec::with_capacity(samples.len());
        let mut last_end_ticks = first_pts;
        for (i, s) in samples.iter().enumerate() {
            let dur = if i + 1 < samples.len() {
                samples[i + 1]
                    .pts_ticks
                    .saturating_sub(s.pts_ticks)
                    .max(1)
                    .min(u32::MAX as u64) as u32
            } else {
                s.duration_ticks.max(1)
            };
            let flags = if s.keyframe {
                SAMPLE_FLAGS_KEY
            } else {
                SAMPLE_FLAGS_DELTA
            };
            trun_entries.push((dur, s.data.len() as u32, flags));
            payload.extend_from_slice(&s.data);
            last_end_ticks = s.pts_ticks.saturating_add(dur as u64);
        }
        let build_moof = |data_offset: i32| -> Vec<u8> {
            let mut mfhd_p = Vec::new();
            be32(&mut mfhd_p, seq);
            let mfhd = full_box(b"mfhd", 0, 0, &mfhd_p);

            let mut tfhd_p = Vec::new();
            be32(&mut tfhd_p, video.track_id);
            let tfhd = full_box(b"tfhd", 0, 0x020000, &tfhd_p); // default-base-is-moof

            let mut tfdt_p = Vec::new();
            be64(&mut tfdt_p, first_pts);
            let tfdt = full_box(b"tfdt", 1, 0, &tfdt_p);

            let mut trun_p = Vec::new();
            be32(&mut trun_p, samples.len() as u32);
            trun_p.extend_from_slice(&data_offset.to_be_bytes());
            for (dur, size, flags) in &trun_entries {
                be32(&mut trun_p, *dur);
                be32(&mut trun_p, *size);
                be32(&mut trun_p, *flags);
            }
            let trun = full_box(b"trun", 0, 0x000701, &trun_p);

            let mut traf_p = Vec::new();
            for b in [tfhd, tfdt, trun] {
                traf_p.extend_from_slice(&b);
            }
            let traf = box_bytes(b"traf", &traf_p);
            let mut moof_p = Vec::new();
            moof_p.extend_from_slice(&mfhd);
            moof_p.extend_from_slice(&traf);
            box_bytes(b"moof", &moof_p)
        };
        let placeholder = build_moof(0);
        let data_offset = i32::try_from(placeholder.len() + 8).map_err(|_| {
            RsreError::mux(
                ErrorCode::MuxIo,
                "fragment moof too large for 32-bit data_offset",
            )
        })?;
        let moof = build_moof(data_offset);
        let mdat = box_bytes(b"mdat", &payload);
        self.sink.write_all(&moof)?;
        self.sink.write_all(&mdat)?;
        self.sink.flush()?;
        self.summary.packets_written += samples.len() as u64;
        self.summary.fragments += 1;
        self.summary.bytes_written = self.sink.position();
        let start_ns = (first_pts as u128 * 1_000_000_000u128 / ts.max(1) as u128) as u64;
        let end_ns = (last_end_ticks as u128 * 1_000_000_000u128 / ts.max(1) as u128) as u64;
        if let Some(frag) = self.frag.as_mut() {
            frag.first_pts_ns.get_or_insert(start_ns);
            frag.end_ns = frag.end_ns.max(end_ns);
            frag.seq = frag.seq.saturating_add(1);
        }
        // Update duration from the media end time (start offset if PTS does not begin at zero).
        let frag = self.frag.as_ref().expect("fragment state");
        if let (Some(start), end) = (frag.first_pts_ns, frag.end_ns) {
            self.summary.duration = MediaDuration::from_nanos(end.saturating_sub(start));
        }
        Ok(())
    }

    fn finalize_faststart(&mut self) -> Result<()> {
        let Some(fast) = self.fast.as_mut() else {
            return Ok(());
        };
        fast.temp
            .flush()
            .map_err(|e| RsreError::from_mux_io("flush faststart temp", e))?;
        fast.temp
            .sync_data()
            .map_err(|e| RsreError::from_mux_io("sync faststart temp", e))?;
        let samples = fast.samples.clone();
        let payload_bytes = fast.payload_bytes;
        let temp_path = fast.temp_path.clone();
        let video = self.video.clone().expect("video configured");
        let total_ticks: u64 = (0..samples.len())
            .map(|i| sample_duration(&samples, i) as u64)
            .sum();
        let ts = self.timescale();
        let total_duration_ms = (total_ticks as u128 * 1000 / ts.max(1) as u128) as u64;

        let ftyp = build_ftyp();
        let title = self.config.as_ref().and_then(|c| c.title.clone());
        let mdat_total = payload_bytes
            .checked_add(8)
            .ok_or_else(|| RsreError::mux(ErrorCode::MuxIo, "mdat size overflow"))?;
        // ISO BMFF: a 32-bit mdat size of 1 selects a 64-bit largesize field.
        let mdat_header_len: u64 = if mdat_total > u32::MAX as u64 { 16 } else { 8 };
        let mut use_co64 = mdat_total > u32::MAX as u64;
        let build = |chunk_offset: u64, use_co64: bool| {
            let tables = SampleTables {
                samples: &samples,
                chunk_offset,
            };
            build_moov(
                &video,
                false,
                Some(&tables),
                total_duration_ms,
                title.as_deref(),
                use_co64,
            )
        };
        let mut moov = build(0, use_co64);
        let mut chunk_offset = ftyp.len() as u64 + moov.len() as u64 + mdat_header_len;
        if chunk_offset > u32::MAX as u64 && !use_co64 {
            use_co64 = true;
            moov = build(0, true);
            chunk_offset = ftyp.len() as u64 + moov.len() as u64 + mdat_header_len;
        }
        if !samples.is_empty() {
            moov = build(chunk_offset, use_co64);
        }
        let mut mdat_header = Vec::with_capacity(16);
        if mdat_header_len == 16 {
            be32(&mut mdat_header, 1); // largesize follows
            fourcc(&mut mdat_header, b"mdat");
            mdat_header.extend_from_slice(&mdat_total.to_be_bytes());
        } else {
            be32(&mut mdat_header, mdat_total as u32);
            fourcc(&mut mdat_header, b"mdat");
        }
        self.sink.write_all(&ftyp)?;
        self.sink.write_all(&moov)?;
        self.sink.write_all(&mdat_header)?;
        copy_file_to_sink(&temp_path, &mut *self.sink)?;
        self.sink.flush()?;
        self.summary.packets_written = samples.len() as u64;
        self.summary.fragments = 0;
        self.summary.duration = MediaDuration::from_millis(total_duration_ms);
        self.summary.bytes_written = self.sink.position();
        let _ = std::fs::remove_file(&temp_path);
        Ok(())
    }
}

#[cfg(test)]
fn find_fourcc(haystack: &[u8], needle: &[u8; 4]) -> Option<usize> {
    haystack.windows(4).position(|w| w == needle)
}

impl Muxer for Mp4Muxer {
    fn configure(&mut self, config: &MuxerConfig) -> Result<()> {
        config.validate()?;
        if config.container != crate::config::ContainerFormat::Mp4 {
            return Err(RsreError::mux(
                ErrorCode::MuxUnsupported,
                "Mp4Muxer requires container Mp4",
            ));
        }
        if !config.audio_tracks.is_empty() {
            return Err(RsreError::mux(
                ErrorCode::MuxUnsupported,
                "MP4 audio muxing requires AAC, which is not implemented; use MKV",
            ));
        }
        let video = config
            .video
            .clone()
            .ok_or_else(|| RsreError::config("Mp4Muxer requires a video track"))?;
        if video.codec != VideoCodec::H264 {
            return Err(RsreError::mux(
                ErrorCode::MuxUnsupported,
                "MP4 supports only self-developed H.264 in this build",
            ));
        }
        // Reset state.
        self.video = Some(video.clone());
        self.interleaver = Some(Interleaver::new(
            [video.track_id],
            config.max_interleave_delay,
        ));
        self.finished = false;
        self.summary = MuxSummary::default();
        match config.mp4_mode {
            Mp4Mode::Fragmented => {
                let ftyp = build_ftyp();
                let moov = build_moov(&video, true, None, 0, config.title.as_deref(), false);
                self.sink.write_all(&ftyp)?;
                self.sink.write_all(&moov)?;
                self.sink.flush()?;
                self.frag = Some(FragState {
                    seq: 1,
                    pending: Vec::new(),
                    first_pts_ns: None,
                    end_ns: 0,
                });
                self.fast = None;
                self.summary.bytes_written = self.sink.position();
            }
            Mp4Mode::Faststart => {
                let mut path = config.path.clone();
                let ext = path
                    .extension()
                    .and_then(|e| e.to_str())
                    .unwrap_or("mp4")
                    .to_owned();
                path.set_extension(format!("{ext}.rsre-mdat.tmp"));
                let temp = OpenOptions::new()
                    .write(true)
                    .create(true)
                    .truncate(true)
                    .open(&path)
                    .map_err(|e| RsreError::from_mux_io("create faststart temp", e))?;
                self.fast = Some(FastState {
                    temp_path: path,
                    temp,
                    samples: Vec::new(),
                    payload_bytes: 0,
                });
                self.frag = None;
                self.summary.bytes_written = 0;
            }
        }
        self.config = Some(config.clone());
        Ok(())
    }

    fn write_packet(&mut self, packet: &MuxPacket) -> Result<()> {
        if self.finished {
            return Err(RsreError::mux(
                ErrorCode::MuxFinalized,
                "MP4 muxer already finished",
            ));
        }
        if self.config.is_none() {
            return Err(RsreError::mux(
                ErrorCode::InvalidState,
                "MP4 muxer not configured",
            ));
        }
        let mut ready = match self.interleaver.as_mut() {
            Some(il) => il.push(packet.clone()),
            None => vec![packet.clone()],
        };
        // Process and release borrow of interleaver before calling &mut self methods.
        for p in ready.drain(..) {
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
        if first_err.is_none() {
            if let Err(e) = if self.frag.is_some() {
                self.flush_fragment().and_then(|_| {
                    self.sink.flush()?;
                    self.summary.bytes_written = self.sink.position();
                    Ok(())
                })
            } else {
                self.finalize_faststart()
            } {
                first_err = Some(e);
            }
        }
        if let Some(e) = first_err {
            // Best effort cleanup of the faststart temp file on failure.
            if let Some(fast) = self.fast.as_ref() {
                let _ = std::fs::remove_file(&fast.temp_path);
            }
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

/// Build a minimal MP4 for tests without requiring an encoder.
pub fn build_test_ftyp() -> Vec<u8> {
    build_ftyp()
}

/// Timestamp helper retained for tests.
pub fn media_time_ticks(pts: MediaTime, fps: u32) -> u64 {
    pts.to_ticks(fps.saturating_mul(1000)).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ftyp_has_expected_magic() {
        let ftyp = build_ftyp();
        assert_eq!(&ftyp[4..8], b"ftyp");
        assert_eq!(&ftyp[8..12], b"isom");
    }

    #[test]
    fn moov_contains_avcc_and_tables() {
        let video = VideoTrackConfig {
            track_id: 1,
            width: 640,
            height: 360,
            fps: 30,
            codec: VideoCodec::H264,
            profile: crate::config::VideoProfile::Baseline,
            extradata: vec![1, 0x42, 0xC0, 0x1F, 0xFF, 0xE1, 0, 0, 0x67],
        };
        let moov = build_moov(&video, true, None, 0, Some("demo"), false);
        assert_eq!(&moov[4..8], b"moov");
        assert!(find_fourcc(&moov, b"avcC").is_some());
        assert!(find_fourcc(&moov, b"mvex").is_some());
        assert!(find_fourcc(&moov, b"avc1").is_some());
    }

    #[test]
    fn faststart_moov_uses_co64_when_offset_exceeds_32_bits() {
        let video = VideoTrackConfig {
            track_id: 1,
            width: 1920,
            height: 1080,
            fps: 60,
            codec: VideoCodec::H264,
            profile: crate::config::VideoProfile::Baseline,
            extradata: vec![1, 0x42, 0xC0, 0x1F, 0xFF, 0xE1, 0, 0, 0x67],
        };
        let samples = [SampleMeta {
            size: 1024,
            keyframe: true,
            pts_ticks: 0,
            duration_ticks: 1001,
        }];
        let offset = 0x1_0000_0100u64;
        let tables = SampleTables {
            samples: &samples,
            chunk_offset: offset,
        };
        let moov = build_moov(&video, false, Some(&tables), 1000, None, true);
        let pos = find_fourcc(&moov, b"co64").expect("co64 box");
        assert!(find_fourcc(&moov, b"stco").is_none());
        let field = pos + 12;
        assert_eq!(&moov[field..field + 8], &offset.to_be_bytes());

        let moov32 = build_moov(&video, false, Some(&tables), 1000, None, false);
        let pos32 = find_fourcc(&moov32, b"stco").expect("stco box");
        assert!(find_fourcc(&moov32, b"co64").is_none());
        let field32 = pos32 + 12;
        assert_eq!(
            &moov32[field32..field32 + 4],
            &(offset as u32).to_be_bytes()
        );
    }
}
