//! Native Windows desktop capture using GDI (`BitBlt`/`CreateDIBSection`).
//!
//! This module uses raw Win32 FFI only, keeping the crate free of third-party dependencies.
//! It captures the primary display, rectangles and top-level window rectangles into BGRA8
//! frames. DPI awareness is enabled so the captured dimensions are physical pixels.

use std::ffi::c_void;
use std::sync::{Arc, Once};
use std::time::Duration;

use crate::capture::{CaptureBackend, CaptureCapabilities, DisplayInfo, WindowInfo};
use crate::config::{CaptureSource, CursorMode};
use crate::error::{ErrorCode, Result, RsreError};
use crate::frame::{FrameFormat, RawFrame, Rect};
use crate::time::{MediaClock, MediaTime};

type Hwnd = *mut c_void;
type Hdc = *mut c_void;
type Hgdiobj = *mut c_void;
type Hbitmap = *mut c_void;
type WndEnumProc = Option<unsafe extern "system" fn(Hwnd, isize) -> i32>;

const SM_CXSCREEN: i32 = 0;
const SM_CYSCREEN: i32 = 1;
const DIB_RGB_COLORS: u32 = 0;
const BI_RGB: u32 = 0;
const SRCCOPY: u32 = 0x00CC_0020;
const CAPTUREBLT: u32 = 0x4000_0000;

#[repr(C)]
struct WinRect {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

#[repr(C)]
struct BitmapInfoHeader {
    bi_size: u32,
    bi_width: i32,
    bi_height: i32,
    bi_planes: u16,
    bi_bit_count: u16,
    bi_compression: u32,
    bi_size_image: u32,
    bi_x_pels_per_meter: i32,
    bi_y_pels_per_meter: i32,
    bi_clr_used: u32,
    bi_clr_important: u32,
}

#[repr(C)]
struct BitmapInfo {
    header: BitmapInfoHeader,
    colors: [u32; 1],
}

#[link(name = "user32")]
extern "system" {
    fn GetSystemMetrics(index: i32) -> i32;
    fn GetDC(hwnd: Hwnd) -> Hdc;
    fn ReleaseDC(hwnd: Hwnd, hdc: Hdc) -> i32;
    fn SetProcessDPIAware() -> i32;
    fn IsWindow(hwnd: Hwnd) -> i32;
    fn IsWindowVisible(hwnd: Hwnd) -> i32;
    fn IsIconic(hwnd: Hwnd) -> i32;
    fn GetWindowRect(hwnd: Hwnd, rect: *mut WinRect) -> i32;
    fn GetWindowTextW(hwnd: Hwnd, buffer: *mut u16, max_count: i32) -> i32;
    fn EnumWindows(callback: WndEnumProc, lparam: isize) -> i32;
}

#[link(name = "gdi32")]
extern "system" {
    fn CreateCompatibleDC(hdc: Hdc) -> Hdc;
    fn CreateDIBSection(
        hdc: Hdc,
        bmi: *const BitmapInfo,
        usage: u32,
        bits: *mut *mut c_void,
        section: *mut c_void,
        offset: u32,
    ) -> Hbitmap;
    fn SelectObject(hdc: Hdc, object: Hgdiobj) -> Hgdiobj;
    fn BitBlt(
        dst: Hdc,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        src: Hdc,
        src_x: i32,
        src_y: i32,
        rop: u32,
    ) -> i32;
    fn DeleteObject(object: Hgdiobj) -> i32;
    fn DeleteDC(hdc: Hdc) -> i32;
}

static DPI_AWARE: Once = Once::new();

fn enable_dpi_awareness() {
    DPI_AWARE.call_once(|| {
        // SAFETY: process-wide Win32 call with no pointers; idempotent.
        unsafe {
            SetProcessDPIAware();
        }
    });
}

fn screen_size() -> Result<(u32, u32)> {
    // SAFETY: GetSystemMetrics is a pure query.
    let w = unsafe { GetSystemMetrics(SM_CXSCREEN) };
    let h = unsafe { GetSystemMetrics(SM_CYSCREEN) };
    if w <= 0 || h <= 0 {
        return Err(RsreError::capture(
            ErrorCode::CaptureUnavailable,
            "Win32 reports no interactive desktop (GetSystemMetrics returned 0)",
        ));
    }
    Ok((w as u32, h as u32))
}

pub fn list_displays() -> Result<Vec<DisplayInfo>> {
    enable_dpi_awareness();
    let (w, h) = screen_size()?;
    Ok(vec![DisplayInfo {
        id: 0,
        name: "Primary Display".to_owned(),
        x: 0,
        y: 0,
        width: w,
        height: h,
        primary: true,
        scale_factor: 1.0,
        rotation: 0,
    }])
}

unsafe extern "system" fn collect_window(hwnd: Hwnd, lparam: isize) -> i32 {
    // SAFETY: `lparam` is the `&mut Vec<WindowInfo>` passed by `list_windows` below.
    let out = unsafe { &mut *(lparam as *mut Vec<WindowInfo>) };
    // SAFETY: all calls use a live HWND supplied by EnumWindows.
    unsafe {
        if IsWindowVisible(hwnd) == 0 || IsIconic(hwnd) != 0 {
            return 1;
        }
        let mut wr = WinRect {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        };
        if GetWindowRect(hwnd, &mut wr) == 0 {
            return 1;
        }
        let width = (wr.right - wr.left).max(0) as u32;
        let height = (wr.bottom - wr.top).max(0) as u32;
        if width == 0 || height == 0 {
            return 1;
        }
        let mut buf = [0u16; 512];
        let n = GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32).max(0) as usize;
        let title = String::from_utf16_lossy(&buf[..n.min(buf.len())]);
        out.push(WindowInfo {
            id: hwnd as u64,
            title,
            x: wr.left,
            y: wr.top,
            width,
            height,
            mapped: true,
        });
    }
    1
}

