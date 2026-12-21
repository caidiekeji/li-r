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
        },
    )
    .unwrap_err();
    assert_eq!(err.code(), ErrorCode::InvalidConfig);
    assert!(!dir.join("shot.png").exists());

    let err = capture_screenshot(&cfg, MediaDuration::from_secs(0)).unwrap_err();
    assert_eq!(err.code(), ErrorCode::InvalidConfig);
}
