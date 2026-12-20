// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0.
// Counts only. No waveform, port name, file, or device identifier is retained.
#[derive(Clone, Default)]
pub(crate) struct AudioMetrics {
    polls: u64,
    drained: u64,
    callbacks: u64,
    first_signal: bool,
}

impl AudioMetrics {
    pub(crate) fn poll(&mut self, source: u32, queued: i32, processed: i32) {
        self.polls += 1;
        self.drained += processed.max(0) as u64;
        if matches!(self.polls, 1 | 32 | 256 | 1024 | 4096 | 16384) {
            eprintln!(
                "[DSaudio] source={} polls={} queued={} processed={} total_processed={} callbacks={} signal_seen={}",
                source, self.polls, queued, processed, self.drained, self.callbacks, self.first_signal
            );
        }
    }

    pub(crate) fn buffer(
        &mut self,
        source: u32,
        status: i32,
        format: i32,
        data: &[u8],
        rate: i32,
    ) -> bool {
        self.callbacks += 1;
        let sample = matches!(self.callbacks, 1 | 16 | 128 | 512 | 2048 | 8192);
        if !sample && (self.first_signal || self.callbacks > 8192) {
            return false;
        }
        let signal = status == 0 && has_signal(format, data);
        let initial = signal && !self.first_signal;
        self.first_signal |= signal;
        if sample || initial {
            eprintln!(
                "[DSaudio] source={} buffer={} status={} format=0x{:x} bytes={} hz={} non_silent={}",
                source, self.callbacks, status, format, data.len(), rate, signal
            );
        }
        sample || initial
    }
}

fn has_signal(format: i32, data: &[u8]) -> bool {
    match format {
        // OpenAL mono/stereo unsigned 8-bit and signed 16-bit PCM.
        0x1100 | 0x1102 => data.iter().any(|&v| v != 128),
        0x1101 | 0x1103 => data.chunks_exact(2).any(|v| v != [0, 0]),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn distinguishes_pcm_silence_and_incomplete_samples() {
        for fmt in [0x1100, 0x1102] {
            assert!(!has_signal(fmt, &[128; 16]));
            assert!(has_signal(fmt, &[128, 127]));
        }
        for fmt in [0x1101, 0x1103] {
            assert!(!has_signal(fmt, &[0, 0, 1]));
            assert!(has_signal(fmt, &[0, 0, 0, 128]));
        }
        assert!(!has_signal(0, &[1, 2]));
    }

    #[test]
    fn callback_is_not_proof_of_signal_or_consumption() {
        let mut m = AudioMetrics::default();
        m.poll(3, 6, 0);
        m.buffer(3, -1, 0x1103, &[1, 2], 44100);
        m.buffer(3, 0, 0x1103, &[0, 0], 44100);
        assert!(!m.first_signal);
        assert!(m.buffer(3, 0, 0x1103, &[1, 0], 44100));
        assert!(!m.buffer(3, 0, 0x1103, &[1, 0], 44100));
        assert_eq!(m.drained, 0);
        m.poll(3, 6, 2);
        assert_eq!(m.drained, 2);
    }
}
