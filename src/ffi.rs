//! C ABI for embedding RSRE in other languages.
//!
//! Safety contract for callers:
//! - `rsre_engine_create` returns an owned opaque pointer; release it exactly once with
//!   `rsre_engine_destroy`. Using an engine after destruction is undefined behavior.
//! - All functions accept NULL for optional input pointers only where documented; NULL for a
//!   required pointer returns an error status instead of crashing.
//! - String-returning functions write UTF-8 plus a trailing NUL into the caller buffer. They
//!   return the number of bytes written (including NUL) or a negative value `-required` when the
//!   buffer is too small or NULL. Call again with a buffer of at least `required` bytes.
//! - Large outputs are not truncated silently; the required size is always reported.
//! - Events are delivered through a bounded polling queue (4096 entries, oldest dropped).

// The C ABI requires safe `extern "C"` symbols so C callers need no Rust `unsafe` keyword;
// every entry point validates null pointers and lifetimes per the contract above.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::cell::RefCell;
use std::collections::VecDeque;
use std::ffi::{c_char, CStr, CString};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use crate::annotate::Annotation;
use crate::config::{
    AudioCodec, AudioConfig, AudioMode, CaptureSource, ContainerFormat, CursorMode,
    EncoderPreference, EngineConfig, LogLevel, Mp4Mode, OverflowPolicy, SegmentConfig, VideoCodec,
    VideoProfile,
};
use crate::engine::{Engine, EngineState, RecordingSummary};
use crate::error::ErrorCode;
use crate::frame::Rect;
use crate::screenshot::{save_annotated_screenshot, ScreenshotOptions};
use crate::time::MediaDuration;

const EVENT_QUEUE_CAPACITY: usize = 4096;

/// C mirror of [`EngineConfig`] with scalar enums and optional NUL-terminated UTF-8 strings.
/// Callers MUST call `rsre_config_init` before modifying fields.
#[repr(C)]
pub struct RsreConfig {
    pub struct_size: u32,
    pub output_path: *const c_char,
    pub container: i32,
    pub capture_kind: i32,
    pub width: u32,
    pub height: u32,
    pub display_id: u32,
    pub window_id: u64,
    pub region_x: i32,
    pub region_y: i32,
    pub region_w: u32,
    pub region_h: u32,
    pub has_region: i32,
    pub display_name: *const c_char,
    pub fps: u32,
    pub bitrate_bps: u32,
    pub keyframe_ms: u32,
    pub cursor: i32,
    pub queue_capacity: i32,
    pub overflow_policy: i32,
    pub max_frame_age_ms: u32,
    pub mp4_mode: i32,
    pub fragment_ms: u32,
    pub interleave_ms: u32,
    pub audio_mode: i32,
    pub sample_rate: u32,
    pub channels: i32,
    pub aec: i32,
    pub separate_tracks: i32,
    pub system_gain: f32,
    pub microphone_gain: f32,
    pub segment_max_ms: u64,
    pub segment_max_bytes: u64,
    pub title: *const c_char,
    pub log_level: i32,
    pub log_file: *const c_char,
    pub log_sensitive: i32,
    pub diagnostics_dir: *const c_char,
}

/// C mirror of the recording summary returned by `rsre_engine_stop`.
#[repr(C)]
#[derive(Default, Clone, Copy)]
pub struct RsreSummary {
    pub frames_encoded: u64,
    pub duration_ms: u64,
    pub frames_dropped: u64,
    pub bytes_written: u64,
    pub segments: u64,
    pub error_code: i32,
}

impl Default for RsreConfig {
    fn default() -> Self {
        Self {
            struct_size: std::mem::size_of::<Self>() as u32,
            output_path: std::ptr::null(),
            container: 0,
            capture_kind: 0,
            width: 0,
            height: 0,
            display_id: 0,
            window_id: 0,
            region_x: 0,
            region_y: 0,
            region_w: 0,
            region_h: 0,
            has_region: 0,
            display_name: std::ptr::null(),
            fps: 60,
            bitrate_bps: 8_000_000,
            keyframe_ms: 2000,
            cursor: 0,
            queue_capacity: 3,
            overflow_policy: 0,
            max_frame_age_ms: 100,
            mp4_mode: 0,
            fragment_ms: 500,
            interleave_ms: 200,
            audio_mode: 0,
            sample_rate: 48_000,
            channels: 2,
            aec: 0,
            separate_tracks: 0,
            system_gain: 1.0,
            microphone_gain: 1.0,
            segment_max_ms: 0,
            segment_max_bytes: 0,
            title: std::ptr::null(),
            log_level: 2,
            log_file: std::ptr::null(),
            log_sensitive: 0,
            diagnostics_dir: std::ptr::null(),
        }
    }
}

