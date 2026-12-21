//! Unicode text rasterization for annotation labels.
//!
//! Linux/macOS load the system FreeType shared library at runtime via `dlopen` (no build-time
//! or Cargo dependency). Windows uses Win32 GDI font rendering. If no font backend is
//! available, callers receive an explicit config error instead of silently dropping glyphs.

use crate::error::{ErrorCode, Result, RsreError};

pub(crate) struct TextMask {
    pub width: u32,
    pub height: u32,
    pub offset_x: i32,
    pub offset_y: i32,
    pub data: Vec<u8>,
}

#[cfg(target_os = "windows")]
mod imp {
    use super::*;
    use std::ffi::c_void;

    type Hdc = *mut c_void;
    type Hfont = *mut c_void;
    type Hgdiobj = *mut c_void;
    type Hbitmap = *mut c_void;

    const DIB_RGB_COLORS: u32 = 0;
    const BI_RGB: u32 = 0;
    const TRANSPARENT: i32 = 1;
    const DT_TOP: u32 = 0x0;
    const DT_LEFT: u32 = 0x0;
    const DT_SINGLELINE: u32 = 0x20;
    const DT_NOPREFIX: u32 = 0x800;
    const ANTIALIASED_QUALITY: u32 = 4;
    const DEFAULT_CHARSET: u32 = 1;

    #[repr(C)]
    struct WinRect {
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
    }

    #[repr(C)]
    struct Size {
        cx: i32,
        cy: i32,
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
        fn GetDC(hwnd: *mut c_void) -> Hdc;
        fn ReleaseDC(hwnd: *mut c_void, hdc: Hdc) -> i32;
        fn DrawTextW(
            hdc: Hdc,
            text: *const u16,
            count: i32,
            rect: *mut WinRect,
            format: u32,
        ) -> i32;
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
        fn DeleteObject(object: Hgdiobj) -> i32;
        fn DeleteDC(hdc: Hdc) -> i32;
        fn CreateFontW(
            height: i32,
            width: i32,
            escapement: i32,
            orientation: i32,
            weight: i32,
            italic: u32,
            underline: u32,
            strikeout: u32,
            charset: u32,
            out_precision: u32,
            clip_precision: u32,
            quality: u32,
            pitch_and_family: u32,
            face: *const u16,
        ) -> Hfont;
        fn SetTextColor(hdc: Hdc, color: u32) -> u32;
        fn SetBkMode(hdc: Hdc, mode: i32) -> i32;
        fn GetTextExtentPoint32W(hdc: Hdc, text: *const u16, count: i32, size: *mut Size) -> i32;
        fn GetGlyphIndicesW(
            hdc: Hdc,
            text: *const u16,
            count: i32,
            indices: *mut u16,
            flags: u32,
        ) -> u32;
    }

    pub(crate) struct FontRenderer;

    impl FontRenderer {
        pub fn load(font_path: Option<&str>) -> Result<Self> {
            if font_path.is_some() {
                return Err(RsreError::new(
                    crate::error::ErrorKind::Config,
                    ErrorCode::InvalidConfig,
                    "custom --font path is not supported by the Windows GDI text backend; omit it to use the system CJK font (Microsoft YaHei / SimSun)",
                ));
            }
            Ok(Self)
        }

