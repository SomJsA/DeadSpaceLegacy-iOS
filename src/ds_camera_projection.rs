/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! Camera aspect/long-view equivalent entry for the original 1.3.34 guest.
//!
//! Guest addresses and historical ledger (same ARMv7 slice, SHA-256
//! `4732db2574300a5407b783c72e0caa6002e961441379cbb86ef5780fa06d36f0`):
//!
//! * `0x0001e838` `GameWorld::GameWorld` derives the displayed landscape
//!   aspect and calls `CameraController::SetAspect`.
//! * `0x0007a464` `CameraController::SetAspect`.
//! * `0x0007a41c`, `0x0007a458`, `0x0007a494`, `0x0007a4d0` are the four
//!   verified `BL m3g::Camera::SetPerspective` call sites.
//! * `0x004da734` `m3g::Camera::SetPerspective(float,float,float,float)`.
//! * `0x004da744` is its `stm sb,{r1,r2,r3}` store (interpreter breakpoint).
//! * `0x004da868` `Camera::UpdateCachedProjectionTransform` builds the cached
//!   matrix with `m00 = cot(fov/2)/aspect`, `m11 = cot(fov/2)`.
//! * `0x0007a0d8` `CameraController::ScreenToWorldSpace` inverts that same
//!   matrix; `0x001a13e4` `Frustum::Frustum` consumes it. Correcting the
//!   stored fov/aspect therefore keeps culling and touch rays in the same
//!   frame geometry.
//!
//! The normal iOS candidate never edits guest instructions:
//!
//! * interpreter build: one BKPT at `0x004da744`, replayed store (opt-in
//!   diagnostic path only);
//! * strict AOT build: a host thunk registered at `0x004da734` in the AOT
//!   dispatch table. The thunk replaces the ten-instruction setter with an
//!   equivalent host store and returns to LR. No AOT artifact, guest byte or
//!   translation record changes.
//!
//! If a future change truly has to modify guest code instead, the ledger above
//! is the address list that must be added to the translation history: the
//! entry, the store, the cached-transform builder and the four call sites. No
//! such change exists in this candidate.

use crate::ds_aspect_policy::{fov_degrees_for_display, ASPECT_TOLERANCE, DEAD_SPACE_BASE_ASPECT};

const ENTRY: u32 = 0x004d_a734;
const SITE: u32 = 0x004d_a744;
const STORE: u32 = 0xe889_000e;
const BKPT: u32 = 0xe120_0070;
const SYMBOL: &str = "__ZN3m3g6Camera14SetPerspectiveEffff";

/// Complete original `m3g::Camera::SetPerspective(float,float,float,float)`.
const EXPECTED: &[u32] = &[
    0xed9d_0a00,
    0xe280_9f5b,
    0xe3a0_c032,
    0xed80_0a5e,
    STORE,
    0xe3a0_2000,
    0xe580_c168,
    0xe5c0_21d0,
    0xf220_0110,
    0xe12f_ff1e,
];

/// Verified `CameraController` call sites. Kept for the ledger and for the
/// interpreter path's reciprocal-aspect guard.
const CAMERA_CONTROLLER_CALLS: [(u32, u32); 4] = [
    (0x0007_a41c, 0xeb11_80c4),
    (0x0007_a458, 0xeb11_80b5),
    (0x0007_a494, 0xeb11_80a6),
    (0x0007_a4d0, 0xeb11_8097),
];

