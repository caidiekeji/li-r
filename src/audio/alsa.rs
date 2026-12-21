//! Raw ALSA PCM capture over libasound loaded at runtime with `dlopen`/`dlsym`.
//!
//! No third-party crate is used. The library is resolved at runtime so builds and headless
//! machines without libasound still work; capture attempts return `AudioUnavailable` with a
//! clear diagnosis when the library or device is missing.

use std::ffi::{CStr, CString};
use std::os::raw::{c_char, c_int, c_uint, c_ulong, c_void};
use std::sync::OnceLock;

use crate::audio::{AudioCapture, AudioCaptureConfig, AudioChunk};
use crate::error::{ErrorCode, Result, RsreError};
use crate::time::MediaTime;

const RTLD_NOW: c_int = 2;
const SND_PCM_STREAM_CAPTURE: c_int = 1;
const SND_PCM_NONBLOCK: c_int = 1;
const ALSA_EAGAIN: c_int = 11;
const SND_PCM_FORMAT_S16_LE: c_int = 2;
const SND_PCM_ACCESS_RW_INTERLEAVED: c_int = 0;

#[link(name = "dl")]
extern "C" {
    fn dlopen(filename: *const c_char, flag: c_int) -> *mut c_void;
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
    fn dlerror() -> *const c_char;
}

struct AlsaApi {
    /// Kept loaded for process lifetime; symbols remain valid as long as handle is open.
    _handle: *mut c_void,
    open: unsafe extern "C" fn(*mut *mut c_void, *const c_char, c_int, c_int) -> c_int,
    set_params:
        unsafe extern "C" fn(*mut c_void, c_int, c_int, c_uint, c_uint, c_int, c_uint) -> c_int,
    readi: unsafe extern "C" fn(*mut c_void, *mut c_void, c_ulong) -> isize,
    recover: unsafe extern "C" fn(*mut c_void, c_int, c_int) -> c_int,
    close: unsafe extern "C" fn(*mut c_void) -> c_int,
    strerror: unsafe extern "C" fn(c_int) -> *const c_char,
}

// SAFETY: the function pointers are immutable after initialization and libasound's PCM API is
// thread-safe when each thread uses its own `snd_pcm_t` handle, which AlsaCapture guarantees.
unsafe impl Send for AlsaApi {}
unsafe impl Sync for AlsaApi {}

static ALSA_API: OnceLock<std::result::Result<AlsaApi, String>> = OnceLock::new();

unsafe fn resolve_symbol(
    handle: *mut c_void,
    name: &str,
) -> std::result::Result<*mut c_void, String> {
    let cname = CString::new(name).map_err(|_| format!("invalid symbol name {name}"))?;
    // SAFETY: `handle` is a live dlopen handle and `cname` is NUL-terminated.
    let ptr = unsafe { dlsym(handle, cname.as_ptr()) };
    if ptr.is_null() {
        // SAFETY: dlerror returns a valid NUL-terminated string or null.
        let msg = unsafe {
            let e = dlerror();
            if e.is_null() {
                format!("symbol {name} not found")
            } else {
                CStr::from_ptr(e).to_string_lossy().into_owned()
            }
        };
        Err(msg)
    } else {
        Ok(ptr)
    }
}

