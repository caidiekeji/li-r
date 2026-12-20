//! Multi-threaded recording engine: lifecycle state machine, capture/encode/audio/mux threads,
//! bounded channels, pause/resume timeline, ordered shutdown and error finalization.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::mpsc::{sync_channel, RecvTimeoutError, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::audio::pcm::{mix_pcm, Resampler};
use crate::audio::{
    conform_chunk, create_audio_source, encode_pcm_packet, AudioCapture, AudioCaptureConfig,
    AudioChunk, EchoCanceller,
};
use crate::capture::{create_capture, CaptureBackend};
use crate::config::{AudioMode, ContainerFormat, EngineConfig};
use crate::encode::{create_video_encoder, VideoEncoder, VideoEncoderConfig};
use crate::error::{ErrorCode, ErrorKind, Result, RsreError};
use crate::frame::{FrameFormat, NormalizedFrame};
use crate::mux::{
    create_file_muxer, AudioTrackConfig, MuxPacket, MuxSummary, Muxer, MuxerConfig,
    VideoTrackConfig,
};
use crate::normalizer::{FrameNormalizer, NormalizeConfig};
use crate::router::{FrameRouter, PopOutcome, PushOutcome, RouterConfig};
use crate::telemetry::{
    acquire_resource, configure_logging, debug, error as log_error, info, recent_logs, warn, Event,
    EventBus, Metrics, MetricsSnapshot, ResourceGuard, ResourceKind,
};
use crate::time::{MediaClock, MediaDuration, MediaTime, SystemClock};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EngineState {
    Idle,
    Recording,
    Paused,
    Stopping,
    Error,
}

