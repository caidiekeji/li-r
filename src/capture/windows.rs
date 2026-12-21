//! Native Windows desktop capture using GDI (`BitBlt`/`CreateDIBSection`) plus `PrintWindow`
//! for top-level windows (including occluded windows) and software cursor compositing.
//!
//! This module uses raw Win32 FFI only, keeping the crate free of third-party dependencies.
//! Multi-monitor layouts are enumerated through `EnumDisplayMonitors`; DPI awareness is
//! enabled so captured dimensions are physical pixels.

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
type Hmonitor = *mut c_void;
type Hicon = *mut c_void;
type WndEnumProc = Option<unsafe extern "system" fn(Hwnd, isize) -> i32>;
type MonitorEnumProc = Option<unsafe extern "system" fn(Hmonitor, Hdc, *mut WinRect, isize) -> i32>;

const SM_XVIRTUALSCREEN: i32 = 76;
const SM_YVIRTUALSCREEN: i32 = 77;
const SM_CXVIRTUALSCREEN: i32 = 78;
const SM_CYVIRTUALSCREEN: i32 = 79;
const MONITORINFOF_PRIMARY: u32 = 1;
const CURSOR_SHOWING: u32 = 1;
const DI_NORMAL: u32 = 0x0003;
const PW_RENDERFULLCONTENT: u32 = 0x0000_0002;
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

#[repr(C)]
struct MonitorInfoExW {
    cb_size: u32,
    rc_monitor: WinRect,
    rc_work: WinRect,
    flags: u32,
    sz_device: [u16; 32],
}

#[repr(C)]
struct Point {
    x: i32,
    y: i32,
}

#[repr(C)]
struct CursorInfo {
    cb_size: u32,
    flags: u32,
    h_cursor: Hicon,
    pt_screen_pos: Point,
}

