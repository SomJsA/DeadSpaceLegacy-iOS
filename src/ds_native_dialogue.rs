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
use std::cell::RefCell;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;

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
const LINE_STRIDE: u32 = 24;
const GLYPH_CHARACTER: u32 = 0x2c;
const MAX_LINES: u32 = 12;
const MAX_GLYPHS: u32 = 1024;
static HOST_READY: AtomicBool = AtomicBool::new(false);

#[derive(Clone)]
pub(crate) struct Caption {
    pub(crate) lines: Vec<String>,
    pub(crate) opacity: f32,
}

thread_local! {
    // A native draw preceding present N is only eligible on present N.
    static CAPTION: RefCell<Option<(u64, Caption)>> = const { RefCell::new(None) };
}

#[derive(Default)]
pub(crate) struct State {
    dx: u32,
    logged: bool,
    installed: bool,
    last_trace: Option<(u64, bool)>,
}

pub(crate) fn classic_requested() -> bool {
    static REQUESTED: OnceLock<bool> = OnceLock::new();
    *REQUESTED.get_or_init(|| {
        std::env::var_os("TOUCHHLE_DS_SUBTITLE_OVERLAY").is_some()
            && std::env::var("TOUCHHLE_DS_NATIVE_SUBTITLE_LAYOUT").as_deref() == Ok("1")
    })
}

fn trace_requested() -> bool {
    static TRACE: OnceLock<bool> = OnceLock::new();
    *TRACE.get_or_init(|| {
        std::env::var("TOUCHHLE_DS_NATIVE_SUBTITLE_TRACE").as_deref() == Ok("1")
    })
}

pub(crate) fn set_host_ready(ready: bool) {
    HOST_READY.store(ready, Ordering::Release);
}

pub(crate) fn caption_for_present() -> Option<Caption> {
    if !classic_requested() {
        return None;
    }
    let frame = crate::window::DS_FRAME_COUNTER.load(Ordering::Relaxed);
    CAPTION.with_borrow(|slot| {
        slot.as_ref()
            .filter(|(target, _)| *target == frame)
            .map(|(_, caption)| caption.clone())
    })
}

fn count(start: u32, end: u32, stride: u32, max: u32) -> Option<u32> {
    let length = end.checked_sub(start)?;
    if length % stride != 0 || length / stride > max || (length > 0 && start < 0x1000) {
        return None;
    }
    Some(length / stride)
}

fn decode_lines(
    begin: u32,
    end: u32,
    mut read: impl FnMut(u32) -> Option<u32>,
) -> Option<Vec<String>> {
    let lines = count(begin, end, LINE_STRIDE, MAX_LINES)?;
    let mut output = Vec::with_capacity(lines as usize);
    let mut total = 0;
    for index in 0..lines {
        let line = begin.checked_add(index * LINE_STRIDE)?;
        let first = read(line.checked_add(4)?)?;
        let last = read(line.checked_add(8)?)?;
        let length = count(first, last, 4, MAX_GLYPHS)?;
        total += length;
        if total > MAX_GLYPHS {
            return None;
        }
        let mut text = String::new();
        for glyph in 0..length {
            let object = read(first.checked_add(glyph * 4)?)?;
            if object < 0x1000 {
                return None;
            }
            let character = char::from_u32(read(object.checked_add(GLYPH_CHARACTER)?)?)?;
            match character {
                // The layout can retain an explicit break in its glyph vector.
                '\r' | '\n' => {}
                c if !c.is_control() => text.push(c),
                _ => return None,
            }
        }
        output.push(text);
    }
    output.iter().any(|line| !line.trim().is_empty()).then_some(output)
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
    let dx = crate::ios_display::render_source().map(|s| s.window_points)
        .map_or(0, |(w, h)| delta(w.max(h)));
    if (dx == 0 && !classic_requested() && !trace_requested())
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
    env.framework_state.opengles.ds_native_dialogue.installed = true;
}

