/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! Diagnostic GPU transfer from a native EAGL drawable to the UIKit compositor.

use super::{get_renderbuffer_size, EAGLContextHostObject, EAGLRenderingAPI};
use crate::frameworks::core_animation::ca_eagl_layer::{
    clear_async_surface, poll_async_surface, present_surface, surface_for_present,
};
use crate::frameworks::core_animation::{gpu_texture_for_present, present_gpu_texture};
use crate::gles::gles11_raw as gl;
use crate::gles::gles11_raw::types::GLuint;
use crate::gles::{GLESContext, GLESImplementation};
use crate::ios_surface_present::{
    async_producer_enabled, async_trace_enabled, record_async_busy, DrawableGeneration, FenceProbe,
    Frame, FrameTrace, ProducerFence, Surface,
};
use crate::objc::id;
use crate::Environment;
use std::cell::RefCell;
use std::sync::{atomic::Ordering, OnceLock};
use std::time::{Duration, Instant};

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

pub(super) fn can_resolve_to_layer(env: &Environment, context: id) -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    let host = env.objc.borrow::<EAGLContextHostObject>(context);
    let permitted = *ENABLED.get_or_init(|| {
        super::ios_msaa::permits_layer_resolve(
            std::env::var("TOUCHHLE_IOS_MSAA_LAYER_RESOLVE").as_deref() == Ok("0"),
            |key| std::env::var_os(key).is_some(),
        )
    });
    let count = host.renderbuffer_drawable_bindings.borrow().len();
    let compatible = host.api == super::kEAGLRenderingAPIOpenGLES2
        || host.compositor_sharegroup.is_some();
    let ready = permitted && compatible && !host.layer_resolve_failed
        && !host.surface_present_failed && count == 1 && !async_producer_enabled();
    static FIRST: std::sync::Once = std::sync::Once::new();
    FIRST.call_once(|| log!(
        "[DSmsaa] layer resolve eligible={} api={} bindings={} compatible={} permitted={} clear_depth={} async={}",
        ready, host.api, count, compatible, permitted, super::ios_msaa::clear_requested(), async_producer_enabled()
    ));
    ready
}

pub(super) fn resolve_to_layer(
    env: &mut Environment,
    context: id,
    drawable: id,
    renderbuffer: GLuint,
    frame: u64,
    src: GLuint,
) -> bool {
    let es2 = env.objc.borrow::<EAGLContextHostObject>(context).api
        == super::kEAGLRenderingAPIOpenGLES2;
    let ok = if es2 {
        copy_es2_surface_to_layer(env, context, drawable, renderbuffer, frame, Some(src))
    } else {
        copy_to_layer(env, context, drawable, renderbuffer, frame, Some(src))
    };
    if !ok {
        env.objc.borrow_mut::<EAGLContextHostObject>(context).layer_resolve_failed = true;
        log!("[DSmsaa] frame={} layer resolve failed, using ordinary resolve and copy", frame);
    }
    ok
}

pub(super) fn copy_to_layer(
    env: &mut Environment,
    context: id,
    drawable: id,
    renderbuffer: GLuint,
    gameplay_frame: u64,
    resolve_from: Option<GLuint>,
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
            // Isolate a pre-existing error from a failed cross-context copy.
            let pending = gles.GetError();
            if pending != gl::NO_ERROR {
                static WARN: std::sync::Once = std::sync::Once::new();
                WARN.call_once(|| log!("[IOSPerf] ES1 pre-copy GL error 0x{:x}", pending));
            }
            if gles.IsTexture(texture) == 0 {
                log_once!("[IOSPerf] GPU layer present unavailable: compositor texture not shared");
                return false;
            }
            if fbo == 0 {
                gles.GenFramebuffersOES(1, &mut fbo);
            }
            if let Some(src) = resolve_from {
                let ok = super::ios_msaa::into_texture(
                    gles.as_mut(), src, fbo, texture, super::ios_msaa::clear_requested(),
                );
                if ok {
                    gles.Flush();
                }
                ok
            } else {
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
                let status = gles.CheckFramebufferStatusOES(gl::FRAMEBUFFER_OES);
                let complete = status == gl::FRAMEBUFFER_COMPLETE_OES;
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
                    static WARN: std::sync::Once = std::sync::Once::new();
                    WARN.call_once(|| log!(
                        "[IOSPerf] ES1 GPU layer fallback: size={}x{} fbo=0x{:x} gl_error=0x{:x}",
                        width, height, status, error
                    ));
                }
                complete && error == gl::NO_ERROR
            }
        }
    };
    if fbo != 0 {
        env.objc
            .borrow_mut::<EAGLContextHostObject>(context)
            .readback_fbo = Some(fbo);
    }
    if copied {
        present_gpu_texture(env, drawable, dimensions, gameplay_frame, resolve_from.is_some());
        static ACTIVE: std::sync::Once = std::sync::Once::new();
        ACTIVE.call_once(|| log!("[IOSPerf] ES1 GPU layer active: {}x{} shared RGB texture", width, height));
    }
    copied
}

