//! Structured logging, events, metrics and resource accounting.

use std::collections::VecDeque;
use std::fs::{File, OpenOptions};
use std::io::{BufWriter, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use crate::config::{json_string, LogLevel};
use crate::engine::EngineState;
use crate::error::ErrorCode;

const LOG_CAPACITY: usize = 2_000;

struct LogState {
    level: LogLevel,
    sensitive: bool,
    entries: VecDeque<String>,
    file: Option<BufWriter<File>>,
}

static LOGGER: OnceLock<Mutex<LogState>> = OnceLock::new();

fn logger() -> &'static Mutex<LogState> {
    LOGGER.get_or_init(|| {
        Mutex::new(LogState {
            level: LogLevel::Info,
            sensitive: false,
            entries: VecDeque::with_capacity(LOG_CAPACITY),
            file: None,
        })
    })
}

/// Configure process-wide structured logging. Safe to call repeatedly; the most recent call wins.
pub fn configure_logging(
    level: LogLevel,
    file: Option<&Path>,
    sensitive: bool,
) -> crate::error::Result<()> {
    let writer = match file {
        Some(path) => {
            if let Some(parent) = path.parent() {
                if !parent.as_os_str().is_empty() {
                    std::fs::create_dir_all(parent)?;
                }
            }
            let f = OpenOptions::new().create(true).append(true).open(path)?;
            Some(BufWriter::new(f))
        }
        None => None,
    };
    let mut state = logger().lock().unwrap_or_else(|e| e.into_inner());
    state.level = level;
    state.sensitive = sensitive;
    state.file = writer;
    Ok(())
}

pub fn logs_allow_sensitive() -> bool {
    logger().lock().unwrap_or_else(|e| e.into_inner()).sensitive
}

pub fn log(level: LogLevel, target: &str, message: &str) {
    let now_ns = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    let level_name = match level {
        LogLevel::Error => "ERROR",
        LogLevel::Warn => "WARN",
        LogLevel::Info => "INFO",
        LogLevel::Debug => "DEBUG",
        LogLevel::Trace => "TRACE",
    };
    let line = format!(
        "{{\"ts_ns\":{now_ns},\"level\":\"{level_name}\",\"target\":{},\"message\":{}}}",
        json_string(target),
        json_string(message)
    );
    let mut state = logger().lock().unwrap_or_else(|e| e.into_inner());
    if level > state.level {
        return;
    }
    if let Some(file) = state.file.as_mut() {
        let _ = writeln!(file, "{line}");
        let _ = file.flush();
    }
    if state.entries.len() >= LOG_CAPACITY {
        state.entries.pop_front();
    }
    state.entries.push_back(line);
}

pub fn error(target: &str, message: &str) {
    log(LogLevel::Error, target, message);
}

pub fn warn(target: &str, message: &str) {
    log(LogLevel::Warn, target, message);
}

pub fn info(target: &str, message: &str) {
    log(LogLevel::Info, target, message);
}

pub fn debug(target: &str, message: &str) {
    log(LogLevel::Debug, target, message);
}

/// Copy of the recent JSON log entries, oldest first.
pub fn recent_logs() -> Vec<String> {
    let state = logger().lock().unwrap_or_else(|e| e.into_inner());
    state.entries.iter().cloned().collect()
}

/// State transitions, degradation notices, and other notifications delivered to subscribers.
#[derive(Debug, Clone)]
pub enum Event {
    StateChanged {
        from: EngineState,
        to: EngineState,
    },
    Degraded {
        stage: String,
        from: String,
        to: String,
        reason: String,
    },
    Error {
        code: ErrorCode,
        message: String,
        recoverable: bool,
    },
    FrameDrop {
        reason: String,
        count: u64,
    },
    SegmentRotated {
        index: u32,
    },
    DeviceChanged {
        kind: String,
        action: String,
    },
    Overload {
        queue_depth: usize,
        dropped_total: u64,
    },
}

