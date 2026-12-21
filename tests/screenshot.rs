//! Integration tests for the self-developed screenshot pipeline and image encoders.

use std::fs;
use std::path::PathBuf;

use rsre::config::{CaptureSource, CursorMode, EngineConfig};
use rsre::error::ErrorCode;
use rsre::screenshot::{capture_screenshot, save_screenshot, ScreenshotOptions};
use rsre::time::MediaDuration;

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("rsre_shot_{tag}_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn synthetic_config(width: u32, height: u32) -> EngineConfig {
    EngineConfig {
        capture: CaptureSource::Synthetic {
            width,
            height,
            animated: false,
        },
        cursor: CursorMode::Hidden,
        ..EngineConfig::default()
    }
}

#[test]
fn captures_synthetic_frame_with_requested_geometry() {
    let cfg = synthetic_config(160, 90);
    let shot = capture_screenshot(&cfg, MediaDuration::from_secs(5)).unwrap();
    assert_eq!(shot.image.width(), 160);
    assert_eq!(shot.image.height(), 90);
    assert_eq!(shot.image.data().len(), 160 * 90 * 3);
}

#[test]
fn saves_png_jpeg_and_bmp_with_valid_container_headers() {
    let dir = temp_dir("formats");
    let cfg = synthetic_config(96, 64);
    let options = ScreenshotOptions {
        timeout: MediaDuration::from_secs(5),
        jpeg_quality: 85,
        font_path: None,
    };

    let png_path = dir.join("shot.png");
    let png = save_screenshot(&cfg, &png_path, &options).unwrap();
    assert_eq!(png.width, 96);
    assert_eq!(png.height, 64);
    assert_eq!(png.format.name(), "png");
    let png_bytes = fs::read(&png_path).unwrap();
    assert_eq!(png.bytes_written, png_bytes.len());
    assert_eq!(&png_bytes[..8], b"\x89PNG\r\n\x1a\n");
    assert!(png.to_json().contains("\"format\":\"png\""));

    let jpg_path = dir.join("shot.JPEG");
    let jpg = save_screenshot(&cfg, &jpg_path, &options).unwrap();
    assert_eq!(jpg.format.name(), "jpeg");
    let jpg_bytes = fs::read(&jpg_path).unwrap();
    assert_eq!(&jpg_bytes[..2], &[0xFF, 0xD8]);
    assert_eq!(&jpg_bytes[jpg_bytes.len() - 2..], &[0xFF, 0xD9]);
    assert!(jpg_bytes.windows(2).any(|w| w == [0xFF, 0xC0]));

    let bmp_path = dir.join("shot.BMP");
    let bmp = save_screenshot(&cfg, &bmp_path, &options).unwrap();
    assert_eq!(bmp.format.name(), "bmp");
    let bmp_bytes = fs::read(&bmp_path).unwrap();
    assert_eq!(bmp_bytes.len(), 54 + 96 * 64 * 3);
    assert_eq!(&bmp_bytes[..2], b"BM");
    assert_eq!(
        u32::from_le_bytes(bmp_bytes[18..22].try_into().unwrap()),
        96
    );
    assert_eq!(
        u32::from_le_bytes(bmp_bytes[22..26].try_into().unwrap()),
        64
    );
}

#[test]
fn rejects_unsupported_extension_and_bad_options() {
    let dir = temp_dir("errors");
    let cfg = synthetic_config(32, 32);
    let err =
        save_screenshot(&cfg, &dir.join("shot.webp"), &ScreenshotOptions::default()).unwrap_err();
    assert_eq!(err.code(), ErrorCode::InvalidConfig);

    let err = save_screenshot(
        &cfg,
        &dir.join("shot.png"),
        &ScreenshotOptions {
            timeout: MediaDuration::from_secs(5),
            jpeg_quality: 0,
            font_path: None,
        },
    )
    .unwrap_err();
    assert_eq!(err.code(), ErrorCode::InvalidConfig);
    assert!(!dir.join("shot.png").exists());

    let err = capture_screenshot(&cfg, MediaDuration::from_secs(0)).unwrap_err();
    assert_eq!(err.code(), ErrorCode::InvalidConfig);
}

#[test]
fn annotated_screenshot_applies_ops_in_order_and_reports_count() {
    use rsre::annotate::Annotation;
    use rsre::screenshot::save_annotated_screenshot;

    let dir = temp_dir("annotated");
    let cfg = synthetic_config(96, 64);
    let options = ScreenshotOptions::default();
    let base_path = dir.join("base.bmp");
    save_screenshot(&cfg, &base_path, &options).unwrap();

    let ops = vec![
        Annotation::parse("redact:20,16,24,12,#112233").unwrap(),
        Annotation::parse("rect:20,16,24,12,#FF0000,2,false").unwrap(),
    ];
    let annotated_path = dir.join("annotated.bmp");
    let summary = save_annotated_screenshot(&cfg, &annotated_path, &options, &ops).unwrap();
    assert_eq!(summary.annotations, 2);
    assert!(summary.to_json().contains("\"annotations\":2"));

    // 96x64 24-bit BMP has 288-byte rows (4-byte aligned); read pixel directly.
    let pixel = |path: &PathBuf, x: usize, y: usize| -> [u8; 3] {
        let bytes = fs::read(path).unwrap();
        let off = 54 + ((63 - y) * 96 + x) * 3;
        [bytes[off + 2], bytes[off + 1], bytes[off]]
    };
    assert_ne!(pixel(&base_path, 30, 22), [0x11, 0x22, 0x33]);
    assert_eq!(pixel(&annotated_path, 30, 22), [0x11, 0x22, 0x33]);
    // Border rectangle is drawn after the redaction and remains on top.
    assert_eq!(pixel(&annotated_path, 20, 16), [0xFF, 0x00, 0x00]);

    // Invalid annotation rejects before capture and does not create an output file.
    let bad_path = dir.join("bad.png");
    let bad = vec![Annotation::Text {
        x: 0,
        y: 0,
        text: String::new(),
        color: rsre::annotate::Color::rgb(255, 255, 255),
        scale: 2,
    }];
    let err = save_annotated_screenshot(&cfg, &bad_path, &options, &bad).unwrap_err();
    assert_eq!(err.code(), ErrorCode::InvalidConfig);
    assert!(!bad_path.exists());
}
