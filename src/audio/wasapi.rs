//! Native Windows audio capture using WASAPI shared mode (raw COM FFI, no third-party crates).
//!
//! Supports the default render endpoint in loopback mode (`system`) and the default capture
//! endpoint (`microphone`). Frames are decoded from the endpoint mix format into interleaved
//! S16LE; the engine's `conform_chunk` resamples/channel-converts to the requested output format.

use std::ffi::c_void;
use std::ptr;
use std::time::{Duration, Instant};

use crate::audio::{AudioCapture, AudioCaptureConfig, AudioChunk};
use crate::error::{ErrorCode, Result, RsreError};
use crate::time::MediaTime;

type Hr = i32;
type Handle = *mut c_void;

const CLSCTX_ALL: u32 = 23;
const COINIT_MULTITHREADED: u32 = 0x0;
const E_DATAFLOW_RENDER: i32 = 0;
const E_DATAFLOW_CAPTURE: i32 = 1;
const E_ROLE_CONSOLE: i32 = 0;
const AUDCLNT_SHAREMODE_SHARED: i32 = 0;
const AUDCLNT_STREAMFLAGS_LOOPBACK: u32 = 0x0002_0000;
const AUDCLNT_BUFFERFLAGS_SILENT: u32 = 0x2;
const WAVE_FORMAT_PCM: u16 = 1;
const WAVE_FORMAT_IEEE_FLOAT: u16 = 3;
const WAVE_FORMAT_EXTENSIBLE: u16 = 0xFFFE;

#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq)]
struct Guid {
    data1: u32,
    data2: u16,
    data3: u16,
    data4: [u8; 8],
}

const fn guid(data1: u32, data2: u16, data3: u16, data4: [u8; 8]) -> Guid {
    Guid {
        data1,
        data2,
        data3,
        data4,
    }
}

const CLSID_MMDEVICE_ENUMERATOR: Guid = guid(
    0xBCDE_0395,
    0xE52F,
    0x467C,
    [0x8E, 0x3D, 0xC4, 0x57, 0x92, 0x91, 0x69, 0x2E],
);
const IID_IMMDEVICE_ENUMERATOR: Guid = guid(
    0xA956_64D2,
    0x9614,
    0x4F35,
    [0xA7, 0x46, 0xDE, 0x8D, 0xB6, 0x36, 0x17, 0xE6],
);
const IID_IAUDIO_CLIENT: Guid = guid(
    0x1CB9_AD4C,
    0xDBFA,
    0x4C32,
    [0xB1, 0x78, 0xC2, 0xF5, 0x68, 0xA7, 0x03, 0xB2],
);
const IID_IAUDIO_CAPTURE_CLIENT: Guid = guid(
    0xC8AD_BD64,
    0xE71E,
    0x48A0,
    [0xA4, 0xDE, 0x18, 0x5C, 0x39, 0x5C, 0xD3, 0x17],
);
const KSDATAFORMAT_SUBTYPE_PCM: Guid = guid(
    0x0000_0001,
    0x0000,
    0x0010,
    [0x80, 0x00, 0x00, 0xAA, 0x00, 0x38, 0x9B, 0x71],
);
const KSDATAFORMAT_SUBTYPE_IEEE_FLOAT: Guid = guid(
    0x0000_0003,
    0x0000,
    0x0010,
    [0x80, 0x00, 0x00, 0xAA, 0x00, 0x38, 0x9B, 0x71],
);

#[repr(C)]
struct IUnknownVtbl {
    query_interface: Handle,
    add_ref: Handle,
    release: unsafe extern "system" fn(Handle) -> u32,
}

#[repr(C)]
struct ImmDeviceEnumeratorVtbl {
    base: IUnknownVtbl,
    enum_audio_endpoints: Handle,
    get_default_audio_endpoint: unsafe extern "system" fn(Handle, i32, i32, *mut Handle) -> Hr,
}

#[repr(C)]
struct ImmDeviceVtbl {
    base: IUnknownVtbl,
    activate: unsafe extern "system" fn(Handle, u32, *const Guid, *mut c_void, *mut Handle) -> Hr,
}