        pub fn render_text(&mut self, text: &str, pixel_size: u32) -> Result<TextMask> {
            let pixel_size = pixel_size.clamp(4, 2048);
            let wide: Vec<u16> = text.encode_utf16().collect();
            if wide.is_empty() {
                return Ok(TextMask {
                    width: 0,
                    height: 0,
                    offset_x: 0,
                    offset_y: 0,
                    data: Vec::new(),
                });
            }
            let face: Vec<u16> = "Microsoft YaHei UI\0".encode_utf16().collect();
            // SAFETY: all GDI objects created below are checked and released before returning.
            unsafe {
                let screen_dc = GetDC(std::ptr::null_mut());
                if screen_dc.is_null() {
                    return Err(font_error("GetDC(NULL) failed for GDI text rendering"));
                }
                let mem_dc = CreateCompatibleDC(screen_dc);
                let font = CreateFontW(
                    -(pixel_size as i32),
                    0,
                    0,
                    0,
                    400,
                    0,
                    0,
                    0,
                    DEFAULT_CHARSET,
                    0,
                    0,
                    ANTIALIASED_QUALITY,
                    0,
                    face.as_ptr(),
                );
                if mem_dc.is_null() || font.is_null() {
                    if !font.is_null() {
                        DeleteObject(font);
                    }
                    if !mem_dc.is_null() {
                        DeleteDC(mem_dc);
                    }
                    ReleaseDC(std::ptr::null_mut(), screen_dc);
                    return Err(font_error("GDI font/DC creation failed"));
                }
                let old_font = SelectObject(mem_dc, font);
                SetBkMode(mem_dc, TRANSPARENT);
                SetTextColor(mem_dc, 0x00FF_FFFF);

                // Reject missing glyphs instead of drawing tofu boxes.
                let mut indices = vec![0u16; wide.len()];
                GetGlyphIndicesW(
                    mem_dc,
                    wide.as_ptr(),
                    wide.len() as i32,
                    indices.as_mut_ptr(),
                    1,
                );
                for (i, ch) in text.chars().enumerate() {
                    if i < indices.len() && indices[i] == 0xFFFF && !ch.is_whitespace() {
                        SelectObject(mem_dc, old_font);
                        DeleteObject(font);
                        DeleteDC(mem_dc);
                        ReleaseDC(std::ptr::null_mut(), screen_dc);
                        return Err(font_error(&format!(
                            "system CJK font lacks glyph U+{:04X} (color emoji fonts are not supported)",
                            ch as u32
                        )));
                    }
                }

                let mut size = Size { cx: 0, cy: 0 };
                GetTextExtentPoint32W(mem_dc, wide.as_ptr(), wide.len() as i32, &mut size);
                let width = size.cx.max(1);
                let height = size.cy.max(1);
                let bmi = BitmapInfo {
                    header: BitmapInfoHeader {
                        bi_size: std::mem::size_of::<BitmapInfoHeader>() as u32,
                        bi_width: width,
                        bi_height: -height,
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
                    SelectObject(mem_dc, old_font);
                    DeleteObject(font);
                    DeleteDC(mem_dc);
                    ReleaseDC(std::ptr::null_mut(), screen_dc);
                    return Err(font_error("GDI text bitmap creation failed"));
                }
                let old_bitmap = SelectObject(mem_dc, bitmap);
                // CreateDIBSection memory is zero-initialised by Windows.
                let mut rect = WinRect {
                    left: 0,
                    top: 0,
                    right: width,
                    bottom: height,
                };
                DrawTextW(
                    mem_dc,
                    wide.as_ptr(),
                    wide.len() as i32,
                    &mut rect,
                    DT_LEFT | DT_TOP | DT_SINGLELINE | DT_NOPREFIX,
                );
                let stride = width as usize * 4;
                let raw = std::slice::from_raw_parts(bits as *const u8, stride * height as usize);
                let mut data = vec![0u8; width as usize * height as usize];
                for y in 0..height as usize {
                    for x in 0..width as usize {
                        let p = y * stride + x * 4;
                        // White text on a black DIB: red channel is the coverage mask.
                        data[y * width as usize + x] = raw[p];
                    }
                }
                SelectObject(mem_dc, old_bitmap);
                DeleteObject(bitmap);
                SelectObject(mem_dc, old_font);
                DeleteObject(font);
                DeleteDC(mem_dc);
                ReleaseDC(std::ptr::null_mut(), screen_dc);
                Ok(TextMask {
                    width: width as u32,
                    height: height as u32,
                    offset_x: 0,
                    offset_y: 0,
                    data,
                })
            }
        }
    }

    fn font_error(message: &str) -> RsreError {
        RsreError::new(
            crate::error::ErrorKind::Config,
            ErrorCode::InvalidConfig,
            message.to_owned(),
        )
    }
}

#[cfg(all(not(target_os = "windows"), target_pointer_width = "64"))]
mod imp {
    use super::*;
    use std::ffi::{CStr, CString};
    use std::os::raw::{c_char, c_int, c_long, c_ulong, c_void};
    use std::sync::OnceLock;

    const RTLD_NOW: c_int = 2;
    const FT_LOAD_RENDER: i32 = 4;