fn load_api() -> std::result::Result<&'static AlsaApi, String> {
    let result =
        ALSA_API.get_or_init(|| {
            let libname =
                CString::new("libasound.so.2").map_err(|_| "bad library name".to_owned())?;
            // SAFETY: `libname` is NUL-terminated; handle is checked for null below.
            let handle = unsafe { dlopen(libname.as_ptr(), RTLD_NOW) };
            if handle.is_null() {
                // SAFETY: dlerror returns a valid string or null.
                let msg = unsafe {
                    let e = dlerror();
                    if e.is_null() {
                        "libasound.so.2 could not be loaded".to_owned()
                    } else {
                        CStr::from_ptr(e).to_string_lossy().into_owned()
                    }
                };
                return Err(msg);
            }
            // SAFETY: each symbol pointer is checked for null and transmuted to the exact C signature
            // declared by ALSA's public headers (snd_pcm_open, snd_pcm_set_params, etc.).
            unsafe {
                let open = resolve_symbol(handle, "snd_pcm_open")?;
                let set_params = resolve_symbol(handle, "snd_pcm_set_params")?;
                let readi = resolve_symbol(handle, "snd_pcm_readi")?;
                let recover = resolve_symbol(handle, "snd_pcm_recover")?;
                let close = resolve_symbol(handle, "snd_pcm_close")?;
                let strerror = resolve_symbol(handle, "snd_strerror")?;
                Ok(AlsaApi {
                    _handle: handle,
                    open: std::mem::transmute::<
                        *mut c_void,
                        unsafe extern "C" fn(
                            *mut *mut c_void,
                            *const c_char,
                            c_int,
                            c_int,
                        ) -> c_int,
                    >(open),
                    set_params: std::mem::transmute::<
                        *mut c_void,
                        unsafe extern "C" fn(
                            *mut c_void,
                            c_int,
                            c_int,
                            c_uint,
                            c_uint,
                            c_int,
                            c_uint,
                        ) -> c_int,
                    >(set_params),
                    readi: std::mem::transmute::<
                        *mut c_void,
                        unsafe extern "C" fn(*mut c_void, *mut c_void, c_ulong) -> isize,
                    >(readi),
                    recover: std::mem::transmute::<
                        *mut c_void,
                        unsafe extern "C" fn(*mut c_void, c_int, c_int) -> c_int,
                    >(recover),
                    close: std::mem::transmute::<
                        *mut c_void,
                        unsafe extern "C" fn(*mut c_void) -> c_int,
                    >(close),
                    strerror: std::mem::transmute::<
                        *mut c_void,
                        unsafe extern "C" fn(c_int) -> *const c_char,
                    >(strerror),
                })
            }
        });
    result.as_ref().map_err(|e| e.clone())
}

fn error_text(api: &AlsaApi, err: c_int) -> String {
    // SAFETY: snd_strerror returns a static NUL-terminated string for any error code.
    unsafe {
        let p = (api.strerror)(err);
        if p.is_null() {
            format!("alsa error {err}")
        } else {
            CStr::from_ptr(p).to_string_lossy().into_owned()
        }
    }
}

struct PcmHandle {
    api: &'static AlsaApi,
    ptr: *mut c_void,
}

impl Drop for PcmHandle {
    fn drop(&mut self) {
        // SAFETY: ptr was returned by snd_pcm_open and is closed exactly once here.
        unsafe {
            (self.api.close)(self.ptr);
        }
    }
}

// SAFETY: the handle is exclusively owned and only used from the thread that reads from it.
unsafe impl Send for PcmHandle {}

pub struct AlsaCapture {
    configured: Option<AudioCaptureConfig>,
    pcm: Option<PcmHandle>,
    started: bool,
    frames_captured: u64,
}

impl AlsaCapture {
    pub fn new() -> Self {
        Self {
            configured: None,
            pcm: None,
            started: false,
            frames_captured: 0,
        }
    }
}

impl Default for AlsaCapture {
    fn default() -> Self {
        Self::new()
    }
}

