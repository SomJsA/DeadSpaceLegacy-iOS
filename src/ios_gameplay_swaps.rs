/* This Source Code Form is subject to the Mozilla Public License, v. 2.0. */

use std::cell::RefCell;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

const HUD_WINDOW: Duration = Duration::from_secs(5);
const HUD_REFRESH: Duration = Duration::from_secs(1);

extern "C" {
    fn touchhle_ios_trial_hud_enabled() -> bool;
    fn touchhle_ios_trial_hud_present(
        window: *mut sdl2_sys::SDL_Window,
        fps: f64,
        p95_ms: f64,
        p99_ms: f64,
        source_width: u32,
        source_height: u32,
        view_x: u32,
        view_y: u32,
        view_width: u32,
        view_height: u32,
    ) -> bool;
}

/// Completion timestamps for distinct frames submitted by the compositor.
#[derive(Default)]
struct FrameWindow {
    last_frame: Option<Instant>,
    intervals: VecDeque<(Instant, Duration)>,
    last_refresh: Option<Instant>,
}

impl FrameWindow {
    fn push(&mut self, now: Instant) {
        if let Some(last) = self.last_frame.replace(now) {
            let interval = now.duration_since(last);
            if !interval.is_zero() {
                if self.intervals.len() == 2048 {
                    self.intervals.pop_front();
                }
                self.intervals.push_back((now, interval));
            }
        }
    }

    fn stats(&mut self, now: Instant) -> (f64, f64, f64) {
        while self
            .intervals
            .front()
            .is_some_and(|(end, _)| now.duration_since(*end) > HUD_WINDOW)
        {
            self.intervals.pop_front();
        }
        let mut durations: Vec<_> = self
            .intervals
            .iter()
            .map(|(_, interval)| *interval)
            .collect();
        if durations.is_empty() {
            return (0.0, 0.0, 0.0);
        }
        durations.sort_unstable();
        let elapsed: Duration = durations.iter().sum();
        let age = self
            .last_frame
            .map_or(Duration::ZERO, |last| now.duration_since(last));
        let fps = durations.len() as f64 / (elapsed + age).as_secs_f64();
        let percentile =
            |p: usize| durations[(durations.len() * p).div_ceil(100) - 1].as_secs_f64() * 1000.0;
        (fps, percentile(95), percentile(99))
    }
}

thread_local! {
    static TRIAL_FRAMES: RefCell<FrameWindow> = RefCell::default();
}

pub(crate) fn trial_hud_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| unsafe { touchhle_ios_trial_hud_enabled() })
}

pub(crate) fn native_trial_output() -> bool {
    trial_hud_enabled() && std::env::var("TOUCHHLE_IOS_TRIAL_NATIVE_OUTPUT").as_deref() != Ok("0")
}

pub(crate) fn reset_trial_window() {
    if trial_hud_enabled() {
        TRIAL_FRAMES.with_borrow_mut(|frames| *frames = FrameWindow::default());
    }
}

pub(crate) fn show_trial_hud(
    window: *mut sdl2_sys::SDL_Window,
    (source_width, source_height): (u32, u32),
    (x, y, width, height): (u32, u32, u32, u32),
) {
    TRIAL_FRAMES.with_borrow_mut(|frames| {
        let now = Instant::now();
        if frames.last_frame.is_none()
            || frames
                .last_refresh
                .is_some_and(|last| now.duration_since(last) < HUD_REFRESH)
        {
            return;
        }
        let (fps, p95_ms, p99_ms) = frames.stats(now);
        let shown = unsafe {
            touchhle_ios_trial_hud_present(
                window,
                fps,
                p95_ms,
                p99_ms,
                source_width,
                source_height,
                x,
                y,
                width,
                height,
            )
        };
        if shown {
            frames.last_refresh = Some(now);
        }
    });
}

#[derive(Default)]
struct Counter {
    // Process-wide guest IDs increase across drawable changes. Discarding an
    // old generation advances this watermark without counting its payloads.
    latest: AtomicU64,
    frames: AtomicU64,
}

impl Counter {
    fn record(&self, guest_frame: u64) -> bool {
        if guest_frame != 0 && guest_frame > self.latest.fetch_max(guest_frame, Relaxed) {
            self.frames.fetch_add(1, Relaxed);
            return true;
        }
        false
    }

    fn discard_through(&self, guest_frame: u64) {
        self.latest.fetch_max(guest_frame, Relaxed);
    }
}

static COUNTER: Counter = Counter {
    latest: AtomicU64::new(0),
    frames: AtomicU64::new(0),
};

pub(crate) fn enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        trial_hud_enabled()
            || std::env::var("TOUCHHLE_IOS_GAMEPLAY_SWAP_COUNT").as_deref() == Ok("1")
    })
}

pub(crate) fn record(guest_frame: u64) {
    if COUNTER.record(guest_frame) && trial_hud_enabled() {
        TRIAL_FRAMES.with_borrow_mut(|frames| frames.push(Instant::now()));
    }
}

pub(crate) fn discard_through(guest_frame: u64) {
    if enabled() {
        COUNTER.discard_through(guest_frame);
    }
}

pub(crate) fn sample() -> Option<u64> {
    enabled().then(|| COUNTER.frames.load(Relaxed))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trial_stats_use_distinct_intervals_and_keep_active_stalls() {
        let start = Instant::now();
        let mut frames = FrameWindow::default();
        for tick in 0..=20 {
            frames.push(start + Duration::from_millis(10 * tick));
        }
        let stalled = start + Duration::from_millis(400);
        frames.push(stalled);
        assert_eq!(frames.stats(stalled), (52.5, 10.0, 200.0));
        assert_eq!(
            frames.stats(stalled + HUD_WINDOW + Duration::from_millis(1)),
            (0.0, 0.0, 0.0),
        );
    }

    #[test]
    fn redraws_and_out_of_order_frames_count_once() {
        let counter = Counter::default();
        for frame in [0, 12, 12, 0, 15, 14, 15, 17] {
            counter.record(frame);
        }
        assert_eq!(counter.frames.load(Relaxed), 3);
    }

    #[test]
    fn drawable_recreation_excludes_old_payloads_and_keeps_the_total() {
        let counter = Counter::default();
        counter.record(5);
        counter.discard_through(7);
        for frame in [0, 5, 6, 7, 8, 8, 10] {
            counter.record(frame);
        }
        counter.discard_through(8);
        counter.record(9);
        assert_eq!(counter.frames.load(Relaxed), 3);
    }
}