    #[cfg(target_os = "linux")]
    #[link(name = "dl")]
    extern "C" {
        fn dlopen(filename: *const c_char, flag: c_int) -> *mut c_void;
        fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
        fn dlerror() -> *const c_char;
    }

    #[cfg(target_os = "macos")]
    extern "C" {
        fn dlopen(filename: *const c_char, flag: c_int) -> *mut c_void;
        fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
        fn dlerror() -> *const c_char;
    }

    #[repr(C)]
    struct FtFaceRec {
        // Only the trailing `glyph` pointer (offset 152 on LP64) is read.
        _head: [u8; 152],
        glyph: *mut FtGlyphSlot,
    }

    #[repr(C)]
    struct FtBitmap {
        rows: u32,
        width: u32,
        pitch: c_int,
        buffer: *mut u8,
        num_grays: u16,
        pixel_mode: u8,
        palette_mode: u8,
        palette: *mut c_void,
    }

    #[repr(C)]
    struct FtGlyphSlot {
        _head: [u8; 128],
        advance_x: c_long,
        advance_y: c_long,
        _format_pad: [u8; 8],
        bitmap: FtBitmap,
        bitmap_left: c_int,
        bitmap_top: c_int,
        _tail: [u8; 104],
    }

    struct FtApi {
        _handle: *mut c_void,
        init: unsafe extern "C" fn(*mut *mut c_void) -> c_int,
        done: unsafe extern "C" fn(*mut c_void) -> c_int,
        new_face:
            unsafe extern "C" fn(*mut c_void, *const c_char, c_long, *mut *mut c_void) -> c_int,
        done_face: unsafe extern "C" fn(*mut c_void) -> c_int,
        set_pixel_sizes: unsafe extern "C" fn(*mut c_void, u32, u32) -> c_int,
        load_char: unsafe extern "C" fn(*mut c_void, c_ulong, i32) -> c_int,
        get_char_index: unsafe extern "C" fn(*mut c_void, c_ulong) -> u32,
    }

    // SAFETY: function pointers stay valid while the library handle is never closed.
    unsafe impl Send for FtApi {}
    unsafe impl Sync for FtApi {}

    static FT_API: OnceLock<std::result::Result<FtApi, String>> = OnceLock::new();

