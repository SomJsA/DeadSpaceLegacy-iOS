/* This Source Code Form is subject to the Mozilla Public License, v. 2.0. */

use std::cell::Cell;
use std::ffi::c_void;
use std::num::NonZeroU32;
use std::ptr::NonNull;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Once, OnceLock};
use std::time::Instant;

use crate::ios_surface_queue::SurfaceQueue;
use crate::objc::id;

extern "C" {
    fn touchhle_ios_surface_create(width: u32, height: u32) -> *mut c_void;
    fn touchhle_ios_surface_release(surface: *mut c_void);
    fn touchhle_ios_surface_texture(surface: *mut c_void, producer: bool, status: *mut i32) -> u32;
    fn touchhle_ios_surface_sync_support(
        producer: bool,
        advertised: *mut bool,
        fence_sync: *mut bool,
        client_wait_sync: *mut bool,
        delete_sync: *mut bool,
    ) -> bool;
    fn touchhle_ios_surface_sync_probe_begin(
        producer: bool,
        context: *mut *mut c_void,
        fence: *mut *mut c_void,
        wait: *mut u32,
    ) -> bool;
    fn touchhle_ios_surface_sync_probe_end(
        context: *mut c_void,
        fence: *mut c_void,
        wait: *mut u32,
    ) -> bool;
    fn touchhle_ios_surface_producer_fence_create(surface: *mut c_void) -> *mut c_void;
    fn touchhle_ios_surface_producer_fence_poll(fence: *mut c_void) -> u32;
    fn touchhle_ios_surface_producer_fence_release(fence: *mut c_void);
    fn touchhle_ios_surface_consumer_is_current(surface: *mut c_void) -> bool;
    fn touchhle_ios_surface_finish_previous_consumer(surface: *mut c_void) -> bool;
    fn touchhle_ios_surface_current_context() -> usize;
    fn touchhle_ios_surface_async_foreground() -> bool;
    fn touchhle_ios_surface_context_trusted() -> bool;
}

static GL_CONTEXT_UNTRUSTED: AtomicBool = AtomicBool::new(false);

fn mark_context_untrusted() {
    GL_CONTEXT_UNTRUSTED.store(true, Ordering::Relaxed);
}

/// Only the experimental native bridge can set this latch. No GL entry may
/// rely on SDL's cached selection once restoring the actual context failed.
pub(crate) fn gl_context_trusted() -> bool {
    !GL_CONTEXT_UNTRUSTED.load(Ordering::Relaxed)
}

/// Reports native capability once per role, with the expected context current.
pub(crate) fn log_sync_support_once(producer: bool) {
    static PRODUCER: Once = Once::new();
    static CONSUMER: Once = Once::new();
    let (once, role, api) = if producer {
        (&PRODUCER, "producer", "GLES2")
    } else {
        (&CONSUMER, "consumer", "GLES1")
    };
    once.call_once(|| {
        let [mut advertised, mut fence_sync, mut client_wait_sync, mut delete_sync] = [false; 4];
        let context_matches_api = unsafe {
            touchhle_ios_surface_sync_support(
                producer,
                &mut advertised,
                &mut fence_sync,
                &mut client_wait_sync,
                &mut delete_sync,
            )
        };
        log!(
            "[IOSPerf] IOSurface sync support role={role} api={api} \
             context_matches_api={context_matches_api} GL_APPLE_sync={advertised} \
             glFenceSyncAPPLE={fence_sync} glClientWaitSyncAPPLE={client_wait_sync} \
             glDeleteSyncAPPLE={delete_sync}"
        );
    });
}

pub(crate) struct FenceProbe {
    role: &'static str,
    api: &'static str,
    context: *mut c_void,
    fence: NonNull<c_void>,
    initial_wait: u32,
}