pub(crate) fn handle_breakpoint(env: &mut Environment) -> bool {
    let state = &env.framework_state.opengles.ds_native_dialogue;
    let dx = state.dx;
    if !state.installed || env.cpu.regs()[Cpu::PC] != DRAW {
        return false;
    }
    let ptr = env.cpu.regs()[3];
    let sp = env.cpu.regs()[Cpu::SP];
    let mut replaced = false;
    if sp.checked_add(24) == Some(ptr) && ptr.checked_add(15).is_some() {
        let rect = [0, 4, 8, 12].map(|offset| word(env, ptr + offset).unwrap_or(u32::MAX));
        if let Some(x) = translated(rect, dx) {
            if dx > 0 {
                env.mem.write(MutPtr::<u32>::from_bits(ptr), x);
            }
            if dx > 0 && !env.framework_state.opengles.ds_native_dialogue.logged {
                echo!(
                    "[DSnative-dialogue] stock rect x={} -> {} delta={}",
                    rect[0],
                    x,
                    dx
                );
                env.framework_state.opengles.ds_native_dialogue.logged = true;
            }
            if classic_requested() || trace_requested() {
                let alpha = sp.checked_add(0x88)
                    .and_then(|address| word(env, address))
                    .map_or(0, |packed| packed >> 24);
                if alpha > 0 {
                    let start = env.cpu.regs()[1];
                    let end = env.cpu.regs()[2];
                    if let Some(lines) = decode_lines(start, end, |address| word(env, address)) {
                        let frame = crate::window::DS_FRAME_COUNTER.load(Ordering::Relaxed) + 1;
                        replaced = classic_requested()
                            && HOST_READY.load(Ordering::Acquire);
                        if trace_requested() {
                            let mut hash = DefaultHasher::new();
                            lines.hash(&mut hash);
                            let digest = hash.finish();
                            let state = &mut env.framework_state.opengles.ds_native_dialogue;
                            if state.last_trace != Some((digest, replaced)) {
                                let lengths: Vec<_> = lines.iter().map(|line| line.chars().count()).collect();
                                echo!("[DSnative-layout] frame={} lines={} lengths={:?} digest={:016x} replaced={}",
                                    frame, lines.len(), lengths, digest, replaced);
                                state.last_trace = Some((digest, replaced));
                            }
                        }
                        if replaced {
                            CAPTION.with_borrow_mut(|slot| {
                                *slot = Some((frame, Caption { lines, opacity: alpha as f32 / 255.0 }));
                            });
                        }
                    }
                }
            }
        }
    }
    // Keep the native layout, alpha and the renderer's decision to call here.
    // If no valid, eligible HD rows exist, execute the original call unchanged.
    env.cpu.regs_mut()[Cpu::LR] = DRAW + 4;
    env.cpu.branch(GuestFunction::from_addr_with_thumb_bit(
        if replaced { DRAW + 4 } else { DRAW_STRING },
    ));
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

    #[test]
    fn native_glyph_ranges_keep_the_original_rows() {
        let mut memory = std::collections::HashMap::new();
        memory.extend([
            (0x1004, 0x2000), (0x1008, 0x2008),
            (0x101c, 0), (0x1020, 0),
            (0x1034, 0x2008), (0x1038, 0x2010),
            (0x2000, 0x3000), (0x2004, 0x3100), (0x2008, 0x3200), (0x200c, 0x3300),
            (0x302c, '甲' as u32), (0x312c, '\n' as u32),
            (0x322c, '乙' as u32), (0x332c, '。' as u32),
        ]);
        assert_eq!(decode_lines(0x1000, 0x1048, |p| memory.get(&p).copied()),
            Some(vec!["甲".into(), "".into(), "乙。".into()]));
        assert!(decode_lines(0x1000, 0x1049, |p| memory.get(&p).copied()).is_none());
        memory.insert(0x332c, 0xd800);
        assert!(decode_lines(0x1000, 0x1048, |p| memory.get(&p).copied()).is_none());
    }
}
