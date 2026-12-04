/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! Optional matched-input native path for the original 1.3.34 signal filter.

use crate::abi::GuestFunction;
use crate::cpu::Cpu;
use crate::ds_skin_math::{
    bounds::{overlap, span},
    policy::{choose, Action, Mode},
};
use crate::mem::{ConstVoidPtr, Mem, MutPtr};
use crate::Environment;
use sha2::{Digest, Sha256};
use std::time::Instant;

const ENTRY: u32 = 0x0005_d698;
const PUSH: u32 = 0xe92d_40f0;
const BKPT: u32 = 0xe120_0070;
const FP_FLAGS: u32 = 0x9f;
const MAX_TAPS: u32 = 128;
const ORIGINAL_SHA256: [u8; 32] = [
    0xaa, 0x07, 0x45, 0x7f, 0x18, 0x9a, 0x65, 0x14, 0x79, 0xe5, 0x08, 0x0d, 0x40, 0x73, 0x81, 0x65,
    0x50, 0xdb, 0x08, 0x3f, 0x9d, 0xa0, 0x66, 0x47, 0x9c, 0x46, 0x3d, 0x29, 0x35, 0xa1, 0x87, 0x74,
];

extern "C" {
    fn touchhle_ios_filter_step(
        input_coefficients: *const f32,
        input_history: *const f32,
        input_length: u32,
        input_head: u32,
        feedback_coefficients: *const f32,
        output_history: *const f32,
        output_length: u32,
        output_head: u32,
        sample: f32,
        result: *mut f32,
    ) -> u32;
}

#[derive(Default)]
pub(crate) struct State {
    mode: Mode,
    calls: u64,
    matched: u64,
    mismatches: u64,
    accelerated: u64,
    unsupported: u64,
    original_ns: u128,
    kernel_ns: u128,
}

pub(crate) fn prime(env: &mut Environment) {
    let requested = std::env::var("TOUCHHLE_DS_SIGNAL_FILTER").ok();
    let mode = Mode::parse(requested.as_deref());
    if !cfg!(target_arch = "aarch64")
        || mode == Mode::Off
        || env.bundle.bundle_identifier() != "com.ea.deadspace.bv"
        || env.bundle.bundle_version() != "1.3.34"
    {
        return;
    }
    if !env
        .mem
        .get_bytes_fallible(ConstVoidPtr::from_bits(ENTRY), 296)
        .is_some_and(|body| Sha256::digest(body)[..] == ORIGINAL_SHA256)
    {
        log!("[DSfilter] fingerprint mismatch; original execution retained");
        return;
    }
    env.mem.write(MutPtr::<u32>::from_bits(ENTRY), BKPT);
    env.cpu.invalidate_cache_range(ENTRY, 4);
    env.framework_state.opengles.ds_signal_filter.mode = mode;
    log!("[DSfilter] verified 1.3.34 signal filter armed in {mode:?} mode");
}

#[derive(Clone, Copy)]
struct Ring {
    coefficients: u32,
    history: u32,
    count: u32,
    head: u32,
}

impl Ring {
    fn ranges(self) -> [(u32, usize); 2] {
        let size = self.count as usize * 4;
        [(self.coefficients, size), (self.history, size)]
    }

    fn next_head(self) -> u32 {
        self.head.checked_sub(1).unwrap_or(self.count - 1)
    }
}

struct Filter {
    object: u32,
    input: Ring,
    output: Ring,
    previous: u32,
    sample: u32,
}

const OBJECT_SIZE: usize = 0x34;

pub(crate) fn checked_bytes(mem: &Mem, address: u32, size: usize) -> Option<&[u8]> {
    span(address, 0, size).ok()?;
    if address & 3 != 0 {
        return None;
    }
    let bytes = mem.get_bytes_fallible(ConstVoidPtr::from_bits(address), size as u32)?;
    (bytes.len() == size).then_some(bytes)
}

impl Filter {
    fn read(mem: &Mem, object: u32) -> Option<Self> {
        let words = checked_bytes(mem, object, OBJECT_SIZE)?;
        let word =
            |offset: usize| u32::from_le_bytes(words[offset..offset + 4].try_into().unwrap());
        let filter = Self {
            object,
            input: Ring {
                coefficients: word(8),
                history: word(0x0c),
                count: word(0x14),
                head: word(0x1c),
            },
            output: Ring {
                coefficients: word(4),
                history: word(0x10),
                count: word(0x18),
                head: word(0x20),
            },
            previous: word(0x28),
            sample: word(0x30),
        };
        for ring in [filter.input, filter.output] {
            if !(1..=MAX_TAPS).contains(&ring.count) || ring.head >= ring.count {
                return None;
            }
        }
        let [input_coefficients, input_history] = filter.input.ranges();
        let [output_coefficients, output_history] = filter.output.ranges();
        let ranges = [
            (object, OBJECT_SIZE),
            input_coefficients,
            input_history,
            output_coefficients,
            output_history,
        ];
        for (index, range) in ranges.iter().copied().enumerate() {
            if ranges[..index]
                .iter()
                .any(|previous| overlap(*previous, range))
            {
                return None;
            }
        }
        Some(filter)
    }