impl Event {
    pub fn to_json(&self) -> String {
        match self {
            Self::StateChanged { from, to } => format!(
                "{{\"type\":\"state_changed\",\"from\":\"{}\",\"to\":\"{}\"}}",
                from.as_str(),
                to.as_str()
            ),
            Self::Degraded { stage, from, to, reason } => format!(
                "{{\"type\":\"degraded\",\"stage\":{},\"from\":{},\"to\":{},\"reason\":{}}}",
                json_string(stage),
                json_string(from),
                json_string(to),
                json_string(reason)
            ),
            Self::Error { code, message, recoverable } => format!(
                "{{\"type\":\"error\",\"code\":{},\"name\":\"{}\",\"message\":{},\"recoverable\":{}}}",
                code.number(),
                code.name(),
                json_string(message),
                recoverable
            ),
            Self::FrameDrop { reason, count } => format!(
                "{{\"type\":\"frame_drop\",\"reason\":{},\"count\":{}}}",
                json_string(reason),
                count
            ),
            Self::SegmentRotated { index } => {
                format!("{{\"type\":\"segment_rotated\",\"index\":{index}}}")
            }
            Self::DeviceChanged { kind, action } => format!(
                "{{\"type\":\"device_changed\",\"kind\":{},\"action\":{}}}",
                json_string(kind),
                json_string(action)
            ),
            Self::Overload { queue_depth, dropped_total } => format!(
                "{{\"type\":\"overload\",\"queue_depth\":{queue_depth},\"dropped_total\":{dropped_total}}}"
            ),
        }
    }
}

type Callback = Arc<dyn Fn(&Event) + Send + Sync>;

/// Thread-safe fan-out event bus. A panicking subscriber never propagates into engine threads.
#[derive(Clone, Default)]
pub struct EventBus {
    subscribers: Arc<Mutex<Vec<(usize, Callback)>>>,
    next_id: Arc<AtomicU64>,
}

impl EventBus {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn subscribe<F>(&self, callback: F) -> usize
    where
        F: Fn(&Event) + Send + Sync + 'static,
    {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed) as usize + 1;
        let mut subs = self.subscribers.lock().unwrap_or_else(|e| e.into_inner());
        subs.push((id, Arc::new(callback)));
        id
    }

    pub fn unsubscribe(&self, id: usize) -> bool {
        let mut subs = self.subscribers.lock().unwrap_or_else(|e| e.into_inner());
        let before = subs.len();
        subs.retain(|(sid, _)| *sid != id);
        subs.len() != before
    }

    pub fn emit(&self, event: &Event) {
        // Clone the callback list so user code cannot deadlock the bus by subscribing/removing.
        let callbacks: Vec<Callback> = {
            let subs = self.subscribers.lock().unwrap_or_else(|e| e.into_inner());
            subs.iter().map(|(_, cb)| Arc::clone(cb)).collect()
        };
        for cb in callbacks {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| cb(event)));
            if result.is_err() {
                error("events", "subscriber callback panicked; isolated");
            }
        }
    }

    pub fn subscriber_count(&self) -> usize {
        self.subscribers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .len()
    }
}

/// Resource categories tracked across all engine instances.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResourceKind {
    Instance,
    Thread,
    Buffer,
    FileHandle,
    GpuResource,
}

#[derive(Default)]
pub struct ResourceTracker {
    instances: AtomicU64,
    threads: AtomicU64,
    buffers: AtomicU64,
    file_handles: AtomicU64,
    gpu_resources: AtomicU64,
}

impl ResourceTracker {
    pub fn acquire(&'static self, kind: ResourceKind) -> ResourceGuard {
        self.counter(kind).fetch_add(1, Ordering::Relaxed);
        ResourceGuard {
            tracker: self,
            kind,
        }
    }

    fn counter(&self, kind: ResourceKind) -> &AtomicU64 {
        match kind {
            ResourceKind::Instance => &self.instances,
            ResourceKind::Thread => &self.threads,
            ResourceKind::Buffer => &self.buffers,
            ResourceKind::FileHandle => &self.file_handles,
            ResourceKind::GpuResource => &self.gpu_resources,
        }
    }

