/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */

const CAPACITY: usize = 65_536;

pub(super) struct PcSampler {
    entries: Vec<u32>,
    dropped: u32,
    remaining: u32,
    random: u32,
}

impl PcSampler {
    pub(super) fn new() -> Self {
        Self {
            entries: Vec::with_capacity(CAPACITY),
            dropped: 0,
            remaining: 4096,
            random: 0x9e37_79b9,
        }
    }

    #[inline]
    pub(super) fn instruction(&mut self, pc: u32, thumb: bool) {
        self.remaining -= 1;
        if self.remaining == 0 {
            self.record(pc | u32::from(thumb));
        }
    }

    #[cold]
    fn record(&mut self, address: u32) {
        // Vary the interval so repeated loops do not alias with the sampler.
        let mut random = self.random;
        random ^= random << 13;
        random ^= random >> 17;
        random ^= random << 5;
        self.random = random;
        self.remaining = 4096 + (random & 8191);
        if self.entries.len() < CAPACITY {
            self.entries.push(address);
        } else {
            self.dropped = self.dropped.saturating_add(1);
        }
    }

    pub(super) fn take(&mut self, write: impl FnOnce(&[u32], u32)) {
        write(&self.entries, self.dropped);
        self.entries.clear();
        self.dropped = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_arm_and_thumb_and_bounds_the_batch() {
        let mut sampler = PcSampler::new();
        for _ in 0..4096 {
            sampler.instruction(0x1000, false);
        }
        for _ in 0..sampler.remaining {
            sampler.instruction(0x2000, true);
        }
        for _ in 2..=CAPACITY {
            sampler.record(0x3000);
        }
        sampler.take(|entries, dropped| {
            assert_eq!(entries.len(), CAPACITY);
            assert_eq!(&entries[..2], &[0x1000, 0x2001]);
            assert_eq!(dropped, 1);
        });
        sampler.take(|entries, dropped| {
            assert!(entries.is_empty());
            assert_eq!(dropped, 0);
        });
    }
}
