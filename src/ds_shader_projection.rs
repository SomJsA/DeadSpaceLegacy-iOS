/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! Apply the desktop opening projection correction at the original shader
//! renderer's matrix store, with the same narrow perspective-matrix guard.

#[cfg(target_os = "ios")]
use crate::{
    cpu::Cpu,
    mem::{ConstVoidPtr, MutPtr},
    Environment,
};
#[cfg(target_os = "ios")]
use sha2::{Digest, Sha256};

#[cfg(target_os = "ios")]
const ENTRY: u32 = 0x0056_75e0;
#[cfg(target_os = "ios")]
const STORE: u32 = 0x0056_763c;
#[cfg(target_os = "ios")]
const BREAKPOINT: u32 = 0xe120_0070;
#[cfg(target_os = "ios")]
const ORIGINAL_FUNCTION_SHA256: [u8; 32] = [
    0x25, 0xc2, 0xcd, 0xba, 0x1f, 0x36, 0x7c, 0x9d, 0x35, 0xd3, 0xd2, 0x88, 0x6f, 0xa9, 0xe3, 0xee,
    0x82, 0xdc, 0xc1, 0x1c, 0x74, 0x59, 0xb2, 0x59, 0xcd, 0x99, 0xab, 0x6d, 0x44, 0x78, 0xb5, 0x53,
];

#[cfg(target_os = "ios")]
#[derive(Default)]
pub(crate) struct State {
    armed: bool,
}

#[cfg(target_os = "ios")]
pub(crate) fn prime(env: &mut Environment) {
    if env.bundle.bundle_identifier() != "com.ea.deadspace.bv"
        || env.bundle.bundle_version() != "1.3.34"
        || std::env::var("TOUCHHLE_DS_NATIVE_EFFECTS").as_deref() == Ok("0")
        || std::env::var("TOUCHHLE_DS_ES2_PROJ_FIX").as_deref() == Ok("0")
        || std::env::var("TOUCHHLE_DS_PROJ_Z_INFINITE").as_deref() == Ok("0")
        || std::env::var_os("TOUCHHLE_DS_NO_PROJ_Z_FIX").is_some()
    {
        return;
    }
    let entry = env.bins[0]
        .exported_symbols
        .get("__ZN3m3g17ShaderRendererAPI13SetProjectionERKN10Vectormath3Aos7Matrix4E");
    if entry != Some(&ENTRY)
        || !env
            .mem
            .get_bytes_fallible(ConstVoidPtr::from_bits(ENTRY), 140)
            .is_some_and(|bytes| Sha256::digest(bytes)[..] == ORIGINAL_FUNCTION_SHA256)
    {
        log!("[DSes2-projection] original iPhone renderer fingerprint did not match");
        return;
    }
    env.mem.write(MutPtr::<u32>::from_bits(STORE), BREAKPOINT);
    env.cpu.note_host_arm_patch(STORE, BREAKPOINT);
    env.cpu.invalidate_cache_range(STORE, 4);
    env.framework_state.opengles.ds_shader_projection.armed = true;
    log!("[DSes2-projection] verified original projection store armed");
}

fn corrected_depth(matrix: &[f32; 16], original: u32) -> u32 {
    if matrix[10].to_bits() == original
        && matrix.iter().all(|value| value.is_finite())
        && (-1.006..=-1.001).contains(&matrix[10])
        && (-0.105..=-0.095).contains(&matrix[14])
        && (matrix[11] + 1.0).abs() < 0.00001
        && [2, 3, 6, 7, 8, 9, 12, 13, 15]
            .iter()
            .all(|&index| matrix[index].abs() < 0.00001)
    {
        (-1.0f32).to_bits()
    } else {
        original
    }
}

#[cfg(target_os = "ios")]
pub(crate) fn handle_breakpoint(env: &mut Environment) -> bool {
    if !env.framework_state.opengles.ds_shader_projection.armed || env.cpu.regs()[Cpu::PC] != STORE
    {
        return false;
    }
    let regs = *env.cpu.regs();
    let original = regs[2];
    let value = env
        .mem
        .get_bytes_fallible(ConstVoidPtr::from_bits(regs[1]), 64)
        .map(|bytes| {
            let matrix = std::array::from_fn(|index| {
                let offset = index * 4;
                f32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
            });
            corrected_depth(&matrix, original)
        })
        .unwrap_or(original);
    // Replay the original store. The game continues with the same guest
    // registers, condition flags, and unmodified source matrix.
    env.mem
        .write(MutPtr::<u32>::from_bits(regs[0].wrapping_add(0x1c8)), value);
    env.cpu.regs_mut()[Cpu::PC] = STORE + 4;
    if value != original {
        log_once!("[DSes2-projection] corrected the opening finite-far projection row");
    }
    true
}

#[cfg(test)]
mod tests {
    use super::corrected_depth;

    #[test]
    fn correction_is_limited_to_the_original_opening_perspective() {
        let mut matrix: [f32; 16] = [0.0; 16];
        matrix[0] = 1.2;
        matrix[5] = 1.8;
        matrix[10] = -1.004008;
        matrix[11] = -1.0;
        matrix[14] = -0.1002;
        let original = matrix[10].to_bits();
        assert_eq!(corrected_depth(&matrix, original), (-1.0f32).to_bits());
        assert_eq!(corrected_depth(&matrix, 20), 20);
        for (index, replacement) in [(14, -0.2), (12, 1.0), (11, 0.0), (5, f32::NAN)] {
            let mut modified = matrix;
            modified[index] = replacement;
            assert_eq!(corrected_depth(&modified, original), original);
        }
    }
}