    pub fn counts(&self) -> (u64, u64, u64, u64, u64) {
        (
            self.instances.load(Ordering::Relaxed),
            self.threads.load(Ordering::Relaxed),
            self.buffers.load(Ordering::Relaxed),
            self.file_handles.load(Ordering::Relaxed),
            self.gpu_resources.load(Ordering::Relaxed),
        )
    }
}

/// RAII guard that releases a tracked resource even on error unwind.
pub struct ResourceGuard {
    tracker: &'static ResourceTracker,
    kind: ResourceKind,
}

impl Drop for ResourceGuard {
    fn drop(&mut self) {
        self.tracker
            .counter(self.kind)
            .fetch_sub(1, Ordering::Relaxed);
    }
}

pub static RESOURCES: ResourceTracker = ResourceTracker {
    instances: AtomicU64::new(0),
    threads: AtomicU64::new(0),
    buffers: AtomicU64::new(0),
    file_handles: AtomicU64::new(0),
    gpu_resources: AtomicU64::new(0),
};

pub fn acquire_resource(kind: ResourceKind) -> ResourceGuard {
    RESOURCES.acquire(kind)
}

#[derive(Debug, Default)]
struct LatencyWindow {
    last: VecDeque<u64>,
    drift: VecDeque<u64>,
}

/// Lock-free counters plus small bounded windows for percentiles and current queue depth.
#[derive(Debug)]
pub struct Metrics {
    frames_captured: AtomicU64,
    frames_normalized: AtomicU64,
    frames_submitted: AtomicU64,
    frames_encoded: AtomicU64,
    frames_dropped: AtomicU64,
    frames_coalesced: AtomicU64,
    frames_expired: AtomicU64,
    overloads: AtomicU64,
    keyframes: AtomicU64,
    packets_encoded: AtomicU64,
    encoded_bytes: AtomicU64,
    packets_muxed: AtomicU64,
    bytes_written: AtomicU64,
    segments: AtomicU64,
    audio_chunks: AtomicU64,
    audio_samples: AtomicU64,
    audio_dropped: AtomicU64,
    queue_depth: AtomicU64,
    queue_capacity: AtomicU64,
    encode_latency_sum_ns: AtomicU64,
    encode_latency_max_ns: AtomicU64,
    encode_latency_samples: AtomicU64,
    first_frame_latency_ns: AtomicU64,
    av_drift_ns: AtomicU64,
    av_drift_peak_ns: AtomicU64,
    drift_state: Mutex<DriftState>,
    started: Mutex<Option<Instant>>,
    window: Mutex<LatencyWindow>,
}

#[derive(Debug)]
struct DriftState {
    video: Option<(u64, Instant)>,
    audio: Option<(u64, Instant)>,
}

/// Estimate where a stream's timeline is now from its latest emitted PTS and the wall time
/// since that packet was emitted. Streams have different packet cadences (audio 20ms, video
/// 16-50ms), so comparing raw last PTS values would count normal cadence phase as drift.
/// Clamp extrapolation for pauses/stalls where neither stream is advancing.
fn estimate_stream_pts(pts_ns: u64, elapsed_ns: u64) -> u64 {
    if elapsed_ns <= 200_000_000 {
        pts_ns.saturating_add(elapsed_ns)
    } else {
        pts_ns
    }
}

impl Default for Metrics {
    fn default() -> Self {
        Self::new()
    }
}

