/* This Source Code Form is subject to the Mozilla Public License, v. 2.0. */

use std::cell::RefCell;
use std::collections::VecDeque;
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

const HUD_WINDOW: Duration = Duration::from_secs(5);
const HUD_REFRESH: Duration = Duration::from_secs(1);

extern "C" {
    fn touchhle_ios_trial_hud_enabled() -> bool;
    fn touchhle_ios_show_fps() -> bool;
    fn touchhle_ios_trial_hud_present(
        window: *mut sdl2_sys::SDL_Window,
        fps: f64,
        p95_ms: f64,
        p99_ms: f64,
        presentation_path: PresentationPath,
        last_frame_age_ms: u32,
        source_width: u32,
        source_height: u32,
        view_x: u32,
        view_y: u32,
        view_width: u32,
        view_height: u32,
    ) -> bool;
}

#[derive(Clone, Copy, Default)]
#[repr(u32)]
pub(crate) enum PresentationPath {
    #[default]
    Unknown = 0,
    Direct = 1,
    GpuCopy = 2,
    CpuReadback = 3,
    MsaaResolve = 5,
}

/// Completion timestamps for distinct frames submitted by the compositor.
#[derive(Default)]
struct FrameWindow {
    last_frame: Option<Instant>,
    last_path: PresentationPath,
    intervals: VecDeque<(Instant, Duration)>,
    last_refresh: Option<Instant>,
}

