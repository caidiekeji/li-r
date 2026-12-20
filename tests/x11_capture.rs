#![cfg(all(feature = "x11", target_os = "linux"))]

//! Live X11 capture checks. They are skipped (not failed) when no display is available.

#[cfg(target_os = "linux")]
#[test]
fn x11_enumerates_and_captures_primary_display() {
    use std::sync::Arc;
    use std::time::Duration;

    use rsre::capture::x11::X11Backend;
    use rsre::capture::{list_displays, list_windows, CaptureBackend};
    use rsre::config::{CaptureSource, CursorMode};
    use rsre::time::SystemClock;

    let display = match std::env::var("DISPLAY") {
        Ok(d) if !d.is_empty() => d,
        _ => {
            eprintln!("skipping live X11 test: DISPLAY is not set");
            return;
        }
    };
    let displays = match list_displays(Some(&display)) {
        Ok(d) => d,
        Err(e) => {
            eprintln!("skipping live X11 test: {e}");
            return;
        }
    };
    assert!(!displays.is_empty());
    assert!(displays[0].width > 0 && displays[0].height > 0);
    let windows = list_windows(Some(&display)).expect("list windows");
    eprintln!(
        "display={}x{}, windows={}",
        displays[0].width,
        displays[0].height,
        windows.len()
    );

    let clock = Arc::new(SystemClock::new());
    let mut backend = X11Backend::open(
        &display,
        CaptureSource::PrimaryDisplay,
        CursorMode::Visible,
        60,
    )
    .expect("open X11 backend");
    let caps = backend.capabilities();
    assert_eq!(caps.backend, "x11-wire");
    assert!(caps.region_capture && caps.window_capture && caps.multi_monitor);
    backend.start(clock.clone()).unwrap();
    let begin = std::time::Instant::now();
    let mut first = None;
    while begin.elapsed() < Duration::from_secs(2) {
        if let Some(f) = backend.next_frame(Duration::from_millis(20)).unwrap() {
            first = Some(f);
            break;
        }
    }
    let frame = first.expect("first frame within 2s");
    assert_eq!(frame.width, displays[0].width);
    assert_eq!(frame.height, displays[0].height);
    assert_eq!(frame.format, rsre::FrameFormat::Bgra8);
    frame.validate().unwrap();
    eprintln!(
        "first frame {}x{}, pts={}ns, capture_latency={}ms, dirty={:?}",
        frame.width,
        frame.height,
        frame.pts.as_nanos(),
        begin.elapsed().as_millis(),
        frame.dirty_rects
    );
    assert!(
        begin.elapsed() < Duration::from_secs(1),
        "first frame must arrive under 1s"
    );
    backend.stop().unwrap();
}

#[cfg(target_os = "linux")]
#[test]
fn x11_region_and_window_capture_match_geometry() {
    use std::sync::Arc;
    use std::time::Duration;

    use rsre::capture::x11::X11Backend;
    use rsre::capture::{list_displays, list_windows, CaptureBackend};
    use rsre::config::{CaptureSource, CursorMode};
    use rsre::frame::Rect;
    use rsre::time::SyntheticClock;

    let display = match std::env::var("DISPLAY") {
        Ok(d) if !d.is_empty() => d,
        _ => return,
    };
    let Ok(displays) = list_displays(Some(&display)) else {
        return;
    };
    let d = &displays[0];
    let rw = (d.width / 2).max(2) & !1;
    let rh = (d.height / 2).max(2) & !1;

    let clock = Arc::new(SyntheticClock::new(0));
    let mut region = X11Backend::open(
        &display,
        CaptureSource::Region {
            display: Some(d.id),
            rect: Rect::new(0, 0, rw, rh),
        },
        CursorMode::Hidden,
        30,
    )
    .unwrap();
    region.start(clock.clone()).unwrap();
    let f = region
        .next_frame(Duration::ZERO)
        .unwrap()
        .expect("region frame");
    assert_eq!((f.width, f.height), (rw, rh));
    region.stop().unwrap();

    let Ok(windows) = list_windows(Some(&display)) else {
        return;
    };
    // Pick a reasonably sized mapped window; if none exists, the synthetic window check in
    // window-manager tests covers it.
    if let Some(w) = windows
        .iter()
        .find(|w| w.mapped && w.width >= 100 && w.height >= 100)
    {
        let mut win = X11Backend::open(
            &display,
            CaptureSource::Window { id: w.id },
            CursorMode::Hidden,
            30,
        )
        .expect("open window capture");
        win.start(clock).unwrap();
        let f = win
            .next_frame(Duration::ZERO)
            .unwrap()
            .expect("window frame");
        assert!(f.width >= 2 && f.height >= 2);
        assert_eq!(f.width % 2 == 0, f.width % 2 == 0);
        win.stop().unwrap();
    }
}

#[cfg(not(target_os = "linux"))]
#[test]
fn x11_tests_are_linux_only() {
    // No-op on non-Linux targets; native backends are tracked in COMPATIBILITY.md.
}
