/* This Source Code Form is subject to the Mozilla Public License, v. 2.0. */

use std::time::{Duration, Instant};

const INTERVAL: Duration = Duration::from_secs(2);

#[derive(Clone, Copy)]
pub(crate) enum Event {
    Queued,
    Synchronous,
    Promoted(Duration),
    FirstDraw { id: u64, age: Duration },
    Busy,
    Dropped { reason: DropReason, age: Duration },
}

#[derive(Clone, Copy)]
pub(crate) enum DropReason {
    Timeout,
    Rebound,
    Other,
}

#[derive(Clone, Copy, Default)]
pub(crate) struct Counts {
    pub(crate) queued: u64,
    pub(crate) synchronous: u64,
    pub(crate) promoted: u64,
    pub(crate) first_draws: u64,
    pub(crate) busy: u64,
    pub(crate) dropped: u64,
    pub(crate) timeouts: u64,
    pub(crate) rebounds: u64,
}

impl Counts {
    fn record(&mut self, event: Event) {
        match event {
            Event::Queued => self.queued += 1,
            Event::Synchronous => self.synchronous += 1,
            Event::Promoted(_) => self.promoted += 1,
            Event::FirstDraw { .. } => self.first_draws += 1,
            Event::Busy => self.busy += 1,
            Event::Dropped { reason, .. } => {
                self.dropped += 1;
                match reason {
                    DropReason::Timeout => self.timeouts += 1,
                    DropReason::Rebound => self.rebounds += 1,
                    DropReason::Other => {}
                }
            }
        }
    }
}

/// Constant-space age statistics. Zero samples are distinguished by the
/// event count in the same report.
#[derive(Default)]
pub(crate) struct AgeStats {
    total_micros: u128,
    samples: u64,
    pub(crate) max_micros: u128,
}

impl AgeStats {
    fn record(&mut self, age: Duration) {
        let micros = age.as_micros();
        self.total_micros += micros;
        self.samples += 1;
        self.max_micros = self.max_micros.max(micros);
    }

    pub(crate) fn mean_micros(&self) -> u128 {
        self.total_micros
            .checked_div(u128::from(self.samples))
            .unwrap_or(0)
    }
}

#[derive(Default)]
pub(crate) struct Window {
    pub(crate) counts: Counts,
    pub(crate) promote_age: AgeStats,
    pub(crate) draw_age: AgeStats,
    pub(crate) drop_age: AgeStats,
    pub(crate) first_draw_id: Option<u64>,
    pub(crate) last_draw_id: Option<u64>,
}

impl Window {
    fn record(&mut self, event: Event) {
        self.counts.record(event);
        match event {
            Event::Promoted(age) => self.promote_age.record(age),
            Event::FirstDraw { id, age } => {
                self.draw_age.record(age);
                self.first_draw_id.get_or_insert(id);
                self.last_draw_id = Some(id);
            }
            Event::Dropped { age, .. } => self.drop_age.record(age),
            _ => {}
        }
    }
}

pub(crate) struct Report {
    pub(crate) elapsed: Duration,
    pub(crate) window: Window,
    pub(crate) totals: Counts,
}

/// Reports are driven by frame activity. Idle intervals create neither timers
/// nor synthetic frames.
#[derive(Default)]
pub(crate) struct Aggregate {
    start: Option<Instant>,
    window: Window,
    totals: Counts,
}

impl Aggregate {
    pub(crate) fn record(&mut self, now: Instant, event: Event) -> Option<Report> {
        let elapsed = now.saturating_duration_since(*self.start.get_or_insert(now));
        self.window.record(event);
        self.totals.record(event);
        if elapsed < INTERVAL {
            return None;
        }
        self.start = Some(now);
        Some(Report {
            elapsed,
            window: std::mem::take(&mut self.window),
            totals: self.totals,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_source_frames_separately_from_busy_attempts() {
        let mut aggregate = Aggregate::default();
        let start = Instant::now();
        assert!(aggregate.record(start, Event::Queued).is_none());
        aggregate.record(start, Event::Busy);
        aggregate.record(start, Event::Promoted(Duration::from_micros(110)));
        aggregate.record(
            start,
            Event::FirstDraw {
                id: 7,
                age: Duration::from_micros(330),
            },
        );
        aggregate.record(start, Event::Synchronous);
        aggregate.record(start, Event::Promoted(Duration::ZERO));
        let report = aggregate
            .record(
                start + INTERVAL,
                Event::FirstDraw {
                    id: 12,
                    age: Duration::from_micros(410),
                },
            )
            .unwrap();
        assert_eq!(report.elapsed, INTERVAL);
        assert_eq!(report.window.counts.queued, 1);
        assert_eq!(report.window.counts.synchronous, 1);
        assert_eq!(report.window.counts.promoted, 2);
        assert_eq!(report.window.counts.first_draws, 2);
        assert_eq!(report.window.counts.busy, 1);
        assert_eq!(report.window.counts.dropped, 0);
        assert_eq!(report.window.first_draw_id, Some(7));
        assert_eq!(report.window.last_draw_id, Some(12));
        assert_eq!(report.window.promote_age.mean_micros(), 55);
        assert_eq!(report.window.draw_age.mean_micros(), 370);
        assert_eq!(report.window.draw_age.max_micros, 410);
    }

    #[test]
    fn rolls_windows_and_accumulates_timeout_and_rebound_totals() {
        let mut aggregate = Aggregate::default();
        let start = Instant::now();
        aggregate.record(start, Event::Queued);
        let timeout = aggregate
            .record(
                start + INTERVAL,
                Event::Dropped {
                    reason: DropReason::Timeout,
                    age: Duration::from_millis(123),
                },
            )
            .unwrap();
        assert_eq!(timeout.window.drop_age.max_micros, 123_000);
        assert_eq!(timeout.window.counts.timeouts, 1);
        assert_eq!(timeout.window.first_draw_id, None);
        assert_eq!(timeout.window.draw_age.mean_micros(), 0);
        aggregate.record(start + INTERVAL, Event::Queued);
        aggregate.record(
            start + INTERVAL,
            Event::Dropped {
                reason: DropReason::Other,
                age: Duration::ZERO,
            },
        );
        let rebound = aggregate
            .record(
                start + INTERVAL * 2,
                Event::Dropped {
                    reason: DropReason::Rebound,
                    age: Duration::from_millis(2),
                },
            )
            .unwrap();
        assert_eq!(rebound.window.counts.timeouts, 0);
        assert_eq!(rebound.window.counts.rebounds, 1);
        assert_eq!(rebound.window.counts.dropped, 2);
        assert_eq!(rebound.totals.queued, 2);
        assert_eq!(rebound.totals.timeouts, 1);
        assert_eq!(rebound.totals.rebounds, 1);
        assert_eq!(rebound.totals.dropped, 3);
    }
}