impl Metrics {
    pub fn new() -> Self {
        Self {
            frames_captured: AtomicU64::new(0),
            frames_normalized: AtomicU64::new(0),
            frames_submitted: AtomicU64::new(0),
            frames_encoded: AtomicU64::new(0),
            frames_dropped: AtomicU64::new(0),
            frames_coalesced: AtomicU64::new(0),
            frames_expired: AtomicU64::new(0),
            overloads: AtomicU64::new(0),
            keyframes: AtomicU64::new(0),
            packets_encoded: AtomicU64::new(0),
            encoded_bytes: AtomicU64::new(0),
            packets_muxed: AtomicU64::new(0),
            bytes_written: AtomicU64::new(0),
            segments: AtomicU64::new(0),
            audio_chunks: AtomicU64::new(0),
            audio_samples: AtomicU64::new(0),
            audio_dropped: AtomicU64::new(0),
            queue_depth: AtomicU64::new(0),
            queue_capacity: AtomicU64::new(0),
            encode_latency_sum_ns: AtomicU64::new(0),
            encode_latency_max_ns: AtomicU64::new(0),
            encode_latency_samples: AtomicU64::new(0),
            first_frame_latency_ns: AtomicU64::new(0),
            av_drift_ns: AtomicU64::new(0),
            av_drift_peak_ns: AtomicU64::new(0),
            drift_state: Mutex::new(DriftState {
                video: None,
                audio: None,
            }),
            started: Mutex::new(None),
            window: Mutex::new(LatencyWindow {
                last: VecDeque::with_capacity(256),
                drift: VecDeque::with_capacity(512),
            }),
        }
    }

    pub fn mark_started(&self) {
        let mut started = self.started.lock().unwrap_or_else(|e| e.into_inner());
        *started = Some(Instant::now());
    }

    pub fn set_queue_capacity(&self, capacity: usize) {
        self.queue_capacity
            .store(capacity as u64, Ordering::Relaxed);
    }

    pub fn set_queue_depth(&self, depth: usize) {
        self.queue_depth.store(depth as u64, Ordering::Relaxed);
    }

    pub fn frame_captured(&self) {
        self.frames_captured.fetch_add(1, Ordering::Relaxed);
    }

    pub fn frame_normalized(&self) {
        self.frames_normalized.fetch_add(1, Ordering::Relaxed);
    }

    pub fn frame_submitted(&self) {
        self.frames_submitted.fetch_add(1, Ordering::Relaxed);
    }

    pub fn frame_encoded(&self) {
        self.frames_encoded.fetch_add(1, Ordering::Relaxed);
    }

    pub fn frame_dropped(&self, count: u64) {
        self.frames_dropped.fetch_add(count, Ordering::Relaxed);
    }

    pub fn frame_coalesced(&self) {
        self.frames_coalesced.fetch_add(1, Ordering::Relaxed);
    }

    pub fn frame_expired(&self) {
        self.frames_expired.fetch_add(1, Ordering::Relaxed);
    }

    pub fn overload(&self) {
        self.overloads.fetch_add(1, Ordering::Relaxed);
    }