struct Inner {
    engine: Engine,
    events: Arc<Mutex<VecDeque<String>>>,
}

/// Opaque engine handle exposed to C. Function pointers are not stored, so the handle is Send.
pub struct RsreEngine {
    inner: Mutex<Inner>,
}

thread_local! {
    static LAST_ERROR: RefCell<(i32, CString)> = RefCell::new((
        0,
        CString::new("no error").unwrap_or_default(),
    ));
}

thread_local! {
    static LAST_SCREENSHOT_JSON: RefCell<CString> = RefCell::new(CString::default());
}

fn set_last_error(code: i32, message: &str) {
    LAST_ERROR.with(|slot| {
        let sanitized: String = message
            .chars()
            .map(|c| if c == '\0' { ' ' } else { c })
            .collect();
        *slot.borrow_mut() = (code, CString::new(sanitized).unwrap_or_default());
    });
}

fn clear_last_error() {
    LAST_ERROR.with(|slot| {
        let mut slot = slot.borrow_mut();
        slot.0 = 0;
        if let Ok(s) = CString::new("") {
            slot.1 = s;
        }
    });
}

fn ffi_string_from_ptr<'a>(ptr: *const c_char, what: &str) -> Result<Option<&'a str>, String> {
    if ptr.is_null() {
        return Ok(None);
    }
    // SAFETY: caller guarantees a valid NUL-terminated C string for the duration of the call.
    let cstr = unsafe { CStr::from_ptr(ptr) };
    match cstr.to_str() {
        Ok(s) => Ok(Some(s)),
        Err(_) => Err(format!("{what} is not valid UTF-8")),
    }
}

fn path_from_ptr(ptr: *const c_char, what: &str) -> Result<Option<PathBuf>, String> {
    Ok(ffi_string_from_ptr(ptr, what)?.map(PathBuf::from))
}