#[repr(C)]
struct WaveFormatEx {
    format_tag: u16,
    channels: u16,
    sample_rate: u32,
    avg_bytes_per_sec: u32,
    block_align: u16,
    bits_per_sample: u16,
    cb_size: u16,
}

#[repr(C)]
struct WaveFormatExtensible {
    format: WaveFormatEx,
    valid_bits: u16,
    channel_mask: u32,
    sub_format: Guid,
}

#[repr(C)]
struct IAudioClientVtbl {
    base: IUnknownVtbl,
    initialize:
        unsafe extern "system" fn(Handle, i32, u32, i64, i64, *const c_void, *const Guid) -> Hr,
    get_buffer_size: Handle,
    get_stream_latency: Handle,
    get_current_padding: Handle,
    is_format_supported: Handle,
    get_mix_format: unsafe extern "system" fn(Handle, *mut *mut WaveFormatEx) -> Hr,
    get_device_period: Handle,
    start: unsafe extern "system" fn(Handle) -> Hr,
    stop: unsafe extern "system" fn(Handle) -> Hr,
    reset: Handle,
    set_event_handle: Handle,
    get_service: unsafe extern "system" fn(Handle, *const Guid, *mut Handle) -> Hr,
}

#[repr(C)]
struct IAudioCaptureClientVtbl {
    base: IUnknownVtbl,
    get_buffer: unsafe extern "system" fn(
        Handle,
        *mut *mut u8,
        *mut u32,
        *mut u32,
        *mut u64,
        *mut u64,
    ) -> Hr,
    release_buffer: unsafe extern "system" fn(Handle, u32) -> Hr,
    get_next_packet_size: unsafe extern "system" fn(Handle, *mut u32) -> Hr,
}

#[link(name = "ole32")]
extern "system" {
    fn CoInitializeEx(reserved: *mut c_void, coinit: u32) -> Hr;
    fn CoUninitialize();
    fn CoCreateInstance(
        clsid: *const Guid,
        outer: *mut c_void,
        clsctx: u32,
        iid: *const Guid,
        out: *mut Handle,
    ) -> Hr;
    fn CoTaskMemFree(mem: *mut c_void);
}

unsafe fn vtbl<'a, T>(obj: Handle) -> &'a T {
    let table = *(obj as *const *const T);
    &*table
}

unsafe fn release(obj: &mut Handle) {
    if !obj.is_null() {
        let table = vtbl::<IUnknownVtbl>(*obj);
        (table.release)(*obj);
        *obj = ptr::null_mut();
    }
}