    pub fn packet_encoded(&self, keyframe: bool, bytes: usize) {
        self.packets_encoded.fetch_add(1, Ordering::Relaxed);
        self.encoded_bytes
            .fetch_add(bytes as u64, Ordering::Relaxed);
        if keyframe {
            self.keyframes.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub fn packet_muxed(&self, _bytes: usize) {
        self.packets_muxed.fetch_add(1, Ordering::Relaxed);
    }

    /// Record the actual number of bytes persisted to the output container so far.
    pub fn set_bytes_written(&self, bytes: u64) {
        self.bytes_written.store(bytes, Ordering::Relaxed);
    }

    pub fn segment_started(&self) {
        self.segments.fetch_add(1, Ordering::Relaxed);
    }

    pub fn audio_chunk(&self, frames: u64, dropped: u64) {
        self.audio_chunks.fetch_add(1, Ordering::Relaxed);
        self.audio_samples.fetch_add(frames, Ordering::Relaxed);
        if dropped > 0 {
            self.audio_dropped.fetch_add(dropped, Ordering::Relaxed);
        }
    }

    pub fn record_encode_latency(&self, latency_ns: u64) {
        self.encode_latency_sum_ns
            .fetch_add(latency_ns, Ordering::Relaxed);
        self.encode_latency_samples.fetch_add(1, Ordering::Relaxed);
        self.encode_latency_max_ns
            .fetch_max(latency_ns, Ordering::Relaxed);
        let mut window = self.window.lock().unwrap_or_else(|e| e.into_inner());
        if window.last.len() >= 256 {
            window.last.pop_front();
        }
        window.last.push_back(latency_ns);
    }

    pub fn set_first_frame_latency(&self, latency_ns: u64) {
        let _ = self.first_frame_latency_ns.compare_exchange(
            0,
            latency_ns.max(1),
            Ordering::Relaxed,
            Ordering::Relaxed,
        );
    }

    /// Record a packet PTS (nanoseconds) and compute A/V drift at the same wall instant.
    pub fn record_av_pts(&self, is_video: bool, pts_ns: u64) {
        let now = Instant::now();
        let drift = {
            let mut st = self.drift_state.lock().unwrap_or_else(|e| e.into_inner());
            let (this, other) = if is_video {
                let other = st.audio;
                (&mut st.video, other)
            } else {
                let other = st.video;
                (&mut st.audio, other)
            };
            let value = other.map(|(other_pts, other_at)| {
                let elapsed = now
                    .saturating_duration_since(other_at)
                    .as_nanos()
                    .min(u64::MAX as u128) as u64;
                pts_ns.abs_diff(estimate_stream_pts(other_pts, elapsed))
            });
            *this = Some((pts_ns, now));
            value
        };
        if let Some(drift) = drift {
            self.av_drift_ns.store(drift, Ordering::Relaxed);
            self.av_drift_peak_ns.fetch_max(drift, Ordering::Relaxed);
            let mut window = self.window.lock().unwrap_or_else(|e| e.into_inner());
            if window.drift.len() >= 512 {
                window.drift.pop_front();
            }
            window.drift.push_back(drift);
        }
    }

    pub fn snapshot(&self) -> MetricsSnapshot {
        let (lat_p95, drift_p95) = {
            let window = self.window.lock().unwrap_or_else(|e| e.into_inner());
            (percentile95(&window.last), percentile95(&window.drift))
        };
        let (instances, threads, buffers, file_handles, gpu_resources) = RESOURCES.counts();
        let elapsed = self
            .started
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .map(|s| s.elapsed().as_secs_f64())
            .unwrap_or(0.0);
        let captured = self.frames_captured.load(Ordering::Relaxed);
        let dropped = self.frames_dropped.load(Ordering::Relaxed);
        MetricsSnapshot {
            frames_captured: captured,
            frames_normalized: self.frames_normalized.load(Ordering::Relaxed),
            frames_submitted: self.frames_submitted.load(Ordering::Relaxed),
            frames_encoded: self.frames_encoded.load(Ordering::Relaxed),
            frames_dropped: dropped,
            frames_coalesced: self.frames_coalesced.load(Ordering::Relaxed),
            frames_expired: self.frames_expired.load(Ordering::Relaxed),
            overloads: self.overloads.load(Ordering::Relaxed),
            keyframes: self.keyframes.load(Ordering::Relaxed),
            packets_encoded: self.packets_encoded.load(Ordering::Relaxed),
            encoded_bytes: self.encoded_bytes.load(Ordering::Relaxed),
            packets_muxed: self.packets_muxed.load(Ordering::Relaxed),
            bytes_written: self.bytes_written.load(Ordering::Relaxed),
            segments: self.segments.load(Ordering::Relaxed),
            audio_chunks: self.audio_chunks.load(Ordering::Relaxed),
            audio_samples: self.audio_samples.load(Ordering::Relaxed),
            audio_dropped: self.audio_dropped.load(Ordering::Relaxed),
            queue_depth: self.queue_depth.load(Ordering::Relaxed),
            queue_capacity: self.queue_capacity.load(Ordering::Relaxed),
            encode_latency_avg_ns: {
                let n = self.encode_latency_samples.load(Ordering::Relaxed);
                if n == 0 {
                    0
                } else {
                    self.encode_latency_sum_ns.load(Ordering::Relaxed) / n
                }
            },
            encode_latency_p95_ns: lat_p95,
            encode_latency_max_ns: self.encode_latency_max_ns.load(Ordering::Relaxed),
            first_frame_latency_ns: self.first_frame_latency_ns.load(Ordering::Relaxed),
            audio_video_drift_ns: self.av_drift_ns.load(Ordering::Relaxed),
            audio_video_drift_p95_ns: drift_p95,
            audio_video_drift_peak_ns: self.av_drift_peak_ns.load(Ordering::Relaxed),
            fps: if elapsed > 0.0 {
                captured as f64 / elapsed
            } else {
                0.0
            },
            drop_rate: if captured > 0 {
                dropped as f64 / captured as f64
            } else {
                0.0
            },
            elapsed_secs: elapsed,
            rss_bytes: read_rss_bytes().unwrap_or(0),
            gpu_usage_percent: None,
            active_instances: instances,
            active_threads: threads,
            active_buffers: buffers,
            file_handles,
            gpu_resources,
        }
    }
}

fn percentile95(values: &VecDeque<u64>) -> u64 {
    if values.is_empty() {
        return 0;
    }
    let mut sorted: Vec<u64> = values.iter().copied().collect();
    sorted.sort_unstable();
    let idx = ((sorted.len() as f64 * 0.95).ceil() as usize).saturating_sub(1);
    sorted[idx.min(sorted.len() - 1)]
}

/// Point-in-time metrics snapshot. Serialises to JSON without external crates.
#[derive(Debug, Clone)]
pub struct MetricsSnapshot {
    pub frames_captured: u64,
    pub frames_normalized: u64,
    pub frames_submitted: u64,
    pub frames_encoded: u64,
    pub frames_dropped: u64,
    pub frames_coalesced: u64,
    pub frames_expired: u64,
    pub overloads: u64,
    pub keyframes: u64,
    pub packets_encoded: u64,
    pub encoded_bytes: u64,
    pub packets_muxed: u64,
    pub bytes_written: u64,
    pub segments: u64,
    pub audio_chunks: u64,
    pub audio_samples: u64,
    pub audio_dropped: u64,
    pub queue_depth: u64,
    pub queue_capacity: u64,
    pub encode_latency_avg_ns: u64,
    pub encode_latency_p95_ns: u64,
    pub encode_latency_max_ns: u64,
    pub first_frame_latency_ns: u64,
    pub audio_video_drift_ns: u64,
    pub audio_video_drift_p95_ns: u64,
    pub audio_video_drift_peak_ns: u64,
    pub fps: f64,
    pub drop_rate: f64,
    pub elapsed_secs: f64,
    pub rss_bytes: u64,
    pub gpu_usage_percent: Option<f32>,
    pub active_instances: u64,
    pub active_threads: u64,
    pub active_buffers: u64,
    pub file_handles: u64,
    pub gpu_resources: u64,
}

impl MetricsSnapshot {
    pub fn to_json(&self) -> String {
        let gpu = self
            .gpu_usage_percent
            .map(|v| format!("{v:.2}"))
            .unwrap_or_else(|| "null".to_owned());
        format!(
            concat!(
                "{{",
                "\"frames_captured\":{},\"frames_normalized\":{},\"frames_submitted\":{},",
                "\"frames_encoded\":{},\"frames_dropped\":{},\"frames_coalesced\":{},",
                "\"frames_expired\":{},\"overloads\":{},\"keyframes\":{},",
                "\"packets_encoded\":{},\"encoded_bytes\":{},\"packets_muxed\":{},",
                "\"bytes_written\":{},\"segments\":{},\"audio_chunks\":{},\"audio_samples\":{},",
                "\"audio_dropped\":{},\"queue_depth\":{},\"queue_capacity\":{},",
                "\"encode_latency_avg_ns\":{},\"encode_latency_p95_ns\":{},",
                "\"encode_latency_max_ns\":{},\"first_frame_latency_ns\":{},",
                "\"audio_video_drift_ns\":{},\"audio_video_drift_p95_ns\":{},",
                "\"audio_video_drift_peak_ns\":{},\"fps\":{:.3},\"drop_rate\":{:.6},",
                "\"elapsed_secs\":{:.3},\"rss_bytes\":{},\"gpu_usage_percent\":{},",
                "\"active_instances\":{},\"active_threads\":{},\"active_buffers\":{},",
                "\"file_handles\":{},\"gpu_resources\":{}",
                "}}"
            ),
            self.frames_captured,
            self.frames_normalized,
            self.frames_submitted,
            self.frames_encoded,
            self.frames_dropped,
            self.frames_coalesced,
            self.frames_expired,
            self.overloads,
            self.keyframes,
            self.packets_encoded,
            self.encoded_bytes,
            self.packets_muxed,
            self.bytes_written,
            self.segments,
            self.audio_chunks,
            self.audio_samples,
            self.audio_dropped,
            self.queue_depth,
            self.queue_capacity,
            self.encode_latency_avg_ns,
            self.encode_latency_p95_ns,
            self.encode_latency_max_ns,
            self.first_frame_latency_ns,
            self.audio_video_drift_ns,
            self.audio_video_drift_p95_ns,
            self.audio_video_drift_peak_ns,
            self.fps,
            self.drop_rate,
            self.elapsed_secs,
            self.rss_bytes,
            gpu,
            self.active_instances,
            self.active_threads,
            self.active_buffers,
            self.file_handles,
            self.gpu_resources
        )
    }
}

/// Resident set size on Linux from `/proc/self/statm`; `None` elsewhere.
pub fn read_rss_bytes() -> Option<u64> {
    #[cfg(target_os = "linux")]
    {
        let text = std::fs::read_to_string("/proc/self/statm").ok()?;
        let pages: u64 = text.split_whitespace().nth(1)?.parse().ok()?;
        Some(pages.saturating_mul(4096))
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn metrics_percentiles_and_drop_rate() {
        let m = Metrics::new();
        for i in 0..10 {
            m.record_encode_latency((i + 1) * 100);
            m.frame_captured();
        }
        m.frame_dropped(1);
        m.record_av_pts(true, 1_000_000_000);
        m.record_av_pts(false, 1_020_000_000);
        let s = m.snapshot();
        assert_eq!(s.encode_latency_max_ns, 1000);
        assert_eq!(s.encode_latency_p95_ns, 1000);
        assert!((s.drop_rate - 0.1).abs() < 1e-9);
        assert!((19_900_000..=20_000_000).contains(&s.audio_video_drift_ns));
        assert!(s.to_json().contains("\"encode_latency_p95_ns\":1000"));
    }

    #[test]
    fn event_bus_isolates_panicking_subscriber() {
        let bus = EventBus::new();
        let id = bus.subscribe(|_| panic!("boom"));
        let hit = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let hit2 = Arc::clone(&hit);
        bus.subscribe(move |_| {
            hit2.fetch_add(1, Ordering::Relaxed);
        });
        bus.emit(&Event::SegmentRotated { index: 2 });
        assert_eq!(hit.load(Ordering::Relaxed), 1);
        assert!(bus.unsubscribe(id));
        assert_eq!(bus.subscriber_count(), 1);
    }

    #[test]
    fn stream_pts_estimation_extrapolates_only_short_gaps() {
        assert_eq!(estimate_stream_pts(1_000, 20_000_000), 20_001_000);
        assert_eq!(estimate_stream_pts(1_000, 200_000_000), 200_001_000);
        assert_eq!(estimate_stream_pts(1_000, 200_000_001), 1_000);
    }

    #[test]
    fn resources_are_released_on_drop() {
        let before = RESOURCES.counts().2;
        {
            let _g1 = acquire_resource(ResourceKind::Buffer);
            let _g2 = acquire_resource(ResourceKind::Buffer);
            assert_eq!(RESOURCES.counts().2, before + 2);
        }
        assert_eq!(RESOURCES.counts().2, before);
    }
}