    fn calculate(&self, mem: &Mem) -> Option<(u32, u32)> {
        let pointers = |ring: Ring| {
            let [coefficients, history] = ring.ranges();
            Some((
                checked_bytes(mem, coefficients.0, coefficients.1)?
                    .as_ptr()
                    .cast::<f32>(),
                checked_bytes(mem, history.0, history.1)?
                    .as_ptr()
                    .cast::<f32>(),
            ))
        };
        let (input_coefficients, input_history) = pointers(self.input)?;
        let (feedback_coefficients, output_history) = pointers(self.output)?;
        let sample = f32::from_bits(self.sample);
        if !sample.is_finite() {
            return None;
        }
        let mut result = 0.0;
        let flags = unsafe {
            touchhle_ios_filter_step(
                input_coefficients,
                input_history,
                self.input.count,
                self.input.head,
                feedback_coefficients,
                output_history,
                self.output.count,
                self.output.head,
                sample,
                &mut result,
            )
        };
        result.is_finite().then_some((result.to_bits(), flags))
    }

    fn result_words(&self, output: u32) -> [(u32, u32); 6] {
        [
            (self.object + 0x1c, self.input.next_head()),
            (self.object + 0x20, self.output.next_head()),
            (self.object + 0x24, self.previous),
            (self.object + 0x28, output),
            (self.input.history + self.input.head * 4, self.sample),
            (self.output.history + self.output.head * 4, output),
        ]
    }
}

pub(crate) fn handle_breakpoint(env: &mut Environment) -> bool {
    let state = &env.framework_state.opengles.ds_signal_filter;
    if state.mode == Mode::Off || env.cpu.regs()[Cpu::PC] != ENTRY {
        return false;
    }
    let mode = state.mode;
    let mut action = choose(
        mode,
        state.mismatches != 0,
        state.matched,
        state.calls,
        true,
        0,
    );
    let original_fpscr = env.cpu.fpscr();
    let kernel_start = Instant::now();
    let candidate = if action != Action::Native {
        Filter::read(&env.mem, env.cpu.regs()[0]).and_then(|filter| {
            let (output, flags) = filter.calculate(&env.mem)?;
            Some((
                filter.result_words(output),
                original_fpscr | (flags & FP_FLAGS),
            ))
        })
    } else {
        None
    };
    let kernel_ns = kernel_start.elapsed().as_nanos();
    let unsupported = candidate.is_none() && action != Action::Native;
    if unsupported {
        action = Action::Native;
    }

    let mut original_ns = 0;
    let mut matched = None;
    if let (Action::Host, Some((words, fpscr))) = (action, candidate) {
        for (address, word) in words {
            env.mem.write(MutPtr::<u32>::from_bits(address), word);
        }
        env.cpu.set_fpscr(fpscr);
        let return_address = env.cpu.regs()[Cpu::LR];
        env.cpu
            .branch(GuestFunction::from_addr_with_thumb_bit(return_address));
    } else {
        let original_start = Instant::now();
        crate::ds_native_call::original_after_push(env, ENTRY, PUSH);
        original_ns = original_start.elapsed().as_nanos();
        if let (Action::Compare, Some((words, fpscr))) = (action, candidate) {
            matched = Some(
                env.cpu.fpscr() == fpscr
                    && words.into_iter().all(|(address, value)| {
                        checked_bytes(&env.mem, address, 4)
                            .is_some_and(|actual| actual == value.to_le_bytes())
                    }),
            );
        }
    }

    let state = &mut env.framework_state.opengles.ds_signal_filter;
    state.calls += 1;
    state.unsupported += u64::from(unsupported);
    state.original_ns += original_ns;
    state.kernel_ns += kernel_ns;
    match matched {
        Some(true) => state.matched += 1,
        Some(false) => state.mismatches += 1,
        None => {}
    }
    if action == Action::Host {
        state.accelerated += 1;
    }
    if state.calls <= 4
        || state.calls % 4096 == 0
        || matched == Some(false) && state.mismatches == 1
    {
        log!("[DSfilter] mode={mode:?} calls={} matched={} mismatches={} accelerated={} unsupported={} original_ns={} kernel_ns={}",
            state.calls, state.matched, state.mismatches, state.accelerated, state.unsupported, state.original_ns, state.kernel_ns);
    }
    true
}