impl EngineState {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Recording => "recording",
            Self::Paused => "paused",
            Self::Stopping => "stopping",
            Self::Error => "error",
        }
    }

    fn to_u8(self) -> u8 {
        match self {
            Self::Idle => 0,
            Self::Recording => 1,
            Self::Paused => 2,
            Self::Stopping => 3,
            Self::Error => 4,
        }
    }

    fn from_u8(v: u8) -> Self {
        match v {
            0 => Self::Idle,
            1 => Self::Recording,
            2 => Self::Paused,
            3 => Self::Stopping,
            _ => Self::Error,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ErrorSnapshot {
    pub kind: ErrorKind,
    pub code: ErrorCode,
    pub message: String,
    pub recoverable: bool,
}

impl ErrorSnapshot {
    fn from_error(err: &RsreError, recoverable: bool) -> Self {
        Self {
            kind: err.kind(),
            code: err.code(),
            message: err.message().to_owned(),
            recoverable,
        }
    }

    fn to_error(&self) -> RsreError {
        RsreError::new(self.kind, self.code, self.message.clone())
    }
}

#[derive(Debug, Clone, Default)]
pub struct RecordingSummary {
    pub frames_encoded: u64,
    pub duration: MediaDuration,
    pub frames_dropped: u64,
    pub bytes_written: u64,
    pub segments: u64,
    pub segment_paths: Vec<PathBuf>,
    pub metrics: Option<MetricsSnapshot>,
}

struct Shared {
    state: Arc<AtomicU8>,
    events: EventBus,
    stop: AtomicBool,
    fatal: Mutex<Option<ErrorSnapshot>>,
    force_keyframe: AtomicBool,
    start_instant: Instant,
}

impl Shared {
    fn state(&self) -> EngineState {
        EngineState::from_u8(self.state.load(Ordering::Acquire))
    }

    fn has_fatal(&self) -> bool {
        self.fatal
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some()
    }

    /// Record the first fatal error, notify subscribers and move the state machine to `Error`.
    fn fail(&self, err: &RsreError) {
        let stored = {
            let mut slot = self.fatal.lock().unwrap_or_else(|e| e.into_inner());
            if slot.is_none() {
                *slot = Some(ErrorSnapshot::from_error(err, false));
                true
            } else {
                false
            }
        };
        if stored {
            self.events.emit(&Event::Error {
                code: err.code(),
                message: err.message().to_owned(),
                recoverable: false,
            });
            log_error(
                "engine",
                &format!("fatal error E{}: {}", err.code().number(), err.message()),
            );
        }
        self.stop.store(true, Ordering::Release);
        loop {
            let cur = self.state();
            if matches!(cur, EngineState::Recording | EngineState::Paused) {
                if self
                    .state
                    .compare_exchange(
                        cur.to_u8(),
                        EngineState::Error.to_u8(),
                        Ordering::AcqRel,
                        Ordering::Acquire,
                    )
                    .is_ok()
                {
                    self.events.emit(&Event::StateChanged {
                        from: cur,
                        to: EngineState::Error,
                    });
                }
            }
            break;
        }
    }

    fn transition(&self, from: EngineState, to: EngineState) -> bool {
        if self
            .state
            .compare_exchange(
                from.to_u8(),
                to.to_u8(),
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok()
        {
            self.events.emit(&Event::StateChanged { from, to });
            true
        } else {
            false
        }
    }
}

struct Session {
    capture: JoinHandle<()>,
    encode: JoinHandle<()>,
    audio: Option<JoinHandle<()>>,
    mux: JoinHandle<()>,
    shared: Arc<Shared>,
    clock: Arc<dyn MediaClock>,
    router: Arc<FrameRouter>,
    mux_result: Arc<Mutex<Option<Result<MuxSummary>>>>,
    segment_paths: Arc<Mutex<Vec<PathBuf>>>,
    metrics: Arc<Metrics>,
    _buffer_guard: ResourceGuard,
}

/// Injectable capture backend factory for deterministic tests and simulated faults.
pub type CaptureFactory =
    Arc<dyn Fn(&EngineConfig) -> Result<Box<dyn CaptureBackend>> + Send + Sync>;

pub struct Engine {
    config: EngineConfig,
    clock_override: Option<Arc<dyn MediaClock>>,
    capture_factory: Option<CaptureFactory>,
    state: Arc<AtomicU8>,
    events: EventBus,
    metrics: Arc<Metrics>,
    session: Option<Session>,
    last_summary: Option<RecordingSummary>,
    last_error: Option<ErrorSnapshot>,
    _instance_guard: ResourceGuard,
}

fn send_mux(tx: &SyncSender<MuxPacket>, mut packet: MuxPacket, shared: &Shared) -> bool {
    let deadline = Instant::now() + Duration::from_millis(500);
    loop {
        match tx.try_send(packet) {
            Ok(()) => return true,
            Err(TrySendError::Full(p)) => {
                if Instant::now() >= deadline {
                    shared.fail(&RsreError::engine(
                        ErrorCode::Timeout,
                        "mux input queue stalled for more than 500ms",
                    ));
                    return false;
                }
                packet = p;
                thread::sleep(Duration::from_millis(2));
            }
            Err(TrySendError::Disconnected(_)) => {
                if !shared.has_fatal() {
                    shared.fail(&RsreError::mux(
                        ErrorCode::MuxIo,
                        "mux thread stopped accepting packets unexpectedly",
                    ));
                }
                return false;
            }
        }
    }
}

fn join_bounded(handle: JoinHandle<()>, deadline: Instant) -> JoinOutcome {
    loop {
        if handle.is_finished() {
            return match handle.join() {
                Ok(()) => JoinOutcome::Joined,
                Err(_) => JoinOutcome::Panicked,
            };
        }
        if Instant::now() >= deadline {
            // Dropping a JoinHandle detaches the thread; all worker loops poll the stop flag
            // and their blocking operations are bounded, so it will still exit promptly.
            return JoinOutcome::TimedOut;
        }
        thread::sleep(Duration::from_millis(1));
    }
}

enum JoinOutcome {
    Joined,
    Panicked,
    TimedOut,
}

fn build_audio_sources(
    config: &EngineConfig,
) -> Result<Vec<(&'static str, Box<dyn AudioCapture>)>> {
    if config.audio.mode == AudioMode::Disabled {
        return Ok(Vec::new());
    }
    let mut sources: Vec<(&'static str, Box<dyn AudioCapture>)> = Vec::new();
    if config.audio.mode.system_enabled() {
        sources.push(("system", create_audio_source(&config.audio, "system")?));
    }
    if config.audio.mode.microphone_enabled() {
        sources.push((
            "microphone",
            create_audio_source(&config.audio, "microphone")?,
        ));
    }
    if sources.is_empty() {
        return Err(RsreError::audio(
            ErrorCode::AudioUnavailable,
            "audio mode selected but no source was created",
        ));
    }
    Ok(sources)
}

fn apply_gain(samples: &mut [i16], gain: f32) {
    for s in samples {
        *s = ((*s as f32) * gain)
            .round()
            .clamp(i16::MIN as f32, i16::MAX as f32) as i16;
    }
}

impl Engine {
    pub fn new(config: EngineConfig) -> Result<Self> {
        config.validate()?;
        Ok(Self {
            config,
            clock_override: None,
            capture_factory: None,
            state: Arc::new(AtomicU8::new(EngineState::Idle.to_u8())),
            events: EventBus::new(),
            metrics: Arc::new(Metrics::new()),
            session: None,
            last_summary: None,
            last_error: None,
            _instance_guard: acquire_resource(ResourceKind::Instance),
        })
    }

    /// Create an engine with an injected clock implementation for deterministic tests.
    pub fn with_clock(config: EngineConfig, clock: Arc<dyn MediaClock>) -> Result<Self> {
        let mut engine = Self::new(config)?;
        engine.clock_override = Some(clock);
        Ok(engine)
    }

    /// Create an engine with an injected capture backend factory (contract tests / fault injection).
    pub fn with_capture_factory(config: EngineConfig, factory: CaptureFactory) -> Result<Self> {
        let mut engine = Self::new(config)?;
        engine.capture_factory = Some(factory);
        Ok(engine)
    }

    pub fn config(&self) -> &EngineConfig {
        &self.config
    }

    pub fn state(&self) -> EngineState {
        EngineState::from_u8(self.state.load(Ordering::Acquire))
    }

    pub fn subscribe<F>(&self, callback: F) -> usize
    where
        F: Fn(&Event) + Send + Sync + 'static,
    {
        self.events.subscribe(callback)
    }

    pub fn unsubscribe(&self, id: usize) -> bool {
        self.events.unsubscribe(id)
    }

    pub fn metrics(&self) -> Arc<Metrics> {
        Arc::clone(&self.metrics)
    }

    pub fn metrics_snapshot(&self) -> MetricsSnapshot {
        self.metrics.snapshot()
    }

    pub fn last_summary(&self) -> Option<&RecordingSummary> {
        self.last_summary.as_ref()
    }

    pub fn last_error(&self) -> Option<&ErrorSnapshot> {
        self.last_error.as_ref()
    }

    /// Start recording. Returns an error if already active, after a fatal error, or when the
    /// configuration asks for an unimplemented capability (explicit, never silently degraded).
    pub fn start(&mut self) -> Result<()> {
        if self.session.is_some() {
            return Err(RsreError::engine(
                ErrorCode::AlreadyStarted,
                format!(
                    "engine is {}; call stop() before starting again",
                    self.state().as_str()
                ),
            ));
        }
        if self.state() != EngineState::Idle {
            return Err(RsreError::engine(
                ErrorCode::InvalidState,
                format!(
                    "engine is in state {}; call stop() to reset",
                    self.state().as_str()
                ),
            ));
        }
        self.config.validate()?;
        if let Some(err) = self.config.compatibility_error() {
            self.events.emit(&Event::Error {
                code: err.code(),
                message: err.message().to_owned(),
                recoverable: true,
            });
            return Err(err);
        }
        configure_logging(
            self.config.log_level,
            self.config.log_file.as_deref(),
            self.config.log_sensitive,
        )?;

        let clock: Arc<dyn MediaClock> = self
            .clock_override
            .clone()
            .unwrap_or_else(|| Arc::new(SystemClock::starting_at(Instant::now())));
        let metrics = Arc::new(Metrics::new());
        self.metrics = Arc::clone(&metrics);
        metrics.mark_started();
        metrics.set_queue_capacity(self.config.queue_capacity);

        let epoch_ns = clock.now_ns();
        let mut backend = match &self.capture_factory {
            Some(factory) => factory(&self.config)?,
            None => create_capture(&self.config)?,
        };
        backend.start(Arc::clone(&clock))?;

        // Fetch the first frame synchronously so encoder dimensions/format come from reality
        // and first-frame latency is bounded to 1 second by contract.
        let normalize_cfg = NormalizeConfig {
            output_format: self.config.normalize_format.unwrap_or(FrameFormat::Nv12),
            rotation_override: None,
            tone_map_hdr: self.config.tone_map_hdr,
        };
        let mut normalizer = FrameNormalizer::new(normalize_cfg);
        let deadline = Instant::now() + Duration::from_secs(1);
        let first_frame: NormalizedFrame = loop {
            match backend.next_frame(Duration::from_millis(5)) {
                Ok(Some(mut raw)) => {
                    raw.pts = MediaTime::from_nanos(raw.pts.as_nanos().saturating_sub(epoch_ns));
                    match normalizer.normalize(raw) {
                        Ok(frame) => break frame,
                        Err(e) => {
                            let _ = backend.stop();
                            return Err(e);
                        }
                    }
                }
                Ok(None) => {
                    if Instant::now() >= deadline {
                        let _ = backend.stop();
                        return Err(RsreError::capture(
                            ErrorCode::Timeout,
                            "capture produced no first frame within 1s",
                        ));
                    }
                }
                Err(e) => {
                    let _ = backend.stop();
                    return Err(e);
                }
            }
        };

        let encoder_config = VideoEncoderConfig {
            codec: self.config.video_codec,
            profile: self.config.profile,
            width: first_frame.width,
            height: first_frame.height,
            fps: self.config.fps,
            bitrate_bps: self.config.bitrate_bps,
            keyframe_interval: self.config.keyframe_interval,
            input_format: first_frame.format,
        };
        let mut encoder = match create_video_encoder(
            self.config.video_codec,
            self.config.profile,
            self.config.encoder,
        ) {
            Ok(e) => e,
            Err(e) => {
                let _ = backend.stop();
                return Err(e);
            }
        };
        if let Err(e) = encoder.configure(&encoder_config) {
            let _ = backend.stop();
            return Err(e);
        }
        let extradata = encoder.extradata().map(|e| e.to_vec()).ok_or_else(|| {
            let _ = backend.stop();
            RsreError::encode(ErrorCode::EncoderInit, "encoder produced no extradata")
        })?;

        let audio_sources = match build_audio_sources(&self.config) {
            Ok(s) => s,
            Err(e) => {
                let _ = backend.stop();
                return Err(e);
            }
        };
        let audio_enabled = !audio_sources.is_empty();

        // Track layout: video=1, audio=2, optional second audio=3.
        let mut audio_tracks = Vec::new();
        if audio_enabled {
            let separate_two = self.config.audio.separate_tracks
                && self.config.audio.mode.system_enabled()
                && self.config.audio.mode.microphone_enabled();
            if separate_two {
                audio_tracks.push(AudioTrackConfig {
                    track_id: 2,
                    sample_rate: self.config.audio.sample_rate,
                    channels: self.config.audio.channels,
                    codec: self.config.audio.codec,
                    title: Some("system".to_owned()),
                });
                audio_tracks.push(AudioTrackConfig {
                    track_id: 3,
                    sample_rate: self.config.audio.sample_rate,
                    channels: self.config.audio.channels,
                    codec: self.config.audio.codec,
                    title: Some("microphone".to_owned()),
                });
            } else {
                audio_tracks.push(AudioTrackConfig {
                    track_id: 2,
                    sample_rate: self.config.audio.sample_rate,
                    channels: self.config.audio.channels,
                    codec: self.config.audio.codec,
                    title: Some("audio".to_owned()),
                });
            }
        }

        let mux_template = MuxerConfig {
            container: self.config.container,
            path: self.config.output.clone(),
            mp4_mode: self.config.mp4_mode,
            fragment_duration: self.config.fragment_duration,
            max_interleave_delay: self.config.max_interleave_delay,
            video: Some(VideoTrackConfig {
                track_id: 1,
                width: first_frame.width,
                height: first_frame.height,
                fps: self.config.fps,
                codec: self.config.video_codec,
                profile: self.config.profile,
                extradata,
            }),
            audio_tracks,
            title: self.config.title.clone(),
        };
        let first_segment_path = segment_path_for(
            &self.config.output,
            self.config.container,
            self.config.segment.enabled,
            1,
        );
        let mut first_cfg = mux_template.clone();
        first_cfg.path = first_segment_path.clone();
        let initial_muxer = match create_file_muxer(&first_cfg) {
            Ok(m) => m,
            Err(e) => {
                let _ = backend.stop();
                return Err(e);
            }
        };

        let shared = Arc::new(Shared {
            state: Arc::clone(&self.state),
            events: self.events.clone(),
            stop: AtomicBool::new(false),
            fatal: Mutex::new(None),
            force_keyframe: AtomicBool::new(false),
            start_instant: Instant::now(),
        });
        let router = Arc::new(FrameRouter::new(
            RouterConfig {
                capacity: self.config.queue_capacity,
                policy: self.config.overflow_policy,
                max_frame_age_ns: self.config.max_frame_age.as_nanos(),
                overload_threshold: 8,
            },
            Arc::clone(&metrics),
        ));
        let mux_capacity = (self.config.queue_capacity * 8).clamp(16, 128);
        let (mux_tx, mux_rx) = sync_channel::<MuxPacket>(mux_capacity);
        let mux_result: Arc<Mutex<Option<Result<MuxSummary>>>> = Arc::new(Mutex::new(None));
        let segment_paths: Arc<Mutex<Vec<PathBuf>>> = Arc::new(Mutex::new(Vec::new()));

        // Count and enqueue the synchronously captured first frame.
        metrics.frame_captured();
        metrics.frame_normalized();
        let push_now = clock.now_ns().saturating_sub(epoch_ns);
        let first_outcome = router.push(first_frame, push_now);
        if first_outcome.sustained_overload() {
            metrics.overload();
            self.events.emit(&Event::Overload {
                queue_depth: router.stats().depth,
                dropped_total: router.stats().dropped_total,
            });
        }

        if !shared.transition(EngineState::Idle, EngineState::Recording) {
            let _ = backend.stop();
            return Err(RsreError::engine(
                ErrorCode::InvalidState,
                "engine state changed unexpectedly during start",
            ));
        }

        // ---- Mux thread ----
        let mux_handle = {
            let thread_shared = Arc::clone(&shared);
            let metrics = Arc::clone(&metrics);
            let mux_result = Arc::clone(&mux_result);
            let segment_paths = Arc::clone(&segment_paths);
            let template = mux_template.clone();
            let segment = self.config.segment;
            let output = self.config.output.clone();
            let container = self.config.container;
            let initial_path = first_segment_path.clone();
            let spawn = thread::Builder::new()
                .name("rsre-mux".to_owned())
                .spawn(move || {
                    let _thread_guard = acquire_resource(ResourceKind::Thread);
                    run_mux_thread(
                        mux_rx,
                        initial_muxer,
                        initial_path,
                        template,
                        segment,
                        output,
                        container,
                        thread_shared,
                        metrics,
                        mux_result,
                        segment_paths,
                    );
                });
            match spawn {
                Ok(h) => h,
                Err(e) => {
                    let _ = backend.stop();
                    let cur = shared.state();
                    if cur != EngineState::Idle {
                        shared
                            .state
                            .store(EngineState::Idle.to_u8(), Ordering::Release);
                        shared.events.emit(&Event::StateChanged {
                            from: cur,
                            to: EngineState::Idle,
                        });
                    }
                    return Err(RsreError::io(format!("spawn mux thread: {e}")));
                }
            }
        };

        // ---- Encode thread ----
        let encode_handle = {
            let thread_shared = Arc::clone(&shared);
            let metrics = Arc::clone(&metrics);
            let thread_router = Arc::clone(&router);
            let tx = mux_tx.clone();
            let clock = Arc::clone(&clock);
            let spawn = thread::Builder::new()
                .name("rsre-encode".to_owned())
                .spawn(move || {
                    let _thread_guard = acquire_resource(ResourceKind::Thread);
                    run_encode_thread(
                        encoder,
                        thread_router,
                        tx,
                        thread_shared,
                        metrics,
                        clock,
                        epoch_ns,
                    );
                });
            match spawn {
                Ok(h) => h,
                Err(e) => {
                    shared.stop.store(true, Ordering::Release);
                    drop(mux_tx);
                    router.close();
                    let _ = backend.stop();
                    let _ = join_bounded(mux_handle, Instant::now() + Duration::from_millis(500));
                    let cur = shared.state();
                    if cur != EngineState::Idle {
                        shared
                            .state
                            .store(EngineState::Idle.to_u8(), Ordering::Release);
                        shared.events.emit(&Event::StateChanged {
                            from: cur,
                            to: EngineState::Idle,
                        });
                    }
                    return Err(RsreError::io(format!("spawn encode thread: {e}")));
                }
            }
        };

        // ---- Audio thread ----
        let audio_handle = if audio_enabled {
            let thread_shared = Arc::clone(&shared);
            let metrics = Arc::clone(&metrics);
            let tx = mux_tx.clone();
            let clock = Arc::clone(&clock);
            let audio_cfg = self.config.audio.clone();
            let separate_two = audio_cfg.separate_tracks
                && audio_cfg.mode.system_enabled()
                && audio_cfg.mode.microphone_enabled();
            let epoch = epoch_ns;
            match thread::Builder::new()
                .name("rsre-audio".to_owned())
                .spawn(move || {
                    let _thread_guard = acquire_resource(ResourceKind::Thread);
                    run_audio_thread(
                        audio_sources,
                        audio_cfg,
                        separate_two,
                        tx,
                        thread_shared,
                        metrics,
                        clock,
                        epoch,
                    );
                }) {
                Ok(h) => Some(h),
                Err(e) => {
                    shared.stop.store(true, Ordering::Release);
                    drop(mux_tx);
                    router.close();
                    let _ = backend.stop();
                    let _ =
                        join_bounded(encode_handle, Instant::now() + Duration::from_millis(500));
                    let _ = join_bounded(mux_handle, Instant::now() + Duration::from_millis(500));
                    let cur = shared.state();
                    if cur != EngineState::Idle {
                        shared
                            .state
                            .store(EngineState::Idle.to_u8(), Ordering::Release);
                        shared.events.emit(&Event::StateChanged {
                            from: cur,
                            to: EngineState::Idle,
                        });
                    }
                    return Err(RsreError::io(format!("spawn audio thread: {e}")));
                }
            }
        } else {
            None
        };

        // ---- Capture thread ----
        let capture_handle = {
            let thread_shared = Arc::clone(&shared);
            let metrics = Arc::clone(&metrics);
            let thread_router = Arc::clone(&router);
            let clock = Arc::clone(&clock);
            let fps = self.config.fps;
            let spawn = thread::Builder::new()
                .name("rsre-capture".to_owned())
                .spawn(move || {
                    let _thread_guard = acquire_resource(ResourceKind::Thread);
                    run_capture_thread(
                        backend,
                        normalizer,
                        thread_router,
                        clock,
                        epoch_ns,
                        fps,
                        thread_shared,
                        metrics,
                    );
                });
            match spawn {
                Ok(h) => h,
                Err(e) => {
                    shared.stop.store(true, Ordering::Release);
                    drop(mux_tx);
                    router.close();
                    // Encode/audio/mux will observe stop; wait briefly so mux finalizes.
                    let _ =
                        join_bounded(encode_handle, Instant::now() + Duration::from_millis(500));
                    let _ = join_bounded(mux_handle, Instant::now() + Duration::from_millis(500));
                    if let Some(h) = audio_handle {
                        let _ = join_bounded(h, Instant::now() + Duration::from_millis(500));
                    }
                    let cur = shared.state();
                    if cur != EngineState::Idle {
                        shared
                            .state
                            .store(EngineState::Idle.to_u8(), Ordering::Release);
                        shared.events.emit(&Event::StateChanged {
                            from: cur,
                            to: EngineState::Idle,
                        });
                    }
                    return Err(RsreError::io(format!("spawn capture thread: {e}")));
                }
            }
        };
        drop(mux_tx);

        metrics.segment_started();
        if self.config.log_sensitive {
            info(
                "engine",
                &format!(
                    "recording started output={} container={} fps={}",
                    self.config.output.display(),
                    self.config.container.extension(),
                    self.config.fps
                ),
            );
        } else {
            info(
                "engine",
                &format!(
                    "recording started output=<redacted> container={} fps={}",
                    self.config.container.extension(),
                    self.config.fps
                ),
            );
        }

        let buffer_guard = acquire_resource(ResourceKind::Buffer);
        self.session = Some(Session {
            capture: capture_handle,
            encode: encode_handle,
            audio: audio_handle,
            mux: mux_handle,
            shared,
            clock,
            router,
            mux_result,
            segment_paths,
            metrics,
            _buffer_guard: buffer_guard,
        });
        Ok(())
    }

    pub fn pause(&mut self) -> Result<()> {
        let Some(session) = self.session.as_ref() else {
            return Err(RsreError::engine(
                ErrorCode::NotStarted,
                "engine is not recording",
            ));
        };
        match self.state() {
            EngineState::Paused => Ok(()),
            EngineState::Recording => {
                session.clock.pause();
                if session
                    .shared
                    .transition(EngineState::Recording, EngineState::Paused)
                {
                    info("engine", "recording paused");
                    Ok(())
                } else {
                    session.clock.resume();
                    Err(RsreError::engine(
                        ErrorCode::InvalidState,
                        format!("cannot pause while engine is {}", self.state().as_str()),
                    ))
                }
            }
            other => Err(RsreError::engine(
                ErrorCode::InvalidState,
                format!("cannot pause while engine is {}", other.as_str()),
            )),
        }
    }

    pub fn resume(&mut self) -> Result<()> {
        let Some(session) = self.session.as_ref() else {
            return Err(RsreError::engine(
                ErrorCode::NotStarted,
                "engine is not recording",
            ));
        };
        match self.state() {
            EngineState::Recording => Ok(()),
            EngineState::Paused => {
                session.clock.resume();
                if session
                    .shared
                    .transition(EngineState::Paused, EngineState::Recording)
                {
                    info("engine", "recording resumed");
                    Ok(())
                } else {
                    session.clock.pause();
                    Err(RsreError::engine(
                        ErrorCode::InvalidState,
                        format!("cannot resume while engine is {}", self.state().as_str()),
                    ))
                }
            }
            other => Err(RsreError::engine(
                ErrorCode::InvalidState,
                format!("cannot resume while engine is {}", other.as_str()),
            )),
        }
    }

    /// Stop recording with an ordered shutdown and a 2-second wall-clock budget. Safe to call
    /// repeatedly; returns the fatal error if the session failed, otherwise its summary.
    pub fn stop(&mut self) -> Result<RecordingSummary> {
        let Some(session) = self.session.take() else {
            if self.state() == EngineState::Error {
                self.state
                    .store(EngineState::Idle.to_u8(), Ordering::Release);
                self.events.emit(&Event::StateChanged {
                    from: EngineState::Error,
                    to: EngineState::Idle,
                });
                if let Some(snap) = self.last_error.clone() {
                    return Err(snap.to_error());
                }
            }
            return Ok(self.last_summary.clone().unwrap_or_default());
        };
        let Session {
            capture,
            encode,
            audio,
            mux,
            shared,
            clock,
            router,
            mux_result,
            segment_paths,
            metrics,
            _buffer_guard,
        } = session;
        let prev = self.state();
        if matches!(prev, EngineState::Recording | EngineState::Paused)
            && !shared.transition(prev, EngineState::Stopping)
        {
            // A fatal error may have moved the state to Error just before stop().
        }
        shared.stop.store(true, Ordering::Release);

        let deadline = Instant::now() + Duration::from_millis(1_900);
        let mut outcome = JoinOutcome::Joined;
        let mut timed_out = false;
        let mut panicked = false;
        let handles = [Some(capture), Some(encode), audio, Some(mux)];
        for handle in handles.into_iter().flatten() {
            match join_bounded(handle, deadline) {
                JoinOutcome::Joined => {}
                JoinOutcome::Panicked => {
                    panicked = true;
                    break;
                }
                JoinOutcome::TimedOut => {
                    timed_out = true;
                    outcome = JoinOutcome::TimedOut;
                    break;
                }
            }
        }
        let _ = outcome;

        let fatal = shared
            .fatal
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let mux_res = mux_result.lock().unwrap_or_else(|e| e.into_inner()).take();
        let paths: Vec<PathBuf> = segment_paths
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        // Release per-session resources before taking the summary snapshot so active resource
        // counters reflect the post-stop state (all workers have exited on this path).
        drop(router);
        drop(clock);
        drop(_buffer_guard);

        if timed_out {
            let err = RsreError::engine(
                ErrorCode::StopTimeout,
                "stop() did not finish within 2s; worker threads were detached and are still exiting",
            );
            self.last_error = Some(ErrorSnapshot::from_error(&err, false));
            if self.state() != EngineState::Error {
                let cur = self.state();
                self.events.emit(&Event::StateChanged {
                    from: cur,
                    to: EngineState::Error,
                });
                self.state
                    .store(EngineState::Error.to_u8(), Ordering::Release);
                self.events.emit(&Event::Error {
                    code: err.code(),
                    message: err.message().to_owned(),
                    recoverable: false,
                });
            }
            log_error("engine", "stop timed out after 2s");
            return Err(err);
        }

        let mut result_error: Option<RsreError> = fatal.map(|f| f.to_error());
        if panicked {
            let err = RsreError::internal("a recorder worker thread panicked during shutdown");
            shared.fail(&err);
            result_error.get_or_insert(err);
        }
        let mux_summary = match &mux_res {
            Some(Ok(s)) => *s,
            _ => MuxSummary::default(),
        };
        if result_error.is_none() {
            let mux_err = match mux_res {
                Some(Ok(_)) => None,
                Some(Err(e)) => Some(e),
                None => Some(RsreError::mux(
                    ErrorCode::MuxIo,
                    "muxer did not report a finalization result",
                )),
            };
            if let Some(e) = mux_err {
                shared.fail(&e);
                result_error = Some(e);
            }
        }
        let snapshot = metrics.snapshot();
        let summary = RecordingSummary {
            frames_encoded: snapshot.frames_encoded,
            duration: mux_summary.duration,
            frames_dropped: snapshot.frames_dropped,
            bytes_written: mux_summary.bytes_written,
            segments: paths.len() as u64,
            segment_paths: paths,
            metrics: Some(snapshot),
        };

        if let Some(err) = &result_error {
            self.last_error = Some(ErrorSnapshot::from_error(err, false));
        } else {
            self.last_error = None;
            self.last_summary = Some(summary.clone());
        }

        let cur = self.state();
        if cur != EngineState::Idle {
            self.state
                .store(EngineState::Idle.to_u8(), Ordering::Release);
            self.events.emit(&Event::StateChanged {
                from: cur,
                to: EngineState::Idle,
            });
        }

        if let Some(dir) = self.config.diagnostics_dir.clone() {
            if let Err(e) = self.export_diagnostics(&dir) {
                warn(
                    "engine",
                    &format!("diagnostics export failed: {}", e.message()),
                );
            }
        }

        if let Some(err) = result_error {
            log_error(
                "engine",
                &format!(
                    "recording stopped with error E{}: {}",
                    err.code().number(),
                    err.message()
                ),
            );
            return Err(err);
        }
        info(
            "engine",
            &format!(
                "recording stopped frames_encoded={} bytes_written={} segments={} duration_ms={}",
                summary.frames_encoded,
                summary.bytes_written,
                summary.segments,
                summary.duration.as_millis()
            ),
        );
        Ok(summary)
    }

    /// Write a diagnostics bundle (config, logs, metrics, basic system info) to `dir`.
    pub fn export_diagnostics(&self, dir: &Path) -> Result<PathBuf> {
        fs::create_dir_all(dir)
            .map_err(|e| RsreError::io(format!("create diagnostics dir: {e}")))?;
        let write = |name: &str, content: &str| -> Result<()> {
            fs::write(dir.join(name), content)
                .map_err(|e| RsreError::io(format!("write diagnostics {name}: {e}")))
        };
        write("config.json", &self.config.to_diagnostic_json())?;
        let logs = recent_logs().join("\n");
        write("logs.jsonl", &logs)?;
        let snapshot = self.metrics.snapshot();
        write("metrics.json", &snapshot.to_json())?;
        let system = format!(
            concat!(
                "{{\"rsre_version\":\"{}\",\"os\":\"{}\",\"arch\":\"{}\",",
                "\"cpus\":{},\"display_env_present\":{},\"wayland_env_present\":{},\"state\":\"{}\"}}\n"
            ),
            crate::VERSION,
            std::env::consts::OS,
            std::env::consts::ARCH,
            thread::available_parallelism().map(|n| n.get()).unwrap_or(1),
            std::env::var_os("DISPLAY").is_some(),
            std::env::var_os("WAYLAND_DISPLAY").is_some(),
            self.state().as_str()
        );
        write("system.json", &system)?;
        if let Some(summary) = &self.last_summary {
            let json = format!(
                "{{\"frames_encoded\":{},\"frames_dropped\":{},\"bytes_written\":{},\"segments\":{},\"duration_ms\":{}}}\n",
                summary.frames_encoded,
                summary.frames_dropped,
                summary.bytes_written,
                summary.segments,
                summary.duration.as_millis()
            );
            write("summary.json", &json)?;
        }
        Ok(dir.to_path_buf())
    }
}

impl std::fmt::Debug for Engine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Engine")
            .field("state", &self.state())
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        if self.session.is_some() {
            let _ = self.stop();
        }
    }
}

fn run_capture_thread(
    mut backend: Box<dyn CaptureBackend>,
    mut normalizer: FrameNormalizer,
    router: Arc<FrameRouter>,
    clock: Arc<dyn MediaClock>,
    epoch_ns: u64,
    initial_fps: u32,
    shared: Arc<Shared>,
    metrics: Arc<Metrics>,
) {
    let mut current_fps = initial_fps;
    loop {
        if shared.stop.load(Ordering::Acquire) {
            break;
        }
        let st = shared.state();
        if st == EngineState::Paused {
            thread::sleep(Duration::from_millis(5));
            continue;
        }
        if matches!(st, EngineState::Stopping | EngineState::Error) {
            break;
        }
        match backend.next_frame(Duration::from_millis(5)) {
            Ok(Some(mut raw)) => {
                metrics.frame_captured();
                raw.pts = MediaTime::from_nanos(raw.pts.as_nanos().saturating_sub(epoch_ns));
                match normalizer.normalize(raw) {
                    Ok(frame) => {
                        metrics.frame_normalized();
                        let now = clock.now_ns().saturating_sub(epoch_ns);
                        match router.push(frame, now) {
                            PushOutcome::Closed => break,
                            PushOutcome::SustainedOverload {
                                dropped_total,
                                queue_depth,
                            } => {
                                metrics.overload();
                                shared.events.emit(&Event::Overload {
                                    queue_depth,
                                    dropped_total,
                                });
                                if current_fps > 10 {
                                    let new_fps = ((current_fps * 3) / 4).max(10);
                                    if backend.set_target_fps(new_fps).is_ok() {
                                        let from = format!("{current_fps}fps");
                                        let to = format!("{new_fps}fps");
                                        shared.events.emit(&Event::Degraded {
                                            stage: "capture".to_owned(),
                                            from,
                                            to,
                                            reason: "sustained frame queue overload".to_owned(),
                                        });
                                        warn(
                                            "capture",
                                            &format!("sustained overload: lowering capture fps to {new_fps}"),
                                        );
                                        current_fps = new_fps;
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                    Err(e) => {
                        shared.fail(&e);
                        break;
                    }
                }
            }
            Ok(None) => {}
            Err(e) => {
                shared.fail(&e);
                break;
            }
        }
    }
    let _ = backend.stop();
    router.close();
}

#[allow(clippy::too_many_arguments)]
fn run_encode_thread(
    mut encoder: Box<dyn VideoEncoder>,
    router: Arc<FrameRouter>,
    mux_tx: SyncSender<MuxPacket>,
    shared: Arc<Shared>,
    metrics: Arc<Metrics>,
    clock: Arc<dyn MediaClock>,
    epoch_ns: u64,
) {
    let mut first_packet = true;
    let mut send_ok = true;

    'work: loop {
        if shared.stop.load(Ordering::Acquire) {
            // Capture closes the router; keep popping only if frames remain and the channel is
            // still open, but never block indefinitely on an absent producer.
            let now = clock.now_ns().saturating_sub(epoch_ns);
            match router.pop(now, Duration::from_millis(1)) {
                PopOutcome::Frame(frame) => {
                    if !encode_one_frame(
                        &mut encoder,
                        frame,
                        &mux_tx,
                        &shared,
                        &metrics,
                        &mut first_packet,
                        true,
                    ) {
                        break 'work;
                    }
                }
                PopOutcome::Closed => break 'work,
                PopOutcome::Timeout { .. } => {
                    // If capture already exited, the router is closed and pop returns Closed.
                    continue;
                }
            }
        }
        let now = clock.now_ns().saturating_sub(epoch_ns);
        match router.pop(now, Duration::from_millis(10)) {
            PopOutcome::Frame(frame) => {
                if !encode_one_frame(
                    &mut encoder,
                    frame,
                    &mux_tx,
                    &shared,
                    &metrics,
                    &mut first_packet,
                    false,
                ) {
                    send_ok = false;
                    break 'work;
                }
            }
            PopOutcome::Timeout { .. } => {
                if shared.has_fatal() && shared.stop.load(Ordering::Acquire) {
                    // On fatal, still exit once the queue is drained; a closed router returns
                    // Closed on the next call.
                    continue;
                }
                debug("encode", "waiting for frames");
            }
            PopOutcome::Closed => break 'work,
        }
    }

    if send_ok || shared.stop.load(Ordering::Acquire) {
        match encoder.flush() {
            Ok(packets) => {
                for pkt in packets {
                    let mp = MuxPacket::video(&pkt);
                    if !send_mux(&mux_tx, mp, &shared) {
                        break;
                    }
                }
            }
            Err(e) => shared.fail(&e),
        }
    }
}

fn encode_one_frame(
    encoder: &mut Box<dyn VideoEncoder>,
    frame: NormalizedFrame,
    mux_tx: &SyncSender<MuxPacket>,
    shared: &Arc<Shared>,
    metrics: &Arc<Metrics>,
    first_packet: &mut bool,
    stopping: bool,
) -> bool {
    if shared.force_keyframe.swap(false, Ordering::AcqRel) {
        encoder.request_keyframe();
    }
    metrics.frame_submitted();
    let started = Instant::now();
    if let Err(e) = encoder.submit(frame) {
        shared.fail(&e);
        return false;
    }
    let latency_ns = started.elapsed().as_nanos().min(u64::MAX as u128) as u64;
    let mut sent_any = false;
    while let Some(pkt) = encoder.poll_packet() {
        sent_any = true;
        metrics.frame_encoded();
        metrics.packet_encoded(pkt.keyframe, pkt.data.len());
        metrics.record_encode_latency(latency_ns);
        metrics.record_av_pts(true, pkt.pts.as_nanos());
        if *first_packet {
            *first_packet = false;
            let latency = shared
                .start_instant
                .elapsed()
                .as_nanos()
                .min(u64::MAX as u128) as u64;
            metrics.set_first_frame_latency(latency);
        }
        let mp = MuxPacket::video(&pkt);
        if !send_mux(mux_tx, mp, shared) {
            return false;
        }
    }
    let _ = (sent_any, stopping);
    true
}

#[allow(clippy::too_many_arguments)]
fn run_audio_thread(
    mut sources: Vec<(&'static str, Box<dyn AudioCapture>)>,
    audio: crate::config::AudioConfig,
    separate_two: bool,
    mux_tx: SyncSender<MuxPacket>,
    shared: Arc<Shared>,
    metrics: Arc<Metrics>,
    clock: Arc<dyn MediaClock>,
    epoch_ns: u64,
) {
    // Configure and start every source before producing chunks.
    for (role, src) in sources.iter_mut() {
        let device = if *role == "system" {
            audio.system_device.clone()
        } else {
            audio.microphone_device.clone()
        };
        let cfg = AudioCaptureConfig {
            sample_rate: audio.sample_rate,
            channels: audio.channels,
            device,
        };
        let started = src.configure(&cfg).and_then(|_| src.start());
        if let Err(e) = started {
            shared.fail(&e);
            for (_, s) in sources.iter_mut() {
                let _ = s.stop();
            }
            return;
        }
    }

    let mut resamplers: Vec<Option<(u32, u32, u16, Resampler)>> =
        (0..sources.len()).map(|_| None).collect();
    let mut aec = if audio.aec && sources.len() == 2 {
        Some(EchoCanceller::new(256))
    } else {
        None
    };
    let frames_per_chunk = (audio.sample_rate as usize / 50).max(1);
    let chunk_period = Duration::from_millis(20);
    let mut base_pts_ns: u64 = 0;
    let mut samples_since_resume: u64 = 0;
    let mut was_paused = false;
    let mut next_tick = Instant::now();

    loop {
        if shared.stop.load(Ordering::Acquire) {
            break;
        }
        let st = shared.state();
        if st == EngineState::Paused {
            was_paused = true;
            thread::sleep(Duration::from_millis(5));
            continue;
        }
        if matches!(st, EngineState::Stopping | EngineState::Error) {
            break;
        }
        if was_paused {
            was_paused = false;
            base_pts_ns = clock.now_ns().saturating_sub(epoch_ns);
            samples_since_resume = 0;
            next_tick = Instant::now();
        }

        let mut chunks: Vec<Option<AudioChunk>> = Vec::with_capacity(sources.len());
        let mut failed = false;
        for (i, (_, src)) in sources.iter_mut().enumerate() {
            match src.capture_chunk(frames_per_chunk) {
                Ok(Some(chunk)) => {
                    match conform_chunk(
                        &chunk,
                        audio.sample_rate,
                        audio.channels,
                        &mut resamplers[i],
                    ) {
                        Ok(c) => chunks.push(Some(c)),
                        Err(e) => {
                            shared.fail(&e);
                            failed = true;
                            break;
                        }
                    }
                }
                Ok(None) => chunks.push(None),
                Err(e) => {
                    shared.fail(&e);
                    failed = true;
                    break;
                }
            }
        }
        if failed {
            break;
        }
        let mut sys: Option<AudioChunk> = None;
        let mut mic: Option<AudioChunk> = None;
        for (i, (role, _)) in sources.iter().enumerate() {
            if let Some(ch) = chunks.get_mut(i).and_then(|c| c.take()) {
                if *role == "system" {
                    sys = Some(ch);
                } else {
                    mic = Some(ch);
                }
            }
        }
        if sys.is_none() && mic.is_none() {
            // No data ready yet; still pace the loop and stop promptly when requested.
            let now = Instant::now();
            if now < next_tick {
                let wait = (next_tick - now).min(Duration::from_millis(5));
                thread::sleep(wait);
            } else {
                next_tick = now + chunk_period;
            }
            continue;
        }

        let ch = audio.channels as usize;
        let had_sys = sys.is_some();
        let had_mic = mic.is_some();
        let mut sys_samples = sys.map(|c| c.samples).unwrap_or_default();
        let mut mic_samples = mic.map(|c| c.samples).unwrap_or_default();
        let max_len = sys_samples.len().max(mic_samples.len());
        let max_len = max_len - (max_len % ch);
        if sys_samples.len() < max_len {
            sys_samples.resize(max_len, 0);
        }
        if mic_samples.len() < max_len {
            mic_samples.resize(max_len, 0);
        }
        let frames_out = (max_len / ch) as u64;
        if frames_out == 0 {
            continue;
        }

        // Echo cancellation uses the system audio as reference for the microphone signal.
        let mic_processed: Vec<i16> =
            if had_sys && had_mic && !sys_samples.is_empty() && !mic_samples.is_empty() {
                if let Some(aec) = aec.as_mut() {
                    let mut out = Vec::with_capacity(mic_samples.len());
                    aec.process(&mic_samples, &sys_samples, audio.channels, &mut out);
                    out
                } else {
                    mic_samples
                }
            } else {
                mic_samples
            };

        let pts_ns = base_pts_ns.saturating_add(
            (samples_since_resume as u128 * 1_000_000_000u128 / audio.sample_rate as u128) as u64,
        );
        let pts = MediaTime::from_nanos(pts_ns);

        if separate_two {
            let mut system_out = sys_samples;
            apply_gain(&mut system_out, audio.system_gain);
            let mut mic_out = mic_processed;
            apply_gain(&mut mic_out, audio.microphone_gain);
            for (track_id, samples) in [(2u32, system_out), (3u32, mic_out)] {
                let chunk = AudioChunk {
                    pts,
                    sample_rate: audio.sample_rate,
                    channels: audio.channels,
                    samples,
                };
                let pkt = encode_pcm_packet(track_id, &chunk);
                metrics.audio_chunk(frames_out, 0);
                metrics.record_av_pts(false, pts_ns);
                let mp = MuxPacket::audio(&pkt);
                if !send_mux(&mux_tx, mp, &shared) {
                    failed = true;
                    break;
                }
            }
        } else {
            let mut mixed = Vec::with_capacity(max_len);
            if !sys_samples.is_empty() {
                mixed.extend_from_slice(&sys_samples);
                apply_gain(&mut mixed, audio.system_gain);
                if !mic_processed.is_empty() {
                    mix_pcm(&mut mixed, &mic_processed, 1.0, audio.microphone_gain);
                }
            } else {
                mixed.extend_from_slice(&mic_processed);
                apply_gain(&mut mixed, audio.microphone_gain);
            }
            let chunk = AudioChunk {
                pts,
                sample_rate: audio.sample_rate,
                channels: audio.channels,
                samples: mixed,
            };
            let pkt = encode_pcm_packet(2, &chunk);
            metrics.audio_chunk(frames_out, 0);
            metrics.record_av_pts(false, pts_ns);
            let mp = MuxPacket::audio(&pkt);
            if !send_mux(&mux_tx, mp, &shared) {
                failed = true;
            }
        }
        if failed {
            break;
        }
        samples_since_resume = samples_since_resume.saturating_add(frames_out);

        next_tick += chunk_period;
        let now = Instant::now();
        if now > next_tick + Duration::from_millis(100) {
            next_tick = now;
        }
        while Instant::now() < next_tick && !shared.stop.load(Ordering::Acquire) {
            let remain = next_tick.saturating_duration_since(Instant::now());
            thread::sleep(remain.min(Duration::from_millis(5)));
        }
    }

    for (_, src) in sources.iter_mut() {
        let _ = src.stop();
    }
}

fn segment_name(stem: &str, ext: &str, index: u32) -> String {
    format!("{stem}_{index:06}.{ext}")
}

fn segment_path_for(
    output: &Path,
    container: ContainerFormat,
    segmented: bool,
    index: u32,
) -> PathBuf {
    if !segmented {
        return output.to_path_buf();
    }
    let parent = output.parent().unwrap_or_else(|| Path::new(""));
    let stem = output
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("recording");
    parent.join(segment_name(stem, container.extension(), index))
}

#[allow(clippy::too_many_arguments)]
fn run_mux_thread(
    rx: std::sync::mpsc::Receiver<MuxPacket>,
    initial_muxer: Box<dyn Muxer>,
    initial_path: PathBuf,
    template: MuxerConfig,
    segment: crate::config::SegmentConfig,
    output: PathBuf,
    container: ContainerFormat,
    shared: Arc<Shared>,
    metrics: Arc<Metrics>,
    mux_result: Arc<Mutex<Option<Result<MuxSummary>>>>,
    segment_paths: Arc<Mutex<Vec<PathBuf>>>,
) {
    let _file_guard = acquire_resource(ResourceKind::FileHandle);
    let mut current: Option<Box<dyn Muxer>> = Some(initial_muxer);
    segment_paths
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(initial_path);
    let mut index: u32 = 1;
    let mut total_bytes = 0u64;
    let mut total_packets = 0u64;
    let mut total_fragments = 0u64;
    let mut total_duration = MediaDuration::ZERO;
    let mut seg_start_pts_ns: Option<u64> = None;
    let mut seg_input_bytes = 0u64;
    let mut seg_has_media = false;
    let mut rotation_requested = false;
    let mut write_error: Option<RsreError> = None;

    let finish_current = |current: &mut Option<Box<dyn Muxer>>,
                          total_bytes: &mut u64,
                          total_packets: &mut u64,
                          total_fragments: &mut u64,
                          total_duration: &mut MediaDuration|
     -> Result<()> {
        if let Some(mut muxer) = current.take() {
            let summary = muxer.finish()?;
            *total_bytes += summary.bytes_written;
            *total_packets += summary.packets_written;
            *total_fragments += summary.fragments;
            *total_duration = MediaDuration::from_nanos(
                total_duration
                    .as_nanos()
                    .saturating_add(summary.duration.as_nanos()),
            );
        }
        Ok(())
    };

    loop {
        match rx.recv_timeout(Duration::from_millis(50)) {
            Ok(packet) => {
                if shared.stop.load(Ordering::Acquire) && shared.has_fatal() {
                    // On fatal errors stop accepting new packets quickly; producers also stop.
                    // Still finalize below so the partial file stays playable.
                    break;
                }
                // Rotate segments only at keyframe boundaries.
                if segment.enabled && seg_has_media && packet.track_id == 1 && packet.keyframe {
                    let elapsed = seg_start_pts_ns
                        .map(|s| packet.pts.as_nanos().saturating_sub(s))
                        .unwrap_or(0);
                    let file_bytes = current.as_ref().map(|m| m.bytes_written()).unwrap_or(0);
                    let bytes = file_bytes.max(seg_input_bytes);
                    let hit_duration = segment
                        .max_duration
                        .map(|d| elapsed >= d.as_nanos())
                        .unwrap_or(false);
                    let hit_bytes = segment.max_bytes.map(|b| bytes >= b).unwrap_or(false);
                    if hit_duration || hit_bytes {
                        if let Err(e) = finish_current(
                            &mut current,
                            &mut total_bytes,
                            &mut total_packets,
                            &mut total_fragments,
                            &mut total_duration,
                        ) {
                            shared.fail(&e);
                            write_error = Some(e);
                            break;
                        }
                        index = index.saturating_add(1);
                        let path = segment_path_for(&output, container, true, index);
                        let mut cfg = template.clone();
                        cfg.path = path.clone();
                        match create_file_muxer(&cfg) {
                            Ok(m) => {
                                current = Some(m);
                                segment_paths
                                    .lock()
                                    .unwrap_or_else(|e| e.into_inner())
                                    .push(path);
                                metrics.segment_started();
                                shared.events.emit(&Event::SegmentRotated { index });
                                seg_start_pts_ns = None;
                                seg_input_bytes = 0;
                                seg_has_media = false;
                                rotation_requested = false;
                            }
                            Err(e) => {
                                shared.fail(&e);
                                write_error = Some(e);
                                break;
                            }
                        }
                    }
                }

                if !seg_has_media {
                    seg_start_pts_ns = Some(packet.pts.as_nanos());
                    seg_has_media = true;
                }
                if let Some(muxer) = current.as_mut() {
                    if let Err(e) = muxer.write_packet(&packet) {
                        shared.fail(&e);
                        write_error = Some(e);
                        break;
                    }
                }
                seg_input_bytes = seg_input_bytes.saturating_add(packet.data.len() as u64);
                metrics.packet_muxed(packet.data.len());
                let written = current.as_ref().map(|m| m.bytes_written()).unwrap_or(0);
                metrics.set_bytes_written(total_bytes.saturating_add(written));

                if segment.enabled && seg_has_media && !rotation_requested {
                    let start = seg_start_pts_ns.unwrap_or(0);
                    // Approximate the current segment's presented duration with the packet PTS
                    // plus its nominal duration (covers video and audio packets).
                    let elapsed = packet
                        .pts
                        .as_nanos()
                        .saturating_sub(start)
                        .saturating_add(packet.duration.as_nanos());
                    let written_now = current.as_ref().map(|m| m.bytes_written()).unwrap_or(0);
                    let bytes_now = seg_input_bytes.max(written_now);
                    let hit_duration = segment
                        .max_duration
                        .map(|d| elapsed >= d.as_nanos())
                        .unwrap_or(false);
                    let hit_bytes = segment.max_bytes.map(|b| bytes_now >= b).unwrap_or(false);
                    if hit_duration || hit_bytes {
                        rotation_requested = true;
                        shared.force_keyframe.store(true, Ordering::Release);
                    }
                }
            }
            Err(RecvTimeoutError::Timeout) => {
                // Keep waiting for producers to drop their senders. If a fatal error occurred,
                // producers exit promptly and disconnect; stop() bounds total wait time.
                if shared.stop.load(Ordering::Acquire) && shared.has_fatal() {
                    // Give producers a short window to finish their current send, then break.
                    // (Any queued packets after a fatal error are not needed for playability.)
                    break;
                }
            }
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }

    // Always finalize the current segment, including every error path.
    let finish_res = finish_current(
        &mut current,
        &mut total_bytes,
        &mut total_packets,
        &mut total_fragments,
        &mut total_duration,
    );
    let final_result: Result<MuxSummary> = if let Some(err) = write_error {
        Err(err)
    } else if let Err(err) = finish_res {
        shared.fail(&err);
        Err(err)
    } else {
        let summary = MuxSummary {
            bytes_written: total_bytes,
            packets_written: total_packets,
            fragments: total_fragments,
            duration: total_duration,
        };
        metrics.set_bytes_written(total_bytes);
        Ok(summary)
    };
    *mux_result.lock().unwrap_or_else(|e| e.into_inner()) = Some(final_result);
}