#[derive(Default)]
struct SurfaceCopyTiming {
    consumer_sync: Duration,
    copy_submit: Duration,
    producer_sync: Duration,
}

#[derive(Default)]
struct SurfaceCopyWindow {
    started: Option<Instant>,
    first_frame: Option<u64>,
    reused: u64,
    allocated: u64,
    timing: SurfaceCopyTiming,
}

impl SurfaceCopyWindow {
    fn record(&mut self, frame: u64, reused: bool, timing: SurfaceCopyTiming, now: Instant) {
        let first_frame = *self.first_frame.get_or_insert(frame);
        if reused {
            self.reused += 1;
        } else {
            self.allocated += 1;
        }
        self.timing.consumer_sync += timing.consumer_sync;
        self.timing.copy_submit += timing.copy_submit;
        self.timing.producer_sync += timing.producer_sync;
        let elapsed = now.saturating_duration_since(*self.started.get_or_insert(now));
        if elapsed >= Duration::from_secs(2) {
            log!(
                "[IOSPerf] IOSurface stages first_frame={first_frame} last_frame={frame} window_ms={:.3} frames={} surface_allocations={} surface_reuses={} consumer_sync_calls={} consumer_sync_ms={:.3} copy_submit_ms={:.3} producer_sync_ms={:.3}",
                elapsed.as_secs_f64() * 1000.0,
                self.allocated + self.reused,
                self.allocated,
                self.reused,
                self.reused,
                self.timing.consumer_sync.as_secs_f64() * 1000.0,
                self.timing.copy_submit.as_secs_f64() * 1000.0,
                self.timing.producer_sync.as_secs_f64() * 1000.0,
            );
            *self = Self {
                started: Some(now),
                ..Self::default()
            };
        }
    }
}

thread_local! {
    // Separate from the general profiler's top-symbol rows, where a short
    // submission or sync can be omitted when larger calls fill the window.
    static SURFACE_COPY_WINDOW: RefCell<SurfaceCopyWindow> = RefCell::new(SurfaceCopyWindow::default());
}

fn time_surface_operation(profile: bool, operation: impl FnOnce()) -> Duration {
    let started = profile.then(Instant::now);
    operation();
    started.map_or(Duration::ZERO, |start| start.elapsed())
}

fn time_surface_finish(profile: bool, producer: bool, finish: impl FnOnce()) -> Duration {
    let probe = if profile {
        FenceProbe::begin(producer)
    } else {
        None
    };
    let elapsed = time_surface_operation(profile, finish);
    if let Some(probe) = probe {
        probe.after_existing_finish();
    }
    elapsed
}

/// Publish an already-rendered IOSurface through the ordinary CA layer.
pub(super) fn publish_live_sealed_surface(
    env: &mut Environment,
    context: id,
    drawable: id,
    renderbuffer: GLuint,
    guest_frame: u64,
) -> bool {
    use crate::ios_surface_present::{complete_live_direct_composition, seal_live_direct_frame};
    if async_producer_enabled() || surface_for_present(env, drawable).is_err() {
        return false;
    }
    let Some(sealed) = seal_live_direct_frame(context.to_bits(), drawable.to_bits(), renderbuffer, guest_frame) else {
        return false;
    };
    let texture = {
        let _compositor = env.window.as_mut().unwrap().make_internal_gl_ctx_current();
        sealed.consumer_texture()
    };
    match texture {
        Ok(texture) => {
            present_surface(
                env,
                drawable,
                Frame {
                    surface: sealed.surface,
                    dimensions: sealed.dimensions,
                    texture,
                    trace: None,
                    guest_frame: 0,
                    msaa_resolved: false,
                },
            );
            true
        }
        Err(status) => {
            log!("[IOSPerf] IOSurface publish event=consumer-import-failed cv_status={status}");
            // The caller may use legacy presentation only after
            // live_direct_before_present confirms the color is materialized.
            complete_live_direct_composition();
            false
        }
    }
}