impl AudioCapture for AlsaCapture {
    fn name(&self) -> &'static str {
        "alsa-pcm"
    }

    fn configure(&mut self, config: &AudioCaptureConfig) -> Result<()> {
        config.validate()?;
        self.configured = Some(config.clone());
        Ok(())
    }

    fn start(&mut self) -> Result<()> {
        if self.started {
            return Err(RsreError::audio(
                ErrorCode::AlreadyStarted,
                "ALSA capture already started",
            ));
        }
        let cfg = self.configured.clone().ok_or_else(|| {
            RsreError::audio(
                ErrorCode::InvalidState,
                "ALSA capture must be configured before start",
            )
        })?;
        let api = load_api().map_err(|e| {
            RsreError::audio(
                ErrorCode::AudioUnavailable,
                format!("libasound.so.2 is unavailable: {e}"),
            )
        })?;
        let device = cfg.device.clone().unwrap_or_else(|| "default".to_owned());
        let cdev = CString::new(device.clone())
            .map_err(|_| RsreError::config("ALSA device name contains an interior NUL byte"))?;
        let mut ptr: *mut c_void = std::ptr::null_mut();
        // Non-blocking open keeps capture_chunk from blocking the engine's stop path when the
        // device is silent or suspended; callers poll at the engine's chunk cadence.
        // SAFETY: cdev is NUL-terminated, stream is capture, ptr is a valid out pointer.
        let rc = unsafe {
            (api.open)(
                &mut ptr,
                cdev.as_ptr(),
                SND_PCM_STREAM_CAPTURE,
                SND_PCM_NONBLOCK,
            )
        };
        if rc < 0 || ptr.is_null() {
            return Err(RsreError::audio(
                ErrorCode::AudioUnavailable,
                format!(
                    "cannot open ALSA capture device '{device}': {}",
                    error_text(api, rc)
                ),
            ));
        }
        // SAFETY: ptr is a valid opened PCM handle; parameters match ALSA's public API.
        let rc = unsafe {
            (api.set_params)(
                ptr,
                SND_PCM_FORMAT_S16_LE,
                SND_PCM_ACCESS_RW_INTERLEAVED,
                cfg.channels as c_uint,
                cfg.sample_rate as c_uint,
                1,
                20_000,
            )
        };
        if rc < 0 {
            let msg = error_text(api, rc);
            // SAFETY: close the handle opened above on error.
            unsafe {
                (api.close)(ptr);
            }
            return Err(RsreError::audio(
                ErrorCode::AudioFormat,
                format!(
                    "cannot configure ALSA device '{device}' ({} Hz, {} ch): {msg}",
                    cfg.sample_rate, cfg.channels
                ),
            ));
        }
        self.pcm = Some(PcmHandle { api, ptr });
        self.frames_captured = 0;
        self.started = true;
        Ok(())
    }

    fn capture_chunk(&mut self, frames: usize) -> Result<Option<AudioChunk>> {
        if !self.started {
            return Ok(None);
        }
        let cfg = self.configured.as_ref().ok_or_else(|| {
            RsreError::audio(ErrorCode::InvalidState, "ALSA capture is not configured")
        })?;
        let Some(pcm) = self.pcm.as_ref() else {
            return Ok(None);
        };
        let frames = frames.max(1);
        let mut buffer = vec![0i16; frames * cfg.channels as usize];
        // SAFETY: buffer has space for `frames` interleaved frames; pcm.ptr is a valid handle.
        let mut rc = unsafe {
            (pcm.api.readi)(
                pcm.ptr,
                buffer.as_mut_ptr() as *mut c_void,
                frames as c_ulong,
            )
        } as c_int;
        if rc == -ALSA_EAGAIN {
            return Ok(None);
        }
        if rc < 0 {
            // SAFETY: pcm.ptr is valid; recover handles XRUN/suspend for this handle.
            let rec = unsafe { (pcm.api.recover)(pcm.ptr, rc, 1) };
            if rec < 0 {
                return Err(RsreError::audio(
                    ErrorCode::DeviceLost,
                    format!(
                        "ALSA capture failed and could not recover: {}",
                        error_text(pcm.api, rc)
                    ),
                ));
            }
            // SAFETY: retry after recovery with the same valid buffer and handle.
            rc = unsafe {
                (pcm.api.readi)(
                    pcm.ptr,
                    buffer.as_mut_ptr() as *mut c_void,
                    frames as c_ulong,
                )
            } as c_int;
            if rc == -ALSA_EAGAIN {
                return Ok(None);
            }
            if rc < 0 {
                return Err(RsreError::audio(
                    ErrorCode::DeviceLost,
                    format!(
                        "ALSA capture failed after recovery: {}",
                        error_text(pcm.api, rc)
                    ),
                ));
            }
        }
        let got = rc as usize;
        buffer.truncate(got * cfg.channels as usize);
        let pts = MediaTime::from_nanos(
            (self.frames_captured as u128 * 1_000_000_000u128 / cfg.sample_rate as u128) as u64,
        );
        self.frames_captured = self.frames_captured.saturating_add(got as u64);
        Ok(Some(AudioChunk {
            pts,
            sample_rate: cfg.sample_rate,
            channels: cfg.channels,
            samples: buffer,
        }))
    }

    fn stop(&mut self) -> Result<()> {
        self.pcm = None;
        self.started = false;
        Ok(())
    }
}
