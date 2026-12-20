//! Unified media time and injectable clocks.

use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Presentation timestamp in nanoseconds from the start of a recording.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct MediaTime(pub u64);

impl MediaTime {
    pub const ZERO: Self = Self(0);

    pub const fn from_nanos(ns: u64) -> Self {
        Self(ns)
    }

    pub const fn from_micros(us: u64) -> Self {
        Self(us.saturating_mul(1_000))
    }

    pub const fn from_millis(ms: u64) -> Self {
        Self(ms.saturating_mul(1_000_000))
    }

    pub const fn from_secs(s: u64) -> Self {
        Self(s.saturating_mul(1_000_000_000))
    }

    pub const fn as_nanos(self) -> u64 {
        self.0
    }

    pub const fn as_millis(self) -> u64 {
        self.0 / 1_000_000
    }

    pub fn saturating_add(self, d: MediaDuration) -> Self {
        Self(self.0.saturating_add(d.0))
    }

    pub fn saturating_sub(self, other: Self) -> MediaDuration {
        MediaDuration(self.0.saturating_sub(other.0))
    }

    /// Signed difference `self - other` in nanoseconds.
    pub fn diff_nanos(self, other: Self) -> i128 {
        self.0 as i128 - other.0 as i128
    }

    /// Convert to a clock timescale with rounding; returns `None` on overflow.
    pub fn to_ticks(self, timescale: u32) -> Option<u64> {
        if timescale == 0 {
            return None;
        }
        let ticks = (self.0 as u128)
            .checked_mul(timescale as u128)?
            .checked_add(500_000_000)?;
        u64::try_from(ticks / 1_000_000_000).ok()
    }
}

impl fmt::Display for MediaTime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:.3}s", self.0 as f64 / 1e9)
    }
}

/// Duration in nanoseconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct MediaDuration(pub u64);

impl MediaDuration {
    pub const ZERO: Self = Self(0);

    pub const fn from_nanos(ns: u64) -> Self {
        Self(ns)
    }

    pub const fn from_micros(us: u64) -> Self {
        Self(us.saturating_mul(1_000))
    }

    pub const fn from_millis(ms: u64) -> Self {
        Self(ms.saturating_mul(1_000_000))
    }

    pub const fn from_secs(s: u64) -> Self {
        Self(s.saturating_mul(1_000_000_000))
    }

    pub fn from_secs_f64(secs: f64) -> Self {
        if !secs.is_finite() || secs <= 0.0 {
            return Self::ZERO;
        }
        Self((secs * 1e9).min(u64::MAX as f64).round() as u64)
    }

    pub const fn as_nanos(self) -> u64 {
        self.0
    }

    pub const fn as_millis(self) -> u64 {
        self.0 / 1_000_000
    }

    pub fn as_secs_f64(self) -> f64 {
        self.0 as f64 / 1e9
    }
}

impl fmt::Display for MediaDuration {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:.3}s", self.0 as f64 / 1e9)
    }
}

/// Single monotonic time source shared by capture, video and audio.
///
/// `pause()` freezes `now_ns()`; `resume()` continues from the frozen value, so paused
/// wall-clock time never enters the media timeline.
pub trait MediaClock: Send + Sync {
    fn now_ns(&self) -> u64;
    fn pause(&self);
    fn resume(&self);
    fn is_paused(&self) -> bool;
}

/// Wall-clock monotonic implementation backed by `std::time::Instant`.
pub struct SystemClock {
    start: Instant,
    state: Mutex<ClockState>,
    paused_flag: AtomicBool,
}

#[derive(Debug, Clone, Copy)]
struct ClockState {
    paused_at: Option<Instant>,
    paused_total_ns: u64,
}

impl SystemClock {
    pub fn new() -> Self {
        Self::starting_at(Instant::now())
    }

    /// Create a zero-origin clock whose `t = 0` is `origin`.
    pub fn starting_at(origin: Instant) -> Self {
        Self {
            start: origin,
            state: Mutex::new(ClockState {
                paused_at: None,
                paused_total_ns: 0,
            }),
            paused_flag: AtomicBool::new(false),
        }
    }

    pub fn elapsed(&self) -> Duration {
        Duration::from_nanos(self.now_ns())
    }

