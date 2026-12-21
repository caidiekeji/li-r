//! RSRE command-line tool: record, list displays/windows, capabilities and diagnostics.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use rsre::annotate::Annotation;
use rsre::capture::{list_displays, list_windows};
use rsre::config::{
    json_string, AudioCodec, AudioMode, CaptureSource, ContainerFormat, CursorMode, EngineConfig,
    LogLevel, Mp4Mode, OverflowPolicy, VideoProfile,
};
use rsre::engine::{Engine, EngineState};
use rsre::frame::Rect;
use rsre::screenshot::{save_annotated_screenshot, ScreenshotOptions};
use rsre::telemetry::Event;
use rsre::time::MediaDuration;

fn usage() -> &'static str {
    "rsre — self-developed screen recording engine (Li-rp)\n\
\n\
USAGE:\n\
  rsre record [OPTIONS]\n\
  rsre displays [--display :99]\n\
  rsre windows [--display :99]\n\
  rsre audio-devices [system|microphone]\n\
  rsre capabilities\n\
  rsre diagnose <DIR>\n\
  rsre --version\n\
\n\
RECORD OPTIONS:\n\
  -o, --output PATH            Output file (default recording.mp4)\n\
      --container mp4|mkv      Container (default inferred from output extension)\n\
      --source SPEC            synthetic[:WxH] | primary | display:<id> | window:<id> |\n\
                               region:<x,y,w,h>[@display]\n\
      --display NAME           X11 display, e.g. :99\n\
      --fps N                  1..=120 (default 60)\n\
      --bitrate-mbps F         Target bitrate in Mbps (default 8)\n\
      --keyframe-ms N          Keyframe interval (default 2000)\n\
      --cursor visible|hidden  Cursor compositing (default visible)\n\
      --queue N                Bounded capture queue depth 1..=64 (default 3)\n\
      --policy POLICY          drop-oldest|coalesce-dirty|backpressure\n\
      --max-frame-age-ms N     Frame expiry threshold (default 100)\n\
      --mp4-mode MODE          fragmented|faststart (default fragmented)\n\
      --fragment-ms N          fMP4 fragment/flush interval (default 500)\n\
      --interleave-ms N        Audio/video interleave hold-back (default 200)\n\
      --audio MODE             off|synthetic|system|microphone|system+mic\n\
      --sample-rate N          Audio sample rate (default 48000)\n\
      --channels N             1 or 2 (default 2)\n\
      --aec                    Enable NLMS echo cancellation (requires system+mic)\n\
      --system-device ID|N     WASAPI system endpoint ID or 1-based index (Windows; default endpoint if unset)\n\
      --microphone-device ID|N WASAPI microphone endpoint ID or 1-based index (Windows)\n\
      --separate-tracks        Write system and microphone as separate MKV tracks\n\
      --system-gain F          System audio gain 0.0..=4.0 (default 1.0)\n\
      --microphone-gain F      Microphone gain 0.0..=4.0 (default 1.0)\n\
      --segment-seconds S      Enable segmentation by duration (>= 0.1s)\n\
      --segment-bytes N        Enable segmentation by size (bytes)\n\
      --title TEXT             Container title metadata\n\
      --log-level LEVEL        error|warn|info|debug|trace (default info)\n\
      --log-file PATH          Append structured JSON logs to file\n\
      --log-sensitive          Allow paths in logs/diagnostics (off by default)\n\
      --diagnostics DIR        Auto-export diagnostics bundle on stop\n\
      --duration SECONDS       Stop automatically after this wall-clock duration\n\
      --duration-ms N          Stop automatically after N milliseconds\n\
\n\
SCREENSHOT / ANNOTATE OPTIONS:\n\
  -o, --output PATH            Output image (.png, .jpg/.jpeg or .bmp; default screenshot.png)\n\
      --source SPEC            Same source spec as record (default primary)\n\
      --display NAME           X11 display, e.g. :99\n\
      --cursor visible|hidden  Cursor compositing (default visible)\n\
      --timeout-ms N           First-frame timeout in milliseconds 1..=60000 (default 5000)\n\
      --jpeg-quality N         JPEG quality 1..=100 (default 90)\n\
      --font PATH              Unicode font file for text labels (FreeType builds)\n\
      --op SPEC                Add an annotation (repeatable; see ANNOTATION OPS)\n\
\n\
ANNOTATION OPS (pixel coordinates, top-left origin, rendered in command order):\n\
  rect:x,y,w,h[,color[,thickness[,filled]]]\n\
  ellipse:x,y,w,h[,color[,thickness[,filled]]]\n\
  line:x1,y1,x2,y2[,color[,thickness]]\n\
  arrow:x1,y1,x2,y2[,color[,thickness]]\n\
  text:x,y,scale,color,text...\n\
  number:x,y,radius,color,label\n\
  mosaic:x,y,w,h,block\n\
  highlight:x,y,w,h,color,alpha\n\
  redact:x,y,w,h,color\n\
  color is #RRGGBB, RRGGBB or red|orange|yellow|green|blue|white|black\n\
\n\
SIGNALS (Unix): SIGINT/SIGTERM stop, SIGUSR1 toggle pause/resume, SIGUSR2 resume.\n"
}

