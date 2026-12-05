/* This Source Code Form is subject to the Mozilla Public License, v. 2.0. */

use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct StockDrawTarget {
    pub(crate) context: u32,
    pub(crate) drawable: u32,
    pub(crate) framebuffer: u32,
    pub(crate) color: u32,
    pub(crate) generation: u64,
}

/// Observation state only. It does not manage or require a native surface.
pub(super) struct StockDrawFrame {
    pub(super) target: StockDrawTarget,
    pub(super) previous_present: u64,
    pub(super) started: Instant,
    pub(super) present_entry: Option<Instant>,
    pub(super) draws: u64,
    pub(super) timing: DrawTiming,
}

impl StockDrawFrame {
    pub(super) fn new(target: StockDrawTarget, previous_present: u64, started: Instant) -> Self {
        Self {
            target,
            previous_present,
            started,
            present_entry: None,
            draws: 0,
            timing: DrawTiming::default(),
        }
    }

    pub(super) fn expired(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.started) >= Duration::from_secs(1)
    }

    pub(super) fn tracks_draw(&self, context: u32, framebuffer: Option<u32>) -> bool {
        self.present_entry.is_none()
            && self.target.context == context
            && Some(self.target.framebuffer) == framebuffer
    }

    pub(super) fn matches_present(&self, target: StockDrawTarget, frame: u64) -> bool {
        self.present_entry.is_some()
            && self.target == target
            && self.previous_present.checked_add(1) == Some(frame)
    }
}

