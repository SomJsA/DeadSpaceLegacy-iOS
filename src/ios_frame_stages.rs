/* This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. */

//! Correlate presenting intervals with completed work on the guest thread.
//!
//! The optional wait columns measure time off the preceding EAGL presenter's
//! virtual thread, from its coroutine suspend to its resume. They include
//! scheduler work and other threads running during that interval. Host stages
//! are inclusive, so their totals can overlap these wait durations.
//!
//! When another virtual thread presents before a wait resumes, attribute only
//! the time up to that boundary and mark the wait open. Retire the remainder
//! instead of charging it to the new presenter. A sleep request is the
//! remaining time until its deadline at wait entry. The two observed sleep
//! buckets split that elapsed time at the deadline. A condition wait includes
//! reacquiring the mutex if that happens before resume.
use std::cell::RefCell;
use std::io::{self, Write};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::OnceLock;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

static STAGES: OnceLock<StageSink> = OnceLock::new();

struct StageSink {
    sender: SyncSender<FrameStageSample>,
    trace_waits: bool,
}

#[derive(Default)]
struct Interval {
    guest_estimate: Duration,
    guest_samples: u64,
    present: Duration,
    readback: Duration,
    iosurface: Duration,
    gpu_copy: Duration,
    composition: Duration,
    swap: Duration,
}

#[derive(Default)]
struct FrameStages {
    previous: Option<(u64, Instant)>,
    interval: Interval,
    waits: WaitTrace,
}

thread_local! {
    static FRAME: RefCell<FrameStages> = RefCell::new(FrameStages::default());
}

pub struct FrameStageSample {
    previous_frame: u64,
    frame: u64,
    wall: Duration,
    unix_us: u128,
    interval: Interval,
    waits: Option<WaitSample>,
}

impl FrameStageSample {
    pub const HEADER: &str = "previous_frame,frame,unix_us,interval_us,guest_estimate_us,guest_samples,eagl_present_us,readback_us,iosurface_us,gpu_copy_us,eagl_composition_us,sdl_swap_us";
    pub const WAIT_HEADER: &str = "previous_render_thread,presenting_thread,waits_started,waits_completed,wait_open_at_present,runnable_yield_us,sleep_requested_us,sleep_before_deadline_us,sleep_overshoot_us,mutex_wait_us,semaphore_wait_us,condition_wait_us,join_wait_us,other_wait_us";

    pub fn write_csv(&self, writer: &mut impl Write) -> io::Result<()> {
        let interval = &self.interval;
        write!(
            writer,
            "{},{},{},{},{},{},{},{},{},{},{},{}",
            self.previous_frame,
            self.frame,
            self.unix_us,
            self.wall.as_micros(),
            interval.guest_estimate.as_micros(),
            interval.guest_samples,
            interval.present.as_micros(),
            interval.readback.as_micros(),
            interval.iosurface.as_micros(),
            interval.gpu_copy.as_micros(),
            interval.composition.as_micros(),
            interval.swap.as_micros()
        )?;
        if let Some(wait) = &self.waits {
            let elapsed = &wait.elapsed;
            write!(
                writer,
                ",{},{},{},{},{},{},{},{},{},{},{},{},{},{}",
                wait.previous_thread,
                wait.presenting_thread,
                elapsed.started,
                elapsed.completed,
                u8::from(wait.open_at_present),
                elapsed.runnable.as_micros(),
                elapsed.sleep_requested.as_micros(),
                elapsed.sleep_before_deadline.as_micros(),
                elapsed.sleep_overshoot.as_micros(),
                elapsed.mutex.as_micros(),
                elapsed.semaphore.as_micros(),
                elapsed.condition.as_micros(),
                elapsed.join.as_micros(),
                elapsed.other.as_micros(),
            )?;
        }
        writeln!(writer)
    }
}

pub(crate) enum WaitKind {
    Runnable,
    Sleep(Instant),
    Mutex,
    Semaphore,
    Condition,
    Join,
    Other,
}

struct PendingWait {
    kind: WaitKind,
    started: Instant,
}

