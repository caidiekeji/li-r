//! Native Windows desktop recorder GUI (pure Win32 FFI, no third-party crates).
//!
//! Drives the same `rsre` engine as the CLI: GDI screen/window/region capture, self-developed
//! H.264/MP4/MKV, and WASAPI system/microphone audio.

#[cfg(not(windows))]
fn main() {
    eprintln!("rsre-gui is a Windows-only native desktop recorder; build and run it on Windows.");
    std::process::exit(1);
}

#[cfg(windows)]
fn main() {
    std::process::exit(gui::run());
}

#[cfg(windows)]
mod gui {
    use std::ffi::c_void;
    use std::mem::size_of;
    use std::path::{Path, PathBuf};
    use std::ptr;
    use std::sync::atomic::{AtomicPtr, Ordering};
    use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
    use std::thread::{self, JoinHandle};
    use std::time::{Duration, Instant};

    use rsre::capture::{list_displays, list_windows, WindowInfo};
    use rsre::config::{
        AudioCodec, AudioConfig, AudioMode, CaptureSource, ContainerFormat, EngineConfig, Mp4Mode,
    };
    use rsre::engine::{Engine, EngineState};
    use rsre::frame::Rect;
    use rsre::screenshot::{save_screenshot, ScreenshotOptions};
    use rsre::time::MediaDuration;
    use rsre::VERSION;

    type Hwnd = *mut c_void;
    type Hinstance = *mut c_void;
    type Hmenu = *mut c_void;
    type Hbrush = *mut c_void;
    type Hfont = *mut c_void;
    type Hicon = *mut c_void;
    type Hcursor = *mut c_void;
    type Hgdiobj = *mut c_void;
    type Hdc = *mut c_void;
    type Wparam = usize;
    type Lparam = isize;
    type Lresult = isize;
    type WndProc = unsafe extern "system" fn(Hwnd, u32, Wparam, Lparam) -> Lresult;

    const WS_OVERLAPPED: u32 = 0x0000_0000;
    const WS_CAPTION: u32 = 0x00C0_0000;
    const WS_SYSMENU: u32 = 0x0008_0000;
    const WS_MINIMIZEBOX: u32 = 0x0002_0000;
    const WS_VISIBLE: u32 = 0x1000_0000;
    const WS_CHILD: u32 = 0x4000_0000;
    const WS_CLIPSIBLINGS: u32 = 0x0400_0000;
    const WS_CLIPCHILDREN: u32 = 0x0200_0000;
    const WS_TABSTOP: u32 = 0x0001_0000;
    const WS_VSCROLL: u32 = 0x0020_0000;
    const WS_EX_CLIENTEDGE: u32 = 0x0000_0200;
    const WS_EX_CONTROLPARENT: u32 = 0x0001_0000;
    const BS_GROUPBOX: u32 = 0x0000_0007;
    const BS_DEFPUSHBUTTON: u32 = 0x0000_0001;
    const BS_PUSHBUTTON: u32 = 0x0000_0000;
    const ES_AUTOHSCROLL: u32 = 0x0000_0080;
    const ES_CENTER: u32 = 0x0000_0001;
    const CBS_DROPDOWNLIST: u32 = 0x0000_0003;
    const SW_SHOW: i32 = 5;
    const SW_SHOWNORMAL: i32 = 1;
    const CS_VREDRAW: u32 = 0x0001;
    const CS_HREDRAW: u32 = 0x0002;
    const COLOR_BTNFACE: i32 = 15;
    const IDC_ARROW: usize = 32512;

    const WM_CREATE: u32 = 0x0001;
    const WM_DESTROY: u32 = 0x0002;
    const WM_CLOSE: u32 = 0x0010;
    const WM_COMMAND: u32 = 0x0111;
    const WM_TIMER: u32 = 0x0113;
    const WM_SETFONT: u32 = 0x0030;
    const WM_CTLCOLORSTATIC: u32 = 0x0138;
    const WM_CTLCOLORBTN: u32 = 0x0135;
    const BN_CLICKED: u32 = 0;
    const CBN_SELCHANGE: u32 = 1;
    const CB_ADDSTRING: u32 = 0x0143;
    const CB_SETCURSEL: u32 = 0x014E;
    const CB_GETCURSEL: u32 = 0x0147;
    const CB_RESETCONTENT: u32 = 0x014B;
    const MB_OK: u32 = 0x0000_0000;
    const MB_YESNO: u32 = 0x0000_0004;
    const MB_ICONERROR: u32 = 0x0000_0010;
    const MB_ICONQUESTION: u32 = 0x0000_0020;
    const IDYES: i32 = 6;
    const OFN_OVERWRITEPROMPT: u32 = 0x0000_0002;
    const OFN_NOCHANGEDIR: u32 = 0x0000_0008;
    const OFN_PATHMUSTEXIST: u32 = 0x0000_0800;
    const OFN_EXPLORER: u32 = 0x0008_0000;
    const TIMER_ID: usize = 1;
    const DEFAULT_CHARSET: u32 = 1;
    const CLEARTYPE_QUALITY: u32 = 5;

    const ID_SOURCE: usize = 101;
    const ID_WINDOW_COMBO: usize = 102;
    const ID_BTN_REFRESH: usize = 103;
    const ID_REGION_X: usize = 104;
    const ID_REGION_Y: usize = 105;
    const ID_REGION_W: usize = 106;
    const ID_REGION_H: usize = 107;
    const ID_OUTPUT: usize = 110;
    const ID_BTN_BROWSE: usize = 111;
    const ID_BTN_OPEN: usize = 112;
    const ID_FPS: usize = 113;
    const ID_DURATION: usize = 114;
    const ID_FORMAT: usize = 115;
    const ID_AUDIO: usize = 116;
    const ID_BTN_START: usize = 120;
    const ID_BTN_PAUSE: usize = 121;
    const ID_BTN_STOP: usize = 122;
    const ID_STATUS: usize = 123;
    const ID_METRICS: usize = 124;
    const ID_NOTE: usize = 125;
    const ID_SCREEN_INFO: usize = 126;
    const ID_BTN_SCREENSHOT: usize = 127;

    #[repr(C)]
    struct WndClassExW {
        cb_size: u32,
        style: u32,
        lpfn_wnd_proc: Option<WndProc>,
        cb_cls_extra: i32,
        cb_wnd_extra: i32,
        h_instance: Hinstance,
        h_icon: Hicon,
        h_cursor: Hcursor,
        hbr_background: Hbrush,
        lpsz_menu_name: *const u16,
        lpsz_class_name: *const u16,
        h_icon_sm: Hicon,
    }

    #[repr(C)]
    struct Point {
        x: i32,
        y: i32,
    }

    #[repr(C)]
    struct Msg {
        hwnd: Hwnd,
        message: u32,
        wparam: Wparam,
        lparam: Lparam,
        time: u32,
        pt: Point,
    }

    #[repr(C)]
    struct OpenFileNameW {
        l_struct_size: u32,
        hwnd_owner: Hwnd,
        h_instance: Hinstance,
        lpstr_filter: *const u16,
        lpstr_custom_filter: *mut u16,
        n_max_cust_filter: u32,
        n_filter_index: u32,
        lpstr_file: *mut u16,
        n_max_file: u32,
        lpstr_file_title: *mut u16,
        n_max_file_title: u32,
        lpstr_initial_dir: *const u16,
        lpstr_title: *const u16,
        flags: u32,
        n_file_offset: u16,
        n_file_extension: u16,
        lpstr_def_ext: *const u16,
        l_cust_data: Lparam,
        lpfn_hook: *mut c_void,
        lp_template_name: *const u16,
        pv_reserved: *mut c_void,
        dw_reserved: u32,
        flags_ex: u32,
    }

