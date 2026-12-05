/* This Source Code Form is subject to the Mozilla Public License, v. 2.0. */

use std::time::{Duration, Instant};

#[derive(Default)]
pub(super) struct DrawTiming {
    pub(super) armed: bool,
    first_start: Option<Instant>,
    last_start: Option<Instant>,
    last_end: Option<Instant>,
    calls: u64,
    total: Duration,
    max: Duration,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Summary {
    pub(super) calls: u64,
    pub(super) first_start_us: Option<u128>,
    pub(super) last_start_us: Option<u128>,
    pub(super) last_end_us: Option<u128>,
    pub(super) draw_total_us: u128,
    pub(super) draw_max_us: u128,
    pub(super) between_calls_us: u128,
    pub(super) after_last_us: Option<u128>,
    pub(super) hold_us: u128,
    pub(super) outside_draw_us: u128,
}

impl DrawTiming {
    pub(super) fn record(&mut self, accepted: Instant, start: Instant, end: Instant) {
        if start < self.last_end.unwrap_or(accepted) || end < start {
            return;
        }
        let elapsed = end.duration_since(start);
        self.first_start.get_or_insert(start);
        self.last_start = Some(start);
        self.last_end = Some(end);
        self.calls += 1;
        self.total += elapsed;
        self.max = self.max.max(elapsed);
    }

    pub(super) fn summary(&self, accepted: Instant, handoff: Instant) -> Summary {
        let hold = handoff.saturating_duration_since(accepted);
        let between = self
            .first_start
            .zip(self.last_end)
            .map(|(first, last)| last.duration_since(first).saturating_sub(self.total));
        Summary {
            calls: self.calls,
            first_start_us: self
                .first_start
                .map(|time| time.duration_since(accepted).as_micros()),
            last_start_us: self
                .last_start
                .map(|time| time.duration_since(accepted).as_micros()),
            last_end_us: self
                .last_end
                .map(|time| time.duration_since(accepted).as_micros()),
            draw_total_us: self.total.as_micros(),
            draw_max_us: self.max.as_micros(),
            between_calls_us: between.unwrap_or_default().as_micros(),
            after_last_us: self
                .last_end
                .map(|time| handoff.saturating_duration_since(time).as_micros()),
            hold_us: hold.as_micros(),
            outside_draw_us: hold.saturating_sub(self.total).as_micros(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zero_draws_leave_the_whole_hold_outside_gl_calls() {
        let start = Instant::now();
        let end = start + Duration::from_millis(20);
        assert_eq!(
            DrawTiming::default().summary(start, end),
            Summary {
                hold_us: 20_000,
                outside_draw_us: 20_000,
                ..Default::default()
            }
        );
    }

    #[test]
    fn draws_and_untimed_intervals_cover_the_hold_once() {
        let accepted = Instant::now();
        let at = |ms| accepted + Duration::from_millis(ms);
        let mut timing = DrawTiming::default();
        timing.record(accepted, at(4), at(8));
        timing.record(accepted, at(11), at(16));
        assert_eq!(
            timing.summary(accepted, at(20)),
            Summary {
                calls: 2,
                first_start_us: Some(4_000),
                last_start_us: Some(11_000),
                last_end_us: Some(16_000),
                draw_total_us: 9_000,
                draw_max_us: 5_000,
                between_calls_us: 3_000,
                after_last_us: Some(4_000),
                hold_us: 20_000,
                outside_draw_us: 11_000,
            },
        );
    }

    #[test]
    fn invalid_or_overlapping_intervals_do_not_add_timing() {
        let accepted = Instant::now();
        let at = |ms| accepted + Duration::from_millis(ms);
        let mut timing = DrawTiming::default();
        timing.record(accepted, accepted - Duration::from_millis(1), at(1));
        timing.record(accepted, at(2), at(4));
        timing.record(accepted, at(3), at(6));
        timing.record(accepted, at(7), at(6));
        let summary = timing.summary(accepted, at(8));
        assert_eq!(summary.calls, 1);
        assert_eq!(summary.draw_total_us, 2_000);
        assert_eq!(summary.outside_draw_us, 6_000);
    }
}