fn config_from_c(c: &RsreConfig) -> Result<EngineConfig, String> {
    if c.struct_size != std::mem::size_of::<RsreConfig>() as u32 {
        return Err(format!(
            "rsre_config.struct_size mismatch (got {}, expected {}); call rsre_config_init",
            c.struct_size,
            std::mem::size_of::<RsreConfig>()
        ));
    }
    let mut cfg = EngineConfig::default();
    if let Some(path) = path_from_ptr(c.output_path, "output_path")? {
        if !path.as_os_str().is_empty() {
            cfg.output = path;
        }
    }
    cfg.container = match c.container {
        0 => ContainerFormat::Mp4,
        1 => ContainerFormat::Mkv,
        2 => ContainerFormat::Webm,
        other => return Err(format!("unknown container code {other}")),
    };
    cfg.capture = match c.capture_kind {
        0 => CaptureSource::PrimaryDisplay,
        1 => CaptureSource::Synthetic {
            width: if c.width == 0 { 1280 } else { c.width },
            height: if c.height == 0 { 720 } else { c.height },
            animated: true,
        },
        2 => CaptureSource::Display { id: c.display_id },
        3 => CaptureSource::Window { id: c.window_id },
        4 | 5 => {
            let rect = Rect::new(c.region_x, c.region_y, c.region_w, c.region_h);
            let display = if c.capture_kind == 5 {
                Some(c.display_id)
            } else {
                None
            };
            CaptureSource::Region { display, rect }
        }
        other => return Err(format!("unknown capture_kind {other}")),
    };
    if c.has_region != 0 && c.capture_kind != 4 && c.capture_kind != 5 {
        cfg.capture = CaptureSource::Region {
            display: Some(c.display_id),
            rect: Rect::new(c.region_x, c.region_y, c.region_w, c.region_h),
        };
    }
    cfg.x11_display = ffi_string_from_ptr(c.display_name, "display_name")?.map(str::to_owned);
    cfg.fps = if c.fps == 0 { 60 } else { c.fps };
    cfg.bitrate_bps = if c.bitrate_bps == 0 {
        8_000_000
    } else {
        c.bitrate_bps
    };
    cfg.keyframe_interval = MediaDuration::from_millis(if c.keyframe_ms == 0 {
        2000
    } else {
        c.keyframe_ms as u64
    });
    cfg.cursor = match c.cursor {
        0 => CursorMode::Visible,
        1 => CursorMode::Hidden,
        other => return Err(format!("unknown cursor code {other}")),
    };
    cfg.queue_capacity = if c.queue_capacity <= 0 {
        3
    } else {
        c.queue_capacity as usize
    };
    cfg.overflow_policy = match c.overflow_policy {
        0 => OverflowPolicy::DropOldest,
        1 => OverflowPolicy::CoalesceDirty,
        2 => OverflowPolicy::Backpressure,
        other => return Err(format!("unknown overflow_policy code {other}")),
    };
    cfg.max_frame_age = MediaDuration::from_millis(if c.max_frame_age_ms == 0 {
        100
    } else {
        c.max_frame_age_ms as u64
    });
    cfg.mp4_mode = match c.mp4_mode {
        0 => Mp4Mode::Fragmented,
        1 => Mp4Mode::Faststart,
        other => return Err(format!("unknown mp4_mode code {other}")),
    };
    cfg.fragment_duration = MediaDuration::from_millis(if c.fragment_ms == 0 {
        500
    } else {
        c.fragment_ms as u64
    });
    cfg.max_interleave_delay = MediaDuration::from_millis(if c.interleave_ms == 0 {
        200
    } else {
        c.interleave_ms as u64
    });
    cfg.audio = AudioConfig {
        mode: match c.audio_mode {
            0 => AudioMode::Disabled,
            1 => AudioMode::Synthetic,
            2 => AudioMode::System,
            3 => AudioMode::Microphone,
            4 => AudioMode::SystemAndMicrophone,
            other => return Err(format!("unknown audio_mode code {other}")),
        },
        codec: AudioCodec::PcmS16Le,
        sample_rate: if c.sample_rate == 0 {
            48_000
        } else {
            c.sample_rate
        },
        channels: if c.channels <= 0 {
            2
        } else {
            c.channels as u16
        },
        system_gain: c.system_gain,
        microphone_gain: c.microphone_gain,
        aec: c.aec != 0,
        separate_tracks: c.separate_tracks != 0,
        system_device: None,
        microphone_device: None,
    };
    let max_duration = (c.segment_max_ms > 0).then(|| MediaDuration::from_millis(c.segment_max_ms));
    let max_bytes = (c.segment_max_bytes > 0).then_some(c.segment_max_bytes);
    cfg.segment = SegmentConfig {
        enabled: max_duration.is_some() || max_bytes.is_some(),
        max_duration,
        max_bytes,
    };
    cfg.title = ffi_string_from_ptr(c.title, "title")?.map(str::to_owned);
    cfg.log_level = match c.log_level {
        0 => LogLevel::Error,
        1 => LogLevel::Warn,
        2 => LogLevel::Info,
        3 => LogLevel::Debug,
        4 => LogLevel::Trace,
        other => return Err(format!("unknown log_level code {other}")),
    };
    cfg.log_file = path_from_ptr(c.log_file, "log_file")?;
    cfg.log_sensitive = c.log_sensitive != 0;
    cfg.diagnostics_dir = path_from_ptr(c.diagnostics_dir, "diagnostics_dir")?;
    // Explicitly pin the only self-developed codec/profile in this build.
    cfg.video_codec = VideoCodec::H264;
    cfg.profile = VideoProfile::Baseline;
    cfg.encoder = EncoderPreference::Auto;
    Ok(cfg)
}

/// Engine states exposed across the C ABI (mirrors RSRE_STATE_* in include/rsre.h).
#[repr(i32)]
pub enum FfiState {
    Idle = 0,
    Recording = 1,
    Paused = 2,
    Stopping = 3,
    Error = 4,
}