#[derive(Default)]
struct WaitTimes {
    started: u64,
    completed: u64,
    runnable: Duration,
    sleep_requested: Duration,
    sleep_before_deadline: Duration,
    sleep_overshoot: Duration,
    mutex: Duration,
    semaphore: Duration,
    condition: Duration,
    join: Duration,
    other: Duration,
}

impl WaitTimes {
    fn record_elapsed(&mut self, pending: PendingWait, now: Instant) {
        let observed = now.saturating_duration_since(pending.started);
        match pending.kind {
            WaitKind::Runnable => self.runnable += observed,
            WaitKind::Sleep(deadline) => {
                let before_deadline = now.min(deadline).saturating_duration_since(pending.started);
                self.sleep_before_deadline += before_deadline;
                self.sleep_overshoot += observed.saturating_sub(before_deadline);
            }
            WaitKind::Mutex => self.mutex += observed,
            WaitKind::Semaphore => self.semaphore += observed,
            WaitKind::Condition => self.condition += observed,
            WaitKind::Join => self.join += observed,
            WaitKind::Other => self.other += observed,
        }
    }
}

struct WaitSample {
    previous_thread: usize,
    presenting_thread: usize,
    open_at_present: bool,
    elapsed: WaitTimes,
}

#[derive(Default)]
struct WaitTrace {
    presenter: Option<usize>,
    pending: Option<PendingWait>,
    elapsed: WaitTimes,
}

impl WaitTrace {
    fn begin(
        &mut self,
        thread: usize,
        kind: impl FnOnce() -> WaitKind,
        now: impl FnOnce() -> Instant,
    ) -> bool {
        if self.presenter != Some(thread) || self.pending.is_some() {
            return false;
        }
        let started = now();
        let kind = kind();
        if let WaitKind::Sleep(deadline) = kind {
            self.elapsed.sleep_requested += deadline.saturating_duration_since(started);
        }
        self.elapsed.started += 1;
        self.pending = Some(PendingWait { kind, started });
        true
    }

    fn finish(&mut self, thread: usize, resumed_at: impl FnOnce() -> Option<Instant>) {
        if self.presenter == Some(thread) {
            if let Some(pending) = self.pending.take() {
                if let Some(now) = resumed_at() {
                    self.elapsed.completed += 1;
                    self.elapsed.record_elapsed(pending, now);
                }
            }
        }
    }

    fn present(&mut self, thread: usize, now: Instant) -> Option<WaitSample> {
        let previous_thread = self.presenter.replace(thread)?;
        let mut elapsed = std::mem::take(&mut self.elapsed);
        let pending = self.pending.take();
        let open_at_present = pending.is_some();
        if let Some(pending) = pending {
            // A different virtual thread can present while the last presenter
            // is suspended. End its observation at this frame boundary.
            // Further time and its eventual resume belong to no wait here.
            elapsed.record_elapsed(pending, now);
        }
        Some(WaitSample {
            previous_thread,
            presenting_thread: thread,
            open_at_present,
            elapsed,
        })
    }
}

impl FrameStages {
    fn close_interval(
        &mut self,
        frame: u64,
        now: Instant,
        unix_us: u128,
        presenting_thread: Option<usize>,
    ) -> Option<FrameStageSample> {
        let interval = std::mem::take(&mut self.interval);
        let waits = presenting_thread.and_then(|thread| self.waits.present(thread, now));
        let (previous_frame, previous) = self.previous.replace((frame, now))?;
        Some(FrameStageSample {
            previous_frame,
            frame,
            wall: now.saturating_duration_since(previous),
            unix_us,
            interval,
            waits,
        })
    }
}

pub fn start(trace_waits: bool) -> Option<Receiver<FrameStageSample>> {
    let (sender, receiver) = mpsc::sync_channel(256);
    STAGES
        .set(StageSink {
            sender,
            trace_waits,
        })
        .ok()
        .map(|()| receiver)
}

