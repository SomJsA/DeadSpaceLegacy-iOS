/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! Align the stock 1.3.34 dialogue rectangle, including when HD text is off.
//! Hud::RenderSubtitle builds this rectangle on the stack for each draw.
//! Neither the HD draw gate nor timings, line breaking and authored margins
//! should change. Do not translate SpriteGraphics or the rest of the HUD.

use crate::abi::GuestFunction;
use crate::cpu::Cpu;
use crate::ds_chapter_overlay::{patch, word};
use crate::mem::MutPtr;
use crate::Environment;

const DRAW: u32 = 0x0018_a2c8;
const DRAW_STRING: u32 = 0x0048_eb78;
const CALL: u32 = 0xeb0c_122a;
const EXPECTED: &[(u32, u32)] = &[
    (0x0018_a02c, 0xe350_0006), // language-specific inset
    (0x0018_a030, 0xe3a0_1042),
    (0x0018_a034, 0xe3a0_0e12),
    (0x0018_a038, 0xe300_2152),
    (0x0018_a03c, 0x03a0_106f),
    (0x0018_a040, 0xe58d_1018),
    (0x0018_a044, 0xe3a0_1019),
    (0x0018_a048, 0xe58d_001c),
    (0x0018_a04c, 0xe58d_2020),
    (0x0018_a050, 0xe58d_1024),
    (DRAW - 4, 0xe28d_3018), // add r3, sp, #24
    (DRAW, CALL),
];

#[derive(Default)]
pub(crate) struct State {
    dx: u32,
    logged: bool,
}

fn delta(width: u32) -> u32 {
    width.saturating_sub(480) / 2
}

fn translated(rect: [u32; 4], dx: u32) -> Option<u32> {
    match rect {
        [x @ (66 | 111), 288, 338, 25] => x.checked_add(dx),
        _ => None,
    }
}

pub(crate) fn prime(env: &mut Environment) {
    let Some((width, _)) = crate::ios_display::render_source().map(|s| s.window_points) else {
        return;
    };
    let dx = delta(width);
    if dx == 0
        || env.bundle.bundle_identifier() != "com.ea.deadspace.bv"
        || env.bundle.bundle_version() != "1.3.34"
        || !EXPECTED
            .iter()
            .all(|&(addr, opcode)| word(env, addr) == Some(opcode))
    {
        return;
    }
    patch(env, DRAW, 0xe120_0070);
    env.framework_state.opengles.ds_native_dialogue.dx = dx;
}

pub(crate) fn handle_breakpoint(env: &mut Environment) -> bool {
    let dx = env.framework_state.opengles.ds_native_dialogue.dx;
    if dx == 0 || env.cpu.regs()[Cpu::PC] != DRAW {
        return false;
    }
    let ptr = env.cpu.regs()[3];
    if env.cpu.regs()[Cpu::SP].checked_add(24) == Some(ptr) && ptr.checked_add(15).is_some() {
        let rect = [0, 4, 8, 12].map(|offset| word(env, ptr + offset).unwrap_or(u32::MAX));
        if let Some(x) = translated(rect, dx) {
            env.mem.write(MutPtr::<u32>::from_bits(ptr), x);
            if !env.framework_state.opengles.ds_native_dialogue.logged {
                echo!(
                    "[DSnative-dialogue] stock rect x={} -> {} delta={}",
                    rect[0],
                    x,
                    dx
                );
                env.framework_state.opengles.ds_native_dialogue.logged = true;
            }
        }
    }
    // Replay the verified BL even if this draw used a different rectangle.
    env.cpu.regs_mut()[Cpu::LR] = DRAW + 4;
    env.cpu
        .branch(GuestFunction::from_addr_with_thumb_bit(DRAW_STRING));
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserve_native_margins_and_language_inset() {
        for (width, x) in [(320, 66), (480, 66), (569, 110), (704, 178), (747, 199)] {
            assert_eq!(translated([66, 288, 338, 25], delta(width)), Some(x));
            assert_eq!(translated([111, 288, 338, 25], delta(width)), Some(x + 45));
        }
        assert_eq!(translated([64, 720, 882, 38], 112), None);
        assert_eq!(translated([178, 288, 338, 25], 112), None);
        assert_eq!(
            DRAW.wrapping_add(8).wrapping_add((CALL << 8) >> 6),
            DRAW_STRING
        );
    }
}
