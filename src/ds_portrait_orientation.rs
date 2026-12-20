/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! Keep the engine's own portrait orientation when Play locks a portrait canvas.

const BRANCH: u32 = 0x0053_0c7c;
const KEEP_ORIENTATION: u32 = 0x0053_0d68;

fn initial_orientation_pc(
    play_points: (u32, u32),
    width: i32,
    height: i32,
    angle: Option<u32>,
) -> u32 {
    // Replay the original BGT unless the already constructed orientation is
    // the portrait object for the current Play session. The fallthrough would
    // replace it with Orientation::GetLandscapeLeft.
    if width > height
        || ((width as u32, height as u32) == play_points && matches!(angle, Some(0 | 180)))
    {
        KEEP_ORIENTATION
    } else {
        BRANCH + 4
    }
}

#[cfg(target_os = "ios")]
mod ios {
    use super::*;
    use crate::cpu::Cpu;
    use crate::ds_chapter_overlay::{patch, word};
    use crate::ios_display_policy::PlayOrientation;
    use crate::mem::ConstVoidPtr;
    use crate::Environment;
    use sha2::{Digest, Sha256};

    const ENTRY: u32 = 0x0053_0c48;
    const SYMBOL: &str =
        "__ZN2im14M3GApplication24CreateInitialOrientationERKN5boost10shared_ptrINS_5IViewEEE";
    const EXPECTED_SHA: [u8; 32] = [
        0x00, 0xb5, 0xb8, 0xfc, 0xe9, 0x9d, 0x45, 0x19, 0xb3, 0x27, 0xc8, 0x01, 0x23, 0x4a, 0xe6,
        0x41, 0x0b, 0xb0, 0xf9, 0xc0, 0x1e, 0xf6, 0xc9, 0x7f, 0x3d, 0x1b, 0x5d, 0x5f, 0xae, 0xc2,
        0xdd, 0x94,
    ];

    pub(crate) fn prime(env: &mut Environment) {
        if crate::ios_display::source_geometry().and_then(|display| display.play_orientation())
            != Some(PlayOrientation::Portrait)
            || env.bundle.bundle_identifier() != "com.ea.deadspace.bv"
            || env.bundle.bundle_version() != "1.3.34"
        {
            return;
        }
        let Some(display) = crate::ios_display::render_source() else {
            return;
        };
        if env.bins[0].exported_symbols.get(SYMBOL).copied() != Some(ENTRY)
            || !env.mem.get_bytes_fallible(ConstVoidPtr::from_bits(ENTRY), 0x134)
                .is_some_and(|bytes| Sha256::digest(bytes)[..] == EXPECTED_SHA)
        {
            log!("[DSportrait] original initial orientation fingerprint did not match");
            return;
        }
        env.framework_state.opengles.ds_portrait_points = Some(display.window_points);
        patch(env, BRANCH, 0xe120_0070);
        log!("[DSportrait] verified original initial orientation branch armed");
    }

    pub(crate) fn handle_breakpoint(env: &mut Environment) -> bool {
        let Some(play_points) = env.framework_state.opengles.ds_portrait_points else {
            return false;
        };
        let regs = env.cpu.regs();
        if regs[Cpu::PC] != BRANCH {
            return false;
        }
        let (width, height) = (regs[0] as i32, regs[1] as i32);
        // r5 holds the caller's shared_ptr<Orientation>. Only inspect its
        // original integer angle; let the engine install the whole object.
        let angle = word(env, regs[5])
            .and_then(|orientation| orientation.checked_add(0x48))
            .and_then(|address| word(env, address));
        let next = initial_orientation_pc(play_points, width, height, angle);
        env.cpu.regs_mut()[Cpu::PC] = next;
        log!("[DSportrait] initial engine orientation points={width}x{height} angle={angle:?} next={next:#010x}");
        true
    }
}

#[cfg(target_os = "ios")]
pub(crate) use ios::{handle_breakpoint, prime};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_only_the_portrait_object_for_the_play_canvas() {
        let points = (375, 667);
        for angle in [0, 180] {
            assert_eq!(initial_orientation_pc(points, 375, 667, Some(angle)), KEEP_ORIENTATION);
        }
        assert_eq!(initial_orientation_pc(points, 375, 667, Some(90)), BRANCH + 4);
        assert_eq!(initial_orientation_pc(points, 375, 667, None), BRANCH + 4);
        assert_eq!(initial_orientation_pc(points, 320, 480, Some(0)), BRANCH + 4);
        assert_eq!(initial_orientation_pc(points, 667, 375, Some(90)), KEEP_ORIENTATION);
    }
}