    unsafe fn resolve(handle: *mut c_void, name: &str) -> std::result::Result<*mut c_void, String> {
        let cname = CString::new(name).map_err(|_| "bad symbol".to_owned())?;
        // SAFETY: handle is a live dlopen handle; cname is NUL-terminated.
        let ptr = unsafe { dlsym(handle, cname.as_ptr()) };
        if ptr.is_null() {
            // SAFETY: dlerror returns a valid NUL-terminated message or null.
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

    fn load_api() -> std::result::Result<&'static FtApi, String> {
        let result = FT_API.get_or_init(|| {
            let names: &[&str] = if cfg!(target_os = "macos") {
                &[
                    "libfreetype.6.dylib",
                    "/opt/homebrew/lib/libfreetype.6.dylib",
                    "/usr/local/lib/libfreetype.6.dylib",
                ]
            } else {
                &["libfreetype.so.6", "libfreetype.so"]
            };
            let mut handle: *mut c_void = std::ptr::null_mut();
            let mut last_error = String::from("libfreetype not found");
            for name in names {
                let cname = CString::new(*name).map_err(|_| "bad library name".to_owned())?;
                // SAFETY: cname is NUL-terminated.
                let h = unsafe { dlopen(cname.as_ptr(), RTLD_NOW) };
                if !h.is_null() {
                    handle = h;
                    break;
                }
                // SAFETY: dlerror returns a valid string or null.
                unsafe {
                    let e = dlerror();
                    if !e.is_null() {
                        last_error = CStr::from_ptr(e).to_string_lossy().into_owned();
                    }
                }
            }
            if handle.is_null() {
                return Err(format!("libfreetype is unavailable: {last_error}"));
            }
            // SAFETY: each symbol is resolved from the live handle and transmuted to the
            // FreeType 2.x public C ABI signature.
            unsafe {
                let init_p = resolve(handle, "FT_Init_FreeType")
                    .map_err(|e| format!("FT_Init_FreeType: {e}"))?;
                let done_p = resolve(handle, "FT_Done_FreeType")
                    .map_err(|e| format!("FT_Done_FreeType: {e}"))?;
                let new_face_p =
                    resolve(handle, "FT_New_Face").map_err(|e| format!("FT_New_Face: {e}"))?;
                let done_face_p =
                    resolve(handle, "FT_Done_Face").map_err(|e| format!("FT_Done_Face: {e}"))?;
                let sizes_p = resolve(handle, "FT_Set_Pixel_Sizes")
                    .map_err(|e| format!("FT_Set_Pixel_Sizes: {e}"))?;
                let load_p =
                    resolve(handle, "FT_Load_Char").map_err(|e| format!("FT_Load_Char: {e}"))?;
                let index_p = resolve(handle, "FT_Get_Char_Index")
                    .map_err(|e| format!("FT_Get_Char_Index: {e}"))?;
                Ok(FtApi {
                    _handle: handle,
                    init: std::mem::transmute::<
                        *mut c_void,
                        unsafe extern "C" fn(*mut *mut c_void) -> c_int,
                    >(init_p),
                    done: std::mem::transmute::<
                        *mut c_void,
                        unsafe extern "C" fn(*mut c_void) -> c_int,
                    >(done_p),
                    new_face: std::mem::transmute::<
                        *mut c_void,
                        unsafe extern "C" fn(
                            *mut c_void,
                            *const c_char,
                            c_long,
                            *mut *mut c_void,
                        ) -> c_int,
                    >(new_face_p),
                    done_face: std::mem::transmute::<
                        *mut c_void,
                        unsafe extern "C" fn(*mut c_void) -> c_int,
                    >(done_face_p),
                    set_pixel_sizes: std::mem::transmute::<
                        *mut c_void,
                        unsafe extern "C" fn(*mut c_void, u32, u32) -> c_int,
                    >(sizes_p),
                    load_char: std::mem::transmute::<
                        *mut c_void,
                        unsafe extern "C" fn(*mut c_void, c_ulong, i32) -> c_int,
                    >(load_p),
                    get_char_index: std::mem::transmute::<
                        *mut c_void,
                        unsafe extern "C" fn(*mut c_void, c_ulong) -> u32,
                    >(index_p),
                })
            }
        });
        result.as_ref().map_err(|e| e.clone())
    }

    fn default_font_candidates() -> &'static [&'static str] {
        if cfg!(target_os = "macos") {
            &[
                "/System/Library/Fonts/PingFang.ttc",
                "/System/Library/Fonts/STHeiti Medium.ttc",
                "/System/Library/Fonts/Hiragino Sans GB.ttc",
                "/Library/Fonts/Arial Unicode.ttf",
            ]
        } else {
            &[
                "/usr/share/fonts/truetype/wqy/wqy-zenhei.ttc",
                "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
                "/usr/share/fonts/truetype/arphic/uming.ttc",
                "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
            ]
        }
    }

    struct Face {
        api: &'static FtApi,
        ptr: *mut c_void,
    }

    impl Drop for Face {
        fn drop(&mut self) {
            // SAFETY: face ptr was returned by FT_New_Face and is freed exactly once.
            unsafe {
                (self.api.done_face)(self.ptr);
            }
        }
    }

    pub(crate) struct FontRenderer {
        api: &'static FtApi,
        face: Face,
    }

