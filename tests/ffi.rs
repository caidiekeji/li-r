#![cfg(feature = "ffi")]

use std::ffi::{c_char, CStr, CString};
use std::ptr;

use rsre::ffi::*;

fn read_buf(buf: &[c_char]) -> String {
    unsafe { CStr::from_ptr(buf.as_ptr()) }
        .to_string_lossy()
        .into_owned()
}

#[test]
fn config_init_and_argument_validation_are_safe() {
    assert_eq!(rsre_config_init(ptr::null_mut()), -1);
    assert_ne!(rsre_last_error_code(), 0);
    // Null required arguments return errors instead of crashing.
    assert!(rsre_engine_create(ptr::null()).is_null());
    assert_eq!(rsre_last_error_code(), 1000);
    assert_eq!(rsre_engine_start(ptr::null_mut()), -1);
    assert_eq!(rsre_engine_state(ptr::null_mut()), -1);
    rsre_engine_destroy(ptr::null_mut());
    unsafe {
        assert_eq!(
            CStr::from_ptr(rsre_version()).to_str().unwrap(),
            rsre::VERSION
        );
        assert_eq!(
            CStr::from_ptr(rsre_error_name(1004)).to_str().unwrap(),
            "DEVICE_LOST"
        );
        assert_eq!(
            CStr::from_ptr(rsre_error_name(12345)).to_str().unwrap(),
            "UNKNOWN"
        );
    }
}

