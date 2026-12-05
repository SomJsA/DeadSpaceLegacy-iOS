/* This Source Code Form is subject to the Mozilla Public License, v. 2.0. */

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::OnceLock;

#[derive(Default)]
struct Counter {
    // Process-wide guest IDs increase across drawable changes. Discarding an
    // old generation advances this watermark without counting its payloads.
    latest: AtomicU64,
    frames: AtomicU64,
}

impl Counter {
    fn record(&self, guest_frame: u64) {
        if guest_frame != 0 && guest_frame > self.latest.fetch_max(guest_frame, Relaxed) {
            self.frames.fetch_add(1, Relaxed);
        }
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
    *ENABLED.get_or_init(|| std::env::var("TOUCHHLE_IOS_GAMEPLAY_SWAP_COUNT").as_deref() == Ok("1"))
}

pub(crate) fn record(guest_frame: u64) {
    COUNTER.record(guest_frame);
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