/// Copy the resolved GLES2 renderbuffer into storage sampled by the GLES1
/// compositor, keeping the normal CALayer tree and all overlay passes.
pub(super) fn copy_es2_surface_to_layer(
    env: &mut Environment,
    context: id,
    drawable: id,
    renderbuffer: GLuint,
    gameplay_frame: u64,
    resolve_from: Option<GLuint>,
) -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    if !*ENABLED.get_or_init(|| std::env::var("TOUCHHLE_IOS_SURFACE_PRESENT").as_deref() == Ok("1"))
        || env.bundle.bundle_identifier() != "com.ea.deadspace.bv"
        || env.bundle.bundle_version() != "1.3.34"
    {
        return false;
    }
    let host = env.objc.borrow::<EAGLContextHostObject>(context);
    if host.api != super::kEAGLRenderingAPIOpenGLES2 || host.surface_present_failed {
        return false;
    }
    let mut fbo = host.readback_fbo.unwrap_or(0);
    let Ok(previous) = surface_for_present(env, drawable) else {
        clear_async_surface(env, drawable);
        return false;
    };
    let _timing = crate::ds_execution_profile::exact_host_scope("<EAGL-IOSurface-copy>");
    let dimensions = {
        let Some(mut gles) = super::super::sync_context(
            &mut env.framework_state.opengles,
            &mut env.objc,
            env.window.as_mut().unwrap(),
            env.current_thread,
        ) else {
            return false;
        };
        let (width, height) = unsafe { get_renderbuffer_size(gles.as_mut(), renderbuffer) };
        if width <= 0 || height <= 0 {
            return false;
        }
        (width as u32, height as u32)
    };
    let mut async_copy = false;
    let mut retired = None;
    let async_enabled = async_producer_enabled();
    if async_enabled {
        if let Some(generation) = DrawableGeneration::current(drawable, context, dimensions) {
            if env
                .framework_state
                .core_animation
                .async_surfaces
                .prepare(generation)
            {
                if !poll_async_surface(env, drawable, false) {
                    return false;
                }
                let queue = &mut env.framework_state.core_animation.async_surfaces;
                if queue.is_pending() {
                    log_once!("[IOSPerf] IOSurface async backpressure: retaining front frame");
                    record_async_busy();
                    if async_trace_enabled() {
                        let pending_id = queue.pending_frame().map_or(0, Frame::trace_id);
                        let retained_id = surface_for_present(env, drawable)
                            .ok()
                            .flatten()
                            .as_ref()
                            .map_or(0, Frame::trace_id);
                        let guest_present = crate::window::DS_FRAME_COUNTER.load(Ordering::Relaxed);
                        log!(
                            "[IOSPerf] IOSurface async event=drop reason=busy \
                             guest_present={guest_present} pending_frame={pending_id} \
                             retained_frame={retained_id}"
                        );
                    }
                    return true;
                }
                async_copy = queue.key() == Some(generation);
                if async_copy {
                    retired = queue.take_spare();
                }
            }
        } else {
            clear_async_surface(env, drawable);
        }
    }
    let recyclable = if async_copy {
        // The front may still be drawn by a timer, even when the producer
        // gets ahead. Only the slot retired by promotion can be overwritten.
        retired
    } else {
        previous.filter(|frame| {
            frame.dimensions == dimensions && frame.surface.can_recycle_for_producer()
        })
    };
    let reused = recyclable.is_some();
    let profile = crate::ds_execution_profile::enabled();
    let mut timing = SurfaceCopyTiming::default();
    let result = (|| {
        let surface = match &recyclable {
            Some(frame) => frame.surface.clone(),
            None => Surface::new(dimensions).ok_or("pixel buffer allocation".to_owned())?,
        };
        let texture = {
            let mut compositor = env.window.as_mut().unwrap().make_internal_gl_ctx_current();
            if profile {
                crate::ios_surface_present::log_sync_support_once(false);
            }
            if reused {
                if async_enabled && !surface.consumer_is_current() {
                    return Err("consumer context changed before recycling".to_owned());
                }
                // The last composite may still be sampling the surface.
                timing.consumer_sync =
                    time_surface_finish(profile, false, || unsafe { compositor.Finish() });
            }
            surface
                .texture(false)
                .map_err(|status| format!("GLES1 texture cache status {status}"))?
        };
        let Some(mut gles) = super::super::sync_context(
            &mut env.framework_state.opengles,
            &mut env.objc,
            env.window.as_mut().unwrap(),
            env.current_thread,
        ) else {
            return Err("lost GLES2 context".to_owned());
        };
        if profile {
            crate::ios_surface_present::log_sync_support_once(true);
        }
        let producer_texture = surface
            .texture(true)
            .map_err(|status| format!("GLES2 texture cache status {status}"))?;
        if fbo == 0 {
            unsafe { gles.GenFramebuffersOES(1, &mut fbo) };
        }
        if fbo == 0 {
            return Err("source framebuffer allocation".to_owned());
        }
        let mut fence = None;
        unsafe {
            if let Some(src) = resolve_from {
                let ok = super::ios_msaa::into_texture(
                    gles.as_mut(), src, fbo, producer_texture.get(), super::ios_msaa::clear_requested(),
                );
                if !ok {
                    return Err("MSAA resolve to IOSurface texture".to_owned());
                }
            } else {
                let (mut previous_fbo, mut previous_binding) = (0, 0);
                gles.GetIntegerv(gl::FRAMEBUFFER_BINDING_OES, &mut previous_fbo);
                gles.GetIntegerv(gl::TEXTURE_BINDING_2D, &mut previous_binding);
                gles.BindFramebufferOES(gl::FRAMEBUFFER_OES, fbo);
                gles.FramebufferRenderbufferOES(
                    gl::FRAMEBUFFER_OES,
                    gl::COLOR_ATTACHMENT0_OES,
                    gl::RENDERBUFFER_OES,
                    renderbuffer,
                );
                let status = gles.CheckFramebufferStatusOES(gl::FRAMEBUFFER_OES);
                if status == gl::FRAMEBUFFER_COMPLETE_OES {
                    gles.BindTexture(gl::TEXTURE_2D, producer_texture.get());
                    // This is the wall time to return from the submission call.
                    // The driver can do part of the wait before this call returns.
                    timing.copy_submit = time_surface_operation(profile, || {
                        gles.CopyTexSubImage2D(
                            gl::TEXTURE_2D,
                            0,
                            0,
                            0,
                            0,
                            0,
                            dimensions.0 as _,
                            dimensions.1 as _,
                        );
                    });
                }
                gles.BindFramebufferOES(gl::FRAMEBUFFER_OES, previous_fbo as _);
                gles.BindTexture(gl::TEXTURE_2D, previous_binding as _);
                let error = gles.GetError();
                if status != gl::FRAMEBUFFER_COMPLETE_OES || error != gl::NO_ERROR {
                    if async_copy && status == gl::FRAMEBUFFER_COMPLETE_OES {
                        // A failed copy can still have queued work. Retire this
                        // slot only after the GLES2 commands are complete.
                        gles.Finish();
                    }
                    return Err(format!(
                        "source FBO 0x{status:x}, GPU copy error 0x{error:x}"
                    ));
                }
            }
            if async_copy {
                fence = ProducerFence::create(&surface);
            }
            // Distinct EAGL sharegroups never wait on each other's fences.
            // Without a producer fence, complete the write before publishing.
            if fence.is_none() {
                timing.producer_sync = time_surface_finish(profile, true, || gles.Finish());
            }
        }
        Ok((
            Frame {
                surface,
                dimensions,
                texture,
                trace: None,
                // A completed copy carries the same guest identity whether it
                // publishes immediately or waits for an asynchronous fence.
                guest_frame: gameplay_frame,
                msaa_resolved: resolve_from.is_some(),
            },
            fence,
        ))
    })();
    let host = env.objc.borrow_mut::<EAGLContextHostObject>(context);
    if fbo != 0 {
        host.readback_fbo = Some(fbo);
    }
    match result {
        Ok((mut frame, fence)) => {
            let now = Instant::now();
            let guest_present = crate::window::DS_FRAME_COUNTER.load(Ordering::Relaxed);
            frame.trace = FrameTrace::begin(guest_present, now, fence.is_some());
            if let Some(fence) = fence {
                env.framework_state
                    .core_animation
                    .async_surfaces
                    .submit(fence, frame, now);
                log_once!("[IOSPerf] IOSurface async producer active (two slots, synchronous consumer reuse)");
            } else {
                if async_copy {
                    env.framework_state.core_animation.async_surfaces.disable();
                    log!("[IOSPerf] IOSurface async fallback: unavailable producer fence");
                }
                if let Some(trace) = &frame.trace {
                    trace.promoted(now);
                }
                present_surface(env, drawable, frame);
            }
            if profile {
                let frame = crate::window::DS_FRAME_COUNTER.load(Ordering::Relaxed);
                SURFACE_COPY_WINDOW.with(|window| {
                    window
                        .borrow_mut()
                        .record(frame, reused, timing, Instant::now())
                });
            }
            log_once!("[IOSPerf] IOSurface GLES2 to GLES1 compositor active");
            true
        }
        Err(error) => {
            if async_copy {
                env.framework_state.core_animation.async_surfaces.disable();
            } else if resolve_from.is_none() {
                host.surface_present_failed = true;
            }
            log!("[IOSPerf] IOSurface compositor fallback: {}", error);
            false
        }
    }
}
