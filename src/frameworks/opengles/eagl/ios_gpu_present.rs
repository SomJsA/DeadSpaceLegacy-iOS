/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! Diagnostic GPU transfer from a native EAGL drawable to the UIKit compositor.

use super::{get_renderbuffer_size, EAGLContextHostObject, EAGLRenderingAPI};
use crate::frameworks::core_animation::{gpu_texture_for_present, present_gpu_texture};
use crate::gles::gles11_raw as gl;
use crate::gles::gles11_raw::types::GLuint;
use crate::gles::{GLESContext, GLESImplementation};
use crate::objc::id;
use crate::Environment;

extern "C" {
    fn touchhle_ios_eagl_sharegroup() -> usize;
}

pub(super) fn create_context(
    env: &mut Environment,
    api: EAGLRenderingAPI,
) -> Option<(Box<dyn GLESContext>, usize)> {
    if api != super::kEAGLRenderingAPIOpenGLES1
        || env.bundle.bundle_identifier() != "com.ea.deadspace.bv"
        || env.bundle.bundle_version() != "1.3.34"
        || std::env::var("TOUCHHLE_IOS_GPU_LAYER_PRESENT").as_deref() != Ok("1")
    {
        return None;
    }
    env.on_parent_stack_in_coroutine(|window, _options| {
        let group = {
            let _compositor = window.make_internal_gl_ctx_current();
            unsafe { touchhle_ios_eagl_sharegroup() }
        };
        if group == 0 {
            log_once!("[IOSPerf] GPU layer present unavailable: no native compositor sharegroup");
            return None;
        }
        window.set_share_with_current_context(true);
        let result = GLESImplementation::GLES1Native.construct(window);
        window.set_share_with_current_context(false);
        match result {
            Ok(context) => Some((context, group)),
            Err(error) => {
                log!(
                    "[IOSPerf] GPU layer present unavailable: shared EAGL creation failed: {error}"
                );
                None
            }
        }
    })
}

pub(super) fn copy_to_layer(
    env: &mut Environment,
    context: id,
    drawable: id,
    renderbuffer: GLuint,
) -> bool {
    let host = env.objc.borrow::<EAGLContextHostObject>(context);
    let Some(group) = host.compositor_sharegroup else {
        return false;
    };
    let cached_fbo = host.readback_fbo;
    let _timing = crate::ds_execution_profile::exact_host_scope("<EAGL-gpu-copy>");
    let (width, height) = {
        let Some(mut gles) = super::super::sync_context(
            &mut env.framework_state.opengles,
            &mut env.objc,
            env.window.as_mut().unwrap(),
            env.current_thread,
        ) else {
            return false;
        };
        if unsafe { touchhle_ios_eagl_sharegroup() } != group {
            log_once!("[IOSPerf] GPU layer present unavailable: EAGL sharegroups differ");
            return false;
        }
        unsafe { get_renderbuffer_size(gles.as_mut(), renderbuffer) }
    };
    if width <= 0 || height <= 0 {
        return false;
    }
    let dimensions = (width as u32, height as u32);
    let Some(texture) = gpu_texture_for_present(env, drawable, dimensions) else {
        log_once!("[IOSPerf] GPU layer present unavailable: drawable needs CPU composition");
        return false;
    };
    let mut fbo = cached_fbo.unwrap_or(0);
    let copied = {
        let Some(mut gles) = super::super::sync_context(
            &mut env.framework_state.opengles,
            &mut env.objc,
            env.window.as_mut().unwrap(),
            env.current_thread,
        ) else {
            return false;
        };
        unsafe {
            if gles.IsTexture(texture) == 0 {
                log_once!("[IOSPerf] GPU layer present unavailable: compositor texture not shared");
                return false;
            }
            if fbo == 0 {
                gles.GenFramebuffersOES(1, &mut fbo);
            }
            let (mut previous_fbo, mut previous_unit, mut previous_texture) = (0, 0, 0);
            gles.GetIntegerv(gl::FRAMEBUFFER_BINDING_OES, &mut previous_fbo);
            gles.GetIntegerv(gl::ACTIVE_TEXTURE, &mut previous_unit);
            gles.ActiveTexture(gl::TEXTURE0);
            gles.GetIntegerv(gl::TEXTURE_BINDING_2D, &mut previous_texture);
            gles.BindFramebufferOES(gl::FRAMEBUFFER_OES, fbo);
            gles.FramebufferRenderbufferOES(
                gl::FRAMEBUFFER_OES,
                gl::COLOR_ATTACHMENT0_OES,
                gl::RENDERBUFFER_OES,
                renderbuffer,
            );
            let complete =
                gles.CheckFramebufferStatusOES(gl::FRAMEBUFFER_OES) == gl::FRAMEBUFFER_COMPLETE_OES;
            if complete {
                gles.BindTexture(gl::TEXTURE_2D, texture);
                gles.CopyTexSubImage2D(gl::TEXTURE_2D, 0, 0, 0, 0, 0, width, height);
                // The compositor consumes the texture from a different native context.
                gles.Flush();
            }
            gles.BindFramebufferOES(gl::FRAMEBUFFER_OES, previous_fbo as _);
            gles.BindTexture(gl::TEXTURE_2D, previous_texture as _);
            gles.ActiveTexture(previous_unit as _);
            let error = gles.GetError();
            if !complete || error != gl::NO_ERROR {
                log_once!("[IOSPerf] GPU layer present fallback: complete={complete} gl_error=0x{error:x}");
            }
            complete && error == gl::NO_ERROR
        }
    };
    if fbo != 0 {
        env.objc
            .borrow_mut::<EAGLContextHostObject>(context)
            .readback_fbo = Some(fbo);
    }
    if copied {
        present_gpu_texture(env, drawable, dimensions);
        log_once!("[IOSPerf] GPU layer present active: {width}x{height} shared RGB texture");
    }
    copied
}
