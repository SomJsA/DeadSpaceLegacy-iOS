/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! Optional native specialization of the measured float-to-PCM16 path.

use crate::abi::GuestFunction;
use crate::cpu::Cpu;
use crate::ds_signal_filter::checked_bytes;
use crate::ds_skin_math::{
    bounds::{overlap, span},
    policy::{choose, interpreter_kernel_fpscr, Action, Mode},
};
use crate::mem::{ConstVoidPtr, Mem, MutPtr};
use crate::Environment;
use sha2::{Digest, Sha256};
use std::time::Instant;

const ENTRY: u32 = 0x0052_9440;
const PUSH: u32 = 0xe92d_40f0;
const BKPT: u32 = 0xe120_0070;
const ORIGINAL_SHA256: [u8; 32] = [
    0x33, 0x00, 0xac, 0x2e, 0xc9, 0xc9, 0x3c, 0x7f, 0xaf, 0x45, 0x54, 0x1e, 0x2c, 0x65, 0x5a, 0x5b,
    0x96, 0x5d, 0xcf, 0xf2, 0xd1, 0x6d, 0xfa, 0xae, 0x0a, 0x87, 0xd7, 0x7d, 0xb0, 0xdd, 0xb7, 0x5b,
];

extern "C" {
    fn touchhle_ios_convert_float_pcm16(
        input: *const f32,
        stride: u32,
        count: u32,
        gain: f32,
        samples: *mut i16,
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
    let requested = std::env::var("TOUCHHLE_DS_PCM16_CONVERT").ok();
    let mode = Mode::parse(requested.as_deref());
    if !cfg!(target_arch = "aarch64")
        || mode == Mode::Off
        || env.cpu.backend_name() != "interpreter"
        || env.bundle.bundle_identifier() != "com.ea.deadspace.bv"
        || env.bundle.bundle_version() != "1.3.34"
    {
        return;
    }
    if !checked_bytes(&env.mem, ENTRY, 3504)
        .is_some_and(|bytes| Sha256::digest(bytes)[..] == ORIGINAL_SHA256)
    {
        log!("[DSpcm16] fingerprint mismatch; original conversion retained");
        return;
    }
    env.mem.write(MutPtr::<u32>::from_bits(ENTRY), BKPT);
    env.cpu.invalidate_cache_range(ENTRY, 4);
    env.framework_state.opengles.ds_pcm16_convert.mode = mode;
    log!("[DSpcm16] verified 1.3.34 conversion armed in {mode:?} mode");
}

struct Conversion {
    output: u32,
    step_bytes: usize,
    output_size: usize,
    samples: Vec<i16>,
    fpscr: u32,
}

impl Conversion {
    fn calculate(mem: &Mem, regs: &[u32; 16], fpscr: u32) -> Option<Self> {
        // Only the sampled float(5) to signed PCM16(2) conversion.
        if (regs[2], regs[3]) != (2, 5) {
            return None;
        }
        let stack = checked_bytes(mem, regs[Cpu::SP], 16)?;
        let arg = |offset: usize| u32::from_le_bytes(stack[offset..offset + 4].try_into().unwrap());
        let count = arg(0);
        let output_stride = arg(4);
        let input_stride = arg(8);
        let gain = f32::from_bits(arg(12));
        if !(1..=65_536).contains(&count)
            || !(1..=32).contains(&output_stride)
            || !(1..=32).contains(&input_stride)
            || !gain.is_finite()
            || regs[0] & 1 != 0
        {
            return None;
        }
        let input_size = (((count - 1) * input_stride + 1) * 4) as usize;
        let output_size = (((count - 1) * output_stride + 1) * 2) as usize;
        let output = span(regs[0], 0, output_size).ok()?;
        if overlap((regs[1], input_size), (output, output_size)) {
            return None;
        }
        let input = checked_bytes(mem, regs[1], input_size)?;
        let mut samples = vec![0_i16; count as usize];
        let flags = unsafe {
            touchhle_ios_convert_float_pcm16(
                input.as_ptr().cast(),
                input_stride,
                count,
                gain,
                samples.as_mut_ptr(),
            )
        };
        let fpscr = interpreter_kernel_fpscr(fpscr, flags)?;
        Some(Self {
            output,
            step_bytes: output_stride as usize * 2,
            output_size,
            samples,
            fpscr,
        })
    }

    fn matches(&self, env: &Environment) -> bool {
        env.cpu.regs()[0] == 0
            && env.cpu.fpscr() == self.fpscr
            && env
                .mem
                .get_bytes_fallible(
                    ConstVoidPtr::from_bits(self.output),
                    self.output_size as u32,
                )
                .is_some_and(|buffer| {
                    buffer.len() == self.output_size
                        && self
                            .samples
                            .iter()
                            .zip(buffer.chunks(self.step_bytes))
                            .all(|(sample, slot)| slot[..2] == sample.to_le_bytes())
                })
    }

    fn replace(&self, env: &mut Environment) -> bool {
        let Some(buffer) = env.mem.get_bytes_fallible_mut(
            ConstVoidPtr::from_bits(self.output),
            self.output_size as u32,
        ) else {
            return false;
        };
        if buffer.len() != self.output_size {
            return false;
        }
        for (sample, slot) in self.samples.iter().zip(buffer.chunks_mut(self.step_bytes)) {
            slot[..2].copy_from_slice(&sample.to_le_bytes());
        }
        env.cpu.set_fpscr(self.fpscr);
        env.cpu.regs_mut()[0] = 0;
        let return_pc = env.cpu.regs()[Cpu::LR];
        env.cpu
            .branch(GuestFunction::from_addr_with_thumb_bit(return_pc));
        true
    }
}

pub(crate) fn handle_breakpoint(env: &mut Environment) -> bool {
    let state = &env.framework_state.opengles.ds_pcm16_convert;
    if state.mode == Mode::Off || env.cpu.regs()[Cpu::PC] != ENTRY {
        return false;
    }
    let mode = state.mode;
    let action = choose(
        mode,
        state.mismatches != 0,
        state.matched,
        state.calls,
        true,
        0,
    );
    let kernel_start = Instant::now();
    let conversion = if action != Action::Native {
        Conversion::calculate(&env.mem, env.cpu.regs(), env.cpu.fpscr())
    } else {
        None
    };
    let kernel_ns = kernel_start.elapsed().as_nanos();
    let unsupported = conversion.is_none() && action != Action::Native;
    let accelerated = action == Action::Host
        && conversion
            .as_ref()
            .is_some_and(|native| native.replace(env));
    let mut original_ns = 0;
    let mut matched = None;
    if !accelerated {
        let start = Instant::now();
        crate::ds_native_call::original_after_push(env, ENTRY, PUSH);
        original_ns = start.elapsed().as_nanos();
        if action == Action::Compare {
            matched = conversion.as_ref().map(|native| native.matches(env));
        }
    }
    let state = &mut env.framework_state.opengles.ds_pcm16_convert;
    state.calls += 1;
    state.matched += u64::from(matched == Some(true));
    state.mismatches += u64::from(matched == Some(false));
    state.accelerated += u64::from(accelerated);
    state.unsupported += u64::from(unsupported);
    state.kernel_ns += kernel_ns;
    state.original_ns += original_ns;
    if state.calls <= 4
        || state.calls % 2048 == 0
        || matched == Some(false) && state.mismatches == 1
    {
        log!("[DSpcm16] mode={mode:?} calls={} matched={} mismatches={} accelerated={} unsupported={} original_ns={} kernel_ns={}",
            state.calls, state.matched, state.mismatches, state.accelerated, state.unsupported,
            state.original_ns, state.kernel_ns);
    }
    true
}