    impl FontRenderer {
        pub fn load(font_path: Option<&str>) -> Result<Self> {
            let api = load_api()
                .map_err(|e| font_error(&format!("Unicode text requires FreeType: {e}")))?;
            let env_path = std::env::var("RSRE_FONT_PATH")
                .ok()
                .filter(|p| !p.trim().is_empty());
            let explicit = font_path.map(ToOwned::to_owned).or(env_path);
            let mut lib: *mut c_void = std::ptr::null_mut();
            // SAFETY: out pointer is valid; returns 0 on success.
            if unsafe { (api.init)(&mut lib) } != 0 || lib.is_null() {
                return Err(font_error("FT_Init_FreeType failed"));
            }
            let explicit_given = explicit.is_some();
            let candidates: Vec<String> = match explicit {
                Some(path) => vec![path],
                None => default_font_candidates()
                    .iter()
                    .map(|s| (*s).to_owned())
                    .collect(),
            };
            let mut last_err = String::from("no candidate font path");
            let mut face_ptr: *mut c_void = std::ptr::null_mut();
            for path in candidates {
                if !explicit_given && !std::path::Path::new(&path).is_file() {
                    continue;
                }
                let Ok(cpath) = CString::new(path.as_str()) else {
                    last_err = format!("font path contains NUL: {path}");
                    continue;
                };
                // SAFETY: cpath is NUL-terminated, face_ptr is a valid out pointer.
                let rc = unsafe { (api.new_face)(lib, cpath.as_ptr(), 0, &mut face_ptr) };
                if rc == 0 && !face_ptr.is_null() {
                    break;
                }
                last_err = format!("FT_New_Face({path}) failed with code {rc}");
            }
            if face_ptr.is_null() {
                // SAFETY: library was initialized above and no face was created.
                unsafe {
                    (api.done)(lib);
                }
                return Err(font_error(&format!(
                    "cannot load Unicode font (set RSRE_FONT_PATH or pass --font): {last_err}"
                )));
            }
            // The library handle is kept alive for the process lifetime (FreeType docs allow
            // one global library; faces reference it). We intentionally do not call done here.
            // Keep library leak-free per process: store it in a Box::leak-free static? The
            // FreeType documentation requires FT_Done_FreeType only at process shutdown; skipping
            // it avoids dangling face references without any per-call leak.
            Ok(Self {
                api,
                face: Face { api, ptr: face_ptr },
            })
        }