fn state_code(state: EngineState) -> i32 {
    match state {
        EngineState::Idle => FfiState::Idle as i32,
        EngineState::Recording => FfiState::Recording as i32,
        EngineState::Paused => FfiState::Paused as i32,
        EngineState::Stopping => FfiState::Stopping as i32,
        EngineState::Error => FfiState::Error as i32,
    }
}

fn summary_json(summary: &RecordingSummary) -> String {
    let paths = summary
        .segment_paths
        .iter()
        .map(|p| crate::config::json_string(&p.to_string_lossy()))
        .collect::<Vec<_>>()
        .join(",");
    let metrics = summary
        .metrics
        .as_ref()
        .map(|m| m.to_json())
        .unwrap_or_else(|| "null".to_owned());
    format!(
        "{{\"frames_encoded\":{},\"duration_ms\":{},\"frames_dropped\":{},\"bytes_written\":{},\"segments\":{},\"segment_paths\":[{}],\"metrics\":{}}}",
        summary.frames_encoded,
        summary.duration.as_millis(),
        summary.frames_dropped,
        summary.bytes_written,
        summary.segments,
        paths,
        metrics
    )
}

fn write_c_string(value: &str, buf: *mut c_char, cap: usize) -> i64 {
    let bytes = value.as_bytes();
    let required = bytes.len() + 1;
    if buf.is_null() || cap < required {
        return -(required as i64);
    }
    // SAFETY: buf is caller-provided writable memory of at least `cap` bytes; required <= cap.
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), buf as *mut u8, bytes.len());
        *buf.add(bytes.len()) = 0;
    }
    required as i64
}

unsafe fn engine_ref<'a>(engine: *mut RsreEngine) -> Result<&'a RsreEngine, i32> {
    if engine.is_null() {
        set_last_error(-1, "engine handle is NULL");
        Err(-1)
    } else {
        Ok(&*engine)
    }
}

fn with_engine<F>(engine: *mut RsreEngine, f: F) -> i32
where
    F: FnOnce(&mut Inner) -> Result<(), crate::error::RsreError>,
{
    match catch_unwind(AssertUnwindSafe(|| {
        let engine = match unsafe { engine_ref(engine) } {
            Ok(e) => e,
            Err(code) => return code,
        };
        let mut guard = match engine.inner.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        match f(&mut guard) {
            Ok(()) => {
                clear_last_error();
                0
            }
            Err(e) => {
                set_last_error(e.code().number() as i32, &e.to_string());
                e.code().number() as i32
            }
        }
    })) {
        Ok(status) => status,
        Err(_) => {
            set_last_error(-1, "internal panic caught at FFI boundary");
            -1
        }
    }
}

/// Fill a config with defaults. Returns 0 on success, -1 if `cfg` is NULL.
#[no_mangle]
pub extern "C" fn rsre_config_init(cfg: *mut RsreConfig) -> i32 {
    if cfg.is_null() {
        set_last_error(-1, "cfg is NULL");
        return -1;
    }
    // SAFETY: non-null pointer to caller-owned writable RsreConfig.
    unsafe {
        cfg.write(RsreConfig::default());
    }
    0
}

/// Crate version string (static storage, never NULL).
#[no_mangle]
pub extern "C" fn rsre_version() -> *const c_char {
    concat!(env!("CARGO_PKG_VERSION"), "\0").as_ptr() as *const c_char
}