pub(crate) fn begin_wait(thread: usize, kind: impl FnOnce() -> WaitKind) -> bool {
    if !STAGES.get().is_some_and(|sink| sink.trace_waits) {
        return false;
    }
    FRAME.with(|state| state.borrow_mut().waits.begin(thread, kind, Instant::now))
}

pub(crate) fn finish_wait(thread: usize, resumed: bool) {
    FRAME.with(|state| {
        state
            .borrow_mut()
            .waits
            .finish(thread, || resumed.then(Instant::now))
    });
}

pub(crate) fn guest(elapsed: Duration, weight: u32) {
    if STAGES.get().is_some() {
        FRAME.with(|frame| {
            let mut frame = frame.borrow_mut();
            frame.interval.guest_estimate += elapsed * weight;
            frame.interval.guest_samples += 1;
        });
    }
}

pub(crate) fn host(symbol: &str, elapsed: Duration) {
    if STAGES.get().is_none() {
        return;
    }
    let select: fn(&mut Interval) -> &mut Duration = match symbol {
        "<EAGL-present>" => |interval: &mut Interval| &mut interval.present,
        "<EAGL-readback>" => |interval| &mut interval.readback,
        "<EAGL-IOSurface-copy>" => |interval| &mut interval.iosurface,
        "<EAGL-gpu-copy>" => |interval| &mut interval.gpu_copy,
        "<EAGL-composition>" => |interval| &mut interval.composition,
        "<SDL-swap>" => |interval| &mut interval.swap,
        _ => return,
    };
    FRAME.with(|frame| *select(&mut frame.borrow_mut().interval) += elapsed);
}