pub fn list_windows() -> Result<Vec<WindowInfo>> {
    enable_dpi_awareness();
    let mut windows: Vec<WindowInfo> = Vec::new();
    // SAFETY: the callback stays valid for the duration of EnumWindows and only mutates `windows`.
    let ok = unsafe { EnumWindows(Some(collect_window), &mut windows as *mut _ as isize) };
    if ok == 0 {
        return Err(RsreError::capture(
            ErrorCode::CaptureUnavailable,
            "EnumWindows failed",
        ));
    }
    windows.sort_by_key(|w| w.id);
    Ok(windows)
}

struct GdiSurface {
    screen_dc: Hdc,
    mem_dc: Hdc,
    bitmap: Hbitmap,
    old_bitmap: Hgdiobj,
    bits: *mut u8,
    width: u32,
    height: u32,
}

// SAFETY: GDI handles and the DIB pointer are only accessed from the single capture thread
// that owns the backend; Windows GDI objects may be used from another thread as long as they
// are not selected into two DCs at once, which is guaranteed by exclusive ownership.
unsafe impl Send for GdiSurface {}

impl GdiSurface {
    fn create(width: u32, height: u32) -> Result<Self> {
        // SAFETY: all Win32 resources created below are checked for null and released in Drop.
        unsafe {
            let screen_dc = GetDC(std::ptr::null_mut());
            if screen_dc.is_null() {
                return Err(RsreError::capture(
                    ErrorCode::CaptureUnavailable,
                    "GetDC(NULL) failed; no interactive desktop is available",
                ));
            }
            let mem_dc = CreateCompatibleDC(screen_dc);
            if mem_dc.is_null() {
                ReleaseDC(std::ptr::null_mut(), screen_dc);
                return Err(RsreError::capture(
                    ErrorCode::CaptureUnavailable,
                    "CreateCompatibleDC failed",
                ));
            }
            let bmi = BitmapInfo {
                header: BitmapInfoHeader {
                    bi_size: std::mem::size_of::<BitmapInfoHeader>() as u32,
                    bi_width: width as i32,
                    // Negative height requests a top-down DIB matching BGRA row order.
                    bi_height: -(height as i32),
                    bi_planes: 1,
                    bi_bit_count: 32,
                    bi_compression: BI_RGB,
                    bi_size_image: 0,
                    bi_x_pels_per_meter: 0,
                    bi_y_pels_per_meter: 0,
                    bi_clr_used: 0,
                    bi_clr_important: 0,
                },
                colors: [0],
            };
            let mut bits: *mut c_void = std::ptr::null_mut();
            let bitmap = CreateDIBSection(
                screen_dc,
                &bmi,
                DIB_RGB_COLORS,
                &mut bits,
                std::ptr::null_mut(),
                0,
            );
            if bitmap.is_null() || bits.is_null() {
                if !bitmap.is_null() {
                    DeleteObject(bitmap);
                }
                DeleteDC(mem_dc);
                ReleaseDC(std::ptr::null_mut(), screen_dc);
                return Err(RsreError::capture(
                    ErrorCode::CaptureUnavailable,
                    "CreateDIBSection failed",
                ));
            }
            let old_bitmap = SelectObject(mem_dc, bitmap);
            Ok(Self {
                screen_dc,
                mem_dc,
                bitmap,
                old_bitmap,
                bits: bits as *mut u8,
                width,
                height,
            })
        }
    }