/// Create an engine from a config. Returns NULL on invalid config/arguments; inspect
/// `rsre_last_error_code` / `rsre_last_error_message`.
#[no_mangle]
pub extern "C" fn rsre_engine_create(cfg: *const RsreConfig) -> *mut RsreEngine {
    match catch_unwind(AssertUnwindSafe(|| {
        if cfg.is_null() {
            set_last_error(ErrorCode::InvalidConfig.number() as i32, "cfg is NULL");
            return std::ptr::null_mut();
        }
        // SAFETY: caller passes a valid RsreConfig pointer for the duration of the call.
        let c = unsafe { &*cfg };
        let engine_cfg = match config_from_c(c) {
            Ok(cfg) => cfg,
            Err(msg) => {
                set_last_error(ErrorCode::InvalidConfig.number() as i32, &msg);
                return std::ptr::null_mut();
            }
        };
        let engine = match Engine::new(engine_cfg) {
            Ok(e) => e,
            Err(e) => {
                set_last_error(e.code().number() as i32, &e.to_string());
                return std::ptr::null_mut();
            }
        };
        let events: Arc<Mutex<VecDeque<String>>> = Arc::new(Mutex::new(VecDeque::new()));
        let queue = Arc::clone(&events);
        engine.subscribe(move |event| {
            let json = event.to_json();
            let mut q = queue.lock().unwrap_or_else(|e| e.into_inner());
            if q.len() >= EVENT_QUEUE_CAPACITY {
                q.pop_front();
            }
            q.push_back(json);
        });
        clear_last_error();
        Box::into_raw(Box::new(RsreEngine {
            inner: Mutex::new(Inner { engine, events }),
        }))
    })) {
        Ok(ptr) => ptr,
        Err(_) => {
            set_last_error(-1, "internal panic caught at FFI boundary");
            std::ptr::null_mut()
        }
    }
}

/// Destroy an engine created by `rsre_engine_create`. NULL is ignored. Stops an active
/// recording first (Drop calls stop within its bounded stop budget).
#[no_mangle]
pub extern "C" fn rsre_engine_destroy(engine: *mut RsreEngine) {
    if engine.is_null() {
        return;
    }
    let _ = catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: pointer was created by Box::into_raw in rsre_engine_create and is destroyed once.
        drop(unsafe { Box::from_raw(engine) });
    }));
}

/// Start recording. Returns 0 or a positive ErrorCode.
#[no_mangle]
pub extern "C" fn rsre_engine_start(engine: *mut RsreEngine) -> i32 {
    with_engine(engine, |inner| inner.engine.start())
}

/// Pause an active recording (idempotent when already paused).
#[no_mangle]
pub extern "C" fn rsre_engine_pause(engine: *mut RsreEngine) -> i32 {
    with_engine(engine, |inner| inner.engine.pause())
}

/// Resume a paused recording (idempotent when already recording).
#[no_mangle]
pub extern "C" fn rsre_engine_resume(engine: *mut RsreEngine) -> i32 {
    with_engine(engine, |inner| inner.engine.resume())
}

/// Stop recording, finalize the output and fill `out` (if non-NULL). Returns 0 on success or
/// a positive ErrorCode; on error the output file has still been finalized best-effort.
#[no_mangle]
pub extern "C" fn rsre_engine_stop(engine: *mut RsreEngine, out: *mut RsreSummary) -> i32 {
    match catch_unwind(AssertUnwindSafe(|| {
        let engine = match unsafe { engine_ref(engine) } {
            Ok(e) => e,
            Err(code) => return code,
        };
        let mut guard = match engine.inner.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        match guard.engine.stop() {
            Ok(summary) => {
                if !out.is_null() {
                    // SAFETY: non-null caller-provided output struct.
                    unsafe {
                        out.write(RsreSummary {
                            frames_encoded: summary.frames_encoded,
                            duration_ms: summary.duration.as_millis(),
                            frames_dropped: summary.frames_dropped,
                            bytes_written: summary.bytes_written,
                            segments: summary.segments,
                            error_code: 0,
                        });
                    }
                }
                clear_last_error();
                0
            }
            Err(e) => {
                if !out.is_null() {
                    // SAFETY: non-null caller-provided output struct.
                    unsafe {
                        out.write(RsreSummary {
                            error_code: e.code().number() as i32,
                            ..RsreSummary::default()
                        });
                    }
                }
                set_last_error(e.code().number() as i32, &e.to_string());
                e.code().number() as i32
            }
        }
    })) {
        Ok(status) => status,
        Err(_) => {
            set_last_error(-1, "internal panic caught at FFI boundary");
            -1
        }
    }
}