/// Pure store correction. `aspect` is the value the guest passed to
/// `SetPerspective`; `display_aspect` is the Play framebuffer's width-to-height ratio.
/// Returns `(stored_fov_bits, stored_aspect_bits)` only when a correction is
/// needed and the aspect provably belongs to this display.
pub(crate) fn corrected_store(fov: f32, aspect: f32, display_aspect: f32) -> Option<(u32, u32)> {
    if !aspect.is_finite() || !display_aspect.is_finite() || display_aspect <= 0.0 {
        return None;
    }
    let effective = if (aspect - display_aspect).abs() <= ASPECT_TOLERANCE {
        // On the native portrait layout the engine already supplies a
        // vertical field of view for this aspect. Widening it again would
        // distort the established portrait projection.
        if aspect < 1.0 && display_aspect < 1.0 {
            return None;
        }
        display_aspect
    } else if aspect > 0.0 && (aspect.recip() - display_aspect).abs() <= ASPECT_TOLERANCE {
        // The controller can order its screen dimensions largest-first. Only
        // treat this as the same camera when the reciprocal matches the real
        // display; unrelated menu cameras stay untouched.
        display_aspect
    } else {
        return None;
    };
    let widened = fov_degrees_for_display(fov, DEAD_SPACE_BASE_ASPECT, effective)?;
    Some((widened.to_bits(), effective.to_bits()))
}

#[cfg(target_os = "ios")]
mod platform {
    use super::*;
    use crate::cpu::Cpu;
    use crate::mem::{ConstVoidPtr, MutPtr};
    use crate::Environment;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

    static ARMED: AtomicBool = AtomicBool::new(false);
    static CORRECTED: AtomicU64 = AtomicU64::new(0);
    static UNCHANGED: AtomicU64 = AtomicU64::new(0);

    fn word(env: &Environment, at: u32) -> Option<u32> {
        Some(u32::from_le_bytes(
            env.mem
                .get_bytes_fallible(ConstVoidPtr::from_bits(at), 4)?
                .try_into()
                .ok()?,
        ))
    }

    fn read_u32(mem: &crate::mem::Mem, at: u32) -> Option<u32> {
        Some(u32::from_le_bytes(
            mem.get_bytes_fallible(ConstVoidPtr::from_bits(at), 4)?
                .try_into()
                .ok()?,
        ))
    }

    fn write_u32(mem: &mut crate::mem::Mem, at: u32, value: u32) -> bool {
        let Some(bytes) = mem.get_bytes_fallible_mut(ConstVoidPtr::from_bits(at), 4) else {
            return false;
        };
        bytes.copy_from_slice(&value.to_le_bytes());
        true
    }

    fn write_u8(mem: &mut crate::mem::Mem, at: u32, value: u8) -> bool {
        let Some(bytes) = mem.get_bytes_fallible_mut(ConstVoidPtr::from_bits(at), 1) else {
            return false;
        };
        bytes[0] = value;
        true
    }

    fn matches(env: &Environment, entry: Option<u32>) -> bool {
        entry == Some(ENTRY)
            && EXPECTED
                .iter()
                .enumerate()
                .all(|(i, value)| word(env, ENTRY + i as u32 * 4) == Some(*value))
    }

    pub(crate) fn prime(env: &mut Environment) {
        if std::env::var("TOUCHHLE_DS_CAMERA_ASPECT").as_deref() == Ok("0") {
            echo!("[DScamera] disabled by TOUCHHLE_DS_CAMERA_ASPECT=0");
            return;
        }
        if env.bundle.bundle_identifier() != "com.ea.deadspace.bv"
            || env.bundle.bundle_version() != "1.3.34"
        {
            echo!("[DScamera] not the original 1.3.34 bundle; unchanged");
            return;
        }
        if !crate::ios_display::active() {
            echo!("[DScamera] host display not installed; unchanged");
            return;
        }
        let entry = env.bins[0].exported_symbols.get(SYMBOL).copied();
        if !matches(env, entry) {
            echo!("[DScamera] unknown original SetPerspective; unchanged");
            return;
        }
        if !CAMERA_CONTROLLER_CALLS
            .iter()
            .all(|&(address, instruction)| word(env, address) == Some(instruction))
        {
            echo!("[DScamera] unknown original camera controller; unchanged");
            return;
        }
        let display = crate::ios_display::camera_aspect().unwrap_or(0.0);
        #[cfg(not(feature = "cpu-aot-strict"))]
        {
            env.mem.write(MutPtr::<u32>::from_bits(SITE), BKPT);
            env.cpu.note_host_arm_patch(SITE, BKPT);
            env.cpu.invalidate_cache_range(SITE, 4);
            echo!(
                "[DScamera] armed mode=interpreter-breakpoint entry={:#010x} site={:#010x} display_aspect={:.5}",
                ENTRY,
                SITE,
                display
            );
        }
        #[cfg(feature = "cpu-aot-strict")]
        {
            env.dyld.note_aot_camera_replacement(&env.mem, ENTRY);
            echo!(
                "[DScamera] armed mode=strict-aot-host-thunk entry={:#010x} site={:#010x} display_aspect={:.5}",
                ENTRY,
                SITE,
                display
            );
        }
        ARMED.store(true, Ordering::Relaxed);
    }

