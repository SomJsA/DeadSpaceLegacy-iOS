/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! Resolve an existing Apple multisample color buffer into the compositor's
//! single-sample texture. Never replace the guest draw attachment.

use crate::gles::{gles11_raw as gl, GLES};

const READ: u32 = 0x8ca8;
const DRAW: u32 = 0x8ca9;
const READ_BINDING: u32 = 0x8caa;

// CLEAR_DEPTH is enabled by the iOS game profile. It is a post-resolve
// operation on the multisample source, not a read of the resolved drawable.
pub(super) fn permits_layer_resolve(opt_out: bool, set: impl Fn(&str) -> bool) -> bool {
    !opt_out
        && ![
            "TOUCHHLE_DUMP_FRAMES",
            "TOUCHHLE_DS_DUMP_FRAMES",
            "TOUCHHLE_DS_DUMP_AT_PRESENT",
            "TOUCHHLE_DS_DUMP_FBO_DIR",
            "TOUCHHLE_DS_MSAA_PROBE",
            "TOUCHHLE_DS_DEPTH_PROBE",
            "TOUCHHLE_DS_PIXEL_TRACE_TRIGGER_DARK",
            "TOUCHHLE_DS_PIXEL_TRACE_TRIGGER_BRIGHT",
            "TOUCHHLE_DS_PIXEL_TRACE_TRIGGER_FRAME_DARK",
        ]
        .iter()
        .any(|key| set(key))
}

pub(super) fn clear_requested() -> bool {
    static CLEAR: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *CLEAR.get_or_init(|| std::env::var_os("TOUCHHLE_DS_MSAA_CLEAR_DEPTH").is_some())
}

unsafe fn clear_source_depth(gles: &mut dyn GLES, src: u32) {
    gles.BindFramebufferOES(gl::FRAMEBUFFER_OES, src);
    let mut mask = 0;
    gles.GetBooleanv(gl::DEPTH_WRITEMASK, &mut mask);
    gles.DepthMask(gl::TRUE);
    gles.ClearDepthf(1.0);
    gles.Clear(gl::DEPTH_BUFFER_BIT);
    gles.DepthMask(mask);
}

pub(super) unsafe fn full_resolve(gles: &mut dyn GLES, src: u32, dst: u32) {
    resolve_color(gles, src, dst);
    if clear_requested() {
        clear_source_depth(gles, src);
    }
}

unsafe fn resolve_color(gles: &mut dyn GLES, src: u32, dst: u32) {
    // APPLE_framebuffer_multisample applies the guest scissor to a resolve.
    // Presentation needs the entire drawing, even after a clipped HUD draw.
    let clipped = gles.IsEnabled(gl::SCISSOR_TEST) != 0;
    if clipped {
        gles.Disable(gl::SCISSOR_TEST);
    }
    gles.BindFramebufferOES(READ, src);
    gles.BindFramebufferOES(DRAW, dst);
    gles.ResolveMultisampleFramebufferAPPLE();
    if clipped {
        gles.Enable(gl::SCISSOR_TEST);
    }
}