struct ArgReader {
    args: Vec<String>,
    index: usize,
}

impl ArgReader {
    fn new(args: Vec<String>) -> Self {
        Self { args, index: 0 }
    }
    fn next(&mut self) -> Option<String> {
        if self.index >= self.args.len() {
            return None;
        }
        let v = self.args[self.index].clone();
        self.index += 1;
        Some(v)
    }
    fn value(&mut self, flag: &str) -> Result<String, String> {
        self.next()
            .ok_or_else(|| format!("missing value for {flag}"))
    }
}

fn parse_on_off_bool(v: &str, flag: &str) -> Result<bool, String> {
    match v {
        "1" | "true" | "on" | "yes" => Ok(true),
        "0" | "false" | "off" | "no" => Ok(false),
        _ => Err(format!("invalid boolean '{v}' for {flag}")),
    }
}

fn parse_source(spec: &str) -> Result<CaptureSource, String> {
    if spec == "primary" {
        return Ok(CaptureSource::PrimaryDisplay);
    }
    if let Some(rest) = spec.strip_prefix("synthetic") {
        if rest.is_empty() {
            return Ok(CaptureSource::Synthetic {
                width: 1280,
                height: 720,
                animated: true,
            });
        }
        let dims = rest
            .strip_prefix(':')
            .ok_or("synthetic source format is synthetic[:WxH]")?;
        let (w, h) = dims
            .split_once('x')
            .ok_or("synthetic source format is synthetic[:WxH]")?;
        let width: u32 = w.parse().map_err(|_| format!("bad width in '{spec}'"))?;
        let height: u32 = h.parse().map_err(|_| format!("bad height in '{spec}'"))?;
        return Ok(CaptureSource::Synthetic {
            width,
            height,
            animated: true,
        });
    }
    if let Some(rest) = spec.strip_prefix("display:") {
        let id: u32 = rest
            .parse()
            .map_err(|_| format!("bad display id in '{spec}'"))?;
        return Ok(CaptureSource::Display { id });
    }
    if let Some(rest) = spec.strip_prefix("window:") {
        let id: u64 = rest
            .parse()
            .map_err(|_| format!("bad window id in '{spec}'"))?;
        return Ok(CaptureSource::Window { id });
    }
    if let Some(rest) = spec.strip_prefix("region:") {
        let (coords, display_part) = match rest.rsplit_once('@') {
            Some((a, b)) => (a, Some(b)),
            None => (rest, None),
        };
        let parts: Vec<&str> = coords.split(',').collect();
        if parts.len() != 4 && parts.len() != 5 {
            return Err(
                "region format is region:x,y,w,h[@display] or region:x,y,w,h,display".into(),
            );
        }
        let x: i32 = parts[0].parse().map_err(|_| "bad region x".to_owned())?;
        let y: i32 = parts[1].parse().map_err(|_| "bad region y".to_owned())?;
        let width: u32 = parts[2]
            .parse()
            .map_err(|_| "bad region width".to_owned())?;
        let height: u32 = parts[3]
            .parse()
            .map_err(|_| "bad region height".to_owned())?;
        let display = match (parts.get(4), display_part) {
            (Some(d), _) => Some(d.parse().map_err(|_| "bad region display id".to_owned())?),
            (None, Some(d)) => Some(d.parse().map_err(|_| "bad region display id".to_owned())?),
            _ => None,
        };
        return Ok(CaptureSource::Region {
            display,
            rect: Rect::new(x, y, width, height),
        });
    }
    Err(format!("unknown source '{spec}'"))
}