    pub(crate) fn handle_breakpoint(env: &mut Environment) -> bool {
        if !ARMED.load(Ordering::Relaxed) || env.cpu.regs()[Cpu::PC] != SITE {
            return false;
        }
        let regs = *env.cpu.regs();
        let original_fov_bits = regs[1];
        let original_aspect_bits = regs[2];
        let base = regs[9];
        let expected_base = regs[0].wrapping_add(0x16c);
        let mut stored_fov = original_fov_bits;
        let mut stored_aspect = original_aspect_bits;
        let mut corrected = false;
        if base == expected_base {
            if let Some(display) = crate::ios_display::camera_aspect() {
                if let Some((fov, aspect)) = corrected_store(
                    f32::from_bits(original_fov_bits),
                    f32::from_bits(original_aspect_bits),
                    display,
                ) {
                    stored_fov = fov;
                    stored_aspect = aspect;
                    corrected = true;
                }
            }
        }
        env.mem.write(MutPtr::<u32>::from_bits(base), stored_fov);
        env.mem
            .write(MutPtr::<u32>::from_bits(base + 4), stored_aspect);
        env.mem.write(MutPtr::<u32>::from_bits(base + 8), regs[3]);
        env.cpu.regs_mut()[Cpu::PC] = SITE + 4;
        if corrected {
            let count = CORRECTED.fetch_add(1, Ordering::Relaxed) + 1;
            if count == 1 || count % 1000 == 0 {
                echo!(
                    "[DScamera] fov corrected #{}: {:.3}->{:.3} deg aspect={:.5}->{:.5}",
                    count,
                    f32::from_bits(original_fov_bits),
                    f32::from_bits(stored_fov),
                    f32::from_bits(original_aspect_bits),
                    f32::from_bits(stored_aspect),
                );
            }
        } else {
            let count = UNCHANGED.fetch_add(1, Ordering::Relaxed) + 1;
            if count <= 5 {
                echo!(
                    "[DScamera] store kept #{}: fov={:.4} aspect={:.5} display={:.5}",
                    count,
                    f32::from_bits(original_fov_bits),
                    f32::from_bits(original_aspect_bits),
                    crate::ios_display::camera_aspect().unwrap_or(0.0),
                );
            }
        }
        true
    }

