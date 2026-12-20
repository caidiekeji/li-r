//! Layer 2: bounded queue, explicit overflow policies and dirty-rectangle coalescing.

use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use crate::config::OverflowPolicy;
use crate::frame::{merge_dirty_rects, NormalizedFrame, Rect};
use crate::telemetry::Metrics;

#[derive(Debug, Clone, Copy)]
pub struct RouterConfig {
    pub capacity: usize,
    pub policy: OverflowPolicy,
    /// Frames older than this (relative to the clock passed to push/pop) are discarded.
    pub max_frame_age_ns: u64,
    /// Consecutive full-queue pushes required before reporting sustained overload.
    pub overload_threshold: u32,
}

impl Default for RouterConfig {
    fn default() -> Self {
        Self {
            capacity: 3,
            policy: OverflowPolicy::DropOldest,
            max_frame_age_ns: 100_000_000,
            overload_threshold: 8,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PushOutcome {
    Queued,
    ReplacedOldest {
        dropped: u64,
    },
    Coalesced {
        dropped: u64,
        merged_rects: usize,
    },
    DroppedNewest,
    /// Emitted once when the queue stays full for `overload_threshold` consecutive pushes.
    SustainedOverload {
        dropped_total: u64,
        queue_depth: usize,
    },
    Closed,
}

impl PushOutcome {
    pub const fn sustained_overload(self) -> bool {
        matches!(self, Self::SustainedOverload { .. })
    }
}

#[derive(Debug)]
pub enum PopOutcome {
    Frame(NormalizedFrame),
    Timeout { expired: u64 },
    Closed,
}

struct QueueState {
    frames: VecDeque<NormalizedFrame>,
    pending_dirty: Vec<Rect>,
    closed: bool,
    consecutive_overloads: u32,
    dropped_total: u64,
    coalesced_total: u64,
    expired_total: u64,
    replaced_total: u64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RouterStats {
    pub depth: usize,
    pub dropped_total: u64,
    pub coalesced_total: u64,
    pub expired_total: u64,
    pub replaced_total: u64,
    pub pending_dirty_rects: usize,
}

/// Bounded single-consumer frame queue. `push` never blocks and never waits for the encoder.
pub struct FrameRouter {
    config: RouterConfig,
    state: Mutex<QueueState>,
    ready: Condvar,
    metrics: Arc<Metrics>,
}

impl FrameRouter {
    pub fn new(config: RouterConfig, metrics: Arc<Metrics>) -> Self {
        let capacity = config.capacity.max(1);
        metrics.set_queue_capacity(capacity);
        Self {
            config: RouterConfig { capacity, ..config },
            state: Mutex::new(QueueState {
                frames: VecDeque::with_capacity(capacity),
                pending_dirty: Vec::new(),
                closed: false,
                consecutive_overloads: 0,
                dropped_total: 0,
                coalesced_total: 0,
                expired_total: 0,
                replaced_total: 0,
            }),
            ready: Condvar::new(),
            metrics,
        }
    }

    pub fn config(&self) -> RouterConfig {
        self.config
    }

    /// Non-blocking capture-side enqueue.
    pub fn push(&self, frame: NormalizedFrame, now_ns: u64) -> PushOutcome {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.closed {
            // The frame is consumed and released; the engine already marks the session done.
            return PushOutcome::Closed;
        }
        let mut evicted_for_dirty = 0usize;
        // Stale frames should never consume queue capacity.
        while let Some(front) = state.frames.front() {
            if now_ns.saturating_sub(front.pts.as_nanos()) > self.config.max_frame_age_ns {
                let old = state.frames.pop_front();
                if let Some(old) = old {
                    state.expired_total += 1;
                    state.dropped_total += 1;
                    self.metrics.frame_expired();
                    self.metrics.frame_dropped(1);
                    if self.config.policy == OverflowPolicy::CoalesceDirty {
                        evicted_for_dirty += self.collect_dirty(&mut state, &old);
                    }
                }
            } else {
                break;
            }
        }

        let mut result = PushOutcome::Queued;
        let mut new_frame = frame;
        if state.frames.len() >= self.config.capacity {
            self.metrics.overload();
            state.consecutive_overloads = state.consecutive_overloads.saturating_add(1);
            match self.config.policy {
                OverflowPolicy::DropOldest => {
                    while state.frames.len() >= self.config.capacity {
                        if state.frames.pop_front().is_some() {
                            state.replaced_total += 1;
                            state.dropped_total += 1;
                            self.metrics.frame_dropped(1);
                        }
                    }
                    result = PushOutcome::ReplacedOldest {
                        dropped: state.replaced_total,
                    };
                }
                OverflowPolicy::CoalesceDirty => {
                    let mut merged = 0usize;
                    while state.frames.len() >= self.config.capacity {
                        if let Some(old) = state.frames.pop_front() {
                            state.replaced_total += 1;
                            state.coalesced_total += 1;
                            state.dropped_total += 1;
                            self.metrics.frame_dropped(1);
                            self.metrics.frame_coalesced();
                            merged += self.collect_dirty(&mut state, &old);
                        }
                    }
                    result = PushOutcome::Coalesced {
                        dropped: state.replaced_total,
                        merged_rects: merged,
                    };
                }
                OverflowPolicy::Backpressure => {
                    // Capture is a real-time source: backpressure manifests as rejecting the
                    // newest frame, keeping the queue full rather than growing without bound.
                    state.dropped_total += 1;
                    self.metrics.frame_dropped(1);
                    let depth = state.frames.len();
                    let dropped_total = state.dropped_total;
                    let sustained = state.consecutive_overloads >= self.config.overload_threshold;
                    self.metrics.set_queue_depth(depth);
                    if sustained {
                        state.consecutive_overloads = 0;
                        return PushOutcome::SustainedOverload {
                            dropped_total,
                            queue_depth: depth,
                        };
                    }
                    return PushOutcome::DroppedNewest;
                }
            }
        }

        if !state.pending_dirty.is_empty() || evicted_for_dirty > 0 {
            let pending = std::mem::take(&mut state.pending_dirty);
            let mut dirty = std::mem::take(&mut new_frame.dirty_rects);
            dirty.extend(pending);
            state.pending_dirty.clear();
            if dirty.len() > 64 {
                if let Some(boxed) = merge_dirty_rects(&dirty) {
                    dirty = vec![boxed];
                }
            }
            new_frame.dirty_rects = dirty;
        }
        state.frames.push_back(new_frame);
        let depth = state.frames.len();
        self.metrics.set_queue_depth(depth);
        if depth < self.config.capacity {
            state.consecutive_overloads = 0;
        }
        let sustained = state.consecutive_overloads >= self.config.overload_threshold;
        let dropped_total = state.dropped_total;
        if sustained {
            // Reset the counter so the engine receives one sustained-overload signal per burst
            // instead of a flood on every frame.
            state.consecutive_overloads = 0;
            self.ready.notify_one();
            PushOutcome::SustainedOverload {
                dropped_total,
                queue_depth: depth,
            }
        } else {
            match result {
                PushOutcome::Coalesced {
                    dropped,
                    merged_rects,
                } => PushOutcome::Coalesced {
                    dropped,
                    merged_rects: merged_rects.max(evicted_for_dirty),
                },
                other => other,
            }
        }
    }

    fn collect_dirty(&self, state: &mut QueueState, old: &NormalizedFrame) -> usize {
        let count = old.dirty_rects.len();
        if count > 0 {
            state.pending_dirty.extend(old.dirty_rects.iter().copied());
        }
        count
    }

    /// Pop the next usable frame, expiring stale frames first. This is called only by EncodeThread.
    pub fn pop(&self, now_ns: u64, timeout: Duration) -> PopOutcome {
        let deadline = Instant::now() + timeout;
        let mut expired_this_call = 0u64;
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            while let Some(front) = state.frames.front() {
                if now_ns.saturating_sub(front.pts.as_nanos()) > self.config.max_frame_age_ns {
                    if let Some(old) = state.frames.pop_front() {
                        state.expired_total += 1;
                        state.dropped_total += 1;
                        expired_this_call += 1;
                        self.metrics.frame_expired();
                        self.metrics.frame_dropped(1);
                        if self.config.policy == OverflowPolicy::CoalesceDirty {
                            self.collect_dirty(&mut state, &old);
                        }
                    }
                } else {
                    break;
                }
            }
            if let Some(mut frame) = state.frames.pop_front() {
                if !state.pending_dirty.is_empty() {
                    let pending = std::mem::take(&mut state.pending_dirty);
                    frame.dirty_rects.extend(pending);
                }
                self.metrics.set_queue_depth(state.frames.len());
                return PopOutcome::Frame(frame);
            }
            if state.closed {
                self.metrics.set_queue_depth(0);
                return PopOutcome::Closed;
            }
            let now = Instant::now();
            if now >= deadline {
                self.metrics.set_queue_depth(0);
                return PopOutcome::Timeout {
                    expired: expired_this_call,
                };
            }
            let wait = (deadline - now).min(Duration::from_millis(10));
            let (guard, _) = self
                .ready
                .wait_timeout(state, wait)
                .unwrap_or_else(|e| e.into_inner());
            state = guard;
        }
    }

    /// Close the queue and wake the encoder thread. Queued frames remain drainable by `pop`
    /// if the caller still wants them; the engine closes only after capture stops.
    pub fn close(&self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.closed = true;
        self.ready.notify_all();
    }

    /// Close and discard any queued frames (used on fatal errors and timeout cleanup).
    pub fn close_and_clear(&self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.closed = true;
        let dropped = state.frames.len() as u64;
        state.frames.clear();
        state.pending_dirty.clear();
        state.dropped_total += dropped;
        if dropped > 0 {
            self.metrics.frame_dropped(dropped);
        }
        self.metrics.set_queue_depth(0);
        self.ready.notify_all();
    }

    pub fn stats(&self) -> RouterStats {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        RouterStats {
            depth: state.frames.len(),
            dropped_total: state.dropped_total,
            coalesced_total: state.coalesced_total,
            expired_total: state.expired_total,
            replaced_total: state.replaced_total,
            pending_dirty_rects: state.pending_dirty.len(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::{ColorMetadata, FrameFormat, FramePayload};
    use crate::time::MediaTime;

    fn frame(seq: u64, pts_ms: u64, dirty: Vec<Rect>) -> NormalizedFrame {
        NormalizedFrame {
            pts: MediaTime::from_millis(pts_ms),
            seq,
            width: 4,
            height: 4,
            stride: 4,
            format: FrameFormat::Nv12,
            dirty_rects: dirty,
            color_metadata: ColorMetadata::default(),
            payload: FramePayload::Cpu(vec![seq as u8; 24]),
        }
    }

    #[test]
    fn drop_oldest_keeps_latest_and_is_bounded() {
        let metrics = Arc::new(Metrics::new());
        let router = FrameRouter::new(
            RouterConfig {
                capacity: 2,
                policy: OverflowPolicy::DropOldest,
                ..Default::default()
            },
            metrics.clone(),
        );
        router.push(frame(0, 0, vec![]), 0);
        router.push(frame(1, 10, vec![]), 10_000_000);
        let out = router.push(frame(2, 20, vec![]), 20_000_000);
        assert!(matches!(out, PushOutcome::ReplacedOldest { .. }));
        let st = router.stats();
        assert_eq!(st.depth, 2);
        assert_eq!(st.dropped_total, 1);
        let PopOutcome::Frame(f) = router.pop(20_000_000, Duration::ZERO) else {
            panic!()
        };
        assert_eq!(f.seq, 1);
        let PopOutcome::Frame(f) = router.pop(20_000_000, Duration::ZERO) else {
            panic!()
        };
        assert_eq!(f.seq, 2);
        assert_eq!(metrics.snapshot().frames_dropped, 1);
    }

    #[test]
    fn coalesce_dirty_merges_evicted_frames_into_next() {
        let router = FrameRouter::new(
            RouterConfig {
                capacity: 1,
                policy: OverflowPolicy::CoalesceDirty,
                ..Default::default()
            },
            Arc::new(Metrics::new()),
        );
        router.push(frame(0, 0, vec![Rect::new(0, 0, 2, 2)]), 0);
        router.push(frame(1, 5, vec![Rect::new(2, 2, 2, 2)]), 5_000_000);
        let PopOutcome::Frame(f) = router.pop(5_000_000, Duration::ZERO) else {
            panic!()
        };
        assert_eq!(f.seq, 1);
        assert_eq!(
            f.dirty_rects,
            vec![Rect::new(2, 2, 2, 2), Rect::new(0, 0, 2, 2)]
        );
        let s = router.stats();
        assert_eq!(s.coalesced_total, 1);
        assert_eq!(s.pending_dirty_rects, 0);
    }

    #[test]
    fn backpressure_drops_newest_without_blocking() {
        let metrics = Arc::new(Metrics::new());
        let router = FrameRouter::new(
            RouterConfig {
                capacity: 2,
                policy: OverflowPolicy::Backpressure,
                ..Default::default()
            },
            metrics.clone(),
        );
        router.push(frame(0, 0, vec![]), 0);
        router.push(frame(1, 5, vec![]), 5_000_000);
        let out = router.push(frame(2, 10, vec![]), 10_000_000);
        assert_eq!(out, PushOutcome::DroppedNewest);
        let PopOutcome::Frame(a) = router.pop(10_000_000, Duration::ZERO) else {
            panic!()
        };
        let PopOutcome::Frame(b) = router.pop(10_000_000, Duration::ZERO) else {
            panic!()
        };
        assert_eq!((a.seq, b.seq), (0, 1));
        assert_eq!(metrics.snapshot().frames_dropped, 1);
    }

    #[test]
    fn stale_frames_are_discarded_at_push_and_pop() {
        let router = FrameRouter::new(
            RouterConfig {
                capacity: 3,
                policy: OverflowPolicy::CoalesceDirty,
                max_frame_age_ns: 100_000_000,
                overload_threshold: 8,
            },
            Arc::new(Metrics::new()),
        );
        router.push(frame(0, 0, vec![Rect::new(0, 0, 1, 1)]), 0);
        // At t=150ms the frame is 150ms old (>100ms) and is expired before the new frame is queued.
        router.push(frame(1, 150, vec![Rect::new(1, 1, 1, 1)]), 150_000_000);
        let PopOutcome::Frame(f) = router.pop(150_000_000, Duration::ZERO) else {
            panic!()
        };
        assert_eq!(f.seq, 1);
        assert_eq!(
            f.dirty_rects,
            vec![Rect::new(1, 1, 1, 1), Rect::new(0, 0, 1, 1)]
        );
        let s = router.stats();
        assert_eq!(s.expired_total, 1);
    }

    #[test]
    fn sustained_overload_signal_fires_once_per_burst() {
        let router = FrameRouter::new(
            RouterConfig {
                capacity: 1,
                policy: OverflowPolicy::DropOldest,
                overload_threshold: 3,
                ..Default::default()
            },
            Arc::new(Metrics::new()),
        );
        router.push(frame(0, 0, vec![]), 0);
        router.push(frame(1, 1, vec![]), 1_000_000);
        router.push(frame(2, 2, vec![]), 2_000_000);
        let out = router.push(frame(3, 3, vec![]), 3_000_000);
        assert!(matches!(out, PushOutcome::SustainedOverload { .. }));
    }

    #[test]
    fn close_wakes_waiting_consumer() {
        let router = Arc::new(FrameRouter::new(
            RouterConfig::default(),
            Arc::new(Metrics::new()),
        ));
        let r2 = Arc::clone(&router);
        let handle = std::thread::spawn(move || r2.pop(0, Duration::from_secs(5)));
        std::thread::sleep(Duration::from_millis(20));
        router.close();
        let t0 = Instant::now();
        let outcome = handle.join().unwrap();
        assert!(matches!(outcome, PopOutcome::Closed));
        assert!(t0.elapsed() < Duration::from_secs(1));
    }
}