    fn capture_into(&self, x: i32, y: i32, out: &mut [u8]) -> Result<()> {
        let expected = self.width as usize * self.height as usize * 4;
        if out.len() != expected {
            return Err(RsreError::capture(
                ErrorCode::CaptureUnavailable,
                "internal capture buffer size mismatch",
            ));
        }
        // SAFETY: both DCs are live for the lifetime of this surface and out/bits are valid
        // buffers of at least width*height*4 bytes.
        unsafe {
            let ok = BitBlt(
                self.mem_dc,
                0,
                0,
                self.width as i32,
                self.height as i32,
                self.screen_dc,
                x,
                y,
                SRCCOPY | CAPTUREBLT,
            );
            if ok == 0 {
                return Err(RsreError::capture(
                    ErrorCode::CaptureUnavailable,
                    "GDI BitBlt failed to capture the desktop",
                ));
            }
            std::ptr::copy_nonoverlapping(self.bits, out.as_mut_ptr(), expected);
        }
        // GDI BI_RGB 32bpp leaves the alpha byte undefined/zero; normalise to opaque BGRA8.
        for px in out.chunks_exact_mut(4) {
            px[3] = 255;
        }
        Ok(())
    }
}

impl Drop for GdiSurface {
    fn drop(&mut self) {
        // SAFETY: handles are owned by this surface and released exactly once.
        unsafe {
            if !self.old_bitmap.is_null() {
                SelectObject(self.mem_dc, self.old_bitmap);
            }
            if !self.bitmap.is_null() {
                DeleteObject(self.bitmap);
            }
            if !self.mem_dc.is_null() {
                DeleteDC(self.mem_dc);
            }
            if !self.screen_dc.is_null() {
                ReleaseDC(std::ptr::null_mut(), self.screen_dc);
            }
        }
    }
}

/// GDI desktop capture backend for the primary display, regions and top-level window rects.
pub struct WindowsBackend {
    source: CaptureSource,
    region: Rect,
    screen_w: u32,
    screen_h: u32,
    fps: u32,
    capabilities: CaptureCapabilities,
    clock: Option<Arc<dyn MediaClock>>,
    started: bool,
    next_due_ns: u64,
    surface: Option<GdiSurface>,
}