        pub fn render_text(&mut self, text: &str, pixel_size: u32) -> Result<TextMask> {
            let pixel_size = pixel_size.clamp(4, 1024);
            // SAFETY: face is live; pixel sizes are within font capabilities.
            if unsafe { (self.api.set_pixel_sizes)(self.face.ptr, 0, pixel_size) } != 0 {
                return Err(font_error("FT_Set_Pixel_Sizes failed"));
            }
            let ascent = pixel_size as i32;
            struct Glyph {
                pen_x: i32,
                left: i32,
                top: i32,
                width: u32,
                height: u32,
                data: Vec<u8>,
            }
            let mut glyphs = Vec::new();
            let mut pen_x = 0i32;
            for ch in text.chars() {
                let code = ch as c_ulong;
                // SAFETY: face is live; code point query.
                let index = unsafe { (self.api.get_char_index)(self.face.ptr, code) };
                if index == 0 {
                    if ch.is_whitespace() {
                        pen_x += (pixel_size as i32 / 3).max(1);
                        continue;
                    }
                    return Err(font_error(&format!(
                        "selected Unicode font lacks glyph U+{:04X} (color emoji fonts are not supported)",
                        ch as u32
                    )));
                }
                // SAFETY: face is live; FT_LOAD_RENDER renders an 8-bit gray bitmap.
                let rc = unsafe { (self.api.load_char)(self.face.ptr, code, FT_LOAD_RENDER) };
                if rc != 0 {
                    return Err(font_error(&format!(
                        "FT_Load_Char(U+{:04X}) failed with code {rc}",
                        ch as u32
                    )));
                }
                // SAFETY: face/glyph slot pointers are valid while the face is live.
                let (slot, advance, left, top, width, height, pitch, mode, buffer) = unsafe {
                    let face = &*(self.face.ptr as *const FtFaceRec);
                    let slot = &*face.glyph;
                    let bm = &slot.bitmap;
                    (
                        slot,
                        ((slot.advance_x + 32) >> 6) as i32,
                        slot.bitmap_left,
                        slot.bitmap_top,
                        bm.width,
                        bm.rows,
                        bm.pitch,
                        bm.pixel_mode,
                        bm.buffer,
                    )
                };
                let _ = slot;
                let mut data = Vec::new();
                if width > 0 && height > 0 && !buffer.is_null() {
                    data.resize(width as usize * height as usize, 0);
                    let pitch_abs = pitch.unsigned_abs() as usize;
                    // SAFETY: FreeType bitmap buffer has `pitch_abs * rows` readable bytes.
                    let raw =
                        unsafe { std::slice::from_raw_parts(buffer, pitch_abs * height as usize) };
                    for y in 0..height as usize {
                        let row_start = if pitch >= 0 {
                            y * pitch_abs
                        } else {
                            (height as usize - 1 - y) * pitch_abs
                        };
                        for x in 0..width as usize {
                            let value = match mode {
                                // FT_PIXEL_MODE_GRAY
                                2 => raw[row_start + x],
                                // FT_PIXEL_MODE_MONO
                                1 => {
                                    let byte = raw[row_start + x / 8];
                                    if byte & (0x80 >> (x % 8)) != 0 {
                                        255
                                    } else {
                                        0
                                    }
                                }
                                other => {
                                    return Err(font_error(&format!(
                                        "font glyph U+{:04X} uses unsupported bitmap pixel mode {other} (color emoji fonts are not supported)",
                                        ch as u32
                                    )));
                                }
                            };
                            data[y * width as usize + x] = value;
                        }
                    }
                }
                glyphs.push(Glyph {
                    pen_x,
                    left,
                    top,
                    width,
                    height,
                    data,
                });
                pen_x += advance.max(0);
            }
            if glyphs.is_empty() {
                return Ok(TextMask {
                    width: pen_x.max(0) as u32,
                    height: pixel_size,
                    offset_x: 0,
                    offset_y: 0,
                    data: vec![0u8; pen_x.max(1) as usize * pixel_size as usize],
                });
            }
            let mut min_x = i32::MAX;
            let mut min_y = i32::MAX;
            let mut max_x = i32::MIN;
            let mut max_y = i32::MIN;
            for g in &glyphs {
                if g.width == 0 || g.height == 0 {
                    continue;
                }
                let gx = g.pen_x + g.left;
                let gy = ascent - g.top;
                min_x = min_x.min(gx);
                min_y = min_y.min(gy);
                max_x = max_x.max(gx + g.width as i32);
                max_y = max_y.max(gy + g.height as i32);
            }
            if min_x == i32::MAX {
                return Ok(TextMask {
                    width: 0,
                    height: 0,
                    offset_x: 0,
                    offset_y: 0,
                    data: Vec::new(),
                });
            }
            let mask_w = (max_x - min_x).max(1) as usize;
            let mask_h = (max_y - min_y).max(1) as usize;
            let mut mask = vec![0u8; mask_w * mask_h];
            for g in &glyphs {
                if g.width == 0 || g.height == 0 {
                    continue;
                }
                let gx = g.pen_x + g.left - min_x;
                let gy = ascent - g.top - min_y;
                for row in 0..g.height as usize {
                    for col in 0..g.width as usize {
                        let dx = gx + col as i32;
                        let dy = gy + row as i32;
                        if dx < 0 || dy < 0 || dx >= mask_w as i32 || dy >= mask_h as i32 {
                            continue;
                        }
                        mask[dy as usize * mask_w + dx as usize] =
                            g.data[row * g.width as usize + col];
                    }
                }
            }
            Ok(TextMask {
                width: mask_w as u32,
                height: mask_h as u32,
                offset_x: min_x,
                offset_y: min_y,
                data: mask,
            })
        }
    }

    fn font_error(message: &str) -> RsreError {
        RsreError::new(
            crate::error::ErrorKind::Config,
            ErrorCode::InvalidConfig,
            message.to_owned(),
        )
    }
}

#[cfg(all(not(target_os = "windows"), not(target_pointer_width = "64")))]
mod imp {
    use super::*;

    pub(crate) struct FontRenderer;

    impl FontRenderer {
        pub fn load(_font_path: Option<&str>) -> Result<Self> {
            Err(RsreError::new(
                crate::error::ErrorKind::Config,
                ErrorCode::InvalidConfig,
                "Unicode text rendering requires a 64-bit target with FreeType",
            ))
        }

        pub fn render_text(&mut self, _text: &str, _pixel_size: u32) -> Result<TextMask> {
            Err(RsreError::new(
                crate::error::ErrorKind::Config,
                ErrorCode::InvalidConfig,
                "Unicode text rendering requires a 64-bit target with FreeType",
            ))
        }
    }
}

pub(crate) use imp::FontRenderer;
