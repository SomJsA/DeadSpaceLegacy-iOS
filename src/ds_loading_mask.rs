/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! Keep the original 1.3.34 loading-tip mask on its centered 480-point canvas.

use crate::abi::GuestFunction;
use crate::cpu::Cpu;
use crate::ds_chapter_overlay::{patch, wide, word};
use crate::{Environment, ThreadId};
use std::sync::atomic::Ordering::Relaxed;

const LOADING_ROOT_CALL: u32 = 0x0026_b064;
const LOADING_ROOT_BL: u32 = 0xeb08_f88e;
const SUBLAYOUT_CALL: u32 = 0x0057_720c;
const SUBLAYOUT_BL: u32 = 0xebfc_c824;
const LAYOUT_DRAW: u32 = 0x004a_92a4;
const LOADING_WAIT_VTABLE: u32 = 0x00a8_73b8;

#[derive(Default)]
pub(crate) struct State {
    offset: i32,
    root_draw: Option<(ThreadId, u64)>,
    logged: bool,
}

pub(crate) fn prime(env: &mut Environment) {
    let Some(source) = crate::ios_display::render_source() else {
        return;
    };
    let (_, width) = source.portrait_points();
    // Dead Space uses its layout width in landscape logical points. Render
    // multiplier and the active output panel after a fold never enter this.
    let offset = (i64::from(width) - 480) / 2;
    let Ok(offset) = i32::try_from(offset) else {
        return;
    };
    if offset == 0
        || env.bundle.bundle_identifier() != "com.ea.deadspace.bv"
        || env.bundle.bundle_version() != "1.3.34"
        || word(env, 0x0026_b040) != Some(0xe595_0044)
        || word(env, LOADING_ROOT_CALL) != Some(LOADING_ROOT_BL)
        || word(env, SUBLAYOUT_CALL) != Some(SUBLAYOUT_BL)
        || word(env, LAYOUT_DRAW) != Some(0xe92d_40f0)
    {
        return;
    }

    for site in [LOADING_ROOT_CALL, SUBLAYOUT_CALL] {
        patch(env, site, 0xe120_0070);
    }
    env.framework_state.opengles.ds_loading_mask.offset = offset;
    log!("[DSloading-bg] armed width={width} offset={offset}");
}

pub(crate) fn handle_breakpoint(env: &mut Environment) -> bool {
    let pc = env.cpu.regs()[Cpu::PC];
    if env.framework_state.opengles.ds_loading_mask.offset == 0 {
        return false;
    }
    let root_draw = (
        env.current_thread,
        crate::window::DS_FRAME_COUNTER.load(Relaxed),
    );
    let layout = env.cpu.regs()[0];

    match pc {
        LOADING_ROOT_CALL => {
            // At this call r5 is LayerLoadingWait; r0 is its owned root layout.
            let owner = env.cpu.regs()[5];
            let matches = layout != 0
                && word(env, owner) == Some(LOADING_WAIT_VTABLE)
                && word(env, owner.wrapping_add(0x44)) == Some(layout);
            env.framework_state.opengles.ds_loading_mask.root_draw = matches.then_some(root_draw);
        }
        SUBLAYOUT_CALL => {
            let state = &env.framework_state.opengles.ds_loading_mask;
            if state.root_draw == Some(root_draw) && is_loading_background(env, layout) {
                let x = f32::from_bits(env.cpu.regs()[3]);
                if x.is_finite() {
                    let state = &mut env.framework_state.opengles.ds_loading_mask;
                    let shifted = x + state.offset as f32;
                    env.cpu.regs_mut()[3] = shifted.to_bits();
                    state.root_draw = None;
                    if !state.logged {
                        log!("[DSloading-bg] UI_LOADER_BG x={x} -> {shifted}");
                        state.logged = true;
                    }
                }
            }
        }
        _ => return false,
    }

    // Both verified instructions are ARM BLs to Layout::Draw. Preserve the
    // stack, VFP arguments, flags and the original return address.
    env.cpu.regs_mut()[Cpu::LR] = pc + 4;
    env.cpu
        .branch(GuestFunction::from_addr_with_thumb_bit(LAYOUT_DRAW));
    true
}

fn is_loading_background(env: &Environment, layout: u32) -> bool {
    let (Some(begin), Some(end)) = (word(env, layout), word(env, layout.wrapping_add(4))) else {
        return false;
    };
    begin != 0
        && end.checked_sub(begin) == Some(16)
        && word(env, layout.wrapping_add(0x14))
            .zip(word(env, layout.wrapping_add(0x18)))
            .is_some_and(|(start, end)| end.checked_sub(start) == Some(48))
        && wide(env, layout.wrapping_add(0x14)).as_deref() == Some("UI_LOADER_BG")
}