impl WindowsBackend {
    pub fn open(source: CaptureSource, cursor_mode: CursorMode, fps: u32) -> Result<Self> {
        enable_dpi_awareness();
        let (sw, sh) = screen_size()?;
        let mut capabilities = CaptureCapabilities::basic("win32-gdi", "windows");
        capabilities.native_formats = vec![FrameFormat::Bgra8];
        capabilities.max_fps = 120;
        capabilities.region_capture = true;
        capabilities.window_capture = true;
        capabilities.multi_monitor = false;
        capabilities.cursor_compositing = false;
        capabilities.max_width = sw.max(1);
        capabilities.max_height = sh.max(1);
        capabilities.hdr10 = false;
        capabilities.hlg = false;
        let _ = cursor_mode; // GDI BitBlt does not include the hardware cursor in this version.

        let region = match source {
            CaptureSource::PrimaryDisplay => Rect::new(0, 0, sw, sh),
            CaptureSource::Display { id } => {
                if id != 0 {
                    return Err(RsreError::capture(
                        ErrorCode::SourceNotFound,
                        format!("Windows display {id} not found (only primary display id 0 is implemented)"),
                    ));
                }
                Rect::new(0, 0, sw, sh)
            }
            CaptureSource::Region { display, rect } => {
                if let Some(id) = display {
                    if id != 0 {
                        return Err(RsreError::capture(
                            ErrorCode::SourceNotFound,
                            format!("Windows display {id} not found (only primary display id 0 is implemented)"),
                        ));
                    }
                }
                rect.validate()?;
                if rect.x < 0
                    || rect.y < 0
                    || rect.x as i64 + rect.width as i64 > sw as i64
                    || rect.y as i64 + rect.height as i64 > sh as i64
                {
                    return Err(RsreError::capture(
                        ErrorCode::CaptureUnavailable,
                        format!(
                            "capture region {}x{}+{}+{} exceeds primary display {}x{}",
                            rect.width, rect.height, rect.x, rect.y, sw, sh
                        ),
                    ));
                }
                rect
            }
            CaptureSource::Window { id } => {
                let hwnd = id as usize as Hwnd;
                // SAFETY: ids returned by list_windows are HWND values; invalid values are
                // rejected by IsWindow before any dereference.
                unsafe {
                    if hwnd.is_null() || IsWindow(hwnd) == 0 {
                        return Err(RsreError::capture(
                            ErrorCode::SourceNotFound,
                            format!("Windows window {id} does not exist"),
                        ));
                    }
                    if IsIconic(hwnd) != 0 {
                        return Err(RsreError::capture(
                            ErrorCode::CaptureUnavailable,
                            format!("Windows window {id} is minimized"),
                        ));
                    }
                    let mut wr = WinRect {
                        left: 0,
                        top: 0,
                        right: 0,
                        bottom: 0,
                    };
                    if GetWindowRect(hwnd, &mut wr) == 0 {
                        return Err(RsreError::capture(
                            ErrorCode::SourceNotFound,
                            format!("GetWindowRect failed for window {id}"),
                        ));
                    }
                    let left = wr.left.max(0);
                    let top = wr.top.max(0);
                    let right = wr.right.min(sw as i32);
                    let bottom = wr.bottom.min(sh as i32);
                    if right <= left || bottom <= top {
                        return Err(RsreError::capture(
                            ErrorCode::CaptureUnavailable,
                            format!("Windows window {id} is off the primary display"),
                        ));
                    }
                    Rect::new(left, top, (right - left) as u32, (bottom - top) as u32)
                }
            }
            CaptureSource::Synthetic { .. } => {
                return Err(RsreError::capture(
                    ErrorCode::BackendUnsupported,
                    "synthetic source must be created by SyntheticBackend",
                ));
            }
        };
        // H.264 4:2:0 and BGRA8->NV12 require even dimensions; crop at most one edge pixel.
        let region = if region.width % 2 != 0 || region.height % 2 != 0 {
            let width = region.width & !1;
            let height = region.height & !1;
            if width == 0 || height == 0 {
                return Err(RsreError::capture(
                    ErrorCode::CaptureUnavailable,
                    format!(
                        "capture region {}x{} is too small for even H.264 dimensions",
                        region.width, region.height
                    ),
                ));
            }
            Rect::new(region.x, region.y, width, height)
        } else {
            region
        };
        Ok(Self {
            source,
            region,
            screen_w: sw,
            screen_h: sh,
            fps: fps.clamp(1, 120),
            capabilities,
            clock: None,
            started: false,
            next_due_ns: 0,
            surface: None,
        })
    }

    fn frame_interval_ns(&self) -> u64 {
        1_000_000_000u64 / self.fps.max(1) as u64
    }

    /// Window capture uses a desktop rectangle crop. Re-query the window each frame so moving
    /// it does not keep recording the original screen area; a size change is reported because
    /// the running encoder cannot switch dimensions mid-recording.
    fn refresh_window_region(&mut self) -> Result<()> {
        let CaptureSource::Window { id } = self.source else {
            return Ok(());
        };
        let hwnd = id as usize as Hwnd;
        // SAFETY: HWND values from list_windows are validated by IsWindow first.
        unsafe {
            if hwnd.is_null() || IsWindow(hwnd) == 0 {
                return Err(RsreError::capture(
                    ErrorCode::SourceNotFound,
                    format!("Windows window {id} no longer exists; stop the recording"),
                ));
            }
            if IsIconic(hwnd) != 0 {
                return Err(RsreError::capture(
                    ErrorCode::CaptureUnavailable,
                    format!("Windows window {id} is minimized; restore it or stop recording"),
                ));
            }
            let mut wr = WinRect {
                left: 0,
                top: 0,
                right: 0,
                bottom: 0,
            };
            if GetWindowRect(hwnd, &mut wr) == 0 {
                return Err(RsreError::capture(
                    ErrorCode::SourceNotFound,
                    format!("GetWindowRect failed for window {id}"),
                ));
            }
            let left = wr.left.max(0);
            let top = wr.top.max(0);
            let right = wr.right.min(self.screen_w as i32);
            let bottom = wr.bottom.min(self.screen_h as i32);
            if right <= left || bottom <= top {
                return Err(RsreError::capture(
                    ErrorCode::CaptureUnavailable,
                    format!("Windows window {id} is off the primary display"),
                ));
            }
            let raw_w = (right - left) as u32;
            let raw_h = (bottom - top) as u32;
            let width = raw_w & !1;
            let height = raw_h & !1;
            if width == 0 || height == 0 {
                return Err(RsreError::capture(
                    ErrorCode::CaptureUnavailable,
                    format!("Windows window {id} became too small to capture"),
                ));
            }
            if width != self.region.width || height != self.region.height {
                return Err(RsreError::capture(
                    ErrorCode::DeviceLost,
                    format!(
                        "Windows window {id} resized from {}x{} to {}x{}; stop and restart recording",
                        self.region.width, self.region.height, width, height
                    ),
                ));
            }
            self.region.x = left;
            self.region.y = top;
        }
        Ok(())
    }
}