#[repr(C)]
struct IconInfo {
    is_icon: i32,
    x_hotspot: u32,
    y_hotspot: u32,
    hbm_mask: Hbitmap,
    hbm_color: Hbitmap,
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
    fn EnumDisplayMonitors(
        hdc: Hdc,
        clip: *const WinRect,
        callback: MonitorEnumProc,
        lparam: isize,
    ) -> i32;
    fn GetMonitorInfoW(monitor: Hmonitor, info: *mut MonitorInfoExW) -> i32;
    fn GetCursorInfo(info: *mut CursorInfo) -> i32;
    fn GetIconInfo(icon: Hicon, info: *mut IconInfo) -> i32;
    fn DrawIconEx(
        hdc: Hdc,
        x: i32,
        y: i32,
        icon: Hicon,
        width: i32,
        height: i32,
        step: u32,
        flicker_free: *mut c_void,
        flags: u32,
    ) -> i32;
    fn PrintWindow(hwnd: Hwnd, hdc: Hdc, flags: u32) -> i32;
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

struct MonitorRecord {
    id: u32,
    name: String,
    x: i32,
    y: i32,
    width: u32,
    height: u32,
    primary: bool,
}

unsafe extern "system" fn collect_monitor(
    monitor: Hmonitor,
    _hdc: Hdc,
    _clip: *mut WinRect,
    lparam: isize,
) -> i32 {
    // SAFETY: `lparam` is the `&mut Vec<MonitorRecord>` passed by `list_monitor_records`.
    let out = unsafe { &mut *(lparam as *mut Vec<MonitorRecord>) };
    let mut info = MonitorInfoExW {
        cb_size: std::mem::size_of::<MonitorInfoExW>() as u32,
        rc_monitor: WinRect {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        },
        rc_work: WinRect {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        },
        flags: 0,
        sz_device: [0u16; 32],
    };
    // SAFETY: monitor is supplied by EnumDisplayMonitors and info is a valid out buffer.
    if unsafe { GetMonitorInfoW(monitor, &mut info) } == 0 {
        return 1;
    }
    let width = (info.rc_monitor.right - info.rc_monitor.left).max(0) as u32;
    let height = (info.rc_monitor.bottom - info.rc_monitor.top).max(0) as u32;
    if width == 0 || height == 0 {
        return 1;
    }
    let device_len = info
        .sz_device
        .iter()
        .position(|&c| c == 0)
        .unwrap_or(info.sz_device.len());
    let mut name = String::from_utf16_lossy(&info.sz_device[..device_len]);
    if name.is_empty() {
        name = format!("Display {}", out.len());
    }
    out.push(MonitorRecord {
        id: 0,
        name,
        x: info.rc_monitor.left,
        y: info.rc_monitor.top,
        width,
        height,
        primary: info.flags & MONITORINFOF_PRIMARY != 0,
    });
    1
}

fn monitor_records() -> Result<Vec<MonitorRecord>> {
    enable_dpi_awareness();
    let mut records: Vec<MonitorRecord> = Vec::new();
    // SAFETY: callback mutates `records` only for the duration of the Enum call.
    let ok = unsafe {
        EnumDisplayMonitors(
            std::ptr::null_mut(),
            std::ptr::null(),
            Some(collect_monitor),
            &mut records as *mut _ as isize,
        )
    };
    if ok == 0 || records.is_empty() {
        return Err(RsreError::capture(
            ErrorCode::CaptureUnavailable,
            "EnumDisplayMonitors found no active displays",
        ));
    }
    // Primary display keeps a stable id 0; remaining displays are ordered spatially.
    records.sort_by_key(|m| (!m.primary, m.y, m.x, m.name.clone()));
    for (i, m) in records.iter_mut().enumerate() {
        m.id = i as u32;
    }
    Ok(records)
}

fn virtual_screen_bounds() -> Result<(i32, i32, u32, u32)> {
    // SAFETY: pure metric queries.
    let (x, y, w, h) = unsafe {
        (
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        )
    };
    if w <= 0 || h <= 0 {
        return Err(RsreError::capture(
            ErrorCode::CaptureUnavailable,
            "Win32 reports no interactive desktop (virtual screen metrics are zero)",
        ));
    }
    Ok((x, y, w as u32, h as u32))
}

pub fn list_displays() -> Result<Vec<DisplayInfo>> {
    let records = monitor_records()?;
    Ok(records
        .into_iter()
        .map(|m| DisplayInfo {
            id: m.id,
            name: m.name,
            x: m.x,
            y: m.y,
            width: m.width,
            height: m.height,
            primary: m.primary,
            scale_factor: 1.0,
            rotation: 0,
        })
        .collect())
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
    /// When set, frames are rendered with PrintWindow so occluded windows are captured.
    window: Option<Hwnd>,
}

// SAFETY: GDI handles and the DIB pointer are only accessed from the single capture thread
// that owns the backend; Windows GDI objects may be used from another thread as long as they
// are not selected into two DCs at once, which is guaranteed by exclusive ownership.
unsafe impl Send for GdiSurface {}

impl GdiSurface {
    fn create(width: u32, height: u32, window: Option<Hwnd>) -> Result<Self> {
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
                window,
            })
        }
    }

    fn capture_into(
        &self,
        x: i32,
        y: i32,
        cursor: Option<(Hicon, i32, i32)>,
        out: &mut [u8],
    ) -> Result<()> {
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
            let mut ok = 0;
            if let Some(hwnd) = self.window {
                // PW_RENDERFULLCONTENT (Win 8.1+) renders DWM-composited/occluded windows
                // without requiring them to be visible on top of the desktop.
                ok = PrintWindow(hwnd, self.mem_dc, PW_RENDERFULLCONTENT);
                if ok == 0 {
                    ok = PrintWindow(hwnd, self.mem_dc, 0);
                }
            }
            if ok == 0 {
                ok = BitBlt(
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
            }
            if ok == 0 {
                return Err(RsreError::capture(
                    ErrorCode::CaptureUnavailable,
                    "GDI capture failed (BitBlt/PrintWindow returned 0)",
                ));
            }
            if let Some((h_cursor, cursor_x, cursor_y)) = cursor {
                let mut icon = IconInfo {
                    is_icon: 0,
                    x_hotspot: 0,
                    y_hotspot: 0,
                    hbm_mask: std::ptr::null_mut(),
                    hbm_color: std::ptr::null_mut(),
                };
                let (mut dx, mut dy) = (cursor_x, cursor_y);
                if GetIconInfo(h_cursor, &mut icon) != 0 {
                    dx -= icon.x_hotspot as i32;
                    dy -= icon.y_hotspot as i32;
                    if !icon.hbm_mask.is_null() {
                        DeleteObject(icon.hbm_mask);
                    }
                    if !icon.hbm_color.is_null() {
                        DeleteObject(icon.hbm_color);
                    }
                }
                // DrawIconEx clips to the DC surface, so off-region cursors are harmless.
                let _ = DrawIconEx(
                    self.mem_dc,
                    dx,
                    dy,
                    h_cursor,
                    0,
                    0,
                    0,
                    std::ptr::null_mut(),
                    DI_NORMAL,
                );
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

/// GDI desktop capture backend for all displays, regions and top-level windows.
pub struct WindowsBackend {
    source: CaptureSource,
    cursor_mode: CursorMode,
    region: Rect,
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
        let monitors = monitor_records()?;
        let primary = monitors.iter().find(|m| m.primary).ok_or_else(|| {
            RsreError::capture(
                ErrorCode::CaptureUnavailable,
                "Win32 reports no primary display",
            )
        })?;
        let (vx, vy, vw, vh) = virtual_screen_bounds()?;
        let max_w = monitors.iter().map(|m| m.width).max().unwrap_or(1).max(1);
        let max_h = monitors.iter().map(|m| m.height).max().unwrap_or(1).max(1);
        let mut capabilities = CaptureCapabilities::basic("win32-gdi", "windows");
        capabilities.native_formats = vec![FrameFormat::Bgra8];
        capabilities.max_fps = 120;
        capabilities.region_capture = true;
        capabilities.window_capture = true;
        capabilities.multi_monitor = monitors.len() > 1;
        capabilities.cursor_compositing = true;
        capabilities.max_width = max_w;
        capabilities.max_height = max_h;
        capabilities.hdr10 = false;
        capabilities.hlg = false;

        let region = match source {
            CaptureSource::PrimaryDisplay => {
                Rect::new(primary.x, primary.y, primary.width, primary.height)
            }
            CaptureSource::Display { id } => {
                let monitor = monitors.get(id as usize).ok_or_else(|| {
                    RsreError::capture(
                        ErrorCode::SourceNotFound,
                        format!(
                            "Windows display {id} not found (available displays: 0..{})",
                            monitors.len().saturating_sub(1)
                        ),
                    )
                })?;
                Rect::new(monitor.x, monitor.y, monitor.width, monitor.height)
            }
            CaptureSource::Region { display, rect } => {
                rect.validate()?;
                if let Some(id) = display {
                    let monitor = monitors.get(id as usize).ok_or_else(|| {
                        RsreError::capture(
                            ErrorCode::SourceNotFound,
                            format!(
                                "Windows display {id} not found (available displays: 0..{})",
                                monitors.len().saturating_sub(1)
                            ),
                        )
                    })?;
                    let right = monitor.x as i64 + monitor.width as i64;
                    let bottom = monitor.y as i64 + monitor.height as i64;
                    if rect.x < monitor.x
                        || rect.y < monitor.y
                        || rect.x as i64 + rect.width as i64 > right
                        || rect.y as i64 + rect.height as i64 > bottom
                    {
                        return Err(RsreError::capture(
                            ErrorCode::CaptureUnavailable,
                            format!(
                                "capture region {}x{}+{}+{} exceeds display {id} {}x{}+{}+{}",
                                rect.width,
                                rect.height,
                                rect.x,
                                rect.y,
                                monitor.width,
                                monitor.height,
                                monitor.x,
                                monitor.y
                            ),
                        ));
                    }
                } else if rect.x < vx
                    || rect.y < vy
                    || rect.x as i64 + rect.width as i64 > vx as i64 + vw as i64
                    || rect.y as i64 + rect.height as i64 > vy as i64 + vh as i64
                {
                    return Err(RsreError::capture(
                        ErrorCode::CaptureUnavailable,
                        format!(
                            "capture region {}x{}+{}+{} exceeds virtual desktop {}x{}+{}+{}",
                            rect.width, rect.height, rect.x, rect.y, vw, vh, vx, vy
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
                    let width = (wr.right - wr.left).max(0) as u32;
                    let height = (wr.bottom - wr.top).max(0) as u32;
                    if width == 0 || height == 0 {
                        return Err(RsreError::capture(
                            ErrorCode::CaptureUnavailable,
                            format!("Windows window {id} has an empty rectangle"),
                        ));
                    }
                    Rect::new(wr.left, wr.top, width, height)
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
            cursor_mode,
            region,
            fps: fps.clamp(1, 120),
            capabilities,
            clock: None,
            started: false,
            next_due_ns: 0,
            surface: None,
        })
    }

    fn display_geometry_changed(&self) -> Result<bool> {
        match self.source {
            CaptureSource::Window { .. } | CaptureSource::Synthetic { .. } => Ok(false),
            CaptureSource::PrimaryDisplay => {
                let monitors = monitor_records()?;
                let Some(m) = monitors.iter().find(|m| m.primary) else {
                    return Ok(true);
                };
                Ok(m.x != self.region.x
                    || m.y != self.region.y
                    || (m.width & !1) != self.region.width
                    || (m.height & !1) != self.region.height)
            }
            CaptureSource::Display { id } => {
                let monitors = monitor_records()?;
                let Some(m) = monitors.iter().find(|m| m.id == id) else {
                    return Ok(true);
                };
                Ok(m.x != self.region.x
                    || m.y != self.region.y
                    || (m.width & !1) != self.region.width
                    || (m.height & !1) != self.region.height)
            }
            CaptureSource::Region {
                display: Some(id), ..
            } => {
                let monitors = monitor_records()?;
                let Some(m) = monitors.iter().find(|m| m.id == id) else {
                    return Ok(true);
                };
                let right = m.x as i64 + m.width as i64;
                let bottom = m.y as i64 + m.height as i64;
                Ok(self.region.x < m.x
                    || self.region.y < m.y
                    || self.region.x as i64 + self.region.width as i64 > right
                    || self.region.y as i64 + self.region.height as i64 > bottom)
            }
            CaptureSource::Region { display: None, .. } => {
                let (vx, vy, vw, vh) = virtual_screen_bounds()?;
                Ok(self.region.x < vx
                    || self.region.y < vy
                    || self.region.x as i64 + self.region.width as i64 > vx as i64 + vw as i64
                    || self.region.y as i64 + self.region.height as i64 > vy as i64 + vh as i64)
            }
        }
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
            let left = wr.left;
            let top = wr.top;
            let raw_w = (wr.right - wr.left).max(0) as u32;
            let raw_h = (wr.bottom - wr.top).max(0) as u32;
            if raw_w == 0 || raw_h == 0 {
                return Err(RsreError::capture(
                    ErrorCode::CaptureUnavailable,
                    format!("Windows window {id} has an empty rectangle"),
                ));
            }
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
        let window = match self.source {
            CaptureSource::Window { id } => Some(id as usize as Hwnd),
            _ => None,
        };
        let surface = GdiSurface::create(self.region.width, self.region.height, window)?;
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
        // Display topology changes on the captured display require restarting the encoder;
        // report them explicitly instead of producing mismatched frames.
        if self.display_geometry_changed()? {
            return Err(RsreError::capture(
                ErrorCode::DeviceLost,
                "Windows display topology or resolution changed; stop and restart the recording",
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
        let cursor = if matches!(self.cursor_mode, CursorMode::Visible)
            && !matches!(self.source, CaptureSource::Window { .. })
        {
            // SAFETY: CursorInfo is initialized with its size and filled by GetCursorInfo.
            unsafe {
                let mut info = CursorInfo {
                    cb_size: std::mem::size_of::<CursorInfo>() as u32,
                    flags: 0,
                    h_cursor: std::ptr::null_mut(),
                    pt_screen_pos: Point { x: 0, y: 0 },
                };
                if GetCursorInfo(&mut info) != 0
                    && info.flags & CURSOR_SHOWING != 0
                    && !info.h_cursor.is_null()
                {
                    Some((
                        info.h_cursor,
                        info.pt_screen_pos.x - self.region.x,
                        info.pt_screen_pos.y - self.region.y,
                    ))
                } else {
                    None
                }
            }
        } else {
            None
        };
        surface.capture_into(self.region.x, self.region.y, cursor, &mut data)?;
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
