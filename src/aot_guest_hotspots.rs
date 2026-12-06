/* This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. */
//! Time a sparse subset of native dispatches from the presenting guest thread.
use std::io::{self, Write};
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

pub(crate) const GUEST_THREAD: usize = 3;
const MEAN_DISPATCH_INTERVAL: u32 = 16_384;
const BATCH_CAPACITY: usize = 2_048;
const QUEUE_CAPACITY: usize = 4;

struct Sink {
    start: Instant,
    sender: SyncSender<Batch>,
}

static SINK: OnceLock<Sink> = OnceLock::new();

pub fn start_trace(start: Instant) -> Option<Receiver<Batch>> {
    let (sender, receiver) = mpsc::sync_channel(QUEUE_CAPACITY);
    SINK.set(Sink { start, sender }).ok().map(|()| receiver)
}

pub fn write_header(out: &mut impl Write) -> io::Result<()> {
    out.write_all(b"DSHS\x01\0\0\0")?;
    out.write_all(&(GUEST_THREAD as u32).to_le_bytes())?;
    out.write_all(&MEAN_DISPATCH_INTERVAL.to_le_bytes())
}

pub struct Batch {
    elapsed_us: u64,
    last_present: u64,
    dropped: u32,
    samples: Vec<Sample>,
}

impl Batch {
    pub fn write(&self, out: &mut impl Write) -> io::Result<()> {
        out.write_all(&self.elapsed_us.to_le_bytes())?;
        out.write_all(&self.last_present.to_le_bytes())?;
        out.write_all(&(self.samples.len() as u32).to_le_bytes())?;
        out.write_all(&self.dropped.to_le_bytes())?;
        for sample in &self.samples {
            out.write_all(&sample.frame.to_le_bytes())?;
            out.write_all(&sample.entry_key.to_le_bytes())?;
            out.write_all(&sample.return_key.to_le_bytes())?;
            out.write_all(&sample.ticks.to_le_bytes())?;
            out.write_all(&sample.wall_ns.to_le_bytes())?;
        }
        Ok(())
    }
}

struct Sample {
    frame: u64,
    entry_key: u32,
    return_key: u32,
    ticks: u32,
    wall_ns: u32,
}

pub(crate) struct Hotspots {
    sink: &'static Sink,
    last_flush: Instant,
    last_present: u64,
    dispatches_until_sample: u32,
    random: u32,
    samples: Vec<Sample>,
    dropped: u32,
}

impl Hotspots {
    pub(crate) fn new() -> Option<Self> {
        let sink = SINK.get()?;
        let mut random = 0x964f_b15d;
        Some(Self {
            sink,
            last_flush: sink.start,
            last_present: 0,
            dispatches_until_sample: next_interval(&mut random),
            random,
            samples: Vec::with_capacity(BATCH_CAPACITY),
            dropped: 0,
        })
    }

    #[inline]
    pub(crate) fn should_sample(&mut self) -> bool {
        self.dispatches_until_sample -= 1;
        if self.dispatches_until_sample != 0 {
            return false;
        }
        self.dispatches_until_sample = next_interval(&mut self.random);
        true
    }

    pub(crate) fn record(&mut self, entry_key: u32, return_key: u32, ticks: u64, wall: Duration) {
        if self.samples.len() == BATCH_CAPACITY {
            self.dropped = self.dropped.saturating_add(1);
            return;
        }
        self.samples.push(Sample {
            frame: self.last_present + 1,
            entry_key,
            return_key,
            ticks: ticks.try_into().unwrap_or(u32::MAX),
            wall_ns: wall.as_nanos().try_into().unwrap_or(u32::MAX),
        });
    }

    pub(crate) fn present(&mut self, frame: u64, now: Instant) -> bool {
        self.last_present = frame;
        now.duration_since(self.last_flush) < Duration::from_secs(1) || self.flush(now)
    }

    /// Returns false when the asynchronous writer has stopped. Rendering and
    /// strict dispatch never wait for disk or for the diagnostic channel.
    pub(crate) fn flush(&mut self, now: Instant) -> bool {
        self.last_flush = now;
        if self.samples.is_empty() && self.dropped == 0 {
            return true;
        }
        let batch = Batch {
            elapsed_us: now.duration_since(self.sink.start).as_micros() as u64,
            last_present: self.last_present,
            dropped: std::mem::take(&mut self.dropped),
            samples: std::mem::replace(&mut self.samples, Vec::with_capacity(BATCH_CAPACITY)),
        };
        match self.sink.sender.try_send(batch) {
            Ok(()) => true,
            Err(TrySendError::Full(mut batch)) => {
                self.dropped = batch.dropped.saturating_add(batch.samples.len() as u32);
                batch.samples.clear();
                self.samples = batch.samples;
                true
            }
            Err(TrySendError::Disconnected(_)) => false,
        }
    }
}

#[cold]
fn next_interval(random: &mut u32) -> u32 {
    *random ^= *random << 13;
    *random ^= *random >> 17;
    *random ^= *random << 5;
    // Jitter each interval so a regular guest loop cannot alias the sample.
    (*random % (2 * MEAN_DISPATCH_INTERVAL - 1)) + 1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sampling_jitter_has_the_expected_bounds_and_mean() {
        let mut rng = 1;
        let intervals: Vec<_> = (0..5_000).map(|_| next_interval(&mut rng)).collect();
        assert!(intervals.iter().all(|&n| n > 0 && n < 2 * MEAN_DISPATCH_INTERVAL));
        assert!(intervals.iter().any(|&n| n < 1_024));
        let average = intervals.iter().sum::<u32>() / intervals.len() as u32;
        assert!((15_800..=17_000).contains(&average));
    }

    #[test]
    fn frame_boundary_serialization_and_queue_backpressure() {
        let start = Instant::now();
        let recv = start_trace(start).unwrap();
        let mut sampler = Hotspots::new().unwrap();
        let first_sample = sampler.dispatches_until_sample;
        for _ in 1..first_sample {
            assert!(!sampler.should_sample());
        }
        assert!(sampler.should_sample());
        sampler.record(0x1001, 0x2031, 8, Duration::from_nanos(33));
        assert!(sampler.present(1, start + Duration::from_secs(1)));
        let batch = recv.try_recv().unwrap();
        let mut output = Vec::new();
        write_header(&mut output).unwrap();
        batch.write(&mut output).unwrap();
        assert_eq!(&output[..8], b"DSHS\x01\0\0\0");
        assert_eq!(&output[16..24], &1_000_000u64.to_le_bytes());
        assert_eq!(&output[40..48], &1u64.to_le_bytes());
        assert_eq!(&output[48..52], &0x1001u32.to_le_bytes());
        assert_eq!(output.len(), 64);
        for _ in 0..=QUEUE_CAPACITY {
            sampler.record(0x3000, 0x4050, 1, Duration::from_nanos(1));
            assert!(sampler.flush(start + Duration::from_secs(2)));
        }
        assert_eq!(sampler.dropped, 1);
        let _: Vec<_> = recv.try_iter().collect();
        assert!(sampler.flush(start + Duration::from_secs(3)));
        assert_eq!(recv.try_recv().unwrap().dropped, 1);
        drop(recv);
        sampler.record(0x3000, 0x4050, 1, Duration::from_nanos(1));
        assert!(!sampler.flush(start + Duration::from_secs(4)));
    }
}
