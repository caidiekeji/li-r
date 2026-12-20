//! Deterministic synthetic capture backend for tests, benchmarks and headless demos.

use std::sync::Arc;
use std::time::Duration;

use crate::capture::{CaptureBackend, CaptureCapabilities};
use crate::error::{ErrorCode, Result, RsreError};
use crate::frame::{FrameFormat, RawFrame, Rect};
use crate::time::MediaClock;

/// Fault injection hooks used by resilience tests (device loss / permission revoked).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyntheticFault {
    None,
    /// Return `DeviceLost` when capture attempts to produce frame `n` (zero-based).
    DeviceLostAt(u64),
    /// Return `PermissionDenied` when capture attempts to produce frame `n`.
    PermissionRevokedAt(u64),
}

pub struct SyntheticBackend {
    width: u32,
    height: u32,
    fps: u32,
    animated: bool,
    clock: Option<Arc<dyn MediaClock>>,
    epoch_ns: u64,
    next_due_ns: u64,
    next_index: u64,
    started: bool,
    fault: SyntheticFault,
}

impl SyntheticBackend {
    pub fn new(width: u32, height: u32, fps: u32, animated: bool) -> Self {
        Self {
            width: width.max(2) & !1,
            height: height.max(2) & !1,
            fps: fps.clamp(1, 120),
            animated,
            clock: None,
            epoch_ns: 0,
            next_due_ns: 0,
            next_index: 0,
            started: false,
            fault: SyntheticFault::None,
        }
    }

    pub fn with_fault(mut self, fault: SyntheticFault) -> Self {
        self.fault = fault;
        self
    }

    fn frame_interval_ns(&self) -> u64 {
        1_000_000_000u64 / self.fps.max(1) as u64
    }

    fn paint(&self, frame_index: u64) -> (Vec<u8>, Vec<Rect>) {
        let w = self.width as usize;
        let h = self.height as usize;
        let mut data = vec![0u8; w * h * 4];
        let anim = if self.animated { frame_index as i64 } else { 0 };
        let shift = ((anim * 7) as u32) % (self.width.max(1));
        // Background: subtle vertical gradient with animated phase.
        for y in 0..h {
            let pulse = ((y as u32 + shift * 2) % 255) as u8;
            let g = 18u8.wrapping_add(pulse / 8);
            let b = 28u8.wrapping_add(pulse / 12);
            let row = y * w * 4;
            for x in 0..w {
                let p = row + x * 4;
                data[p] = b;
                data[p + 1] = g;
                data[p + 2] = 16;
                data[p + 3] = 255;
            }
        }
        // Grid lines every 64 pixels make motion and resolution changes easy to inspect.
        let grid = 64usize;
        for y in (0..h).step_by(grid) {
            for x in 0..w {
                let p = (y * w + x) * 4;
                data[p] = 70;
                data[p + 1] = 80;
                data[p + 2] = 90;
            }
        }
        for x in (0..w).step_by(grid) {
            for y in 0..h {
                let p = (y * w + x) * 4;
                data[p] = 70;
                data[p + 1] = 80;
                data[p + 2] = 90;
            }
        }
        let mut rects = Vec::new();
        // Top colour bars are static; the moving blocks are what dirty-rect tracking reports.
        let bar_h = (self.height / 10).max(8);
        let bar_w = (self.width / 8).max(4);
        let palette: [(u8, u8, u8); 8] = [
            (235, 235, 235),
            (240, 220, 40),
            (40, 220, 230),
            (40, 190, 70),
            (220, 50, 210),
            (230, 60, 50),
            (60, 80, 230),
            (30, 30, 30),
        ];
        for (i, (r, g, b)) in palette.iter().enumerate() {
            let x0 = i * bar_w as usize;
            let x1 = ((i + 1) * bar_w as usize).min(w);
            for y in 0..bar_h as usize {
                for x in x0..x1 {
                    let p = (y * w + x) * 4;
                    data[p] = *b;
                    data[p + 1] = *g;
                    data[p + 2] = *r;
                }
            }
        }
        let bw = (self.width / 7).max(24);
        let bh = (self.height / 5).max(24);
        let travel = self.width.saturating_sub(bw).max(1);
        let max_x = if self.animated {
            ((frame_index * 13) % travel as u64) as u32
        } else {
            travel / 3
        };
        let y0 = (bar_h + (self.height - bar_h - bh) / 2).min(self.height.saturating_sub(bh));
        let cur = Rect::new(
            max_x as i32,
            y0 as i32,
            bw.min(self.width),
            bh.min(self.height),
        );
        // Red block with a bright centre stripe.
        for y in cur.y as usize..(cur.y as u32 + cur.height) as usize {
            for x in cur.x as usize..(cur.x as u32 + cur.width) as usize {
                if x >= w || y >= h {
                    continue;
                }
                let p = (y * w + x) * 4;
                let stripe = (x as u32 - cur.x as u32) * 100 / cur.width.max(1);
                data[p] = 40;
                data[p + 1] = 50 + (stripe as u8 / 2);
                data[p + 2] = 220;
            }
        }
        let prev_cur = if self.animated && frame_index > 0 {
            let prev_travel = self.width.saturating_sub(bw).max(1);
            let px = (((frame_index - 1) * 13) % prev_travel as u64) as u32;
            Some(Rect::new(
                px as i32,
                y0 as i32,
                bw.min(self.width),
                bh.min(self.height),
            ))
        } else {
            None
        };
        if frame_index == 0 {
            rects.push(Rect::new(0, 0, self.width, self.height));
        } else if let Some(prev) = prev_cur {
            rects.push(cur.union(&prev).clamp_to(self.width, self.height));
        }
        (data, rects)
    }
}