/// Current state: 0 idle, 1 recording, 2 paused, 3 stopping, 4 error; -1 if `engine` is NULL.
#[no_mangle]
pub extern "C" fn rsre_engine_state(engine: *mut RsreEngine) -> i32 {
    catch_unwind(AssertUnwindSafe(|| {
        let engine = match unsafe { engine_ref(engine) } {
            Ok(e) => e,
            Err(code) => return code,
        };
        let guard = match engine.inner.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        state_code(guard.engine.state())
    }))
    .unwrap_or(-1)
}

/// Write the current metrics snapshot as JSON. See module docs for the return convention.
#[no_mangle]
pub extern "C" fn rsre_engine_metrics_json(
    engine: *mut RsreEngine,
    buf: *mut c_char,
    cap: usize,
) -> i64 {
    catch_unwind(AssertUnwindSafe(|| {
        let engine = match unsafe { engine_ref(engine) } {
            Ok(e) => e,
            Err(_) => return -1,
        };
        let guard = match engine.inner.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        let json = guard.engine.metrics_snapshot().to_json();
        write_c_string(&json, buf, cap)
    }))
    .unwrap_or(-1)
}

/// Write the most recent recording summary as JSON (`null` if never stopped).
#[no_mangle]
pub extern "C" fn rsre_engine_last_summary_json(
    engine: *mut RsreEngine,
    buf: *mut c_char,
    cap: usize,
) -> i64 {
    catch_unwind(AssertUnwindSafe(|| {
        let engine = match unsafe { engine_ref(engine) } {
            Ok(e) => e,
            Err(_) => return -1,
        };
        let guard = match engine.inner.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        let json = guard
            .engine
            .last_summary()
            .map(summary_json)
            .unwrap_or_else(|| "null".to_owned());
        write_c_string(&json, buf, cap)
    }))
    .unwrap_or(-1)
}

/// Poll one queued event JSON. Returns 1 if an event was written, 0 if the queue is empty,
/// negative on error (`-required` if the buffer is too small).
#[no_mangle]
pub extern "C" fn rsre_engine_poll_event(
    engine: *mut RsreEngine,
    buf: *mut c_char,
    cap: usize,
) -> i64 {
    catch_unwind(AssertUnwindSafe(|| {
        let engine = match unsafe { engine_ref(engine) } {
            Ok(e) => e,
            Err(_) => return -1,
        };
        let (event, written) = {
            let guard = match engine.inner.lock() {
                Ok(g) => g,
                Err(poisoned) => poisoned.into_inner(),
            };
            let event = guard
                .events
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .pop_front();
            match event {
                Some(ev) => {
                    let written = write_c_string(&ev, buf, cap);
                    (Some(ev), written)
                }
                None => (None, 0),
            }
        };
        if event.is_none() {
            return 0;
        }
        if written < 0 {
            // Put the event back so callers can retry with a larger buffer.
            let guard = match engine.inner.lock() {
                Ok(g) => g,
                Err(poisoned) => poisoned.into_inner(),
            };
            guard
                .events
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push_front(event.unwrap_or_default());
            return written;
        }
        1
    }))
    .unwrap_or(-1)
}

/// Export a diagnostics bundle into `dir`. Returns 0 or a positive ErrorCode.
#[no_mangle]
pub extern "C" fn rsre_engine_export_diagnostics(
    engine: *mut RsreEngine,
    dir: *const c_char,
) -> i32 {
    catch_unwind(AssertUnwindSafe(|| {
        let engine = match unsafe { engine_ref(engine) } {
            Ok(e) => e,
            Err(code) => return code,
        };
        let dir = match path_from_ptr(dir, "dir") {
            Ok(Some(d)) => d,
            Ok(None) => {
                set_last_error(ErrorCode::InvalidConfig.number() as i32, "dir is NULL");
                return ErrorCode::InvalidConfig.number() as i32;
            }
            Err(msg) => {
                set_last_error(ErrorCode::InvalidConfig.number() as i32, &msg);
                return ErrorCode::InvalidConfig.number() as i32;
            }
        };
        let guard = match engine.inner.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        match guard.engine.export_diagnostics(Path::new(&dir)) {
            Ok(_) => {
                clear_last_error();
                0
            }
            Err(e) => {
                set_last_error(e.code().number() as i32, &e.to_string());
                e.code().number() as i32
            }
        }
    }))
    .unwrap_or(-1)
}