pub(crate) fn present(frame: u64, now: Instant, presenting_thread: usize) {
    let Some(sink) = STAGES.get() else { return };
    let unix_us = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_micros();
    if let Some(sample) = FRAME.with(|state| {
        state.borrow_mut().close_interval(
            frame,
            now,
            unix_us,
            sink.trace_waits.then_some(presenting_thread),
        )
    }) {
        // The sampler owns all file I/O. A stopped or slow sampler creates a
        // visible gap in frame IDs and does not stall the game thread.
        let _ = sink.sender.try_send(sample);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_enabled_sink_delivers_tagged_waits_through_the_existing_bounded_queue() {
        assert!(!begin_wait(3, || panic!()));
        let receiver = start(true).unwrap();
        let now = Instant::now();
        present(40, now, 3);
        assert!(!begin_wait(9, || panic!()));
        assert!(begin_wait(3, || WaitKind::Semaphore));
        finish_wait(3, true);
        guest(Duration::from_millis(2), 2);
        host("<EAGL-readback>", Duration::from_millis(1));
        present(41, now + Duration::from_millis(20), 3);
        let sample = receiver.try_recv().unwrap();
        assert_eq!((sample.previous_frame, sample.frame), (40, 41));
        assert_eq!(sample.interval.guest_estimate, Duration::from_millis(4));
        assert_eq!(sample.interval.readback, Duration::from_millis(1));
        let wait = sample.waits.unwrap();
        assert_eq!((wait.elapsed.started, wait.elapsed.completed), (1, 1));
        assert_eq!((wait.previous_thread, wait.presenting_thread), (3, 3));
        for frame in 42..=400 {
            present(frame, now + Duration::from_millis(frame), 3);
        }
        assert_eq!(receiver.try_iter().count(), 256);
    }

    #[test]
    fn writes_work_for_the_interval_ending_at_the_given_frame() {
        let mut stages = FrameStages::default();
        let now = Instant::now();
        stages.interval.readback = Duration::from_millis(80);
        assert!(stages.close_interval(1, now, 100_000, None).is_none());
        stages.interval.present = Duration::from_millis(30);
        stages.interval.readback = Duration::from_millis(27);
        stages.interval.guest_estimate = Duration::from_millis(20);
        stages.interval.guest_samples = 38;
        let row = stages
            .close_interval(2, now + Duration::from_millis(54), 154_000, None)
            .unwrap();
        let mut out = Vec::new();
        row.write_csv(&mut out).unwrap();
        assert_eq!(out, b"1,2,154000,54000,20000,38,30000,27000,0,0,0,0\n");
        assert!(stages.interval.readback.is_zero());
    }

    #[test]
    fn wait_columns_split_sleep_at_its_deadline_and_exclude_unrelated_threads() {
        let mut stages = FrameStages::default();
        let now = Instant::now();
        let at = |ms| now + Duration::from_millis(ms);
        assert!(!stages.waits.begin(3, || panic!(), || panic!()));
        assert!(stages.close_interval(20, now, 100_000, Some(3)).is_none());
        assert!(!stages.waits.begin(9, || panic!(), || panic!()));
        assert!(stages.waits.begin(3, || WaitKind::Sleep(at(48)), || at(8)));
        assert!(!stages.waits.begin(3, || panic!(), || panic!()));
        stages.waits.finish(9, || panic!());
        stages.waits.finish(3, || Some(at(53)));
        assert!(stages.waits.begin(3, || WaitKind::Runnable, || at(54)));
        stages.waits.finish(3, || Some(at(61)));
        assert!(stages.waits.begin(3, || WaitKind::Semaphore, || at(63)));
        stages.waits.finish(3, || Some(at(73)));
        let sample = stages.close_interval(21, at(80), 180_000, Some(3)).unwrap();
        let mut out = Vec::new();
        sample.write_csv(&mut out).unwrap();
        assert_eq!(
            out,
            b"20,21,180000,80000,0,0,0,0,0,0,0,0,3,3,3,3,0,7000,40000,40000,5000,0,10000,0,0,0\n"
        );
        assert_eq!(
            out.split(|byte| *byte == b',').count(),
            FrameStageSample::HEADER.split(',').count()
                + FrameStageSample::WAIT_HEADER.split(',').count()
        );
    }

    #[test]
    fn a_new_presenter_clips_an_active_wait_and_retires_the_later_resume() {
        let mut waits = WaitTrace::default();
        let now = Instant::now();
        let at = |ms| now + Duration::from_millis(ms);
        assert!(waits.present(4, now).is_none());
        assert!(waits.begin(4, || WaitKind::Sleep(at(70)), || at(20)));
        let handoff = waits.present(7, at(50)).unwrap();
        assert_eq!((handoff.previous_thread, handoff.presenting_thread), (4, 7));
        assert!(handoff.open_at_present);
        assert_eq!((handoff.elapsed.started, handoff.elapsed.completed), (1, 0));
        assert_eq!(handoff.elapsed.sleep_requested, Duration::from_millis(50));
        assert_eq!(
            handoff.elapsed.sleep_before_deadline,
            Duration::from_millis(30)
        );
        assert!(handoff.elapsed.sleep_overshoot.is_zero());

        assert!(waits.begin(7, || WaitKind::Condition, || at(60)));
        waits.finish(4, || panic!());
        waits.finish(7, || Some(at(85)));
        let resumed = waits.present(4, at(100)).unwrap();
        assert_eq!((resumed.previous_thread, resumed.presenting_thread), (7, 4));
        assert!(!resumed.open_at_present);
        assert_eq!(resumed.elapsed.condition, Duration::from_millis(25));
        assert!(resumed.elapsed.sleep_before_deadline.is_zero());
        assert!(resumed.elapsed.sleep_overshoot.is_zero());
    }

    #[test]
    fn an_unwinding_wait_does_not_report_a_completed_span() {
        let mut waits = WaitTrace::default();
        let now = Instant::now();
        assert!(waits.present(2, now).is_none());
        for kind in [WaitKind::Mutex, WaitKind::Join, WaitKind::Other] {
            assert!(waits.begin(2, || kind, || now));
            waits.finish(2, || None);
        }
        let sample = waits.present(2, now + Duration::from_millis(80)).unwrap();
        assert_eq!((sample.elapsed.started, sample.elapsed.completed), (3, 0));
        assert!(sample.elapsed.mutex.is_zero());
        assert!(sample.elapsed.join.is_zero());
        assert!(sample.elapsed.other.is_zero());
        assert!(!sample.open_at_present);
    }
}