fn record(args: Vec<String>) -> i32 {
    let mut reader = ArgReader::new(args);
    let mut cfg = EngineConfig::default();
    let mut container_explicit = false;
    let mut source_set = false;
    let mut cursor_set = false;
    let mut mp4_mode_set = false;
    let mut duration: Option<Duration> = None;
    while let Some(arg) = reader.next() {
        let mut need = |flag: &str| reader.value(flag);
        let parsed: Result<(), String> = (|| {
            match arg.as_str() {
                "-h" | "--help" => {
                    println!("{}", usage());
                    std::process::exit(0);
                }
                "-o" | "--output" => cfg.output = PathBuf::from(need(&arg)?),
                "--container" => {
                    cfg.container = match need(&arg)?.as_str() {
                        "mp4" => ContainerFormat::Mp4,
                        "mkv" => ContainerFormat::Mkv,
                        "webm" => ContainerFormat::Webm,
                        other => return Err(format!("unsupported container '{other}'")),
                    };
                    container_explicit = true;
                }
                "--source" => {
                    cfg.capture = parse_source(&need(&arg)?)?;
                    source_set = true;
                }
                "--display" => cfg.x11_display = Some(need(&arg)?),
                "--fps" => {
                    cfg.fps = need(&arg)?
                        .parse()
                        .map_err(|_| "invalid --fps".to_owned())?
                }
                "--bitrate-mbps" => {
                    let v: f64 = need(&arg)?
                        .parse()
                        .map_err(|_| "invalid --bitrate-mbps".to_owned())?;
                    cfg.bitrate_bps = (v * 1_000_000.0) as u32;
                }
                "--keyframe-ms" => {
                    let v: u64 = need(&arg)?
                        .parse()
                        .map_err(|_| "invalid --keyframe-ms".to_owned())?;
                    cfg.keyframe_interval = MediaDuration::from_millis(v);
                }
                "--cursor" => {
                    cfg.cursor = match need(&arg)?.as_str() {
                        "visible" => CursorMode::Visible,
                        "hidden" => CursorMode::Hidden,
                        other => return Err(format!("invalid --cursor '{other}'")),
                    };
                    cursor_set = true;
                }
                "--queue" => {
                    cfg.queue_capacity = need(&arg)?
                        .parse()
                        .map_err(|_| "invalid --queue".to_owned())?
                }
                "--policy" => {
                    cfg.overflow_policy = match need(&arg)?.as_str() {
                        "drop-oldest" => OverflowPolicy::DropOldest,
                        "coalesce-dirty" => OverflowPolicy::CoalesceDirty,
                        "backpressure" => OverflowPolicy::Backpressure,
                        other => return Err(format!("invalid --policy '{other}'")),
                    };
                }
                "--max-frame-age-ms" => {
                    let v: u64 = need(&arg)?
                        .parse()
                        .map_err(|_| "invalid --max-frame-age-ms".to_owned())?;
                    cfg.max_frame_age = MediaDuration::from_millis(v);
                }
                "--mp4-mode" => {
                    cfg.mp4_mode = match need(&arg)?.as_str() {
                        "fragmented" => Mp4Mode::Fragmented,
                        "faststart" => Mp4Mode::Faststart,
                        other => return Err(format!("invalid --mp4-mode '{other}'")),
                    };
                    mp4_mode_set = true;
                }
                "--fragment-ms" => {
                    let v: u64 = need(&arg)?
                        .parse()
                        .map_err(|_| "invalid --fragment-ms".to_owned())?;
                    cfg.fragment_duration = MediaDuration::from_millis(v);
                }
                "--interleave-ms" => {
                    let v: u64 = need(&arg)?
                        .parse()
                        .map_err(|_| "invalid --interleave-ms".to_owned())?;
                    cfg.max_interleave_delay = MediaDuration::from_millis(v);
                }
                "--audio" => {
                    cfg.audio.mode = match need(&arg)?.as_str() {
                        "off" => AudioMode::Disabled,
                        "synthetic" => AudioMode::Synthetic,
                        "system" => AudioMode::System,
                        "microphone" => AudioMode::Microphone,
                        "system+mic" | "system+microphone" => AudioMode::SystemAndMicrophone,
                        other => return Err(format!("invalid --audio '{other}'")),
                    };
                }
                "--audio-codec" => {
                    cfg.audio.codec = match need(&arg)?.as_str() {
                        "pcm" | "pcm_s16le" => AudioCodec::PcmS16Le,
                        "aac" => AudioCodec::Aac,
                        "opus" => AudioCodec::Opus,
                        other => return Err(format!("invalid --audio-codec '{other}'")),
                    };
                }
                "--sample-rate" => {
                    cfg.audio.sample_rate = need(&arg)?
                        .parse()
                        .map_err(|_| "invalid --sample-rate".to_owned())?
                }
                "--channels" => {
                    cfg.audio.channels = need(&arg)?
                        .parse()
                        .map_err(|_| "invalid --channels".to_owned())?
                }
                "--system-device" => cfg.audio.system_device = Some(need(&arg)?),
                "--microphone-device" => cfg.audio.microphone_device = Some(need(&arg)?),
                "--aec" => cfg.audio.aec = true,
                "--no-aec" => cfg.audio.aec = false,
                "--separate-tracks" => cfg.audio.separate_tracks = true,
                "--system-gain" => {
                    cfg.audio.system_gain = need(&arg)?
                        .parse()
                        .map_err(|_| "invalid --system-gain".to_owned())?
                }
                "--microphone-gain" => {
                    cfg.audio.microphone_gain = need(&arg)?
                        .parse()
                        .map_err(|_| "invalid --microphone-gain".to_owned())?
                }
                "--segment-seconds" => {
                    let v: f64 = need(&arg)?
                        .parse()
                        .map_err(|_| "invalid --segment-seconds".to_owned())?;
                    cfg.segment.enabled = true;
                    cfg.segment.max_duration = Some(MediaDuration::from_secs_f64(v));
                }
                "--segment-bytes" => {
                    let v: u64 = need(&arg)?
                        .parse()
                        .map_err(|_| "invalid --segment-bytes".to_owned())?;
                    cfg.segment.enabled = true;
                    cfg.segment.max_bytes = Some(v);
                }
                "--title" => cfg.title = Some(need(&arg)?),
                "--log-level" => {
                    cfg.log_level = match need(&arg)?.as_str() {
                        "error" => LogLevel::Error,
                        "warn" => LogLevel::Warn,
                        "info" => LogLevel::Info,
                        "debug" => LogLevel::Debug,
                        "trace" => LogLevel::Trace,
                        other => return Err(format!("invalid --log-level '{other}'")),
                    };
                }
                "--log-file" => cfg.log_file = Some(PathBuf::from(need(&arg)?)),
                "--log-sensitive" => {
                    cfg.log_sensitive = parse_on_off_bool(&need(&arg)?, "--log-sensitive")?
                }
                "--diagnostics" => cfg.diagnostics_dir = Some(PathBuf::from(need(&arg)?)),
                "--duration" => {
                    let v: f64 = need(&arg)?
                        .parse()
                        .map_err(|_| "invalid --duration".to_owned())?;
                    if !v.is_finite() || v <= 0.0 {
                        return Err("--duration must be positive".into());
                    }
                    duration = Some(Duration::from_secs_f64(v));
                }
                "--duration-ms" => {
                    let v: u64 = need(&arg)?
                        .parse()
                        .map_err(|_| "invalid --duration-ms".to_owned())?;
                    duration = Some(Duration::from_millis(v));
                }
                other => return Err(format!("unknown option '{other}'; use --help")),
            }
            Ok(())
        })();
        if let Err(e) = parsed {
            eprintln!("error: {e}");
            return 2;
        }
    }
    let _ = (source_set, cursor_set, mp4_mode_set);
    if !container_explicit {
        if let Some(ext) = cfg.output.extension().and_then(|e| e.to_str()) {
            if let Some(c) = ContainerFormat::from_extension(ext) {
                cfg.container = c;
            }
        }
    }
    // These fields are kept explicit here to confirm defaults and intent despite being CLI flags.

    if let Err(e) = cfg.validate() {
        eprintln!("error: {e}");
        return 2;
    }
    let mut engine = match Engine::new(cfg) {
        Ok(e) => e,
        Err(e) => {
            eprintln!("error: {e}");
            return 2;
        }
    };
    engine.subscribe(|event| {
        if matches!(
            event,
            Event::Error { .. } | Event::Degraded { .. } | Event::SegmentRotated { .. }
        ) {
            eprintln!("{}", event.to_json());
        }
    });
    if let Err(e) = engine.start() {
        eprintln!("error: {e}");
        return 1;
    }
    #[cfg(unix)]
    signals::install();
    let started = Instant::now();
    let mut last_pause_requests: u32 = 0;
    let mut last_resume_requests: u64 = 0;
    loop {
        let stop_signal = signals::stop_requested();
        let pause_requests = signals::pause_requests();
        let resume_requests = signals::resume_requests();
        if pause_requests != last_pause_requests {
            last_pause_requests = pause_requests;
            if engine.state() == EngineState::Recording {
                if let Err(e) = engine.pause() {
                    eprintln!("pause failed: {e}");
                }
            } else if engine.state() == EngineState::Paused {
                if let Err(e) = engine.resume() {
                    eprintln!("resume failed: {e}");
                }
            }
        }
        if resume_requests != last_resume_requests {
            last_resume_requests = resume_requests;
            if engine.state() == EngineState::Paused {
                let _ = engine.resume();
            }
        }
        if stop_signal {
            break;
        }
        if engine.state() == EngineState::Error {
            break;
        }
        if let Some(limit) = duration {
            if started.elapsed() >= limit {
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    match engine.stop() {
        Ok(summary) => {
            let paths = summary
                .segment_paths
                .iter()
                .map(|p| json_string(&p.to_string_lossy()))
                .collect::<Vec<_>>()
                .join(",");
            let metrics_json = summary
                .metrics
                .as_ref()
                .map(|m| m.to_json())
                .unwrap_or_else(|| "null".to_owned());
            println!(
                "{{\"ok\":true,\"frames_encoded\":{},\"duration_ms\":{},\"frames_dropped\":{},\"bytes_written\":{},\"segments\":{},\"segment_paths\":[{}],\"metrics\":{}}}",
                summary.frames_encoded,
                summary.duration.as_millis(),
                summary.frames_dropped,
                summary.bytes_written,
                summary.segments,
                paths,
                metrics_json
            );
            0
        }
        Err(e) => {
            eprintln!("error: {e}");
            println!(
                "{{\"ok\":false,\"error_code\":{},\"error_name\":{},\"message\":{}}}",
                e.code().number(),
                json_string(e.code().name()),
                json_string(e.message())
            );
            1
        }
    }
}

#[cfg(unix)]
mod signals {
    use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

    static STOP: AtomicBool = AtomicBool::new(false);
    static PAUSE_REQUESTS: AtomicU32 = AtomicU32::new(0);
    static RESUME_REQUESTS: AtomicU64 = AtomicU64::new(0);

    extern "C" {
        fn signal(signum: i32, handler: extern "C" fn(i32)) -> usize;
    }

    extern "C" fn on_stop(_: i32) {
        STOP.store(true, Ordering::Release);
    }
    extern "C" fn on_pause(_: i32) {
        PAUSE_REQUESTS.fetch_add(1, Ordering::Release);
    }
    extern "C" fn on_resume(_: i32) {
        RESUME_REQUESTS.fetch_add(1, Ordering::Release);
    }

    pub fn install() {
        // SAFETY: signal() is called with valid C-compatible handler function pointers.
        // Handlers only perform lock-free atomic operations, which is async-signal-safe.
        unsafe {
            signal(2, on_stop); // SIGINT
            signal(15, on_stop); // SIGTERM
            signal(10, on_pause); // SIGUSR1
            signal(12, on_resume); // SIGUSR2
        }
    }

    pub fn stop_requested() -> bool {
        STOP.load(Ordering::Acquire)
    }
    pub fn pause_requests() -> u32 {
        PAUSE_REQUESTS.load(Ordering::Acquire)
    }
    pub fn resume_requests() -> u64 {
        RESUME_REQUESTS.load(Ordering::Acquire)
    }
}

#[cfg(not(unix))]
mod signals {
    pub fn stop_requested() -> bool {
        false
    }
    pub fn pause_requests() -> u32 {
        0
    }
    pub fn resume_requests() -> u64 {
        0
    }
}

fn screenshot_command(args: Vec<String>, require_annotation: bool) -> i32 {
    let mut reader = ArgReader::new(args);
    let mut cfg = EngineConfig::default();
    let mut output = PathBuf::from("screenshot.png");
    let mut timeout = MediaDuration::from_secs(5);
    let mut jpeg_quality: u8 = 90;
    let mut source_set = false;
    let mut cursor_set = false;
    let mut annotations: Vec<Annotation> = Vec::new();
    let mut font_path: Option<String> = None;
    while let Some(arg) = reader.next() {
        let mut need = |flag: &str| reader.value(flag);
        let parsed: Result<(), String> = (|| {
            match arg.as_str() {
                "-h" | "--help" => {
                    println!("{}", usage());
                    std::process::exit(0);
                }
                "-o" | "--output" => output = PathBuf::from(need(&arg)?),
                "--source" => {
                    cfg.capture = parse_source(&need(&arg)?)?;
                    source_set = true;
                }
                "--display" => cfg.x11_display = Some(need(&arg)?),
                "--cursor" => {
                    cfg.cursor = match need(&arg)?.as_str() {
                        "visible" => CursorMode::Visible,
                        "hidden" => CursorMode::Hidden,
                        other => return Err(format!("invalid --cursor '{other}'")),
                    };
                    cursor_set = true;
                }
                "--timeout-ms" => {
                    let v: u64 = need(&arg)?
                        .parse()
                        .map_err(|_| "invalid --timeout-ms".to_owned())?;
                    timeout = MediaDuration::from_millis(v);
                }
                "--jpeg-quality" => {
                    jpeg_quality = need(&arg)?
                        .parse()
                        .map_err(|_| "invalid --jpeg-quality".to_owned())?
                }
                "--font" => font_path = Some(need(&arg)?),
                "--op" | "--annotate" => {
                    let spec = need(&arg)?;
                    annotations.push(Annotation::parse(&spec).map_err(|e| e.to_string())?);
                }
                other => return Err(format!("unknown screenshot option '{other}'")),
            }
            Ok(())
        })();
        if let Err(e) = parsed {
            eprintln!("error: {e}\n\n{}", usage());
            return 2;
        }
    }
    if require_annotation && annotations.is_empty() {
        eprintln!("error: annotate requires at least one --op SPEC");
        return 2;
    }
    if !source_set {
        cfg.capture = CaptureSource::PrimaryDisplay;
    }
    if !cursor_set {
        cfg.cursor = CursorMode::Visible;
    }
    let options = ScreenshotOptions {
        timeout,
        jpeg_quality,
        font_path,
    };
    match save_annotated_screenshot(&cfg, &output, &options, &annotations) {
        Ok(summary) => {
            println!("{}", summary.to_json());
            0
        }
        Err(e) => {
            eprintln!("error: {e}");
            1
        }
    }
}

fn displays(args: Vec<String>) -> i32 {
    let mut reader = ArgReader::new(args);
    let mut display: Option<String> = None;
    while let Some(arg) = reader.next() {
        match arg.as_str() {
            "--display" => match reader.value("--display") {
                Ok(v) => display = Some(v),
                Err(e) => {
                    eprintln!("error: {e}");
                    return 2;
                }
            },
            other => {
                eprintln!("error: unknown option '{other}'");
                return 2;
            }
        }
    }
    match list_displays(display.as_deref()) {
        Ok(list) => {
            for d in list {
                println!(
                    "{}\t{}\t{}\t{}\t{}x{}\tprimary={}\tscale={:.2}\trotation={}",
                    d.id,
                    if d.name.is_empty() { "-" } else { &d.name },
                    d.x,
                    d.y,
                    d.width,
                    d.height,
                    d.primary,
                    d.scale_factor,
                    d.rotation
                );
            }
            0
        }
        Err(e) => {
            eprintln!("error: {e}");
            1
        }
    }
}

fn windows(args: Vec<String>) -> i32 {
    let mut reader = ArgReader::new(args);
    let mut display: Option<String> = None;
    while let Some(arg) = reader.next() {
        match arg.as_str() {
            "--display" => match reader.value("--display") {
                Ok(v) => display = Some(v),
                Err(e) => {
                    eprintln!("error: {e}");
                    return 2;
                }
            },
            other => {
                eprintln!("error: unknown option '{other}'");
                return 2;
            }
        }
    }
    match list_windows(display.as_deref()) {
        Ok(list) => {
            for w in list {
                println!(
                    "{}\t{}\t{}\t{}x{}\tmapped={}\t{}",
                    w.id,
                    w.x,
                    w.y,
                    w.width,
                    w.height,
                    w.mapped,
                    json_string(&w.title)
                );
            }
            0
        }
        Err(e) => {
            eprintln!("error: {e}");
            1
        }
    }
}

fn audio_devices(args: Vec<String>) -> i32 {
    let role = args.first().map(String::as_str).unwrap_or("system");
    if args.len() > 1 || !matches!(role, "system" | "microphone") {
        eprintln!("usage: rsre audio-devices [system|microphone]");
        return 2;
    }
    #[cfg(target_os = "windows")]
    {
        let wasapi_role = if role == "system" {
            rsre::audio::wasapi::WasapiRole::System
        } else {
            rsre::audio::wasapi::WasapiRole::Microphone
        };
        match rsre::audio::wasapi::list_audio_devices(wasapi_role) {
            Ok(ids) => {
                for (i, id) in ids.iter().enumerate() {
                    println!("{}\t{}", i + 1, id);
                }
                0
            }
            Err(e) => {
                eprintln!("error: {e}");
                1
            }
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = role;
        eprintln!("error: WASAPI audio-device enumeration is only available on Windows");
        1
    }
}

fn capabilities() -> i32 {
    let encoders = rsre::encode::video_encoder_capabilities();
    let mut enc_json = Vec::new();
    for e in encoders {
        let profiles: Vec<String> = e
            .profiles
            .iter()
            .map(|p| {
                format!(
                    "\"{}\"",
                    match p {
                        VideoProfile::Baseline => "baseline",
                        VideoProfile::Main => "main",
                        VideoProfile::High => "high",
                    }
                )
            })
            .collect();
        let inputs: Vec<String> = e
            .supported_inputs
            .iter()
            .map(|f| format!("\"{}\"", f.name()))
            .collect();
        enc_json.push(format!(
            "{{\"codec\":\"{}\",\"profiles\":[{}],\"hardware\":{},\"implementation\":\"{}\",\"max_width\":{},\"max_height\":{},\"inputs\":[{}]}}",
            e.codec.name(),
            profiles.join(","),
            e.hardware,
            e.implementation,
            e.max_width,
            e.max_height,
            inputs.join(",")
        ));
    }
    println!(
        concat!(
            "{{\"version\":\"{}\",",
            "\"encoders\":[{}],",
            "\"containers\":[\"mp4\",\"mkv\"],",
            "\"implemented\":[\"x11-capture\",\"synthetic-capture\",\"frame-normalizer\",\"bounded-router\",",
            "\"h264-baseline-native\",\"pcm-s16le\",\"synthetic-audio\",\"alsa-microphone\",\"nlms-aec\",",
            "\"mp4-fragmented-faststart\",\"mkv-ebml\",\"segmentation\",\"diagnostics\",\"c-ffi\"],",
            "\"unimplemented\":[\"windows-dxgi-wgc\",\"macos-screencapturekit\",\"wayland-pipewire\",",
            "\"hevc\",\"av1\",\"hardware-encoders\",\"aac\",\"opus\",\"webm\",\"10bit-hdr-encode\",",
            "\"gpu-zero-copy\",\"linux-system-audio-monitor\"]}}"
        ),
        rsre::VERSION,
        enc_json.join(",")
    );
    0
}

fn diagnose(args: Vec<String>) -> i32 {
    let mut reader = ArgReader::new(args);
    let dir = match reader.next() {
        Some(d) if !d.starts_with('-') => PathBuf::from(d),
        _ => {
            eprintln!("usage: rsre diagnose <DIR>");
            return 2;
        }
    };
    let cfg = EngineConfig::default();
    let engine = match Engine::new(cfg) {
        Ok(e) => e,
        Err(e) => {
            eprintln!("error: {e}");
            return 1;
        }
    };
    match engine.export_diagnostics(&dir) {
        Ok(path) => {
            println!("diagnostics written to {}", path.display());
            0
        }
        Err(e) => {
            eprintln!("error: {e}");
            1
        }
    }
}

fn main() {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() || args[0] == "-h" || args[0] == "--help" {
        print!("{}", usage());
        std::process::exit(if args.is_empty() { 2 } else { 0 });
    }
    if args[0] == "--version" || args[0] == "-V" {
        println!("rsre {}", rsre::VERSION);
        return;
    }
    let command = args.remove(0);
    let code = match command.as_str() {
        "record" => record(args),
        "screenshot" => screenshot_command(args, false),
        "annotate" => screenshot_command(args, true),
        "displays" => displays(args),
        "windows" => windows(args),
        "audio-devices" => audio_devices(args),
        "capabilities" => capabilities(),
        "diagnose" => diagnose(args),
        other => {
            eprintln!("error: unknown command '{other}'\n\n{}", usage());
            2
        }
    };
    std::process::exit(code);
}