fn screenshot_common(
    cfg: *const RsreConfig,
    output_path: *const c_char,
    timeout_ms: u32,
    jpeg_quality: i32,
    annotations: &[Annotation],
) -> i32 {
    catch_unwind(AssertUnwindSafe(|| {
        if cfg.is_null() {
            set_last_error(ErrorCode::InvalidConfig.number() as i32, "cfg is NULL");
            return ErrorCode::InvalidConfig.number() as i32;
        }
        let Some(path) = path_from_ptr(output_path, "output_path").ok().flatten() else {
            set_last_error(
                ErrorCode::InvalidConfig.number() as i32,
                "output_path must be a valid non-NULL UTF-8 path",
            );
            return ErrorCode::InvalidConfig.number() as i32;
        };
        if path.as_os_str().is_empty() {
            set_last_error(
                ErrorCode::InvalidConfig.number() as i32,
                "output_path must not be empty",
            );
            return ErrorCode::InvalidConfig.number() as i32;
        }
        let mut engine_cfg = match config_from_c(unsafe { &*cfg }) {
            Ok(cfg) => cfg,
            Err(msg) => {
                set_last_error(ErrorCode::InvalidConfig.number() as i32, &msg);
                return ErrorCode::InvalidConfig.number() as i32;
            }
        };
        engine_cfg.output = PathBuf::from("rsre-screenshot-mode");
        let timeout = if timeout_ms == 0 {
            MediaDuration::from_secs(5)
        } else {
            MediaDuration::from_millis(timeout_ms as u64)
        };
        if timeout.as_nanos() > 60_000_000_000 {
            set_last_error(
                ErrorCode::InvalidConfig.number() as i32,
                "timeout_ms must be in 1..=60000",
            );
            return ErrorCode::InvalidConfig.number() as i32;
        }
        let quality = if jpeg_quality == 0 { 90 } else { jpeg_quality };
        if !(1..=100).contains(&quality) {
            set_last_error(
                ErrorCode::InvalidConfig.number() as i32,
                "jpeg_quality must be in 1..=100",
            );
            return ErrorCode::InvalidConfig.number() as i32;
        }
        let options = ScreenshotOptions {
            timeout,
            jpeg_quality: quality as u8,
            font_path: None,
        };
        match save_annotated_screenshot(&engine_cfg, &path, &options, annotations) {
            Ok(summary) => {
                let sanitized: String = summary
                    .to_json()
                    .chars()
                    .map(|c| if c == '\0' { ' ' } else { c })
                    .collect();
                LAST_SCREENSHOT_JSON.with(|slot| {
                    *slot.borrow_mut() = CString::new(sanitized).unwrap_or_default();
                });
                clear_last_error();
                0
            }
            Err(e) => {
                set_last_error(e.code().number() as i32, &e.to_string());
                e.code().number() as i32
            }
        }
    }))
    .unwrap_or(-1)
}

/// Capture and save one screenshot (PNG/JPEG/BMP selected by `output_path` extension).
///
/// `timeout_ms` 0 uses the 5000 ms default (allowed 1..=60000).
/// `jpeg_quality` 0 uses the 90 default (allowed 1..=100).
/// Returns 0 or a positive ErrorCode; on success `rsre_screenshot_last_summary_json` holds the result.
#[no_mangle]
pub extern "C" fn rsre_screenshot(
    cfg: *const RsreConfig,
    output_path: *const c_char,
    timeout_ms: u32,
    jpeg_quality: i32,
) -> i32 {
    screenshot_common(cfg, output_path, timeout_ms, jpeg_quality, &[])
}