    #[link(name = "user32")]
    extern "system" {
        fn RegisterClassExW(class: *const WndClassExW) -> u16;
        fn CreateWindowExW(
            ex_style: u32,
            class_name: *const u16,
            window_name: *const u16,
            style: u32,
            x: i32,
            y: i32,
            width: i32,
            height: i32,
            parent: Hwnd,
            menu: Hmenu,
            instance: Hinstance,
            param: *mut c_void,
        ) -> Hwnd;
        fn DefWindowProcW(hwnd: Hwnd, msg: u32, wparam: Wparam, lparam: Lparam) -> Lresult;
        fn ShowWindow(hwnd: Hwnd, cmd: i32) -> i32;
        fn UpdateWindow(hwnd: Hwnd);
        fn GetMessageW(msg: *mut Msg, hwnd: Hwnd, min: u32, max: u32) -> i32;
        fn TranslateMessage(msg: *const Msg) -> i32;
        fn DispatchMessageW(msg: *const Msg) -> Lresult;
        fn IsDialogMessageW(hwnd: Hwnd, msg: *mut Msg) -> i32;
        fn SendMessageW(hwnd: Hwnd, msg: u32, wparam: Wparam, lparam: Lparam) -> Lresult;
        fn PostQuitMessage(code: i32);
        fn DestroyWindow(hwnd: Hwnd) -> i32;
        fn SetWindowTextW(hwnd: Hwnd, text: *const u16) -> i32;
        fn GetWindowTextW(hwnd: Hwnd, buf: *mut u16, max_count: i32) -> i32;
        fn GetWindowTextLengthW(hwnd: Hwnd) -> i32;
        fn EnableWindow(hwnd: Hwnd, enable: i32) -> i32;
        fn SetFocus(hwnd: Hwnd) -> Hwnd;
        fn SetTimer(hwnd: Hwnd, id: usize, elapse: u32, func: *mut c_void) -> usize;
        fn KillTimer(hwnd: Hwnd, id: usize) -> i32;
        fn MessageBoxW(hwnd: Hwnd, text: *const u16, caption: *const u16, flags: u32) -> i32;
        fn LoadCursorW(instance: Hinstance, name: *const u16) -> Hcursor;
        fn GetSysColorBrush(index: i32) -> Hbrush;
        fn SetProcessDPIAware() -> i32;
        fn GetDC(hwnd: Hwnd) -> Hdc;
        fn ReleaseDC(hwnd: Hwnd, hdc: Hdc) -> i32;
        fn GetSysColor(index: i32) -> u32;
        fn PeekMessageW(msg: *mut Msg, hwnd: Hwnd, min: u32, max: u32, remove: u32) -> i32;
    }

    #[link(name = "gdi32")]
    extern "system" {
        fn CreateFontW(
            height: i32,
            width: i32,
            escapement: i32,
            orientation: i32,
            weight: i32,
            italic: u32,
            underline: u32,
            strike_out: u32,
            charset: u32,
            out_precision: u32,
            clip_precision: u32,
            quality: u32,
            pitch: u32,
            face: *const u16,
        ) -> Hfont;
        fn DeleteObject(obj: Hgdiobj) -> i32;
        fn GetDeviceCaps(hdc: Hdc, index: i32) -> i32;
        fn SetBkColor(hdc: Hdc, color: u32) -> u32;
        fn SetBkMode(hdc: Hdc, mode: i32) -> i32;
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn GetModuleHandleW(module: *const u16) -> Hinstance;
    }

    #[link(name = "comdlg32")]
    extern "system" {
        fn GetSaveFileNameW(ofn: *mut OpenFileNameW) -> i32;
    }

    #[link(name = "shell32")]
    extern "system" {
        fn ShellExecuteW(
            hwnd: Hwnd,
            verb: *const u16,
            file: *const u16,
            params: *const u16,
            dir: *const u16,
            show: i32,
        ) -> Hinstance;
    }

    #[link(name = "ole32")]
    extern "system" {
        fn CoInitializeEx(reserved: *mut c_void, coinit: u32) -> i32;
        fn CoUninitialize();
    }