impl FenceProbe {
    pub(crate) fn begin(producer: bool) -> Option<Self> {
        static ENABLED: OnceLock<bool> = OnceLock::new();
        if !*ENABLED
            .get_or_init(|| std::env::var("TOUCHHLE_IOS_SURFACE_FENCE_PROBE").as_deref() == Ok("1"))
        {
            return None;
        }
        static PRODUCER: Once = Once::new();
        static CONSUMER: Once = Once::new();
        let (once, role, api) = if producer {
            (&PRODUCER, "producer", "GLES2")
        } else {
            (&CONSUMER, "consumer", "GLES1")
        };
        let mut probe = None;
        once.call_once(|| {
            let mut context = std::ptr::null_mut();
            let mut fence = std::ptr::null_mut();
            let mut initial_wait = 0;
            let supported = unsafe {
                touchhle_ios_surface_sync_probe_begin(
                    producer,
                    &mut context,
                    &mut fence,
                    &mut initial_wait,
                )
            };
            if let Some(fence) = NonNull::new(fence) {
                probe = Some(Self {
                    role,
                    api,
                    context,
                    fence,
                    initial_wait,
                });
            } else {
                log!(
                    "[IOSPerf] IOSurface fence probe role={role} api={api} \
                     supported={supported} created=false"
                );
            }
        });
        probe
    }

    pub(crate) fn after_existing_finish(self) {
        let mut final_wait = 0;
        let delete_called = unsafe {
            touchhle_ios_surface_sync_probe_end(self.context, self.fence.as_ptr(), &mut final_wait)
        };
        log!(
            "[IOSPerf] IOSurface fence probe role={} api={} supported=true created=true \
             initial_wait={:#06x} after_existing_finish={final_wait:#06x} \
             context_unchanged={delete_called} delete_called={delete_called}",
            self.role,
            self.api,
            self.initial_wait
        );
    }
}

pub(crate) struct Surface(NonNull<c_void>);

impl Surface {
    pub(crate) fn new(dimensions: (u32, u32)) -> Option<Rc<Self>> {
        NonNull::new(unsafe { touchhle_ios_surface_create(dimensions.0, dimensions.1) })
            .map(|surface| Rc::new(Self(surface)))
    }

    /// The requested GLES context must be current.
    pub(crate) fn texture(&self, producer: bool) -> Result<NonZeroU32, i32> {
        let mut status = 0;
        let name = unsafe { touchhle_ios_surface_texture(self.0.as_ptr(), producer, &mut status) };
        NonZeroU32::new(name).ok_or(status)
    }

    pub(crate) fn consumer_is_current(&self) -> bool {
        unsafe { touchhle_ios_surface_consumer_is_current(self.0.as_ptr()) }
    }

    pub(crate) fn rebind_consumer(&self) -> Option<NonZeroU32> {
        let finished = unsafe { touchhle_ios_surface_finish_previous_consumer(self.0.as_ptr()) };
        if !finished {
            if !unsafe { touchhle_ios_surface_context_trusted() } {
                mark_context_untrusted();
            }
            return None;
        }
        self.texture(false).ok()
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        unsafe { touchhle_ios_surface_release(self.0.as_ptr()) };
    }
}

#[derive(Clone)]
pub(crate) struct Frame {
    pub(crate) surface: Rc<Surface>,
    pub(crate) dimensions: (u32, u32),
    pub(crate) texture: NonZeroU32,
    pub(crate) trace: Option<Rc<FrameTrace>>,
}

pub(crate) struct FrameTrace {
    id: u64,
    submitted: Instant,
    promoted: Cell<Option<Instant>>,
    consumed: Cell<bool>,
}

impl FrameTrace {
    pub(crate) fn begin(guest_present: u64, submitted: Instant, queued: bool) -> Option<Rc<Self>> {
        if !async_trace_enabled() {
            return None;
        }
        static NEXT_FRAME: AtomicU64 = AtomicU64::new(1);
        let id = NEXT_FRAME.fetch_add(1, Ordering::Relaxed);
        let state = if queued { "queued" } else { "synchronous" };
        log!("[IOSPerf] IOSurface async frame={id} event={state} guest_present={guest_present}");
        Some(Rc::new(Self {
            id,
            submitted,
            promoted: Cell::new(None),
            consumed: Cell::new(false),
        }))
    }