    /// AOT equivalent entry. Returns false only when the guest object pointer
    /// or stack argument is not readable/writable; the caller turns that into a
    /// normal guest fault rather than corrupting host state.
    pub(crate) fn aot_set_perspective(regs: &mut [u32; 16], mem: &mut crate::mem::Mem) -> bool {
        if !ARMED.load(Ordering::Relaxed) {
            return false;
        }
        let this = regs[0];
        let far = match read_u32(mem, regs[13]) {
            Some(bits) => f32::from_bits(bits),
            None => return false,
        };
        let fov = f32::from_bits(regs[1]);
        let aspect = f32::from_bits(regs[2]);
        let near = f32::from_bits(regs[3]);
        let (stored_fov, stored_aspect, corrected) = match crate::ios_display::camera_aspect() {
            Some(display) => match corrected_store(fov, aspect, display) {
                Some((fov_bits, aspect_bits)) => (fov_bits, aspect_bits, true),
                None => (regs[1], regs[2], false),
            },
            None => (regs[1], regs[2], false),
        };
        if !write_u32(mem, this.wrapping_add(0x16c), stored_fov)
            || !write_u32(mem, this.wrapping_add(0x170), stored_aspect)
            || !write_u32(mem, this.wrapping_add(0x174), near.to_bits())
            || !write_u32(mem, this.wrapping_add(0x178), far.to_bits())
            || !write_u32(mem, this.wrapping_add(0x168), 0x32)
            || !write_u8(mem, this.wrapping_add(0x1d0), 0)
        {
            return false;
        }
        regs[9] = this.wrapping_add(0x16c);
        regs[2] = 0;
        regs[12] = 0x32;
        regs[Cpu::PC] = regs[Cpu::LR];
        if corrected {
            let count = CORRECTED.fetch_add(1, Ordering::Relaxed) + 1;
            if count == 1 || count % 1000 == 0 {
                echo!(
                    "[DScamera] aot fov corrected #{}: {:.3}->{:.3} deg aspect={:.5}->{:.5}",
                    count,
                    fov,
                    f32::from_bits(stored_fov),
                    aspect,
                    f32::from_bits(stored_aspect),
                );
            }
        } else {
            let first = UNCHANGED.fetch_add(1, Ordering::Relaxed) == 0;
            if first && crate::ios_display::camera_aspect().is_some_and(|ratio| ratio < 1.0) {
                echo!("[DScamera] aot kept guest fov={fov:.3} aspect={aspect:.5}");
            }
        }
        true
    }
}

#[cfg(target_os = "ios")]
pub(crate) use platform::{aot_set_perspective, handle_breakpoint, prime};

#[cfg(test)]
mod tests {
    use super::corrected_store;
    use crate::ds_aspect_policy::DEAD_SPACE_BASE_ASPECT;

    #[test]
    fn wide_display_store_is_untouched() {
        for aspect in [1.5, 1.6, 1.7778, 2.164] {
            assert_eq!(corrected_store(55.0, aspect, aspect), None, "{aspect}");
        }
    }

    #[test]
    fn narrow_display_widens_and_stores_the_display_aspect() {
        let (fov, aspect) = corrected_store(55.0, 4.0 / 3.0, 4.0 / 3.0).unwrap();
        assert!(f32::from_bits(fov) > 55.0);
        assert_eq!(f32::from_bits(aspect), 4.0 / 3.0);
    }

    #[test]
    fn native_portrait_camera_keeps_its_existing_field_of_view() {
        let portrait = 750.0 / 1334.0;
        assert_eq!(corrected_store(97.827, 375.0 / 667.0, portrait), None);
        assert!(corrected_store(30.922, 667.0 / 375.0, portrait).is_some());
    }

    #[test]
    fn reciprocal_camera_aspect_is_recognized_only_when_it_matches() {
        let display = 2048.0 / 2732.0;
        let (_, aspect) = corrected_store(55.0, 1.0 / display, display).unwrap();
        assert_eq!(f32::from_bits(aspect), display);
        assert_eq!(corrected_store(55.0, 1.7777, display), None);
    }

    #[test]
    fn unrelated_or_invalid_aspects_are_untouched() {
        assert_eq!(corrected_store(55.0, 1.0, DEAD_SPACE_BASE_ASPECT), None);
        assert_eq!(corrected_store(f32::NAN, 1.333, 1.333), None);
        assert_eq!(corrected_store(55.0, f32::NAN, 1.333), None);
        assert_eq!(corrected_store(55.0, 1.333, f32::NAN), None);
    }
}