#[test]
fn ffi_records_synthetic_mp4_and_exports_diagnostics() {
    let dir = std::env::temp_dir().join(format!("rsre_ffi_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let out = dir.join("ffi.mkv");
    let diag = dir.join("diag");
    let out_c = CString::new(out.to_string_lossy().as_bytes()).unwrap();
    let diag_c = CString::new(diag.to_string_lossy().as_bytes()).unwrap();
    let title_c = CString::new("FFI test").unwrap();
    let mut cfg = unsafe {
        let mut c: RsreConfig = std::mem::zeroed();
        assert_eq!(rsre_config_init(&mut c), 0);
        c
    };
    cfg.output_path = out_c.as_ptr();
    cfg.capture_kind = 1; // synthetic
    cfg.container = 1; // mkv (audio requires mkv)
    cfg.width = 240;
    cfg.height = 136;
    cfg.fps = 20;
    cfg.title = title_c.as_ptr();
    cfg.diagnostics_dir = diag_c.as_ptr();
    cfg.audio_mode = 1;
    let engine = rsre_engine_create(&cfg);
    assert!(!engine.is_null(), "create failed: {}", unsafe {
        CStr::from_ptr(rsre_last_error_message()).to_string_lossy()
    });
    assert_eq!(rsre_engine_state(engine), 0);
    assert_eq!(rsre_engine_start(engine), 0);
    assert_eq!(rsre_engine_state(engine), 1);
    std::thread::sleep(std::time::Duration::from_millis(500));
    // Metrics JSON: first call with tiny buffer reports required size, second succeeds.
    let mut small = [0 as c_char; 4];
    let needed = rsre_engine_metrics_json(engine, small.as_mut_ptr(), small.len());
    assert!(needed < 0, "expected -required, got {needed}");
    let required = (-needed) as usize;
    let mut metrics_buf = vec![0 as c_char; required];
    let written = rsre_engine_metrics_json(engine, metrics_buf.as_mut_ptr(), metrics_buf.len());
    assert_eq!(written, required as i64);
    let metrics = read_buf(&metrics_buf);
    assert!(metrics.contains("\"frames_encoded\""), "{metrics}");
    // At least one event must have been queued (state changes).
    let mut ev_buf = vec![0 as c_char; 4096];
    let mut events = 0;
    loop {
        let r = rsre_engine_poll_event(engine, ev_buf.as_mut_ptr(), ev_buf.len());
        if r == 1 {
            let ev = read_buf(&ev_buf);
            assert!(ev.starts_with('{'));
            events += 1;
        } else {
            assert_eq!(r, 0);
            break;
        }
    }
    assert!(events >= 1);
    let mut summary = RsreSummary::default();
    assert_eq!(rsre_engine_stop(engine, &mut summary), 0);
    assert_eq!(summary.error_code, 0);
    assert!(
        summary.frames_encoded >= 3,
        "frames={}",
        summary.frames_encoded
    );
    assert!(summary.bytes_written > 100);
    assert!(out.exists());
    assert_eq!(rsre_engine_state(engine), 0);
    let mut sum_buf = vec![0 as c_char; 65536];
    let n = rsre_engine_last_summary_json(engine, sum_buf.as_mut_ptr(), sum_buf.len());
    assert!(n > 0);
    assert!(read_buf(&sum_buf).contains("\"frames_encoded\""));
    assert_eq!(rsre_engine_export_diagnostics(engine, diag_c.as_ptr()), 0);
    assert!(diag.join("config.json").exists());
    assert!(diag.join("metrics.json").exists());
    assert!(diag.join("system.json").exists());
    rsre_engine_destroy(engine);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn ffi_rejects_struct_size_mismatch_and_unsupported_container() {
    let mut cfg = unsafe {
        let mut c: RsreConfig = std::mem::zeroed();
        rsre_config_init(&mut c);
        c
    };
    cfg.struct_size = 4;
    assert!(rsre_engine_create(&cfg).is_null());
    assert_eq!(rsre_last_error_code(), 1000);
    cfg.struct_size = std::mem::size_of::<RsreConfig>() as u32;
    cfg.container = 2; // webm: parsed but unsupported by the engine
    cfg.capture_kind = 1;
    let out = CString::new("/tmp/rsre_ffi_webm.webm").unwrap();
    cfg.output_path = out.as_ptr();
    let engine = rsre_engine_create(&cfg);
    assert!(!engine.is_null());
    let status = rsre_engine_start(engine);
    assert_eq!(status, 3000, "expected MUX_UNSUPPORTED");
    assert!(
        unsafe { CStr::from_ptr(rsre_last_error_message()).to_string_lossy() }
            .to_ascii_lowercase()
            .contains("webm")
    );
    rsre_engine_destroy(engine);
}

#[test]
fn ffi_screenshot_writes_png_and_reports_errors() {
    let dir = std::env::temp_dir().join(format!("rsre_ffi_shot_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut cfg = unsafe {
        let mut c: RsreConfig = std::mem::zeroed();
        assert_eq!(rsre_config_init(&mut c), 0);
        c
    };
    cfg.capture_kind = 1; // synthetic
    cfg.width = 96;
    cfg.height = 64;
    cfg.cursor = 1; // hidden

    // Null arguments and bad options fail cleanly.
    assert_eq!(rsre_screenshot(ptr::null(), ptr::null(), 0, 0), 1000);
    let out = dir.join("shot.png");
    let out_c = CString::new(out.to_string_lossy().as_bytes()).unwrap();
    assert_eq!(rsre_screenshot(&cfg, ptr::null(), 0, 0), 1000);
    assert_eq!(rsre_screenshot(&cfg, out_c.as_ptr(), 0, 101), 1000);
    assert_eq!(rsre_screenshot(&cfg, out_c.as_ptr(), 60_001, 0), 1000);

    assert_eq!(rsre_screenshot(&cfg, out_c.as_ptr(), 5000, 0), 0);
    let png = std::fs::read(&out).unwrap();
    assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
    let mut summary = vec![0 as c_char; 512];
    let n = rsre_screenshot_last_summary_json(summary.as_mut_ptr(), summary.len());
    assert!(n > 0);
    let text = read_buf(&summary);
    assert!(text.contains("\"format\":\"png\""), "{text}");
    assert!(text.contains("\"width\":96"), "{text}");

    let jpg = dir.join("shot.jpg");
    let jpg_c = CString::new(jpg.to_string_lossy().as_bytes()).unwrap();
    assert_eq!(rsre_screenshot(&cfg, jpg_c.as_ptr(), 5000, 75), 0);
    let bytes = std::fs::read(&jpg).unwrap();
    assert_eq!(&bytes[..2], &[0xFF, 0xD8]);
    assert_eq!(&bytes[bytes.len() - 2..], &[0xFF, 0xD9]);

    let bad = dir.join("shot.gif");
    let bad_c = CString::new(bad.to_string_lossy().as_bytes()).unwrap();
    assert_eq!(rsre_screenshot(&cfg, bad_c.as_ptr(), 5000, 0), 1000);
    assert_eq!(rsre_last_error_code(), 1000);
}

#[test]
fn ffi_annotated_screenshot_accepts_multiline_ops() {
    let dir = std::env::temp_dir().join(format!("rsre_ffi_annot_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut cfg = unsafe {
        let mut c: RsreConfig = std::mem::zeroed();
        assert_eq!(rsre_config_init(&mut c), 0);
        c
    };
    cfg.capture_kind = 1;
    cfg.width = 96;
    cfg.height = 64;
    cfg.cursor = 1;

    let out = dir.join("annot.png");
    let out_c = CString::new(out.to_string_lossy().as_bytes()).unwrap();
    let ops = CString::new("rect:8,8,30,20,#FF0000,2,false\nredact:50,20,20,16,#000000").unwrap();
    assert_eq!(
        rsre_annotate_screenshot(&cfg, ptr::null(), 0, 0, ops.as_ptr()),
        1000
    );
    assert_eq!(
        rsre_annotate_screenshot(&cfg, out_c.as_ptr(), 0, 0, ptr::null()),
        1000
    );
    assert_eq!(
        rsre_annotate_screenshot(
            &cfg,
            out_c.as_ptr(),
            0,
            0,
            CString::new("bogus:1").unwrap().as_ptr()
        ),
        1000
    );
    assert_eq!(
        rsre_annotate_screenshot(
            &cfg,
            out_c.as_ptr(),
            0,
            0,
            CString::new("\n \n").unwrap().as_ptr()
        ),
        1000
    );
    assert_eq!(
        rsre_annotate_screenshot(&cfg, out_c.as_ptr(), 5000, 0, ops.as_ptr()),
        0
    );
    assert!(out.exists());
    let mut summary = vec![0 as c_char; 512];
    let n = rsre_screenshot_last_summary_json(summary.as_mut_ptr(), summary.len());
    assert!(n > 0);
    let text = read_buf(&summary);
    assert!(text.contains("\"annotations\":2"), "{text}");
}