fn hr_error(context: &str, hr: Hr) -> RsreError {
    RsreError::audio(
        ErrorCode::AudioUnavailable,
        format!("{context} failed (HRESULT 0x{:08X})", hr as u32),
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WasapiRole {
    System,
    Microphone,
}

struct FormatInfo {
    tag: u16,
    channels: usize,
    sample_rate: u32,
    block_align: usize,
    bits: u16,
}

pub struct WasapiCapture {
    role: WasapiRole,
    config: Option<AudioCaptureConfig>,
    com_initialized: bool,
    enumerator: Handle,
    device: Handle,
    client: Handle,
    capture: Handle,
    started: bool,
    format: Option<FormatInfo>,
    out_channels: usize,
    pending: Vec<i16>,
    last_output: Instant,
    emitted_frames: u64,
}

// SAFETY: COM pointers are created and used only by the engine's single audio thread; the
// struct is moved into that thread before start() and never shared concurrently.
unsafe impl Send for WasapiCapture {}

impl WasapiCapture {
    pub fn new(role: WasapiRole) -> Self {
        Self {
            role,
            config: None,
            com_initialized: false,
            enumerator: ptr::null_mut(),
            device: ptr::null_mut(),
            client: ptr::null_mut(),
            capture: ptr::null_mut(),
            started: false,
            format: None,
            out_channels: 1,
            pending: Vec::new(),
            last_output: Instant::now(),
            emitted_frames: 0,
        }
    }

    fn release_com(&mut self) {
        // SAFETY: every handle is either null or a live COM interface created in start().
        unsafe {
            if !self.capture.is_null() {
                release(&mut self.capture);
            }
            if !self.client.is_null() {
                if self.started {
                    let table = vtbl::<IAudioClientVtbl>(self.client);
                    let _ = (table.stop)(self.client);
                }
                self.started = false;
                release(&mut self.client);
            }
            if !self.device.is_null() {
                release(&mut self.device);
            }
            if !self.enumerator.is_null() {
                release(&mut self.enumerator);
            }
            if self.com_initialized {
                CoUninitialize();
                self.com_initialized = false;
            }
        }
    }

    fn start_native(&mut self) -> Result<()> {
        // SAFETY: all COM pointers are owned by `self` and released by release_com().
        unsafe {
            let hr = CoInitializeEx(ptr::null_mut(), COINIT_MULTITHREADED);
            if hr < 0 {
                return Err(hr_error("CoInitializeEx", hr));
            }
            self.com_initialized = true;

            let mut enumerator: Handle = ptr::null_mut();
            let hr = CoCreateInstance(
                &CLSID_MMDEVICE_ENUMERATOR,
                ptr::null_mut(),
                CLSCTX_ALL,
                &IID_IMMDEVICE_ENUMERATOR,
                &mut enumerator,
            );
            if hr < 0 || enumerator.is_null() {
                self.release_com();
                return Err(hr_error("CoCreateInstance(MMDeviceEnumerator)", hr));
            }
            self.enumerator = enumerator;

            let (flow, flags) = match self.role {
                WasapiRole::System => (E_DATAFLOW_RENDER, AUDCLNT_STREAMFLAGS_LOOPBACK),
                WasapiRole::Microphone => (E_DATAFLOW_CAPTURE, 0),
            };
            let mut device: Handle = ptr::null_mut();
            let table = vtbl::<ImmDeviceEnumeratorVtbl>(self.enumerator);
            let hr = (table.get_default_audio_endpoint)(
                self.enumerator,
                flow,
                E_ROLE_CONSOLE,
                &mut device,
            );
            if hr < 0 || device.is_null() {
                self.release_com();
                return Err(hr_error(
                    "GetDefaultAudioEndpoint (no default audio endpoint)",
                    hr,
                ));
            }
            self.device = device;

            let mut client: Handle = ptr::null_mut();
            let table = vtbl::<ImmDeviceVtbl>(self.device);
            let hr = (table.activate)(
                self.device,
                CLSCTX_ALL,
                &IID_IAUDIO_CLIENT,
                ptr::null_mut(),
                &mut client,
            );
            if hr < 0 || client.is_null() {
                self.release_com();
                return Err(hr_error("IMMDevice::Activate(IAudioClient)", hr));
            }
            self.client = client;

            let table = vtbl::<IAudioClientVtbl>(self.client);
            let mut mix_ptr: *mut WaveFormatEx = ptr::null_mut();
            let hr = (table.get_mix_format)(self.client, &mut mix_ptr);
            if hr < 0 || mix_ptr.is_null() {
                self.release_com();
                return Err(hr_error("IAudioClient::GetMixFormat", hr));
            }
            let format = match parse_mix_format(mix_ptr) {
                Ok(f) => f,
                Err(e) => {
                    CoTaskMemFree(mix_ptr as *mut c_void);
                    self.release_com();
                    return Err(e);
                }
            };
            self.out_channels = format.channels.min(2);

            // 200 ms shared buffer keeps pause/resume latency bounded on both roles.
            let hr = (table.initialize)(
                self.client,
                AUDCLNT_SHAREMODE_SHARED,
                flags,
                2_000_000,
                0,
                mix_ptr as *const c_void,
                ptr::null(),
            );
            CoTaskMemFree(mix_ptr as *mut c_void);
            if hr < 0 {
                self.release_com();
                return Err(hr_error("IAudioClient::Initialize", hr));
            }
            self.format = Some(format);

            let mut capture: Handle = ptr::null_mut();
            let hr = (table.get_service)(self.client, &IID_IAUDIO_CAPTURE_CLIENT, &mut capture);
            if hr < 0 || capture.is_null() {
                self.release_com();
                return Err(hr_error(
                    "IAudioClient::GetService(IAudioCaptureClient)",
                    hr,
                ));
            }
            self.capture = capture;

            let hr = (table.start)(self.client);
            if hr < 0 {
                self.release_com();
                return Err(hr_error("IAudioClient::Start", hr));
            }
            self.started = true;
            self.pending.clear();
            self.last_output = Instant::now();
            self.emitted_frames = 0;
            Ok(())
        }
    }

    fn drain_packets(&mut self) -> Result<()> {
        let format = match self.format.as_ref() {
            Some(f) => FormatInfo {
                tag: f.tag,
                channels: f.channels,
                sample_rate: f.sample_rate,
                block_align: f.block_align,
                bits: f.bits,
            },
            None => return Ok(()),
        };
        // SAFETY: capture is a live IAudioCaptureClient and every returned buffer is released
        // before the next call; slice length is derived from the API's frame count.
        unsafe {
            for _ in 0..64 {
                let table = vtbl::<IAudioCaptureClientVtbl>(self.capture);
                let mut next: u32 = 0;
                let hr = (table.get_next_packet_size)(self.capture, &mut next);
                if hr < 0 {
                    return Err(hr_error("IAudioCaptureClient::GetNextPacketSize", hr));
                }
                if next == 0 {
                    break;
                }
                let mut data: *mut u8 = ptr::null_mut();
                let mut frames: u32 = 0;
                let mut flags: u32 = 0;
                let mut dev_pos: u64 = 0;
                let mut qpc_pos: u64 = 0;
                let hr = (table.get_buffer)(
                    self.capture,
                    &mut data,
                    &mut frames,
                    &mut flags,
                    &mut dev_pos,
                    &mut qpc_pos,
                );
                if hr < 0 {
                    return Err(hr_error("IAudioCaptureClient::GetBuffer", hr));
                }
                let frame_count = frames as usize;
                if frame_count > 0 {
                    if flags & AUDCLNT_BUFFERFLAGS_SILENT != 0 || data.is_null() {
                        self.pending
                            .extend(std::iter::repeat(0i16).take(frame_count * self.out_channels));
                    } else {
                        let len = frame_count.saturating_mul(format.block_align);
                        let bytes = std::slice::from_raw_parts(data, len);
                        decode_packet(
                            bytes,
                            format.tag,
                            format.bits,
                            format.channels,
                            format.block_align,
                            frame_count,
                            self.out_channels,
                            &mut self.pending,
                        );
                    }
                }
                let hr = (table.release_buffer)(self.capture, frames);
                if hr < 0 {
                    return Err(hr_error("IAudioCaptureClient::ReleaseBuffer", hr));
                }
            }
        }
        Ok(())
    }
}

fn parse_mix_format(ptr: *const WaveFormatEx) -> Result<FormatInfo> {
    // SAFETY: `ptr` is returned by GetMixFormat and points to at least WAVEFORMATEX.
    let base = unsafe { &*ptr };
    let (mut tag, channels, sample_rate, block_align, bits) = (
        base.format_tag,
        base.channels as usize,
        base.sample_rate,
        base.block_align as usize,
        base.bits_per_sample,
    );
    if tag == WAVE_FORMAT_EXTENSIBLE {
        if base.cb_size < 22 || std::mem::size_of::<WaveFormatExtensible>() != 40 {
            return Err(RsreError::audio(
                ErrorCode::AudioFormat,
                "WASAPI mix format is EXTENSIBLE but truncated",
            ));
        }
        // SAFETY: EXTENSIBLE guarantees the trailing WAVEFORMATEXTENSIBLE fields.
        let ext = unsafe { &*(ptr as *const WaveFormatExtensible) };
        tag = if ext.sub_format == KSDATAFORMAT_SUBTYPE_IEEE_FLOAT {
            WAVE_FORMAT_IEEE_FLOAT
        } else if ext.sub_format == KSDATAFORMAT_SUBTYPE_PCM {
            WAVE_FORMAT_PCM
        } else {
            return Err(RsreError::audio(
                ErrorCode::AudioFormat,
                "unsupported WASAPI extensible subformat (expected PCM or IEEE float)",
            ));
        };
    }
    let format_ok = match tag {
        WAVE_FORMAT_IEEE_FLOAT => bits == 32,
        WAVE_FORMAT_PCM => matches!(bits, 8 | 16 | 24 | 32),
        _ => false,
    };
    let bytes_per_frame = (bits as usize + 7) / 8 * channels;
    if !format_ok
        || channels == 0
        || channels > 8
        || !(8_000..=192_000).contains(&sample_rate)
        || block_align < bytes_per_frame
    {
        return Err(RsreError::audio(
            ErrorCode::AudioFormat,
            format!(
                "unsupported WASAPI mix format: tag={tag}, bits={bits}, channels={channels}, rate={sample_rate}, block_align={block_align}"
            ),
        ));
    }
    Ok(FormatInfo {
        tag,
        channels,
        sample_rate,
        block_align,
        bits,
    })
}

/// Decode one WASAPI packet into interleaved S16LE at `out_channels` (1 or 2).
#[allow(clippy::too_many_arguments)]
fn decode_packet(
    data: &[u8],
    tag: u16,
    bits: u16,
    in_channels: usize,
    block_align: usize,
    frames: usize,
    out_channels: usize,
    out: &mut Vec<i16>,
) {
    let bytes_per_sample = (bits as usize + 7) / 8;
    let bytes_per_frame_needed = bytes_per_sample * in_channels;
    if in_channels == 0
        || !matches!(out_channels, 1 | 2)
        || block_align < bytes_per_frame_needed
        || data.len() < frames.saturating_mul(block_align)
    {
        return;
    }
    let read_sample = |offset: usize| -> i16 {
        match (tag, bits) {
            (WAVE_FORMAT_IEEE_FLOAT, 32) => {
                let v = f32::from_le_bytes([
                    data[offset],
                    data[offset + 1],
                    data[offset + 2],
                    data[offset + 3],
                ]);
                ((v.clamp(-1.0, 1.0) * 32767.0).round() as i16).clamp(i16::MIN, i16::MAX)
            }
            (WAVE_FORMAT_PCM, 16) => i16::from_le_bytes([data[offset], data[offset + 1]]),
            (WAVE_FORMAT_PCM, 24) => {
                let raw = (data[offset] as i32)
                    | ((data[offset + 1] as i32) << 8)
                    | ((data[offset + 2] as i32) << 16);
                let signed = (raw << 8) >> 8;
                (signed >> 8) as i16
            }
            (WAVE_FORMAT_PCM, 32) => {
                let v = i32::from_le_bytes([
                    data[offset],
                    data[offset + 1],
                    data[offset + 2],
                    data[offset + 3],
                ]);
                (v >> 16) as i16
            }
            (WAVE_FORMAT_PCM, 8) => (((data[offset] as i16) - 128) << 8) as i16,
            _ => 0,
        }
    };
    out.reserve(frames * out_channels);
    for frame in 0..frames {
        let base = frame * block_align;
        let left = read_sample(base);
        let right = if in_channels >= 2 {
            read_sample(base + bytes_per_sample)
        } else {
            left
        };
        if out_channels == 2 {
            out.push(left);
            out.push(right);
        } else if in_channels == 1 {
            out.push(left);
        } else {
            out.push(((left as i32 + right as i32) / 2) as i16);
        }
    }
}

impl AudioCapture for WasapiCapture {
    fn name(&self) -> &'static str {
        match self.role {
            WasapiRole::System => "wasapi-loopback",
            WasapiRole::Microphone => "wasapi-microphone",
        }
    }

    fn configure(&mut self, config: &AudioCaptureConfig) -> Result<()> {
        config.validate()?;
        if config.device.as_deref().is_some_and(|d| !d.is_empty()) {
            return Err(RsreError::audio(
                ErrorCode::AudioUnavailable,
                "selecting a specific WASAPI device is not implemented; leave the device unset to use the Windows default endpoint",
            ));
        }
        self.config = Some(config.clone());
        Ok(())
    }

    fn start(&mut self) -> Result<()> {
        if self.config.is_none() {
            return Err(RsreError::audio(
                ErrorCode::InvalidState,
                "WasapiCapture::start called before configure",
            ));
        }
        if self.started {
            return Err(RsreError::audio(
                ErrorCode::InvalidState,
                "WasapiCapture is already started",
            ));
        }
        self.start_native()
    }

    fn capture_chunk(&mut self, frames: usize) -> Result<Option<AudioChunk>> {
        if !self.started {
            return Err(RsreError::audio(
                ErrorCode::InvalidState,
                "WasapiCapture::capture_chunk called before start",
            ));
        }
        self.drain_packets()?;
        let format = match self.format.as_ref() {
            Some(f) => f,
            None => return Ok(None),
        };
        let want = frames.max(1) * self.out_channels;
        let take = self.pending.len().min(want);
        let samples: Vec<i16>;
        if take > 0 {
            samples = self.pending.drain(..take).collect();
        } else if self.role == WasapiRole::System {
            // Loopback endpoints may stop delivering packets when nothing is playing; emit
            // silence at real-time pace so the audio track stays continuous.
            let elapsed = self.last_output.elapsed();
            let period = Duration::from_millis(20);
            if elapsed < period {
                return Ok(None);
            }
            // Pace by wall clock: emit as many 20 ms periods as elapsed, capped to 4.
            let periods = ((elapsed.as_millis() / period.as_millis()) as usize).clamp(1, 4);
            let silent_frames = ((format.sample_rate as usize * 20) / 1000).max(1) * periods;
            samples = vec![0i16; silent_frames * self.out_channels];
        } else {
            return Ok(None);
        }
        let chunk_frames = samples.len() / self.out_channels;
        let pts_ns = (self.emitted_frames as u128 * 1_000_000_000u128
            / format.sample_rate.max(1) as u128) as u64;
        self.emitted_frames = self.emitted_frames.saturating_add(chunk_frames as u64);
        self.last_output = Instant::now();
        Ok(Some(AudioChunk {
            pts: MediaTime::from_nanos(pts_ns),
            sample_rate: format.sample_rate,
            channels: self.out_channels as u16,
            samples,
        }))
    }

    fn stop(&mut self) -> Result<()> {
        self.release_com();
        self.format = None;
        self.pending.clear();
        Ok(())
    }
}

impl Drop for WasapiCapture {
    fn drop(&mut self) {
        self.release_com();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_float_stereo_to_s16le() {
        let mut bytes = Vec::new();
        for (l, r) in [(0.0f32, 1.0f32), (-1.0f32, 0.5f32)] {
            bytes.extend_from_slice(&l.to_le_bytes());
            bytes.extend_from_slice(&r.to_le_bytes());
        }
        let mut out = Vec::new();
        decode_packet(&bytes, WAVE_FORMAT_IEEE_FLOAT, 32, 2, 8, 2, 2, &mut out);
        assert_eq!(out, vec![0, 32767, -32767, 16384]);
    }

    #[test]
    fn decodes_pcm16_mono_and_duplicates_to_stereo() {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&123i16.to_le_bytes());
        bytes.extend_from_slice(&(-456i16).to_le_bytes());
        let mut out = Vec::new();
        decode_packet(&bytes, WAVE_FORMAT_PCM, 16, 1, 2, 2, 2, &mut out);
        assert_eq!(out, vec![123, 123, -456, -456]);
    }

    #[test]
    fn decodes_signed_24bit_pcm() {
        let bytes = [0xFFu8, 0xFF, 0xFF, 0x00, 0x10, 0x00];
        let mut out = Vec::new();
        decode_packet(&bytes, WAVE_FORMAT_PCM, 24, 1, 3, 2, 1, &mut out);
        assert_eq!(out, vec![-1, 16]);
    }

    #[test]
    fn decodes_stereo_to_mono_mix() {
        let mut bytes = Vec::new();
        for v in [100i16, 300, -100, 100] {
            bytes.extend_from_slice(&v.to_le_bytes());
        }
        let mut out = Vec::new();
        decode_packet(&bytes, WAVE_FORMAT_PCM, 16, 2, 4, 2, 1, &mut out);
        assert_eq!(out, vec![200, 0]);
    }
}