    fn lock_state(&self) -> std::sync::MutexGuard<'_, ClockState> {
        // A poisoned mutex only means a previous caller panicked; the clock state is still
        // a plain pair of integers and remains safe to read.
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl Default for SystemClock {
    fn default() -> Self {
        Self::new()
    }
}

impl MediaClock for SystemClock {
    fn now_ns(&self) -> u64 {
        let state = self.lock_state();
        let reference = state.paused_at.unwrap_or_else(Instant::now);
        let elapsed = reference.saturating_duration_since(self.start);
        elapsed.as_nanos().min(u64::MAX as u128) as u64
            - state
                .paused_total_ns
                .min(elapsed.as_nanos().min(u64::MAX as u128) as u64)
    }

    fn pause(&self) {
        let mut state = self.lock_state();
        if state.paused_at.is_none() {
            state.paused_at = Some(Instant::now());
            self.paused_flag.store(true, Ordering::Release);
        }
    }

    fn resume(&self) {
        let mut state = self.lock_state();
        if let Some(paused_at) = state.paused_at.take() {
            let extra = Instant::now()
                .saturating_duration_since(paused_at)
                .as_nanos();
            state.paused_total_ns = state.paused_total_ns.saturating_add(extra as u64);
            self.paused_flag.store(false, Ordering::Release);
        }
    }

    fn is_paused(&self) -> bool {
        self.paused_flag.load(Ordering::Acquire)
    }
}

/// Deterministic clock for tests and benchmark harnesses. Time advances only when told.
pub struct SyntheticClock {
    now: Mutex<u64>,
    paused: AtomicBool,
}

impl SyntheticClock {
    pub fn new(start_ns: u64) -> Self {
        Self {
            now: Mutex::new(start_ns),
            paused: AtomicBool::new(false),
        }
    }

    /// Advance by `delta`; has no effect while paused, mirroring `SystemClock` semantics.
    pub fn advance(&self, delta: Duration) {
        if self.paused.load(Ordering::Acquire) {
            return;
        }
        let mut now = self.now.lock().unwrap_or_else(|e| e.into_inner());
        *now = now.saturating_add(delta.as_nanos().min(u64::MAX as u128) as u64);
    }

    pub fn advance_millis(&self, ms: u64) {
        self.advance(Duration::from_millis(ms));
    }

    pub fn set_ns(&self, ns: u64) {
        let mut now = self.now.lock().unwrap_or_else(|e| e.into_inner());
        *now = ns;
    }
}

impl Default for SyntheticClock {
    fn default() -> Self {
        Self::new(0)
    }
}

impl MediaClock for SyntheticClock {
    fn now_ns(&self) -> u64 {
        *self.now.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn pause(&self) {
        self.paused.store(true, Ordering::Release);
    }

    fn resume(&self) {
        self.paused.store(false, Ordering::Release);
    }

    fn is_paused(&self) -> bool {
        self.paused.load(Ordering::Acquire)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn synthetic_pause_excludes_elapsed_time() {
        let c = SyntheticClock::new(0);
        c.advance_millis(100);
        assert_eq!(c.now_ns(), 100_000_000);
        c.pause();
        c.advance_millis(500);
        assert_eq!(c.now_ns(), 100_000_000);
        c.resume();
        c.advance_millis(50);
        assert_eq!(c.now_ns(), 150_000_000);
    }

    #[test]
    fn time_conversions_round_and_saturate() {
        assert_eq!(MediaTime::from_millis(1).to_ticks(90_000), Some(90));
        assert_eq!(MediaDuration::from_millis(500).as_nanos(), 500_000_000);
        assert_eq!(MediaDuration::from_secs_f64(f64::NAN), MediaDuration::ZERO);
        assert_eq!(MediaTime::from_nanos(u64::MAX).to_ticks(0), None);
        assert!(MediaTime::from_nanos(u64::MAX).to_ticks(90_000).is_some());
    }

    #[test]
    fn system_clock_is_monotonic() {
        let c = SystemClock::new();
        let a = c.now_ns();
        std::thread::sleep(Duration::from_millis(2));
        let b = c.now_ns();
        assert!(b >= a);
        assert!(c.now_ns() < u64::MAX);
    }
}