/// Capture one screenshot and rasterize `ops_text` (one annotation per line, same syntax as the
/// CLI `--op` value) before saving. Returns 0 or a positive ErrorCode; summary JSON is stored in
/// the same thread-local slot as `rsre_screenshot`.
#[no_mangle]
pub extern "C" fn rsre_annotate_screenshot(
    cfg: *const RsreConfig,
    output_path: *const c_char,
    timeout_ms: u32,
    jpeg_quality: i32,
    ops_text: *const c_char,
) -> i32 {
    if ops_text.is_null() {
        set_last_error(ErrorCode::InvalidConfig.number() as i32, "ops_text is NULL");
        return ErrorCode::InvalidConfig.number() as i32;
    }
    let text = match catch_unwind(AssertUnwindSafe(|| {
        unsafe { std::ffi::CStr::from_ptr(ops_text) }
            .to_str()
            .map(str::to_owned)
    })) {
        Ok(Ok(text)) => text,
        Ok(Err(_)) => {
            set_last_error(
                ErrorCode::InvalidConfig.number() as i32,
                "ops_text must be valid UTF-8",
            );
            return ErrorCode::InvalidConfig.number() as i32;
        }
        Err(_) => return -1,
    };
    let mut annotations = Vec::new();
    for (index, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        match Annotation::parse(line) {
            Ok(op) => annotations.push(op),
            Err(e) => {
                set_last_error(
                    ErrorCode::InvalidConfig.number() as i32,
                    &format!("annotation line {}: {e}", index + 1),
                );
                return ErrorCode::InvalidConfig.number() as i32;
            }
        }
    }
    if annotations.is_empty() {
        set_last_error(
            ErrorCode::InvalidConfig.number() as i32,
            "ops_text must contain at least one annotation",
        );
        return ErrorCode::InvalidConfig.number() as i32;
    }
    screenshot_common(cfg, output_path, timeout_ms, jpeg_quality, &annotations)
}

/// Write the JSON summary of the last successful `rsre_screenshot` on this thread (`{}` before
/// any screenshot). Uses the module string return convention.
#[no_mangle]
pub extern "C" fn rsre_screenshot_last_summary_json(buf: *mut c_char, cap: usize) -> i64 {
    catch_unwind(AssertUnwindSafe(|| {
        LAST_SCREENSHOT_JSON.with(|slot| {
            let guard = slot.borrow();
            let text = if guard.as_bytes().is_empty() {
                "{}"
            } else {
                guard.to_str().unwrap_or("{}")
            };
            write_c_string(text, buf, cap)
        })
    }))
    .unwrap_or(-1)
}

/// Last error code on the calling thread (0 after the last successful call).
#[no_mangle]
pub extern "C" fn rsre_last_error_code() -> i32 {
    LAST_ERROR.with(|slot| slot.borrow().0)
}

/// Last error message on the calling thread (static thread-local storage; valid until the next
/// FFI call on the same thread).
#[no_mangle]
pub extern "C" fn rsre_last_error_message() -> *const c_char {
    LAST_ERROR.with(|slot| slot.borrow().1.as_ptr())
}

/// Map an ErrorCode number to a static canonical name. Unknown codes return "UNKNOWN".
#[no_mangle]
pub extern "C" fn rsre_error_name(code: i32) -> *const c_char {
    let name: &'static str = match code as u32 {
        1000 => "INVALID_CONFIG\0",
        1001 => "CAPTURE_UNAVAILABLE\0",
        1002 => "PERMISSION_DENIED\0",
        1003 => "SOURCE_NOT_FOUND\0",
        1004 => "DEVICE_LOST\0",
        1005 => "TIMEOUT\0",
        1006 => "BACKEND_UNSUPPORTED\0",
        1007 => "INVALID_REGION\0",
        2000 => "ENCODER_UNSUPPORTED\0",
        2001 => "ENCODER_INIT\0",
        2002 => "ENCODER_FAILED\0",
        3000 => "MUX_UNSUPPORTED\0",
        3001 => "MUX_IO\0",
        3002 => "MUX_INVALID_TRACK\0",
        3003 => "MUX_FINALIZED\0",
        3004 => "DISK_FULL\0",
        4000 => "INVALID_STATE\0",
        4001 => "ALREADY_STARTED\0",
        4002 => "NOT_STARTED\0",
        4003 => "STOP_TIMEOUT\0",
        5000 => "AUDIO_UNAVAILABLE\0",
        5001 => "AUDIO_FORMAT\0",
        6000 => "INVALID_FRAME\0",
        7000 => "IO\0",
        9000 => "INTERNAL\0",
        _ => "UNKNOWN\0",
    };
    name.as_ptr() as *const c_char
}