    static APP_PTR: AtomicPtr<AppState> = AtomicPtr::new(ptr::null_mut());

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn get_text(hwnd: Hwnd) -> String {
        if hwnd.is_null() {
            return String::new();
        }
        // SAFETY: hwnd is a live edit/combo control owned by this window.
        unsafe {
            let len = GetWindowTextLengthW(hwnd).max(0) as usize;
            let mut buf = vec![0u16; len + 1];
            let n = GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32).max(0) as usize;
            String::from_utf16_lossy(&buf[..n.min(buf.len())])
        }
    }

    fn set_text(hwnd: Hwnd, text: &str) {
        if hwnd.is_null() {
            return;
        }
        let w = wide(text);
        // SAFETY: hwnd is a live child control and w is NUL-terminated.
        unsafe {
            SetWindowTextW(hwnd, w.as_ptr());
        }
    }

    fn combo_sel(combo: Hwnd) -> usize {
        if combo.is_null() {
            return 0;
        }
        // SAFETY: query only; CB_ERR (-1) maps to 0.
        unsafe { SendMessageW(combo, CB_GETCURSEL, 0, 0).max(0) as usize }
    }

    fn combo_add(combo: Hwnd, text: &str) {
        let w = wide(text);
        // SAFETY: combo is a live combo box and w is NUL-terminated.
        unsafe {
            SendMessageW(combo, CB_ADDSTRING, 0, w.as_ptr() as Lparam);
        }
    }

    fn combo_set(combo: Hwnd, index: usize) {
        // SAFETY: combo is a live combo box.
        unsafe {
            SendMessageW(combo, CB_SETCURSEL, index, 0);
        }
    }

    fn b2i(flag: bool) -> i32 {
        if flag {
            1
        } else {
            0
        }
    }

    fn format_clock(secs: f64) -> String {
        let total = secs.max(0.0) as u64;
        format!(
            "{:02}:{:02}:{:02}",
            total / 3600,
            (total % 3600) / 60,
            total % 60
        )
    }

    fn default_output_path() -> PathBuf {
        if let Ok(profile) = std::env::var("USERPROFILE") {
            let root = Path::new(&profile);
            let videos = root.join("Videos");
            if videos.is_dir() {
                return videos.join("rsre-recording.mp4");
            }
            if root.is_dir() {
                return root.join("rsre-recording.mp4");
            }
        }
        PathBuf::from("rsre-recording.mp4")
    }

    fn default_scale() -> f32 {
        // SAFETY: GetDC(NULL) returns the screen DC; GetDeviceCaps is a pure metric query.
        unsafe {
            let hdc = GetDC(ptr::null_mut());
            if hdc.is_null() {
                return 1.0;
            }
            let dpi = GetDeviceCaps(hdc, 88); // LOGPIXELSX
            ReleaseDC(ptr::null_mut(), hdc);
            if dpi >= 96 {
                dpi as f32 / 96.0
            } else {
                1.0
            }
        }
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Phase {
        Idle,
        Starting,
        Recording,
        Paused,
        Stopping,
    }

    enum WorkerCmd {
        Pause,
        Resume,
        Stop,
    }

    enum WorkerEvent {
        Started,
        Status {
            elapsed_secs: f64,
            fps: f64,
            frames: u64,
            dropped: u64,
            bytes: u64,
        },
        Paused,
        Resumed,
        Notice(String),
        Finished {
            output: PathBuf,
            frames: u64,
            duration_ms: u64,
            bytes_written: u64,
        },
        Failed(String),
    }

    fn worker_main(
        config: EngineConfig,
        auto_stop: Option<f64>,
        events: Sender<WorkerEvent>,
        commands: Receiver<WorkerCmd>,
    ) {
        let output_path = config.output.clone();
        let mut engine = match Engine::new(config) {
            Ok(engine) => engine,
            Err(e) => {
                let _ = events.send(WorkerEvent::Failed(e.to_string()));
                return;
            }
        };
        if let Err(e) = engine.start() {
            let _ = events.send(WorkerEvent::Failed(e.to_string()));
            return;
        }
        if events.send(WorkerEvent::Started).is_err() {
            let _ = engine.stop();
            return;
        }
        let mut last_status = Instant::now();
        let mut stop_requested = false;
        loop {
            loop {
                match commands.try_recv() {
                    Ok(WorkerCmd::Pause) => {
                        if engine.state() == EngineState::Recording {
                            match engine.pause() {
                                Ok(()) => {
                                    let _ = events.send(WorkerEvent::Paused);
                                }
                                Err(e) => {
                                    let _ =
                                        events.send(WorkerEvent::Notice(format!("暂停失败：{e}")));
                                }
                            }
                        }
                    }
                    Ok(WorkerCmd::Resume) => {
                        if engine.state() == EngineState::Paused {
                            match engine.resume() {
                                Ok(()) => {
                                    let _ = events.send(WorkerEvent::Resumed);
                                }
                                Err(e) => {
                                    let _ =
                                        events.send(WorkerEvent::Notice(format!("恢复失败：{e}")));
                                }
                            }
                        }
                    }
                    Ok(WorkerCmd::Stop) => {
                        stop_requested = true;
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        stop_requested = true;
                        break;
                    }
                }
            }
            if stop_requested {
                break;
            }
            if engine.state() == EngineState::Error {
                let message = engine
                    .last_error()
                    .map(|e| format!("{}（{}）", e.message, e.code.name()))
                    .unwrap_or_else(|| "引擎进入错误状态".to_owned());
                let _ = engine.stop();
                let _ = events.send(WorkerEvent::Failed(message));
                return;
            }
            let snapshot = engine.metrics_snapshot();
            if let Some(limit) = auto_stop {
                if snapshot.elapsed_secs >= limit {
                    break;
                }
            }
            if last_status.elapsed() >= Duration::from_millis(200) {
                let _ = events.send(WorkerEvent::Status {
                    elapsed_secs: snapshot.elapsed_secs,
                    fps: snapshot.fps,
                    frames: snapshot.frames_encoded,
                    dropped: snapshot.frames_dropped,
                    bytes: snapshot.bytes_written,
                });
                last_status = Instant::now();
            }
            thread::sleep(Duration::from_millis(10));
        }
        match engine.stop() {
            Ok(summary) => {
                let _ = events.send(WorkerEvent::Finished {
                    output: output_path,
                    frames: summary.frames_encoded,
                    duration_ms: summary.duration.as_millis(),
                    bytes_written: summary.bytes_written,
                });
            }
            Err(e) => {
                let _ = events.send(WorkerEvent::Failed(e.to_string()));
            }
        }
    }

    struct AppState {
        hwnd: Hwnd,
        scale: f32,
        font: Hfont,
        bold_font: Hfont,
        source_combo: Hwnd,
        window_combo: Hwnd,
        region_x: Hwnd,
        region_y: Hwnd,
        region_w: Hwnd,
        region_h: Hwnd,
        btn_refresh: Hwnd,
        screen_info: Hwnd,
        output_edit: Hwnd,
        btn_browse: Hwnd,
        btn_open: Hwnd,
        fps_edit: Hwnd,
        duration_edit: Hwnd,
        format_combo: Hwnd,
        audio_combo: Hwnd,
        note_label: Hwnd,
        btn_start: Hwnd,
        btn_pause: Hwnd,
        btn_stop: Hwnd,
        btn_screenshot: Hwnd,
        status_label: Hwnd,
        metrics_label: Hwnd,
        windows: Vec<WindowInfo>,
        phase: Phase,
        closing: bool,
        headless_smoke: bool,
        last_error: Option<String>,
        last_output: PathBuf,
        event_tx: Sender<WorkerEvent>,
        event_rx: Receiver<WorkerEvent>,
        cmd_tx: Option<Sender<WorkerCmd>>,
        worker: Option<JoinHandle<()>>,
    }

    impl AppState {
        fn new(scale: f32) -> Self {
            let (event_tx, event_rx) = mpsc::channel();
            Self {
                hwnd: ptr::null_mut(),
                scale,
                font: ptr::null_mut(),
                bold_font: ptr::null_mut(),
                source_combo: ptr::null_mut(),
                window_combo: ptr::null_mut(),
                region_x: ptr::null_mut(),
                region_y: ptr::null_mut(),
                region_w: ptr::null_mut(),
                region_h: ptr::null_mut(),
                btn_refresh: ptr::null_mut(),
                screen_info: ptr::null_mut(),
                output_edit: ptr::null_mut(),
                btn_browse: ptr::null_mut(),
                btn_open: ptr::null_mut(),
                fps_edit: ptr::null_mut(),
                duration_edit: ptr::null_mut(),
                format_combo: ptr::null_mut(),
                audio_combo: ptr::null_mut(),
                note_label: ptr::null_mut(),
                btn_start: ptr::null_mut(),
                btn_pause: ptr::null_mut(),
                btn_stop: ptr::null_mut(),
                btn_screenshot: ptr::null_mut(),
                status_label: ptr::null_mut(),
                metrics_label: ptr::null_mut(),
                windows: Vec::new(),
                phase: Phase::Idle,
                closing: false,
                headless_smoke: false,
                last_error: None,
                last_output: default_output_path(),
                event_tx,
                event_rx,
                cmd_tx: None,
                worker: None,
            }
        }

        fn s(&self, value: i32) -> i32 {
            (value as f32 * self.scale).round() as i32
        }

        #[allow(clippy::too_many_arguments)] // explicit layout coordinates keep dialog code readable
        fn create_control(
            &self,
            class: &str,
            text: &str,
            style: u32,
            ex_style: u32,
            x: i32,
            y: i32,
            w: i32,
            h: i32,
            id: usize,
            font: Hfont,
        ) -> Hwnd {
            let class_w = wide(class);
            let text_w = wide(text);
            // SAFETY: all strings are NUL-terminated and live for the duration of the call;
            // the parent window is already being created on this UI thread.
            let hwnd = unsafe {
                CreateWindowExW(
                    ex_style,
                    class_w.as_ptr(),
                    text_w.as_ptr(),
                    style,
                    self.s(x),
                    self.s(y),
                    self.s(w),
                    self.s(h),
                    self.hwnd,
                    id as Hmenu,
                    ptr::null_mut(),
                    ptr::null_mut(),
                )
            };
            if !hwnd.is_null() && !font.is_null() {
                // SAFETY: both handles are valid; the control retains the font handle.
                unsafe {
                    SendMessageW(hwnd, WM_SETFONT, font as usize, 1);
                }
            }
            hwnd
        }

        fn on_create(&mut self, hwnd: Hwnd) {
            self.hwnd = hwnd;
            let face = wide("Microsoft YaHei UI");
            // SAFETY: CreateFontW returns a GDI font owned by this window and deleted on destroy.
            unsafe {
                self.font = CreateFontW(
                    -self.s(15),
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
                    CLEARTYPE_QUALITY,
                    0,
                    face.as_ptr(),
                );
                self.bold_font = CreateFontW(
                    -self.s(23),
                    0,
                    0,
                    0,
                    600,
                    0,
                    0,
                    0,
                    DEFAULT_CHARSET,
                    0,
                    0,
                    CLEARTYPE_QUALITY,
                    0,
                    face.as_ptr(),
                );
            }
            let base = WS_CHILD | WS_VISIBLE | WS_CLIPSIBLINGS;
            // SAFETY (whole block): controls are created on the UI thread with live handles and
            // NUL-terminated strings; handles are retained for later updates.
            // Group boxes first so subsequent controls draw above them.
            self.create_control(
                "BUTTON",
                "采集来源",
                base | BS_GROUPBOX,
                0,
                20,
                76,
                824,
                140,
                0,
                self.font,
            );
            self.create_control(
                "BUTTON",
                "输出与音频",
                base | BS_GROUPBOX,
                0,
                20,
                228,
                824,
                148,
                0,
                self.font,
            );
            self.create_control(
                "BUTTON",
                "录制控制",
                base | BS_GROUPBOX,
                0,
                20,
                388,
                824,
                172,
                0,
                self.font,
            );

            self.create_control(
                "STATIC",
                "RSRE 录屏（Li-rp）— 自研跨平台录屏引擎",
                base,
                0,
                20,
                12,
                824,
                34,
                0,
                self.bold_font,
            );
            self.create_control(
                "STATIC",
                "主屏 / 区域 / 窗口 · 自研 H.264 · MP4/MKV · 系统声音 / 麦克风",
                base,
                0,
                20,
                46,
                824,
                22,
                0,
                self.font,
            );

            self.create_control("STATIC", "来源", base, 0, 36, 106, 60, 22, 0, self.font);
            self.source_combo = self.create_control(
                "COMBOBOX",
                "",
                base | WS_TABSTOP | CBS_DROPDOWNLIST | WS_VSCROLL,
                0,
                104,
                102,
                180,
                200,
                ID_SOURCE,
                self.font,
            );
            self.screen_info = self.create_control(
                "STATIC",
                "主屏：读取中…",
                base,
                0,
                300,
                106,
                520,
                22,
                ID_SCREEN_INFO,
                self.font,
            );
            self.create_control("STATIC", "区域 X", base, 0, 36, 142, 54, 22, 0, self.font);
            self.region_x = self.create_control(
                "EDIT",
                "0",
                base | WS_TABSTOP | ES_AUTOHSCROLL | ES_CENTER,
                WS_EX_CLIENTEDGE,
                94,
                138,
                60,
                24,
                ID_REGION_X,
                self.font,
            );
            self.create_control("STATIC", "Y", base, 0, 166, 142, 20, 22, 0, self.font);
            self.region_y = self.create_control(
                "EDIT",
                "0",
                base | WS_TABSTOP | ES_AUTOHSCROLL | ES_CENTER,
                WS_EX_CLIENTEDGE,
                188,
                138,
                60,
                24,
                ID_REGION_Y,
                self.font,
            );
            self.create_control("STATIC", "宽", base, 0, 262, 142, 24, 22, 0, self.font);
            self.region_w = self.create_control(
                "EDIT",
                "1280",
                base | WS_TABSTOP | ES_AUTOHSCROLL | ES_CENTER,
                WS_EX_CLIENTEDGE,
                290,
                138,
                68,
                24,
                ID_REGION_W,
                self.font,
            );
            self.create_control("STATIC", "高", base, 0, 372, 142, 24, 22, 0, self.font);
            self.region_h = self.create_control(
                "EDIT",
                "720",
                base | WS_TABSTOP | ES_AUTOHSCROLL | ES_CENTER,
                WS_EX_CLIENTEDGE,
                400,
                138,
                68,
                24,
                ID_REGION_H,
                self.font,
            );
            self.create_control(
                "STATIC",
                "坐标以主屏左上角为原点，宽高需为偶数",
                base,
                0,
                486,
                142,
                330,
                22,
                0,
                self.font,
            );
            self.create_control("STATIC", "窗口", base, 0, 36, 178, 60, 22, 0, self.font);
            self.window_combo = self.create_control(
                "COMBOBOX",
                "",
                base | WS_TABSTOP | CBS_DROPDOWNLIST | WS_VSCROLL,
                0,
                104,
                174,
                400,
                220,
                ID_WINDOW_COMBO,
                self.font,
            );
            self.btn_refresh = self.create_control(
                "BUTTON",
                "刷新窗口",
                base | WS_TABSTOP | BS_PUSHBUTTON,
                0,
                516,
                170,
                88,
                28,
                ID_BTN_REFRESH,
                self.font,
            );
            self.create_control(
                "STATIC",
                "仅列出当前可见顶层窗口",
                base,
                0,
                618,
                174,
                210,
                22,
                0,
                self.font,
            );

            self.create_control("STATIC", "输出文件", base, 0, 36, 258, 72, 22, 0, self.font);
            self.output_edit = self.create_control(
                "EDIT",
                "",
                base | WS_TABSTOP | ES_AUTOHSCROLL,
                WS_EX_CLIENTEDGE,
                112,
                254,
                490,
                26,
                ID_OUTPUT,
                self.font,
            );
            self.btn_browse = self.create_control(
                "BUTTON",
                "浏览…",
                base | WS_TABSTOP | BS_PUSHBUTTON,
                0,
                610,
                252,
                84,
                28,
                ID_BTN_BROWSE,
                self.font,
            );
            self.btn_open = self.create_control(
                "BUTTON",
                "打开目录",
                base | WS_TABSTOP | BS_PUSHBUTTON,
                0,
                702,
                252,
                92,
                28,
                ID_BTN_OPEN,
                self.font,
            );

            self.create_control("STATIC", "帧率 FPS", base, 0, 36, 302, 72, 22, 0, self.font);
            self.fps_edit = self.create_control(
                "EDIT",
                "20",
                base | WS_TABSTOP | ES_AUTOHSCROLL | ES_CENTER,
                WS_EX_CLIENTEDGE,
                112,
                298,
                60,
                24,
                ID_FPS,
                self.font,
            );
            self.create_control(
                "STATIC",
                "时长(秒, 0=手动)",
                base,
                0,
                196,
                302,
                126,
                22,
                0,
                self.font,
            );
            self.duration_edit = self.create_control(
                "EDIT",
                "0",
                base | WS_TABSTOP | ES_AUTOHSCROLL | ES_CENTER,
                WS_EX_CLIENTEDGE,
                326,
                298,
                60,
                24,
                ID_DURATION,
                self.font,
            );
            self.create_control("STATIC", "容器", base, 0, 410, 302, 44, 22, 0, self.font);
            self.format_combo = self.create_control(
                "COMBOBOX",
                "",
                base | WS_TABSTOP | CBS_DROPDOWNLIST | WS_VSCROLL,
                0,
                458,
                296,
                92,
                160,
                ID_FORMAT,
                self.font,
            );
            self.create_control("STATIC", "音频", base, 0, 566, 302, 42, 22, 0, self.font);
            self.audio_combo = self.create_control(
                "COMBOBOX",
                "",
                base | WS_TABSTOP | CBS_DROPDOWNLIST | WS_VSCROLL,
                0,
                612,
                296,
                214,
                180,
                ID_AUDIO,
                self.font,
            );
            self.note_label = self.create_control(
                "STATIC",
                "提示：选择音频时将自动使用 MKV（PCM S16LE 音轨），可用 VLC / mpv 等播放器播放。",
                base,
                0,
                112,
                338,
                700,
                22,
                ID_NOTE,
                self.font,
            );

            self.btn_start = self.create_control(
                "BUTTON",
                "● 开始录制",
                base | WS_TABSTOP | BS_DEFPUSHBUTTON,
                0,
                36,
                424,
                124,
                40,
                ID_BTN_START,
                self.font,
            );
            self.btn_pause = self.create_control(
                "BUTTON",
                "暂停",
                base | WS_TABSTOP | BS_PUSHBUTTON,
                0,
                172,
                424,
                108,
                40,
                ID_BTN_PAUSE,
                self.font,
            );
            self.btn_stop = self.create_control(
                "BUTTON",
                "停止",
                base | WS_TABSTOP | BS_PUSHBUTTON,
                0,
                292,
                424,
                88,
                40,
                ID_BTN_STOP,
                self.font,
            );
            self.btn_screenshot = self.create_control(
                "BUTTON",
                "截屏 PNG/JPEG/BMP",
                base | WS_TABSTOP | BS_PUSHBUTTON,
                0,
                392,
                424,
                140,
                40,
                ID_BTN_SCREENSHOT,
                self.font,
            );
            self.status_label = self.create_control(
                "STATIC", "就绪", base, 0, 400, 476, 430, 24, ID_STATUS, self.font,
            );
            self.metrics_label = self.create_control(
                "STATIC",
                "选择参数后点击「开始录制」",
                base,
                0,
                400,
                504,
                430,
                24,
                ID_METRICS,
                self.font,
            );

            self.create_control(
                "STATIC",
                "零第三方 crate · 自研 H.264 / MP4 / MKV · Win32 GDI 采集 · Windows WASAPI 音频",
                base,
                0,
                20,
                576,
                824,
                22,
                0,
                self.font,
            );
            self.create_control(
                "STATIC",
                "说明：系统声音通过 WASAPI 默认输出端点回环采集，麦克风通过默认输入端点采集；不含图形化裁剪框。",
                base,
                0,
                20,
                602,
                824,
                22,
                0,
                self.font,
            );

            for item in ["主显示器", "主屏区域", "指定窗口"] {
                combo_add(self.source_combo, item);
            }
            combo_set(self.source_combo, 0);
            for item in ["MP4", "MKV"] {
                combo_add(self.format_combo, item);
            }
            combo_set(self.format_combo, 0);
            for item in ["无音频", "系统声音（回环）", "麦克风", "系统声音 + 麦克风"]
            {
                combo_add(self.audio_combo, item);
            }
            combo_set(self.audio_combo, 0);

            set_text(self.output_edit, &self.last_output.to_string_lossy());
            self.initialize_screen_fields();
            self.refresh_windows();
            self.update_input_states();
            // SAFETY: creates a 200 ms UI timer for draining worker events.
            unsafe {
                SetTimer(self.hwnd, TIMER_ID, 200, ptr::null_mut());
            }
        }

        fn initialize_screen_fields(&mut self) {
            match list_displays(None).ok().and_then(|d| d.into_iter().next()) {
                Some(display) => {
                    set_text(
                        self.screen_info,
                        &format!("主屏：{}×{} 像素", display.width, display.height),
                    );
                    let rw = ((display.width.min(1280)) & !1).max(2);
                    let rh = ((display.height.min(720)) & !1).max(2);
                    set_text(self.region_w, &rw.to_string());
                    set_text(self.region_h, &rh.to_string());
                }
                None => {
                    set_text(self.screen_info, "主屏：读取失败");
                }
            }
        }

        fn refresh_windows(&mut self) {
            match list_windows(None) {
                Ok(windows) => {
                    let own = self.hwnd as usize as u64;
                    self.windows = windows.into_iter().filter(|w| w.id != own).collect();
                    // SAFETY: combo is a live control; reset and re-add filtered items.
                    unsafe {
                        SendMessageW(self.window_combo, CB_RESETCONTENT, 0, 0);
                    }
                    for window in &self.windows {
                        let title = if window.title.trim().is_empty() {
                            "（无标题窗口）".to_owned()
                        } else {
                            window.title.trim().to_owned()
                        };
                        combo_add(
                            self.window_combo,
                            &format!("{}  [{}×{}]", title, window.width, window.height),
                        );
                    }
                    if !self.windows.is_empty() {
                        combo_set(self.window_combo, 0);
                    } else {
                        combo_add(self.window_combo, "（没有可录制的可见窗口）");
                        combo_set(self.window_combo, 0);
                    }
                }
                Err(e) => {
                    self.windows.clear();
                    unsafe {
                        SendMessageW(self.window_combo, CB_RESETCONTENT, 0, 0);
                    }
                    combo_add(self.window_combo, "（窗口枚举失败）");
                    combo_set(self.window_combo, 0);
                    set_text(self.status_label, &format!("窗口枚举失败：{e}"));
                }
            }
            self.update_input_states();
        }

        fn update_input_states(&self) {
            if self.hwnd.is_null() {
                return;
            }
            let locked = self.phase != Phase::Idle;
            let source = combo_sel(self.source_combo);
            let audio_on = combo_sel(self.audio_combo) > 0;
            // SAFETY: all handles are live child controls created in on_create.
            unsafe {
                EnableWindow(self.source_combo, b2i(!locked));
                EnableWindow(self.fps_edit, b2i(!locked));
                EnableWindow(self.duration_edit, b2i(!locked));
                EnableWindow(self.audio_combo, b2i(!locked));
                EnableWindow(self.format_combo, b2i(!locked && !audio_on));
                EnableWindow(self.output_edit, b2i(!locked));
                EnableWindow(self.btn_browse, b2i(!locked));
                EnableWindow(self.btn_open, b2i(!locked));

                let region_enabled = !locked && source == 1;
                for h in [self.region_x, self.region_y, self.region_w, self.region_h] {
                    EnableWindow(h, b2i(region_enabled));
                }
                let window_enabled = !locked && source == 2;
                EnableWindow(self.window_combo, b2i(window_enabled));
                EnableWindow(self.btn_refresh, b2i(window_enabled));

                EnableWindow(self.btn_start, b2i(self.phase == Phase::Idle));
                EnableWindow(
                    self.btn_pause,
                    b2i(matches!(self.phase, Phase::Recording | Phase::Paused)),
                );
                EnableWindow(
                    self.btn_stop,
                    b2i(matches!(
                        self.phase,
                        Phase::Starting | Phase::Recording | Phase::Paused
                    )),
                );
                EnableWindow(
                    self.btn_screenshot,
                    b2i(matches!(
                        self.phase,
                        Phase::Idle | Phase::Recording | Phase::Paused
                    )),
                );
            }
        }

        fn browse_output(&mut self) {
            let current = get_text(self.output_edit);
            let mut file_buf = vec![0u16; 1024];
            for (slot, ch) in file_buf.iter_mut().zip(current.encode_utf16().take(1023)) {
                *slot = ch;
            }
            let filter_text =
                "MP4 视频 (*.mp4)\0*.mp4\0MKV 视频 (*.mkv)\0*.mkv\0所有文件 (*.*)\0*.*\0\0";
            let filter: Vec<u16> = filter_text.encode_utf16().collect();
            let title = wide("保存录制文件");
            let audio_on = combo_sel(self.audio_combo) > 0;
            let mkv = audio_on || combo_sel(self.format_combo) == 1;
            let def_ext = wide(if mkv { "mkv" } else { "mp4" });
            let mut ofn = OpenFileNameW {
                l_struct_size: size_of::<OpenFileNameW>() as u32,
                hwnd_owner: self.hwnd,
                h_instance: ptr::null_mut(),
                lpstr_filter: filter.as_ptr(),
                lpstr_custom_filter: ptr::null_mut(),
                n_max_cust_filter: 0,
                n_filter_index: if mkv { 2 } else { 1 },
                lpstr_file: file_buf.as_mut_ptr(),
                n_max_file: file_buf.len() as u32,
                lpstr_file_title: ptr::null_mut(),
                n_max_file_title: 0,
                lpstr_initial_dir: ptr::null(),
                lpstr_title: title.as_ptr(),
                flags: OFN_OVERWRITEPROMPT | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR | OFN_EXPLORER,
                n_file_offset: 0,
                n_file_extension: 0,
                lpstr_def_ext: def_ext.as_ptr(),
                l_cust_data: 0,
                lpfn_hook: ptr::null_mut(),
                lp_template_name: ptr::null(),
                pv_reserved: ptr::null_mut(),
                dw_reserved: 0,
                flags_ex: 0,
            };
            // SAFETY: OPENFILENAMEW and buffers remain valid for the duration of the call.
            let ok = unsafe { GetSaveFileNameW(&mut ofn) };
            if ok != 0 {
                let len = file_buf
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(file_buf.len());
                let path = String::from_utf16_lossy(&file_buf[..len]);
                set_text(self.output_edit, &path);
                self.last_output = PathBuf::from(path);
            }
        }

        fn open_output_folder(&mut self) {
            let output_text = get_text(self.output_edit);
            let candidate = if output_text.trim().is_empty() {
                self.last_output.clone()
            } else {
                PathBuf::from(output_text.trim())
            };
            let dir = if candidate.is_dir() {
                candidate
            } else {
                candidate
                    .parent()
                    .filter(|p| !p.as_os_str().is_empty())
                    .map(Path::to_path_buf)
                    .unwrap_or_else(|| PathBuf::from("."))
            };
            let verb = wide("open");
            let target = wide(&dir.to_string_lossy());
            // SAFETY: strings are NUL-terminated; Explorer handles the folder path.
            unsafe {
                ShellExecuteW(
                    self.hwnd,
                    verb.as_ptr(),
                    target.as_ptr(),
                    ptr::null(),
                    ptr::null(),
                    SW_SHOWNORMAL,
                );
            }
        }

        fn collect_source(&self) -> std::result::Result<CaptureSource, String> {
            let source_index = combo_sel(self.source_combo);
            Ok(match source_index {
                1 => {
                    let x: i32 = get_text(self.region_x)
                        .trim()
                        .parse()
                        .map_err(|_| "区域 X 必须是整数".to_owned())?;
                    let y: i32 = get_text(self.region_y)
                        .trim()
                        .parse()
                        .map_err(|_| "区域 Y 必须是整数".to_owned())?;
                    let width: u32 = get_text(self.region_w)
                        .trim()
                        .parse()
                        .map_err(|_| "区域宽度必须是正整数".to_owned())?;
                    let height: u32 = get_text(self.region_h)
                        .trim()
                        .parse()
                        .map_err(|_| "区域高度必须是正整数".to_owned())?;
                    if width == 0 || height == 0 {
                        return Err("区域宽高必须大于 0".to_owned());
                    }
                    if width % 2 != 0 || height % 2 != 0 {
                        return Err("区域宽高必须为偶数（H.264 4:2:0 要求）".to_owned());
                    }
                    if x < 0 || y < 0 {
                        return Err("区域 X / Y 不能为负数（仅支持主屏范围）".to_owned());
                    }
                    CaptureSource::Region {
                        display: None,
                        rect: Rect::new(x, y, width, height),
                    }
                }
                2 => {
                    let index = combo_sel(self.window_combo);
                    let window = self
                        .windows
                        .get(index)
                        .ok_or_else(|| "请先刷新并选择一个可见窗口".to_owned())?;
                    CaptureSource::Window { id: window.id }
                }
                _ => CaptureSource::PrimaryDisplay,
            })
        }

        fn default_screenshot_path(&self) -> PathBuf {
            let output = get_text(self.output_edit);
            let mut path = if output.trim().is_empty() {
                self.last_output.clone()
            } else {
                PathBuf::from(output.trim())
            };
            path.set_file_name("screenshot.png");
            path
        }

        fn choose_screenshot_path(&self) -> Option<PathBuf> {
            let default_path = self.default_screenshot_path();
            let mut file_buf = vec![0u16; 1024];
            for (slot, ch) in file_buf
                .iter_mut()
                .zip(default_path.to_string_lossy().encode_utf16().take(1023))
            {
                *slot = ch;
            }
            let filter_text = "PNG 图片 (*.png)\0*.png\0JPEG 图片 (*.jpg;*.jpeg)\0*.jpg;*.jpeg\0BMP 图片 (*.bmp)\0*.bmp\0\0";
            let filter: Vec<u16> = filter_text.encode_utf16().collect();
            let title = wide("保存截图");
            let def_ext = wide("png");
            let mut ofn = OpenFileNameW {
                l_struct_size: size_of::<OpenFileNameW>() as u32,
                hwnd_owner: self.hwnd,
                h_instance: ptr::null_mut(),
                lpstr_filter: filter.as_ptr(),
                lpstr_custom_filter: ptr::null_mut(),
                n_max_cust_filter: 0,
                n_filter_index: 1,
                lpstr_file: file_buf.as_mut_ptr(),
                n_max_file: file_buf.len() as u32,
                lpstr_file_title: ptr::null_mut(),
                n_max_file_title: 0,
                lpstr_initial_dir: ptr::null(),
                lpstr_title: title.as_ptr(),
                flags: OFN_OVERWRITEPROMPT | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR | OFN_EXPLORER,
                n_file_offset: 0,
                n_file_extension: 0,
                lpstr_def_ext: def_ext.as_ptr(),
                l_cust_data: 0,
                lpfn_hook: ptr::null_mut(),
                lp_template_name: ptr::null(),
                pv_reserved: ptr::null_mut(),
                dw_reserved: 0,
                flags_ex: 0,
            };
            // SAFETY: OPENFILENAMEW and buffers remain valid for the duration of the call.
            let ok = unsafe { GetSaveFileNameW(&mut ofn) };
            if ok == 0 {
                return None;
            }
            let len = file_buf
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(file_buf.len());
            Some(PathBuf::from(String::from_utf16_lossy(&file_buf[..len])))
        }

        fn capture_screenshot_to(&mut self, path: &Path) -> std::result::Result<(), String> {
            let capture = self.collect_source()?;
            let cfg = EngineConfig {
                capture,
                ..EngineConfig::default()
            };
            let options = ScreenshotOptions {
                timeout: MediaDuration::from_secs(5),
                jpeg_quality: 92,
                font_path: None,
            };
            let summary = save_screenshot(&cfg, path, &options).map_err(|e| e.to_string())?;
            set_text(self.status_label, "✓ 截图已保存");
            set_text(
                self.metrics_label,
                &format!(
                    "截图 {}×{} · {:.1} KB · {}",
                    summary.width,
                    summary.height,
                    summary.bytes_written as f64 / 1024.0,
                    summary.path.to_string_lossy()
                ),
            );
            Ok(())
        }

        fn take_screenshot(&mut self) {
            let Some(path) = self.choose_screenshot_path() else {
                return;
            };
            if let Err(message) = self.capture_screenshot_to(&path) {
                set_text(self.status_label, "✗ 截图失败");
                self.show_error(&format!("截图失败：{message}"));
            }
        }

        fn collect_config(&mut self) -> std::result::Result<(EngineConfig, Option<f64>), String> {
            let capture = self.collect_source()?;

            let fps: u32 = get_text(self.fps_edit)
                .trim()
                .parse()
                .map_err(|_| "帧率 FPS 必须是整数".to_owned())?;
            if !(1..=120).contains(&fps) {
                return Err("帧率 FPS 必须在 1..=120 之间".to_owned());
            }
            let duration: f64 = get_text(self.duration_edit)
                .trim()
                .parse()
                .map_err(|_| "时长必须是数字（秒，0 表示手动停止）".to_owned())?;
            if !duration.is_finite() || duration < 0.0 {
                return Err("时长必须是非负数字".to_owned());
            }
            let auto_stop = if duration == 0.0 {
                None
            } else {
                Some(duration)
            };

            let audio_mode = match combo_sel(self.audio_combo) {
                1 => AudioMode::System,
                2 => AudioMode::Microphone,
                3 => AudioMode::SystemAndMicrophone,
                _ => AudioMode::Disabled,
            };
            let container = if combo_sel(self.format_combo) == 1 {
                ContainerFormat::Mkv
            } else {
                ContainerFormat::Mp4
            };
            let mut container = if audio_mode != AudioMode::Disabled {
                ContainerFormat::Mkv
            } else {
                container
            };
            let output_text = get_text(self.output_edit).trim().to_owned();
            if output_text.is_empty() {
                return Err("输出文件路径不能为空".to_owned());
            }
            let mut output = PathBuf::from(&output_text);
            let want_ext = container.extension();
            let ext = output
                .extension()
                .and_then(|e| e.to_str())
                .map(|e| e.to_ascii_lowercase());
            match ext.as_deref() {
                Some(e) if e == want_ext => {}
                Some("mp4") | Some("mkv") | None => {
                    output.set_extension(want_ext);
                    container = if want_ext == "mkv" {
                        ContainerFormat::Mkv
                    } else {
                        ContainerFormat::Mp4
                    };
                    if container == ContainerFormat::Mkv {
                        combo_set(self.format_combo, 1);
                    } else {
                        combo_set(self.format_combo, 0);
                    }
                    set_text(self.output_edit, &output.to_string_lossy());
                }
                Some(_) => {
                    // Preserve a custom extension only when the user explicitly typed one.
                }
            }

            let config = EngineConfig {
                output,
                container,
                capture,
                fps,
                mp4_mode: Mp4Mode::Fragmented,
                title: Some("RSRE Li-rp Recording".to_owned()),
                audio: AudioConfig {
                    mode: audio_mode,
                    codec: AudioCodec::PcmS16Le,
                    sample_rate: 48_000,
                    channels: 2,
                    ..AudioConfig::default()
                },
                ..EngineConfig::default()
            };
            config.validate().map_err(|e| e.to_string())?;
            if let Some(e) = config.compatibility_error() {
                return Err(e.to_string());
            }
            Ok((config, auto_stop))
        }

        fn start_recording(&mut self) {
            if self.phase != Phase::Idle {
                return;
            }
            let (config, auto_stop) = match self.collect_config() {
                Ok(v) => v,
                Err(msg) => {
                    self.show_error(&msg);
                    return;
                }
            };
            let (cmd_tx, cmd_rx) = mpsc::channel();
            let events = self.event_tx.clone();
            let handle = match thread::Builder::new()
                .name("rsre-gui-recorder".to_owned())
                .spawn(move || worker_main(config, auto_stop, events, cmd_rx))
            {
                Ok(h) => h,
                Err(e) => {
                    self.show_error(&format!("无法创建录制线程：{e}"));
                    return;
                }
            };
            self.cmd_tx = Some(cmd_tx);
            self.worker = Some(handle);
            self.last_error = None;
            self.phase = Phase::Starting;
            set_text(self.status_label, "正在准备录制…");
            set_text(self.metrics_label, "初始化采集与编码器");
            set_text(self.btn_pause, "暂停");
            self.update_input_states();
            // SAFETY: buttons are live controls; move keyboard focus to the pause button.
            unsafe {
                SetFocus(self.btn_pause);
            }
        }

        fn send_command(&self, cmd: WorkerCmd) {
            if let Some(tx) = &self.cmd_tx {
                let _ = tx.send(cmd);
            }
        }

        fn stop_recording(&mut self) {
            if matches!(
                self.phase,
                Phase::Recording | Phase::Paused | Phase::Starting
            ) {
                self.phase = Phase::Stopping;
                set_text(self.status_label, "正在停止并保存文件…");
                self.update_input_states();
                self.send_command(WorkerCmd::Stop);
            } else if self.phase == Phase::Stopping {
                self.send_command(WorkerCmd::Stop);
            }
        }

        fn join_worker(&mut self) {
            self.cmd_tx = None;
            if let Some(handle) = self.worker.take() {
                let _ = handle.join();
            }
        }

        fn show_error(&self, message: &str) {
            if self.headless_smoke {
                return;
            }
            let text = wide(message);
            let caption = wide("RSRE 录屏");
            // SAFETY: strings are NUL-terminated; modal message box belongs to this window.
            unsafe {
                MessageBoxW(
                    self.hwnd,
                    text.as_ptr(),
                    caption.as_ptr(),
                    MB_OK | MB_ICONERROR,
                );
            }
        }

        fn handle_event(&mut self, event: WorkerEvent) {
            match event {
                WorkerEvent::Started => {
                    if self.phase == Phase::Starting {
                        self.phase = Phase::Recording;
                        set_text(self.status_label, "● 正在录制");
                        set_text(self.btn_pause, "暂停");
                        self.update_input_states();
                    }
                }
                WorkerEvent::Status {
                    elapsed_secs,
                    fps,
                    frames,
                    dropped,
                    bytes,
                } => {
                    if matches!(self.phase, Phase::Recording | Phase::Paused) {
                        let status = if self.phase == Phase::Paused {
                            "⏸ 已暂停"
                        } else {
                            "● 正在录制"
                        };
                        set_text(self.status_label, status);
                        set_text(
                            self.metrics_label,
                            &format!(
                                "时间 {} · {:.1} fps · 帧 {} · 丢帧 {} · {:.2} MB",
                                format_clock(elapsed_secs),
                                fps,
                                frames,
                                dropped,
                                bytes as f64 / (1024.0 * 1024.0)
                            ),
                        );
                    }
                }
                WorkerEvent::Paused => {
                    if self.phase == Phase::Recording {
                        self.phase = Phase::Paused;
                        set_text(self.status_label, "⏸ 已暂停");
                        set_text(self.btn_pause, "恢复");
                        self.update_input_states();
                    }
                }
                WorkerEvent::Resumed => {
                    if self.phase == Phase::Paused {
                        self.phase = Phase::Recording;
                        set_text(self.status_label, "● 正在录制");
                        set_text(self.btn_pause, "暂停");
                        self.update_input_states();
                    }
                }
                WorkerEvent::Notice(message) => {
                    set_text(self.status_label, &message);
                }
                WorkerEvent::Finished {
                    output,
                    frames,
                    duration_ms,
                    bytes_written,
                } => {
                    self.join_worker();
                    self.phase = Phase::Idle;
                    self.last_output = output.clone();
                    set_text(self.output_edit, &output.to_string_lossy());
                    set_text(self.status_label, "✓ 录制完成");
                    set_text(
                        self.metrics_label,
                        &format!(
                            "时长 {:.1}s · 编码 {} 帧 · {:.2} MB · {}",
                            duration_ms as f64 / 1000.0,
                            frames,
                            bytes_written as f64 / (1024.0 * 1024.0),
                            output.to_string_lossy()
                        ),
                    );
                    set_text(self.btn_pause, "暂停");
                    self.update_input_states();
                    if self.closing {
                        // SAFETY: destroys this window on the UI thread, ending the message loop.
                        unsafe {
                            DestroyWindow(self.hwnd);
                        }
                    }
                }
                WorkerEvent::Failed(message) => {
                    self.join_worker();
                    self.phase = Phase::Idle;
                    self.last_error = Some(message.clone());
                    set_text(self.status_label, "✗ 录制失败");
                    set_text(self.metrics_label, &message);
                    set_text(self.btn_pause, "暂停");
                    self.update_input_states();
                    if self.closing {
                        // SAFETY: destroys this window on the UI thread.
                        unsafe {
                            DestroyWindow(self.hwnd);
                        }
                    } else {
                        self.show_error(&message);
                    }
                }
            }
        }

        fn on_timer(&mut self) {
            loop {
                match self.event_rx.try_recv() {
                    Ok(event) => self.handle_event(event),
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        if matches!(
                            self.phase,
                            Phase::Starting | Phase::Recording | Phase::Paused | Phase::Stopping
                        ) {
                            self.join_worker();
                            self.phase = Phase::Idle;
                            set_text(self.status_label, "✗ 录制线程意外退出");
                            set_text(self.metrics_label, "请重试或查看 CLI 输出");
                            self.update_input_states();
                            if self.closing {
                                unsafe {
                                    DestroyWindow(self.hwnd);
                                }
                            }
                        }
                        break;
                    }
                }
            }
        }

        fn on_command(&mut self, id: usize, code: u32) {
            match (id, code) {
                (ID_BTN_START, BN_CLICKED) => self.start_recording(),
                (ID_BTN_PAUSE, BN_CLICKED) => match self.phase {
                    Phase::Recording => self.send_command(WorkerCmd::Pause),
                    Phase::Paused => self.send_command(WorkerCmd::Resume),
                    _ => {}
                },
                (ID_BTN_STOP, BN_CLICKED) => self.stop_recording(),
                (ID_BTN_SCREENSHOT, BN_CLICKED) => self.take_screenshot(),
                (ID_BTN_BROWSE, BN_CLICKED) => self.browse_output(),
                (ID_BTN_OPEN, BN_CLICKED) => self.open_output_folder(),
                (ID_BTN_REFRESH, BN_CLICKED) => self.refresh_windows(),
                (ID_SOURCE, CBN_SELCHANGE) => {
                    if combo_sel(self.source_combo) == 2 && self.windows.is_empty() {
                        self.refresh_windows();
                    }
                    self.update_input_states();
                }
                (ID_AUDIO, CBN_SELCHANGE) => {
                    let audio_on = combo_sel(self.audio_combo) > 0;
                    if audio_on {
                        combo_set(self.format_combo, 1);
                        set_text(
                            self.note_label,
                            "已选择音频：容器固定为 MKV（PCM S16LE 音轨），请使用 VLC / mpv 等播放器播放。",
                        );
                    } else {
                        set_text(
                            self.note_label,
                            "提示：选择音频时将自动使用 MKV（PCM S16LE 音轨），可用 VLC / mpv 等播放器播放。",
                        );
                    }
                    self.update_input_states();
                }
                _ => {}
            }
        }

        fn on_close(&mut self) {
            if self.phase != Phase::Idle {
                if self.closing {
                    return;
                }
                let text = wide("正在录制，是否停止录制并退出？");
                let caption = wide("退出确认");
                // SAFETY: strings are NUL-terminated; modal confirmation belongs to this window.
                let answer = unsafe {
                    MessageBoxW(
                        self.hwnd,
                        text.as_ptr(),
                        caption.as_ptr(),
                        MB_YESNO | MB_ICONQUESTION,
                    )
                };
                if answer == IDYES {
                    self.closing = true;
                    self.stop_recording();
                }
                return;
            }
            // SAFETY: no recording in progress; close the window normally.
            unsafe {
                DestroyWindow(self.hwnd);
            }
        }

        fn on_destroy(&mut self) {
            // SAFETY: kills this window's timer; PostQuitMessage ends the message loop.
            unsafe {
                KillTimer(self.hwnd, TIMER_ID);
                PostQuitMessage(0);
            }
        }

        fn cleanup(&mut self) {
            self.cmd_tx = None;
            if let Some(handle) = self.worker.take() {
                let _ = handle.join();
            }
            // SAFETY: GDI font objects created in on_create are no longer selected into any
            // control after the window is destroyed; releasing them here avoids leaks.
            unsafe {
                if !self.font.is_null() {
                    DeleteObject(self.font);
                    self.font = ptr::null_mut();
                }
                if !self.bold_font.is_null() {
                    DeleteObject(self.bold_font);
                    self.bold_font = ptr::null_mut();
                }
            }
        }
    }

    unsafe extern "system" fn wnd_proc(
        hwnd: Hwnd,
        msg: u32,
        wparam: Wparam,
        lparam: Lparam,
    ) -> Lresult {
        let state_ptr = APP_PTR.load(Ordering::Acquire);
        if state_ptr.is_null() {
            // SAFETY: default handling before/after state registration.
            return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
        }
        // SAFETY: single UI thread owns the boxed AppState; it outlives the window.
        let state = unsafe { &mut *state_ptr };
        match msg {
            WM_CREATE => {
                state.on_create(hwnd);
                0
            }
            WM_COMMAND => {
                let id = wparam & 0xFFFF;
                let code = ((wparam >> 16) & 0xFFFF) as u32;
                state.on_command(id, code);
                0
            }
            WM_TIMER => {
                if wparam == TIMER_ID {
                    state.on_timer();
                }
                0
            }
            WM_CLOSE => {
                state.on_close();
                0
            }
            WM_DESTROY => {
                state.on_destroy();
                0
            }
            WM_CTLCOLORSTATIC | WM_CTLCOLORBTN => {
                // Fill label/button backgrounds with the dialog face color instead of white.
                let hdc = wparam as Hdc;
                unsafe {
                    SetBkColor(hdc, GetSysColor(COLOR_BTNFACE));
                    SetBkMode(hdc, 1);
                    GetSysColorBrush(COLOR_BTNFACE) as isize
                }
            }
            _ => {
                // SAFETY: default handling for unhandled messages.
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
        }
    }

    pub fn run() -> i32 {
        let args: Vec<String> = std::env::args().skip(1).collect();
        if args.iter().any(|a| a == "--version") {
            println!("rsre-gui {VERSION}");
            return 0;
        }
        if args.iter().any(|a| a == "--help") {
            println!(
                "rsre-gui {VERSION}\n\nNative Windows desktop recorder for the RSRE / Li-rp engine.\nUsage: rsre-gui.exe [--smoke] [--smoke-record] [--smoke-screenshot] [--version]\n  --smoke             construct the window and controls without showing it, then exit\n  --smoke-record      run a hidden 1-second GUI recording smoke test and exit\n  --smoke-screenshot  run a hidden GUI screenshot smoke test and exit\n  --version           print version"
            );
            return 0;
        }
        let smoke = args.iter().any(|a| a == "--smoke");
        let smoke_record = args.iter().any(|a| a == "--smoke-record");
        let smoke_screenshot = args.iter().any(|a| a == "--smoke-screenshot");
        // SAFETY: process-wide DPI awareness before any window/metric is created.
        unsafe {
            SetProcessDPIAware();
        }
        let scale = default_scale();
        // Apartment-threaded COM is required by the common Save File dialog on the UI thread.
        // SAFETY: balanced by CoUninitialize below when the call succeeds.
        let com_hr = unsafe { CoInitializeEx(ptr::null_mut(), 0x2) };
        let com_owned = com_hr >= 0;

        // SAFETY: win32 module/class registration with NUL-terminated strings.
        let hinstance = unsafe { GetModuleHandleW(ptr::null()) };
        let class_name = wide("RsreGuiWindowClass");
        let cursor = unsafe { LoadCursorW(ptr::null_mut(), IDC_ARROW as *const u16) };
        let brush = unsafe { GetSysColorBrush(COLOR_BTNFACE) };
        let wc = WndClassExW {
            cb_size: size_of::<WndClassExW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfn_wnd_proc: Some(wnd_proc),
            cb_cls_extra: 0,
            cb_wnd_extra: 0,
            h_instance: hinstance,
            h_icon: ptr::null_mut(),
            h_cursor: cursor,
            hbr_background: brush,
            lpsz_menu_name: ptr::null(),
            lpsz_class_name: class_name.as_ptr(),
            h_icon_sm: ptr::null_mut(),
        };
        // SAFETY: wc and class_name stay valid for the call.
        let atom = unsafe { RegisterClassExW(&wc) };
        if atom == 0 {
            eprintln!("RegisterClassExW failed");
            if com_owned {
                unsafe { CoUninitialize() };
            }
            return 1;
        }

        let mut state = Box::new(AppState::new(scale));
        let state_ptr = &mut *state as *mut AppState;
        APP_PTR.store(state_ptr, Ordering::Release);
        let title = wide("RSRE 录屏（Li-rp）");
        // Clip children during parent repaint and clip siblings so alt-tab/uncover does not
        // flash the dialog background over controls.
        let style = WS_OVERLAPPED
            | WS_CAPTION
            | WS_SYSMENU
            | WS_MINIMIZEBOX
            | WS_CLIPCHILDREN
            | if smoke || smoke_record || smoke_screenshot {
                0
            } else {
                WS_VISIBLE
            };
        // SAFETY: strings and state pointer remain live during and after window creation.
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_CONTROLPARENT,
                class_name.as_ptr(),
                title.as_ptr(),
                style,
                80,
                60,
                (880.0 * scale).round() as i32,
                (692.0 * scale).round() as i32,
                ptr::null_mut(),
                ptr::null_mut(),
                hinstance,
                state_ptr as *mut c_void,
            )
        };
        if hwnd.is_null() {
            APP_PTR.store(ptr::null_mut(), Ordering::Release);
            state.cleanup();
            drop(state);
            eprintln!("CreateWindowExW failed");
            if com_owned {
                unsafe { CoUninitialize() };
            }
            return 1;
        }
        if smoke_screenshot {
            state.headless_smoke = true;
            let out = std::env::temp_dir().join("rsre-gui-smoke.png");
            let _ = std::fs::remove_file(&out);
            combo_set(state.source_combo, 0);
            let result = state.capture_screenshot_to(&out);
            let mut msg: Msg = unsafe { std::mem::zeroed() };
            // SAFETY: destroys the hidden test window and drains its quit message.
            unsafe {
                DestroyWindow(hwnd);
                while PeekMessageW(&mut msg, ptr::null_mut(), 0, 0, 1) != 0 {
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            APP_PTR.store(ptr::null_mut(), Ordering::Release);
            state.cleanup();
            drop(state);
            if com_owned {
                unsafe { CoUninitialize() };
            }
            let png_ok = std::fs::read(&out)
                .map(|bytes| bytes.len() > 8 && bytes.starts_with(b"\x89PNG\r\n\x1a\n"))
                .unwrap_or(false);
            match result {
                Ok(()) if png_ok => {
                    println!("GUI_SCREENSHOT_SMOKE_OK {}", out.display());
                    return 0;
                }
                Ok(()) => {
                    eprintln!("GUI_SCREENSHOT_SMOKE_FAILED: output file missing or not PNG");
                    return 1;
                }
                Err(message) => {
                    eprintln!("GUI_SCREENSHOT_SMOKE_FAILED: {message}");
                    return 1;
                }
            }
        }
        if smoke_record {
            state.headless_smoke = true;
            let out = std::env::temp_dir().join("rsre-gui-smoke.mp4");
            let _ = std::fs::remove_file(&out);
            combo_set(state.source_combo, 0);
            combo_set(state.audio_combo, 0);
            combo_set(state.format_combo, 0);
            set_text(state.fps_edit, "5");
            set_text(state.duration_edit, "1");
            set_text(state.output_edit, &out.to_string_lossy());
            state.start_recording();
            let mut msg: Msg = unsafe { std::mem::zeroed() };
            let deadline = Instant::now() + Duration::from_secs(30);
            while Instant::now() < deadline {
                // SAFETY: message pump on the UI thread for the hidden test window.
                unsafe {
                    while PeekMessageW(&mut msg, ptr::null_mut(), 0, 0, 1) != 0 {
                        TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                }
                if state.phase == Phase::Idle && state.worker.is_none() {
                    break;
                }
                thread::sleep(Duration::from_millis(10));
            }
            if state.phase != Phase::Idle || state.worker.is_some() {
                state.stop_recording();
                let grace = Instant::now() + Duration::from_secs(10);
                while Instant::now() < grace
                    && (state.phase != Phase::Idle || state.worker.is_some())
                {
                    // SAFETY: continue pumping so Finished/Failed and timer events arrive.
                    unsafe {
                        while PeekMessageW(&mut msg, ptr::null_mut(), 0, 0, 1) != 0 {
                            TranslateMessage(&msg);
                            DispatchMessageW(&msg);
                        }
                    }
                    thread::sleep(Duration::from_millis(10));
                }
            }
            let file_ok = std::fs::metadata(&out)
                .map(|m| m.len() > 0)
                .unwrap_or(false);
            let ok = state.last_error.is_none()
                && state.phase == Phase::Idle
                && state.worker.is_none()
                && file_ok;
            let detail = state
                .last_error
                .clone()
                .unwrap_or_else(|| get_text(state.metrics_label));
            // SAFETY: destroys the hidden test window and drains its quit message.
            unsafe {
                DestroyWindow(hwnd);
                while PeekMessageW(&mut msg, ptr::null_mut(), 0, 0, 1) != 0 {
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            APP_PTR.store(ptr::null_mut(), Ordering::Release);
            state.cleanup();
            drop(state);
            if com_owned {
                unsafe { CoUninitialize() };
            }
            if ok {
                println!("GUI_RECORD_SMOKE_OK {}", out.display());
                return 0;
            } else {
                eprintln!("GUI_RECORD_SMOKE_FAILED: {detail}");
                return 1;
            }
        }
        if smoke {
            // SAFETY: window exists with all controls constructed; close it without showing.
            unsafe {
                DestroyWindow(hwnd);
                let mut msg: Msg = std::mem::zeroed();
                while GetMessageW(&mut msg, ptr::null_mut(), 0, 0) > 0 {
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            APP_PTR.store(ptr::null_mut(), Ordering::Release);
            state.cleanup();
            drop(state);
            if com_owned {
                unsafe { CoUninitialize() };
            }
            println!("GUI_SMOKE_OK");
            return 0;
        }
        // SAFETY: window is live; show/update on UI thread.
        unsafe {
            ShowWindow(hwnd, SW_SHOW);
            UpdateWindow(hwnd);
        }
        let mut exit_code = 0;
        loop {
            let mut msg: Msg = unsafe { std::mem::zeroed() };
            // SAFETY: message loop on the UI thread; IsDialogMessageW enables Tab/Enter navigation.
            let ret = unsafe { GetMessageW(&mut msg, ptr::null_mut(), 0, 0) };
            if ret < 0 {
                exit_code = 1;
                break;
            }
            if ret == 0 {
                break;
            }
            unsafe {
                if IsDialogMessageW(hwnd, &mut msg) == 0 {
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
        }
        APP_PTR.store(ptr::null_mut(), Ordering::Release);
        state.cleanup();
        drop(state);
        if com_owned {
            unsafe { CoUninitialize() };
        }
        exit_code
    }
}