#[derive(Default)]
pub(super) struct DrawTiming {
    pub(super) armed_guest_lr: Option<u32>,
    first: Option<DrawSample>,
    last_start: Option<Instant>,
    last_end: Option<Instant>,
    calls: u64,
    total: Duration,
    slowest: Option<DrawSample>,
    before_context: CheckTiming,
    before_bind: CheckTiming,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct DrawCall {
    pub(super) mode: u32,
    pub(super) count: i32,
    pub(super) index_type: Option<u32>,
    // Guest return address as recorded, including the Thumb bit.
    pub(super) guest_lr: u32,
}

impl DrawCall {
    pub(super) fn name(self) -> &'static str {
        if self.index_type.is_some() {
            "DrawElements"
        } else {
            "DrawArrays"
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct DrawSample {
    pub(super) ordinal: u64,
    pub(super) start_offset: Duration,
    pub(super) elapsed: Duration,
    pub(super) cpu_elapsed: Option<Duration>,
    pub(super) call: DrawCall,
}

pub(super) enum ContextCheck {
    BeforeContext,
    BeforeBind,
}

#[derive(Default)]
struct CheckTiming {
    calls: u64,
    rejected: u64,
    total: Duration,
    max: Duration,
}

impl CheckTiming {
    fn summary(&self) -> CheckSummary {
        CheckSummary {
            calls: self.calls,
            rejected: self.rejected,
            total_us: self.total.as_micros(),
            max_us: self.max.as_micros(),
        }
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct CheckSummary {
    pub(super) calls: u64,
    pub(super) rejected: u64,
    pub(super) total_us: u128,
    pub(super) max_us: u128,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Summary {
    pub(super) calls: u64,
    pub(super) first_start_us: Option<u128>,
    pub(super) last_start_us: Option<u128>,
    pub(super) last_end_us: Option<u128>,
    pub(super) draw_total_us: u128,
    pub(super) draw_max_us: u128,
    pub(super) first: Option<DrawSample>,
    pub(super) slowest: Option<DrawSample>,
    pub(super) between_calls_us: u128,
    pub(super) after_last_us: Option<u128>,
    pub(super) hold_us: u128,
    pub(super) outside_draw_us: u128,
    pub(super) before_context: CheckSummary,
    pub(super) before_bind: CheckSummary,
}

impl DrawTiming {
    pub(super) fn record(
        &mut self,
        accepted: Instant,
        start: Instant,
        end: Instant,
        call: DrawCall,
        cpu_elapsed: Option<Duration>,
    ) {
        if start < self.last_end.unwrap_or(accepted) || end < start {
            return;
        }
        let elapsed = end.duration_since(start);
        self.last_start = Some(start);
        self.last_end = Some(end);
        self.calls += 1;
        self.total += elapsed;
        let sample = DrawSample {
            ordinal: self.calls,
            start_offset: start.duration_since(accepted),
            elapsed,
            cpu_elapsed,
            call,
        };
        self.first.get_or_insert(sample);
        if self.slowest.is_none_or(|draw| elapsed > draw.elapsed) {
            self.slowest = Some(sample);
        }
    }

    pub(super) fn record_context_check(
        &mut self,
        check: ContextCheck,
        elapsed: Duration,
        accepted: bool,
    ) {
        let timing = match check {
            ContextCheck::BeforeContext => &mut self.before_context,
            ContextCheck::BeforeBind => &mut self.before_bind,
        };
        timing.calls += 1;
        timing.rejected += u64::from(!accepted);
        timing.total += elapsed;
        timing.max = timing.max.max(elapsed);
    }

    pub(super) fn summary(&self, accepted: Instant, handoff: Instant) -> Summary {
        let hold = handoff.saturating_duration_since(accepted);
        let between = self.first.zip(self.last_end).map(|(first, last)| {
            last.duration_since(accepted)
                .saturating_sub(first.start_offset)
                .saturating_sub(self.total)
        });
        Summary {
            calls: self.calls,
            first_start_us: self.first.map(|draw| draw.start_offset.as_micros()),
            last_start_us: self
                .last_start
                .map(|time| time.duration_since(accepted).as_micros()),
            last_end_us: self
                .last_end
                .map(|time| time.duration_since(accepted).as_micros()),
            draw_total_us: self.total.as_micros(),
            draw_max_us: self.slowest.map_or(0, |draw| draw.elapsed.as_micros()),
            first: self.first,
            slowest: self.slowest,
            between_calls_us: between.unwrap_or_default().as_micros(),
            after_last_us: self
                .last_end
                .map(|time| handoff.saturating_duration_since(time).as_micros()),
            hold_us: hold.as_micros(),
            outside_draw_us: hold.saturating_sub(self.total).as_micros(),
            before_context: self.before_context.summary(),
            before_bind: self.before_bind.summary(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ARRAYS: DrawCall = DrawCall {
        mode: 0x5,
        count: 4,
        index_type: None,
        guest_lr: 0x1005,
    };
    const ELEMENTS: DrawCall = DrawCall {
        mode: 0x4,
        count: 405,
        index_type: Some(0x1403),
        guest_lr: 0x2004,
    };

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
        timing.record(accepted, at(4), at(8), ARRAYS, Some(Duration::ZERO));
        timing.record(accepted, at(11), at(16), ELEMENTS, Some(Duration::from_micros(720)));
        assert_eq!(
            timing.summary(accepted, at(20)),
            Summary {
                calls: 2,
                first_start_us: Some(4_000),
                last_start_us: Some(11_000),
                last_end_us: Some(16_000),
                draw_total_us: 9_000,
                draw_max_us: 5_000,
                first: Some(DrawSample {
                    ordinal: 1,
                    start_offset: Duration::from_millis(4),
                    elapsed: Duration::from_millis(4),
                    cpu_elapsed: Some(Duration::ZERO),
                    call: ARRAYS,
                }),
                slowest: Some(DrawSample {
                    ordinal: 2,
                    start_offset: Duration::from_millis(11),
                    elapsed: Duration::from_millis(5),
                    cpu_elapsed: Some(Duration::from_micros(720)),
                    call: ELEMENTS,
                }),
                between_calls_us: 3_000,
                after_last_us: Some(4_000),
                hold_us: 20_000,
                outside_draw_us: 11_000,
                ..Default::default()
            },
        );
    }

    #[test]
    fn peak_keeps_its_identity_when_later_draws_are_shorter_or_tied() {
        let accepted = Instant::now();
        let at = |ms| accepted + Duration::from_millis(ms);
        let mut timing = DrawTiming::default();
        timing.record(accepted, at(1), at(2), ELEMENTS, None);
        timing.record(accepted, at(3), at(210), ARRAYS, None);
        timing.record(accepted, at(211), at(418), ELEMENTS, None);
        timing.record(accepted, at(419), at(424), ELEMENTS, None);

        let summary = timing.summary(accepted, at(425));
        let slowest = summary.slowest.unwrap();
        assert_eq!(slowest.ordinal, 2);
        assert_eq!(slowest.start_offset, Duration::from_millis(3));
        assert_eq!(summary.draw_max_us, 207_000);
        let first = summary.first.unwrap();
        assert_eq!(first.ordinal, 1);
        assert_eq!(first.call, ELEMENTS);
        assert_eq!(first.elapsed, Duration::from_millis(1));
        assert_eq!(first.cpu_elapsed, None);
        assert_eq!(slowest.call, ARRAYS);
        assert_eq!(slowest.call.name(), "DrawArrays");
        assert_eq!(ELEMENTS.name(), "DrawElements");
    }

    #[test]
    fn context_and_bind_checks_are_independent_and_remain_outside_draws() {
        let accepted = Instant::now();
        let mut timing = DrawTiming::default();
        timing.record_context_check(ContextCheck::BeforeContext, Duration::from_nanos(500), true);
        timing.record_context_check(
            ContextCheck::BeforeContext,
            Duration::from_nanos(900),
            false,
        );
        timing.record_context_check(ContextCheck::BeforeBind, Duration::from_micros(3), true);
        timing.record_context_check(ContextCheck::BeforeBind, Duration::from_micros(7), true);
        let log = timing.summary(accepted, accepted + Duration::from_micros(80));
        assert_eq!(
            log.before_context,
            CheckSummary {
                calls: 2,
                rejected: 1,
                total_us: 1,
                max_us: 0
            }
        );
        assert_eq!(
            log.before_bind,
            CheckSummary {
                calls: 2,
                rejected: 0,
                total_us: 10,
                max_us: 7
            }
        );
        assert_eq!((log.draw_total_us, log.outside_draw_us), (0, 80));
    }

    #[test]
    fn invalid_or_overlapping_intervals_do_not_add_timing() {
        let accepted = Instant::now();
        let at = |ms| accepted + Duration::from_millis(ms);
        let mut timing = DrawTiming::default();
        timing.record(accepted, accepted - Duration::from_millis(1), at(1), ARRAYS, None);
        timing.record(accepted, at(2), at(4), ELEMENTS, None);
        timing.record(accepted, at(3), at(6), ARRAYS, None);
        timing.record(accepted, at(7), at(6), ARRAYS, None);
        let summary = timing.summary(accepted, at(8));
        assert_eq!(summary.calls, 1);
        assert_eq!(summary.draw_total_us, 2_000);
        assert_eq!(summary.outside_draw_us, 6_000);
        let slowest = summary.slowest.unwrap();
        assert_eq!(slowest.ordinal, 1);
        assert_eq!(slowest.call, ELEMENTS);
    }

    #[test]
    fn stock_draw_report_requires_matching_drawable_binding_and_next_present() {
        let started = Instant::now();
        let target = StockDrawTarget {
            context: 1,
            drawable: 2,
            framebuffer: 3,
            color: 4,
            generation: 5,
        };
        let mut frame = StockDrawFrame::new(target, 6346, started);
        assert!(frame.tracks_draw(1, Some(3)));
        assert!(!frame.tracks_draw(6, Some(3)));
        assert!(!frame.tracks_draw(1, Some(6)));
        assert!(!frame.matches_present(target, 6347));
        frame.present_entry = Some(started + Duration::from_millis(45));
        assert!(!frame.tracks_draw(1, Some(3)));
        assert!(frame.matches_present(target, 6347));
        for changed in [
            StockDrawTarget {
                context: 6,
                ..target
            },
            StockDrawTarget {
                drawable: 6,
                ..target
            },
            StockDrawTarget {
                framebuffer: 6,
                ..target
            },
            StockDrawTarget { color: 6, ..target },
            StockDrawTarget {
                generation: 6,
                ..target
            },
        ] {
            assert!(!frame.matches_present(changed, 6347));
        }
        assert!(!frame.matches_present(target, 6348));
        assert!(!frame.expired(started + Duration::from_millis(999)));
        assert!(frame.expired(started + Duration::from_secs(1)));
    }
}