impl CaptureBackend for WindowsBackend {
    fn name(&self) -> &'static str {
        "win32-gdi"
    }

    fn capabilities(&self) -> CaptureCapabilities {
        self.capabilities.clone()
    }

    fn start(&mut self, clock: Arc<dyn MediaClock>) -> Result<()> {
        if self.started {
            return Err(RsreError::engine(
                ErrorCode::AlreadyStarted,
                "Windows capture already started",
            ));
        }
        let surface = GdiSurface::create(self.region.width, self.region.height)?;
        let now = clock.now_ns();
        self.surface = Some(surface);
        self.clock = Some(clock);
        self.next_due_ns = now;
        self.started = true;
        Ok(())
    }

    fn next_frame(&mut self, wait: Duration) -> Result<Option<RawFrame>> {
        if !self.started {
            return Err(RsreError::engine(
                ErrorCode::NotStarted,
                "Windows capture not started",
            ));
        }
        // Resolution changes require restarting the encoder; report them explicitly instead
        // of silently producing frames with mismatched dimensions.
        // SAFETY: pure metric query.
        let (sw, sh) = unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) };
        if sw <= 0 || sh <= 0 || sw as u32 != self.screen_w || sh as u32 != self.screen_h {
            return Err(RsreError::capture(
                ErrorCode::DeviceLost,
                "Windows display resolution changed; stop and restart the recording",
            ));
        }
        self.refresh_window_region()?;
        let clock = self.clock.as_ref().ok_or_else(|| {
            RsreError::engine(ErrorCode::NotStarted, "Windows capture clock missing")
        })?;
        let now = clock.now_ns();
        let period = self.frame_interval_ns();
        let mut due = self.next_due_ns;
        while now >= due.saturating_add(period) {
            due = due.saturating_add(period);
            self.next_due_ns = due;
        }
        if now + 100_000 < due {
            if !wait.is_zero() {
                let sleep_ns = (due - now).min(wait.as_nanos().min(u64::MAX as u128) as u64);
                std::thread::sleep(Duration::from_nanos(sleep_ns.min(20_000_000)));
            }
            return Ok(None);
        }
        let w = self.region.width;
        let h = self.region.height;
        let mut data = vec![0u8; w as usize * h as usize * 4];
        let surface = self.surface.as_ref().ok_or_else(|| {
            RsreError::engine(ErrorCode::NotStarted, "Windows GDI surface missing")
        })?;
        surface.capture_into(self.region.x, self.region.y, &mut data)?;
        let now_after = clock.now_ns();
        if now_after.saturating_sub(due) > period.saturating_mul(2) {
            self.next_due_ns = now_after.saturating_add(period);
        } else {
            self.next_due_ns = due.saturating_add(period);
        }
        let pts = now.max(due);
        Ok(Some(RawFrame {
            pts: MediaTime::from_nanos(pts),
            width: w,
            height: h,
            stride: (w * 4) as i32,
            format: FrameFormat::Bgra8,
            rotation_degrees: 0,
            pixel_density: 1.0,
            dirty_rects: Vec::new(),
            color_metadata: crate::frame::ColorMetadata::default(),
            payload: crate::frame::FramePayload::Cpu(data),
        }))
    }

    fn stop(&mut self) -> Result<()> {
        self.surface = None;
        self.started = false;
        self.clock = None;
        self.next_due_ns = 0;
        Ok(())
    }

    fn set_target_fps(&mut self, fps: u32) -> Result<()> {
        if !(1..=120).contains(&fps) {
            return Err(RsreError::config("target fps out of range 1..=120"));
        }
        self.fps = fps;
        if let Some(clock) = &self.clock {
            self.next_due_ns = clock.now_ns();
        }
        Ok(())
    }
}

// Keep the field referenced on all platforms (source is useful in diagnostics later).
impl WindowsBackend {
    pub fn source(&self) -> CaptureSource {
        self.source
    }
}
