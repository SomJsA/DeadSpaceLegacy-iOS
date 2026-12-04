/* This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. */

//! Correlate presenting intervals with completed work on the guest thread.
use std::cell::RefCell;
use std::io::{self, Write};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::OnceLock;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

static STAGES: OnceLock<SyncSender<FrameStageSample>> = OnceLock::new();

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
}

impl FrameStageSample {
    pub const HEADER: &str = "previous_frame,frame,unix_us,interval_us,guest_estimate_us,guest_samples,eagl_present_us,readback_us,iosurface_us,gpu_copy_us,eagl_composition_us,sdl_swap_us";

    pub fn write_csv(&self, writer: &mut impl Write) -> io::Result<()> {
        let interval = &self.interval;
        writeln!(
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
        )
    }
}

impl FrameStages {
    fn close_interval(
        &mut self,
        frame: u64,
        now: Instant,
        unix_us: u128,
    ) -> Option<FrameStageSample> {
        let interval = std::mem::take(&mut self.interval);
        let (previous_frame, previous) = self.previous.replace((frame, now))?;
        Some(FrameStageSample {
            previous_frame,
            frame,
            wall: now.saturating_duration_since(previous),
            unix_us,
            interval,
        })
    }
}

pub fn start() -> Option<Receiver<FrameStageSample>> {
    let (sender, receiver) = mpsc::sync_channel(256);
    STAGES.set(sender).ok().map(|()| receiver)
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

pub(crate) fn present(frame: u64, now: Instant) {
    let Some(sender) = STAGES.get() else { return };
    let unix_us = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_micros();
    if let Some(sample) = FRAME.with(|state| state.borrow_mut().close_interval(frame, now, unix_us))
    {
        // The sampler owns all file I/O. A stopped or slow sampler creates a
        // visible gap in frame IDs and does not stall the game thread.
        let _ = sender.try_send(sample);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_work_for_the_interval_ending_at_the_given_frame() {
        let mut stages = FrameStages::default();
        let now = Instant::now();
        stages.interval.readback = Duration::from_millis(80);
        assert!(stages.close_interval(1, now, 100_000).is_none());
        stages.interval.present = Duration::from_millis(30);
        stages.interval.readback = Duration::from_millis(27);
        stages.interval.guest_estimate = Duration::from_millis(20);
        stages.interval.guest_samples = 38;
        let row = stages
            .close_interval(2, now + Duration::from_millis(54), 154_000)
            .unwrap();
        let mut out = Vec::new();
        row.write_csv(&mut out).unwrap();
        assert_eq!(out, b"1,2,154000,54000,20000,38,30000,27000,0,0,0,0\n");
        assert!(stages.interval.readback.is_zero());
    }
}