/// The scratch FBO is private to EAGL, with no depth/stencil attachment.
/// A failed attempt leaves the source intact for the ordinary resolve + copy.
pub(super) unsafe fn into_texture(
    gles: &mut dyn GLES,
    src: u32,
    scratch: u32,
    texture: u32,
    clear_depth: bool,
) -> bool {
    if src == 0 || scratch == 0 || scratch == src || texture == 0 {
        return false;
    }
    let pending = gles.GetError();
    if pending != gl::NO_ERROR {
        static WARN: std::sync::Once = std::sync::Once::new();
        WARN.call_once(|| log!("[DSmsaa] pending GL error before resolve: 0x{:x}", pending));
    }
    let (mut previous_read, mut previous_draw) = (0, 0);
    gles.GetIntegerv(READ_BINDING, &mut previous_read);
    gles.GetIntegerv(gl::FRAMEBUFFER_BINDING_OES, &mut previous_draw);
    if gles.GetError() != gl::NO_ERROR {
        return false;
    }
    gles.BindFramebufferOES(gl::FRAMEBUFFER_OES, scratch);
    if gles.GetError() != gl::NO_ERROR {
        return false;
    }
    gles.FramebufferTexture2DOES(
        gl::FRAMEBUFFER_OES,
        gl::COLOR_ATTACHMENT0_OES,
        gl::TEXTURE_2D,
        texture,
        0,
    );
    let status = gles.CheckFramebufferStatusOES(gl::FRAMEBUFFER_OES);
    let ready = gles.GetError() == gl::NO_ERROR && status == gl::FRAMEBUFFER_COMPLETE_OES;
    let mut resolve_error = gl::NO_ERROR;
    if ready {
        resolve_color(gles, src, scratch);
        resolve_error = gles.GetError();
        if clear_depth && resolve_error == gl::NO_ERROR {
            clear_source_depth(gles, src);
        }
    }
    // Break the reference before the IOSurface is recycled. Do not retain
    // a shared texture in this context across frame or layer changes.
    gles.BindFramebufferOES(gl::FRAMEBUFFER_OES, scratch);
    gles.FramebufferTexture2DOES(
        gl::FRAMEBUFFER_OES,
        gl::COLOR_ATTACHMENT0_OES,
        gl::TEXTURE_2D,
        0,
        0,
    );
    gles.BindFramebufferOES(READ, previous_read as _);
    gles.BindFramebufferOES(DRAW, previous_draw as _);
    let restore_error = gles.GetError();
    let error = if resolve_error != gl::NO_ERROR {
        resolve_error
    } else {
        restore_error
    };
    if !ready || error != gl::NO_ERROR {
        log!(
            "[DSmsaa] layer resolve unavailable fbo_status=0x{:x} error=0x{:x}",
            status,
            error
        );
        return false;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Driver {
        read: u32,
        draw: u32,
        texture: u32,
        incomplete: bool,
        fail_resolve: bool,
        clipped: bool,
        error: u32,
        resolves: Vec<(u32, u32, u32)>,
        depth_mask: u8,
        cleared: Vec<u32>,
    }

    #[allow(non_snake_case)]
    impl GLES for Driver {
        unsafe fn GetIntegerv(&mut self, key: u32, p: *mut i32) {
            *p = match key {
                READ_BINDING => self.read,
                gl::FRAMEBUFFER_BINDING_OES => self.draw,
                _ => panic!("unexpected query"),
            } as i32;
        }
        unsafe fn IsEnabled(&mut self, cap: u32) -> u8 {
            assert_eq!(cap, gl::SCISSOR_TEST);
            self.clipped as u8
        }
        unsafe fn Enable(&mut self, cap: u32) {
            assert_eq!(cap, gl::SCISSOR_TEST);
            self.clipped = true;
        }
        unsafe fn Disable(&mut self, cap: u32) {
            assert_eq!(cap, gl::SCISSOR_TEST);
            self.clipped = false;
        }
        unsafe fn BindFramebufferOES(&mut self, target: u32, name: u32) {
            match target {
                READ => self.read = name,
                DRAW => self.draw = name,
                gl::FRAMEBUFFER_OES => {
                    self.read = name;
                    self.draw = name;
                }
                _ => panic!("unknown target"),
            }
        }
        unsafe fn FramebufferTexture2DOES(
            &mut self,
            target: u32,
            attachment: u32,
            kind: u32,
            name: u32,
            level: i32,
        ) {
            assert_eq!(self.draw, 9);
            assert_eq!(
                (target, attachment, kind, level),
                (
                    gl::FRAMEBUFFER_OES,
                    gl::COLOR_ATTACHMENT0_OES,
                    gl::TEXTURE_2D,
                    0
                )
            );
            self.texture = name;
        }
        unsafe fn CheckFramebufferStatusOES(&mut self, _: u32) -> u32 {
            if self.incomplete {
                0x8cd6
            } else {
                gl::FRAMEBUFFER_COMPLETE_OES
            }
        }
        unsafe fn ResolveMultisampleFramebufferAPPLE(&mut self) {
            assert!(!self.clipped);
            self.resolves.push((self.read, self.draw, self.texture));
            if self.fail_resolve {
                self.error = 0x502;
            }
        }
        unsafe fn GetBooleanv(&mut self, key: u32, p: *mut u8) {
            assert_eq!(key, gl::DEPTH_WRITEMASK);
            *p = self.depth_mask;
        }
        unsafe fn DepthMask(&mut self, flag: u8) {
            self.depth_mask = flag;
        }
        unsafe fn ClearDepthf(&mut self, depth: f32) {
            assert_eq!(depth, 1.0);
        }
        unsafe fn Clear(&mut self, mask: u32) {
            assert_eq!(mask, gl::DEPTH_BUFFER_BIT);
            assert_eq!(self.depth_mask, gl::TRUE);
            assert_eq!(self.resolves.last().unwrap().0, self.draw);
            self.cleared.push(self.draw);
        }
        unsafe fn GetError(&mut self) -> u32 {
            std::mem::take(&mut self.error)
        }
    }

    #[test]
    fn mobile_depth_default_is_not_a_probe() {
        let mobile = |name: &str| name == "TOUCHHLE_DS_MSAA_CLEAR_DEPTH";
        assert!(permits_layer_resolve(false, mobile));
        assert!(!permits_layer_resolve(true, mobile));
        for key in [
            "TOUCHHLE_DS_MSAA_PROBE",
            "TOUCHHLE_DUMP_FRAMES",
            "TOUCHHLE_DS_DEPTH_PROBE",
        ] {
            assert!(!permits_layer_resolve(false, |name| mobile(name) || name == key));
        }
    }

    #[test]
    fn only_clear_source_depth_after_resolve_and_restore_mask() {
        for mask in [gl::TRUE, gl::FALSE] {
            for clear in [true, false] {
                let mut gl = Driver {
                    read: 1,
                    draw: 2,
                    clipped: true,
                    depth_mask: mask,
                    ..Default::default()
                };
                assert!(unsafe { into_texture(&mut gl, 7, 9, 11, clear) });
                assert_eq!(gl.cleared, if clear { vec![7] } else { vec![] });
                assert_eq!(
                    (gl.read, gl.draw, gl.texture, gl.clipped, gl.depth_mask),
                    (1, 2, 0, true, mask)
                );
            }
        }
    }

    #[test]
    fn resolves_into_texture_and_restores_split_bindings() {
        for clipped in [true, false] {
            let mut gl = Driver {
                read: 1,
                draw: 2,
                clipped,
                ..Default::default()
            };
            assert!(unsafe { into_texture(&mut gl, 7, 9, 11, true) });
            assert_eq!(gl.resolves, [(7, 9, 11)]);
            assert_eq!(
                (gl.read, gl.draw, gl.texture, gl.clipped),
                (1, 2, 0, clipped)
            );
        }
    }

    #[test]
    fn reject_incomplete_or_invalid_target_and_allow_same_frame_retry() {
        for incomplete in [true, false] {
            let mut gl = Driver {
                read: 1,
                draw: 2,
                clipped: true,
                incomplete,
                fail_resolve: true,
                ..Default::default()
            };
            assert!(!unsafe { into_texture(&mut gl, 7, 9, 11, true) });
            assert_eq!(gl.resolves.len(), if incomplete { 0 } else { 1 });
            assert!(gl.cleared.is_empty());
            assert_eq!(
                (gl.read, gl.draw, gl.texture, gl.clipped, gl.error),
                (1, 2, 0, true, 0)
            );
            gl.fail_resolve = false;
            unsafe {
                full_resolve(&mut gl, 7, 10);
            }
            assert_eq!(gl.resolves.last(), Some(&(7, 10, 0)));
            assert!(gl.clipped);
        }
    }

    #[test]
    fn reject_zero_or_alias_before_binding() {
        let mut gl = Driver::default();
        for (src, dst, tex) in [(0, 9, 11), (7, 0, 11), (7, 7, 11), (7, 9, 0)] {
            assert!(!unsafe { into_texture(&mut gl, src, dst, tex, false) });
        }
        assert!(gl.resolves.is_empty());
    }
}
