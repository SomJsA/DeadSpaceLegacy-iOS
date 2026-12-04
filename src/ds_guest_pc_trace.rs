/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */

use crate::environment::Environment;
use std::fs::OpenOptions;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

pub fn present(env: &mut Environment, frame: u64) {
    static PATH: OnceLock<Option<PathBuf>> = OnceLock::new();
    let Some(path) = PATH.get_or_init(|| std::env::var_os("TOUCHHLE_DS_GUEST_PC_FILE").map(Into::into))
    else {
        return;
    };

    if frame == 1 {
        for image in &env.bins {
            log!(
                "[DSGuestPC] image={:?} base=0x{:08x} end=0x{:08x}",
                image.name,
                image.text_base,
                image.last_segment_end,
            );
        }
    }
    env.cpu.take_guest_pc_samples(|samples, dropped| {
        if let Err(error) = append_batch(path, frame, samples, dropped) {
            log_once!("[DSGuestPC] write failed: {error}");
        }
    });
}

fn append_batch(path: &Path, frame: u64, samples: &[u32], dropped: u32) -> io::Result<()> {
    // Stream complete batches to disk, with no file handle held across game frames.
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    let empty = file.metadata()?.len() == 0;
    let mut output = Vec::with_capacity(24 + 4 * samples.len());
    if empty {
        output.extend_from_slice(b"DSPC\x01\x00\x00\x00");
    }
    output.extend_from_slice(&frame.to_le_bytes());
    output.extend_from_slice(&(samples.len() as u32).to_le_bytes());
    output.extend_from_slice(&dropped.to_le_bytes());
    for &sample in samples {
        output.extend_from_slice(&sample.to_le_bytes());
    }
    file.write_all(&output)
}