    pub(crate) fn promoted(&self, now: Instant) {
        if self.promoted.replace(Some(now)).is_none() {
            log!(
                "[IOSPerf] IOSurface async frame={} event=promoted submit_to_promote_us={}",
                self.id,
                now.saturating_duration_since(self.submitted).as_micros()
            );
        }
    }

    pub(crate) fn consumed(&self, now: Instant) {
        let Some(promoted) = self.promoted.get() else {
            return;
        };
        if !self.consumed.replace(true) {
            log!(
                "[IOSPerf] IOSurface async frame={} event=first_compositor_draw \
                 submit_to_draw_us={} promote_to_draw_us={}",
                self.id,
                now.saturating_duration_since(self.submitted).as_micros(),
                now.saturating_duration_since(promoted).as_micros(),
            );
        }
    }

    pub(crate) fn dropped(&self, now: Instant, reason: &str) {
        log!(
            "[IOSPerf] IOSurface async frame={} event=drop reason={reason} pending_us={}",
            self.id,
            now.saturating_duration_since(self.submitted).as_micros(),
        );
    }
}

impl Frame {
    pub(crate) fn trace_id(&self) -> u64 {
        self.trace.as_ref().map_or(0, |trace| trace.id)
    }
}

pub(crate) fn async_trace_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    async_producer_enabled()
        && *ENABLED
            .get_or_init(|| std::env::var("TOUCHHLE_IOS_SURFACE_ASYNC_TRACE").as_deref() == Ok("1"))
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct DrawableGeneration {
    pub(crate) drawable: id,
    pub(crate) context: id,
    pub(crate) native_context: usize,
    pub(crate) dimensions: (u32, u32),
}

impl DrawableGeneration {
    pub(crate) fn current(drawable: id, context: id, dimensions: (u32, u32)) -> Option<Self> {
        let native_context = unsafe { touchhle_ios_surface_current_context() };
        (native_context != 0).then_some(Self {
            drawable,
            context,
            native_context,
            dimensions,
        })
    }
}

pub(crate) type AsyncSurfaces = SurfaceQueue<DrawableGeneration, ProducerFence, Frame>;

pub(crate) fn async_producer_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        std::env::var("TOUCHHLE_IOS_SURFACE_ASYNC_PRODUCER").as_deref() == Ok("1")
            && std::env::var("TOUCHHLE_IOS_PRESENT_DRIVEN_COMPOSITE").as_deref() != Ok("1")
    })
}

pub(crate) fn async_foreground() -> bool {
    unsafe { touchhle_ios_surface_async_foreground() }
}

pub(crate) struct ProducerFence(NonNull<c_void>);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum FenceFailure {
    Wait,
    Rebound,
    Untrusted,
}

impl ProducerFence {
    pub(crate) fn create(surface: &Surface) -> Option<Self> {
        NonNull::new(unsafe { touchhle_ios_surface_producer_fence_create(surface.0.as_ptr()) })
            .map(Self)
    }

    pub(crate) fn poll(&mut self) -> Result<bool, FenceFailure> {
        match unsafe { touchhle_ios_surface_producer_fence_poll(self.0.as_ptr()) } {
            0x911a | 0x911c => Ok(true),
            0x911b => Ok(false),
            0xd501 => Err(FenceFailure::Rebound),
            0xd502 => {
                mark_context_untrusted();
                Err(FenceFailure::Untrusted)
            }
            _ => Err(FenceFailure::Wait),
        }
    }
}

impl Drop for ProducerFence {
    fn drop(&mut self) {
        unsafe { touchhle_ios_surface_producer_fence_release(self.0.as_ptr()) };
    }
}