impl CaptureBackend for SyntheticBackend {
    fn name(&self) -> &'static str {
        "synthetic"
    }

    fn capabilities(&self) -> CaptureCapabilities {
        CaptureCapabilities {
            backend: "synthetic".to_owned(),
            gpu_payload: false,
            dirty_rects: true,
            max_fps: 120,
            native_formats: vec![FrameFormat::Bgra8],
            hdr10: false,
            hlg: false,
            cursor_compositing: false,
            window_capture: false,
            region_capture: false,
            multi_monitor: false,
            max_width: 16_384,
            max_height: 16_384,
            platform: "any",
        }
    }

    fn start(&mut self, clock: Arc<dyn MediaClock>) -> Result<()> {
        if self.started {
            return Err(RsreError::engine(
                ErrorCode::AlreadyStarted,
                "synthetic capture already started",
            ));
        }
        self.epoch_ns = clock.now_ns();
        self.next_due_ns = self.epoch_ns;
        self.next_index = 0;
        self.clock = Some(clock);
        self.started = true;
        Ok(())
    }

    fn next_frame(&mut self, wait: Duration) -> Result<Option<RawFrame>> {
        if !self.started {
            return Err(RsreError::engine(
                ErrorCode::NotStarted,
                "synthetic capture not started",
            ));
        }
        let clock = self.clock.as_ref().ok_or_else(|| {
            RsreError::engine(ErrorCode::NotStarted, "synthetic capture clock missing")
        })?;
        let now = clock.now_ns();
        let period = self.frame_interval_ns();
        // Skip slots missed while paused or while the consumer was stalled; this keeps PTS
        // aligned with the shared clock instead of emitting a catch-up burst.
        let mut due = self.next_due_ns;
        while now >= due.saturating_add(period) {
            self.next_index = self.next_index.saturating_add(1);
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
        match self.fault {
            SyntheticFault::DeviceLostAt(n) if self.next_index == n => {
                return Err(RsreError::capture(
                    ErrorCode::DeviceLost,
                    "synthetic capture device lost (fault injection)",
                ));
            }
            SyntheticFault::PermissionRevokedAt(n) if self.next_index == n => {
                return Err(RsreError::capture(
                    ErrorCode::PermissionDenied,
                    "synthetic screen-recording permission revoked (fault injection)",
                ));
            }
            _ => {}
        }
        let (data, dirty_rects) = self.paint(self.next_index);
        self.next_index = self.next_index.saturating_add(1);
        let now_after = clock.now_ns();
        if now_after.saturating_sub(due) > period.saturating_mul(2) {
            self.next_due_ns = now_after.saturating_add(period);
        } else {
            self.next_due_ns = due.saturating_add(period);
        }
        let pts = now.max(due);
        Ok(Some(RawFrame {
            pts: crate::time::MediaTime::from_nanos(pts),
            width: self.width,
            height: self.height,
            stride: (self.width * 4) as i32,
            format: FrameFormat::Bgra8,
            rotation_degrees: 0,
            pixel_density: 1.0,
            dirty_rects,
            color_metadata: crate::frame::ColorMetadata::default(),
            payload: crate::frame::FramePayload::Cpu(data),
        }))
    }

    fn stop(&mut self) -> Result<()> {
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
            self.epoch_ns = clock.now_ns();
        }
        self.next_index = 0;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::time::SyntheticClock;

    #[test]
    fn synthetic_is_deterministic_and_follows_injected_clock() {
        let clock = Arc::new(SyntheticClock::new(0));
        let mut b = SyntheticBackend::new(64, 36, 30, true);
        b.start(clock.clone()).unwrap();
        let f0 = b.next_frame(Duration::ZERO).unwrap().unwrap();
        assert_eq!(f0.width, 64);
        assert_eq!(f0.pts.as_nanos(), 0);
        assert!(b.next_frame(Duration::ZERO).unwrap().is_none());
        clock.advance_millis(34);
        let f1 = b.next_frame(Duration::ZERO).unwrap().unwrap();
        assert_eq!(f1.pts.as_nanos(), 34_000_000);
        assert!(!f1.dirty_rects.is_empty());
        assert_ne!(f0.payload_bytes_for_test(), f1.payload_bytes_for_test());
    }

    #[test]
    fn fault_injection_reports_device_lost() {
        let clock = Arc::new(SyntheticClock::new(0));
        let mut b =
            SyntheticBackend::new(32, 32, 60, true).with_fault(SyntheticFault::DeviceLostAt(1));
        b.start(clock.clone()).unwrap();
        assert!(b.next_frame(Duration::ZERO).unwrap().is_some());
        clock.advance_millis(20);
        let err = b.next_frame(Duration::ZERO).unwrap_err();
        assert_eq!(err.code(), ErrorCode::DeviceLost);
    }

    impl RawFrame {
        fn payload_bytes_for_test(&self) -> &[u8] {
            match &self.payload {
                crate::frame::FramePayload::Cpu(b) => b,
                _ => &[],
            }
        }
    }
}