impl FrameWindow {
    fn push(&mut self, now: Instant, path: PresentationPath) {
        self.last_path = path;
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
            .is_some_and(|(end, _)| now.duration_since(*end) >= HUD_WINDOW)
        {
            self.intervals.pop_front();
        }
        let Some(&(first_end, first_interval)) = self.intervals.front() else {
            return (0.0, 0.0, 0.0);
        };

        // Count arrivals in the window. The first retained interval can start
        // well before it, for example after the game resumes from a stall.
        let observed = (now.duration_since(first_end) + first_interval).min(HUD_WINDOW);
        let fps = self.intervals.len() as f64 / observed.as_secs_f64();
        let mut durations: Vec<_> = self
            .intervals
            .iter()
            .filter_map(|(end, interval)| {
                (now.duration_since(*end) + *interval <= HUD_WINDOW).then_some(*interval)
            })
            .collect();
        if durations.is_empty() {
            return (fps, 0.0, 0.0);
        }
        durations.sort_unstable();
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
    static SHOW_FPS: OnceLock<bool> = OnceLock::new();
    if !*SHOW_FPS.get_or_init(|| unsafe { touchhle_ios_show_fps() }) {
        return;
    }
    TRIAL_FRAMES.with_borrow_mut(|frames| {
        let now = Instant::now();
        let Some(last_frame) = frames.last_frame else { return };
        if frames.last_refresh.is_some_and(|last| now.duration_since(last) < HUD_REFRESH) {
            return;
        }
        let (fps, p95_ms, p99_ms) = frames.stats(now);
        let age_ms = now.duration_since(last_frame).as_millis().try_into().unwrap_or(u32::MAX);
        let shown = unsafe {
            touchhle_ios_trial_hud_present(
                window,
                fps,
                p95_ms,
                p99_ms,
                frames.last_path,
                age_ms,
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
    fn record(&self, guest_frame: u64) -> Option<u64> {
        if guest_frame != 0 && guest_frame > self.latest.fetch_max(guest_frame, Relaxed) {
            return Some(self.frames.fetch_add(1, Relaxed) + 1);
        }
        None
    }

    fn discard_through(&self, guest_frame: u64) {
        self.latest.fetch_max(guest_frame, Relaxed);
    }
}

static COUNTER: Counter = Counter {
    latest: AtomicU64::new(0),
    frames: AtomicU64::new(0),
};

pub struct GameplaySwapSample {
    pub sequence: u64,
    pub guest_frame: u64,
    pub elapsed_us: u128,
}

struct TraceSink {
    start: Instant,
    sender: SyncSender<GameplaySwapSample>,
}

static TRACE: OnceLock<TraceSink> = OnceLock::new();

static LAST_OUTPUT_WITH_GAMEPLAY: AtomicU64 = AtomicU64::new(0);
static DRAW_CALLS: AtomicU64 = AtomicU64::new(0);
static DRAW_ELEMENTS: AtomicU64 = AtomicU64::new(0);
static CHAPTER: AtomicU64 = AtomicU64::new(0);
static FOREGROUND: AtomicU64 = AtomicU64::new(1);

pub(crate) fn draw(count: i32, instances: i32) {
    if count > 0 && instances > 0 && TRACE.get().is_some() {
        DRAW_CALLS.fetch_add(1, Relaxed);
        DRAW_ELEMENTS.fetch_add(count as u64 * instances as u64, Relaxed);
    }
}

pub(crate) fn chapter(chapter: u8) {
    CHAPTER.store(u64::from(chapter), Relaxed);
}

pub(crate) fn foreground(active: bool) {
    FOREGROUND.store(u64::from(active), Relaxed);
}

pub fn playtest_activity() -> (u64, u64, u64, u64) {
    (
        DRAW_CALLS.load(Relaxed),
        DRAW_ELEMENTS.load(Relaxed),
        CHAPTER.load(Relaxed),
        FOREGROUND.load(Relaxed),
    )
}

pub fn start_trace(start: Instant) -> Option<Receiver<GameplaySwapSample>> {
    let (sender, receiver) = mpsc::sync_channel(256);
    TRACE.set(TraceSink { start, sender }).ok()?;
    Some(receiver)
}

pub(crate) fn enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        trial_hud_enabled()
            || std::env::var("TOUCHHLE_IOS_GAMEPLAY_SWAP_COUNT").as_deref() == Ok("1")
            || std::env::var("TOUCHHLE_IOS_GAMEPLAY_SWAP_TRACE").as_deref() == Ok("1")
    })
}

pub(crate) fn record(guest_frame: u64, path: PresentationPath) {
    let Some(sequence) = COUNTER.record(guest_frame) else {
        return;
    };
    LAST_OUTPUT_WITH_GAMEPLAY.store(crate::ios_display::surface_generation(), Relaxed);
    let hud = trial_hud_enabled();
    let trace = TRACE.get();
    if !hud && trace.is_none() {
        return;
    }
    let now = Instant::now();
    if hud {
        TRIAL_FRAMES.with_borrow_mut(|frames| frames.push(now, path));
    }
    if let Some(trace) = trace {
        // The sequence exposes dropped samples without blocking the render
        // thread or writing a file from inside the compositor.
        let _ = trace.sender.try_send(GameplaySwapSample {
            sequence,
            guest_frame,
            elapsed_us: now.duration_since(trace.start).as_micros(),
        });
    }
}

pub(crate) fn discard_through(guest_frame: u64) {
    if enabled() {
        COUNTER.discard_through(guest_frame);
    }
}

pub(crate) fn has_frame_on_current_output() -> bool {
    let generation = LAST_OUTPUT_WITH_GAMEPLAY.load(Relaxed);
    generation != 0 && generation == crate::ios_display::surface_generation()
}

pub(crate) fn sample() -> Option<u64> {
    enabled().then(|| COUNTER.frames.load(Relaxed))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn automatic_playtest_channel_keeps_distinct_swaps_and_scene_counters() {
        let trace = start_trace(Instant::now()).unwrap();
        draw(-3, 4);
        draw(40, 2);
        chapter(12);
        foreground(false);
        assert_eq!(playtest_activity(), (1, 80, 12, 0));
        record(101, PresentationPath::GpuCopy);
        record(101, PresentationPath::CpuReadback);
        record(102, PresentationPath::Direct);
        let first = trace.try_recv().unwrap();
        let second = trace.try_recv().unwrap();
        assert_eq!((first.sequence, first.guest_frame), (1, 101));
        assert_eq!((second.sequence, second.guest_frame), (2, 102));
        assert!(second.elapsed_us >= first.elapsed_us);
        assert!(trace.try_recv().is_err());
    }

    #[test]
    fn trial_stats_use_distinct_intervals_and_keep_active_stalls() {
        let start = Instant::now();
        let mut frames = FrameWindow::default();
        for tick in 0..=20 {
            frames.push(start + Duration::from_millis(10 * tick), PresentationPath::Direct);
        }
        let stalled = start + Duration::from_millis(400);
        frames.push(stalled, PresentationPath::GpuCopy);
        assert_eq!(frames.stats(stalled), (52.5, 10.0, 200.0));
        assert!(matches!(frames.last_path, PresentationPath::GpuCopy));
        assert_eq!(
            frames.stats(stalled + HUD_WINDOW + Duration::from_millis(1)),
            (0.0, 0.0, 0.0),
        );
    }

    #[test]
    fn old_stall_does_not_dilute_recently_recovered_fps_or_percentiles() {
        let start = Instant::now();
        let mut frames = FrameWindow::default();
        frames.push(start, PresentationPath::Direct);
        for tick in 0..=180 {
            frames.push(start + Duration::from_millis(30_000 + 25 * tick), PresentationPath::Direct);
        }
        // The first half-second of the five-second window is still a stall.
        // The subsequent 4.5 seconds hold new frames at 40 FPS.
        assert_eq!(frames.stats(start + Duration::from_millis(34_500)), (36.2, 25.0, 25.0));
        frames.push(start + Duration::from_millis(34_525), PresentationPath::Direct);
        assert_eq!(frames.stats(start + Duration::from_millis(35_000)).0, 36.2);
    }

    #[test]
    fn redraws_and_out_of_order_frames_count_once() {
        let counter = Counter::default();
        let sequences = [0, 12, 12, 0, 15, 14, 15, 17]
            .map(|frame| counter.record(frame));
        assert_eq!(sequences, [None, Some(1), None, None, Some(2), None, None, Some(3)]);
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
