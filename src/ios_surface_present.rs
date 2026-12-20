/* This Source Code Form is subject to the Mozilla Public License, v. 2.0. */

use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::num::NonZeroU32;
use std::ptr::NonNull;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::{Once, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::ios_surface_metrics::{Aggregate, DropReason, Event};
use crate::ios_surface_queue::SurfaceQueue;
use crate::objc::id;

#[path = "ios_surface_submission.rs"]
mod submission;
use submission::{DrawnSurface, Submission};
#[path = "ios_live_draw_timing.rs"]
mod draw_timing;
pub(crate) use draw_timing::StockDrawTarget;
use draw_timing::{ContextCheck, DrawCall, DrawTiming, StockDrawFrame, Summary};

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
    fn touchhle_ios_surface_renderability_probe(
        width: i32,
        height: i32,
        proof: *mut RenderabilityProof,
    );
    fn touchhle_ios_surface_copyback_probe(width: i32, height: i32, proof: *mut CopybackProof);
    fn touchhle_ios_surface_attachment_probe(
        framebuffer: u32,
        color: u32,
        width: i32,
        height: i32,
        proof: *mut AttachmentProof,
        retained_surface: *mut *mut c_void,
    );
    fn touchhle_ios_surface_direct_frame_begin(
        surface: *mut c_void,
        framebuffer: u32,
        color: u32,
        width: i32,
        height: i32,
        generation: u64,
        frame: u64,
        clear_mask: u32,
        require_prepared_texture: bool,
        completed_consumer: bool,
    ) -> u32;
    fn touchhle_ios_surface_direct_frame_finish(
        generation: u64,
        frame: u64,
        proof: *mut CopybackProof,
    ) -> u32;
    fn touchhle_ios_surface_direct_frame_current() -> bool;
    fn touchhle_ios_surface_sealed_owner_current() -> bool;
    fn touchhle_ios_surface_direct_can_delete_textures(names: *const u8, count: usize) -> bool;
    fn touchhle_ios_surface_allows_producer_view(surface: *const c_void) -> bool;
    fn touchhle_ios_surface_direct_frame_seal(
        surface: *mut c_void,
        generation: u64,
        frame: u64,
        producer_finishes: *mut u32,
        producer_finish_us: *mut u64,
    ) -> u32;
    fn touchhle_ios_surface_direct_frame_consumer_texture(
        surface: *mut c_void,
        generation: u64,
        frame: u64,
        status: *mut i32,
    ) -> u32;
    fn touchhle_ios_surface_direct_frame_return_to_producer(generation: u64, frame: u64) -> u32;
    fn touchhle_ios_surface_direct_frame_clear_sealed(
        generation: u64,
        frame: u64,
        mask: u32,
    ) -> u32;
    fn touchhle_ios_surface_direct_frame_roll(
        next: *mut c_void,
        generation: u64,
        frame: u64,
        next_frame: u64,
        mask: u32,
        recycle: bool,
        consumer_finish_us: *mut u64,
    ) -> u32;
}

#[repr(C)]
#[derive(Default)]
struct RenderabilityPhase {
    status: u32,
    framebuffer_status: u32,
    gl_error: u32,
    texture_status: i32,
    rgba: [u8; 4],
}

#[repr(C)]
#[derive(Default)]
struct RenderabilityProof {
    producer: RenderabilityPhase,
    consumer: RenderabilityPhase,
    depth_bits: i32,
    depth_width: i32,
    depth_height: i32,
    restore_status: u32,
    prior_context_verified: u32,
}

#[repr(C)]
#[derive(Default)]
struct CopybackProof {
    status: u32,
    source_fbo: u32,
    destination_fbo: u32,
    gl_error: u32,
    restore_status: u32,
    prior_context_verified: u32,
    lower_rgba: [u8; 4],
    upper_rgba: [u8; 4],
}

#[repr(C)]
#[derive(Default)]
struct AttachmentProof {
    status: u32,
    original_fbo_status: u32,
    attached_fbo_status: u32,
    restored_fbo_status: u32,
    depth_renderbuffer: u32,
    color_format: i32,
    depth_bits: i32,
    attachment_restored: u32,
    bindings_restored: u32,
    prior_context_verified: u32,
}

static GL_CONTEXT_UNTRUSTED: AtomicBool = AtomicBool::new(false);

fn mark_context_untrusted() {
    GL_CONTEXT_UNTRUSTED.store(true, Ordering::Relaxed);
    discard_warmed_direct_attachment(None);
}

/// Only the experimental native bridge can set this latch. No GL entry may
/// rely on SDL's cached selection once restoring the actual context failed.
pub(crate) fn gl_context_trusted() -> bool {
    !GL_CONTEXT_UNTRUSTED.load(Ordering::Relaxed)
}

static FBO_PROBED: Once = Once::new();
static FBO_VERIFIED: AtomicBool = AtomicBool::new(false);
static COPYBACK_VERIFIED: AtomicBool = AtomicBool::new(false);
static ATTACHMENT_PROBED: AtomicBool = AtomicBool::new(false);
static DIRECT_FRAME_ATTEMPTED: AtomicBool = AtomicBool::new(false);
static DIRECT_REARM_AFTER: AtomicU64 = AtomicU64::new(0);
const NO_DRAW_PROBE: u8 = 0;
const DIRECT_DRAW_PROBE: u8 = 1;
const STOCK_DRAW_PROBE: u8 = 2;
static DRAW_PROBE: AtomicU8 = AtomicU8::new(NO_DRAW_PROBE);

pub(crate) fn direct_frame_open() -> bool {
    DRAW_PROBE.load(Ordering::Relaxed) == DIRECT_DRAW_PROBE
}

struct LiveDirectFrame {
    surface: Rc<Surface>,
    context: u32,
    drawable: u32,
    framebuffer: u32,
    color: u32,
    generation: u64,
    dimensions: (i32, i32),
    previous_present: u64,
    burst_step: usize,
    submitted_guest_frame: u64,
    draws: u64,
    accepted_at: Instant,
    sealed: bool,
    composing: bool,
    publication: Submission,
    compositor_defer_until: Option<Instant>,
    draw_timing: Option<DrawTiming>,
    phase_timing: Option<DirectPhaseTiming>,
}

impl LiveDirectFrame {
    fn attachment_key(&self) -> DirectAttachmentKey {
        DirectAttachmentKey {
            context: self.context,
            drawable: self.drawable,
            framebuffer: self.framebuffer,
            color: self.color,
            generation: self.generation,
            dimensions: self.dimensions,
            color_format: crate::ds_drawable_topology::drawable_color_format(),
            samples: crate::ds_drawable_topology::drawable_samples(),
            surface_generation: crate::ios_display::surface_generation(),
        }
    }
}

struct DirectPhaseTiming {
    prepare: Duration,
    accepted_cpu: Option<Duration>,
    seal_start: Option<Instant>,
    seal_start_cpu: Option<Duration>,
    seal_end: Option<Instant>,
    swap_start: Option<Instant>,
    swap_end: Option<Instant>,
}

fn sample_direct_phases(step: usize) -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    step != 0
        && trace_direct_step(step)
        && *ENABLED
            .get_or_init(|| std::env::var("TOUCHHLE_IOS_DIRECT_PHASE_TIMING").as_deref() == Ok("1"))
}

impl LiveDirectFrame {
    fn report_draw_timing(&self, until: Instant, reason: &str, status: u32) {
        if !LIVE_DRAW_TIMING.swap(false, Ordering::Relaxed) {
            return;
        }
        let Some(timing) = &self.draw_timing else {
            return;
        };
        log_native_draw_timing(
            "IOSurface live",
            reason,
            status,
            (self.generation, self.previous_present),
            self.draws,
            timing.summary(self.accepted_at, until),
        );
    }

    fn report_phase_timing(&self, restore_end: Instant) {
        let Some(timing) = &self.phase_timing else {
            return;
        };
        let (Some(seal_start), Some(seal_end), Some(swap_start), Some(swap_end)) = (
            timing.seal_start,
            timing.seal_end,
            timing.swap_start,
            timing.swap_end,
        ) else {
            return;
        };
        let render_thread_cpu_us = timing
            .seal_start_cpu
            .zip(timing.accepted_cpu)
            .and_then(|(end, start)| end.checked_sub(start))
            .map(|elapsed| elapsed.as_micros());
        log!(
            "[IOSPerf] IOSurface direct phases generation={} guest_frame={} slot={} \
             prepare_wall_us={} accepted_to_seal_wall_us={} accepted_to_seal_thread_cpu_us={render_thread_cpu_us:?} \
             seal_wall_us={} seal_end_to_swap_wall_us={} host_swap_wall_us={} swap_to_restore_wall_us={}",
            self.generation, self.submitted_guest_frame, self.burst_step,
            timing.prepare.as_micros(), (seal_start - self.accepted_at).as_micros(),
            (seal_end - seal_start).as_micros(), (swap_start - seal_end).as_micros(),
            (swap_end - swap_start).as_micros(), (restore_end - swap_end).as_micros(),
        );
    }
}

fn log_native_draw_timing(
    source: &str,
    reason: &str,
    status: u32,
    (generation, previous_present): (u64, u64),
    draws: u64,
    timing: Summary,
) {
    let slowest = timing.slowest;
    log!(
        "[IOSPerf] {source} native-draw timing reason={reason} status={status:#x} \
         generation={} previous_present={} tracked_draws={} native_calls={} hold_us={} \
         first_start_us={:?} last_start_us={:?} last_end_us={:?} draw_total_us={} draw_max_us={} \
         between_calls_us={} after_last_us={:?} outside_draw_us={} scope=gles2-call-wall \
         before_context_calls={} before_context_rejected={} before_context_total_us={} before_context_max_us={} \
         before_bind_calls={} before_bind_rejected={} before_bind_total_us={} before_bind_max_us={} \
         slowest_ordinal={:?} slowest_start_us={:?} slowest_call={:?} slowest_mode={:x?} \
         slowest_count={:?} slowest_index_type={:x?} slowest_guest_lr={:x?} slowest_thread_cpu_us={:?}",
        generation, previous_present, draws, timing.calls, timing.hold_us,
        timing.first_start_us, timing.last_start_us, timing.last_end_us, timing.draw_total_us,
        timing.draw_max_us, timing.between_calls_us, timing.after_last_us, timing.outside_draw_us,
        timing.before_context.calls, timing.before_context.rejected, timing.before_context.total_us,
        timing.before_context.max_us, timing.before_bind.calls, timing.before_bind.rejected,
        timing.before_bind.total_us, timing.before_bind.max_us,
        slowest.map(|draw| draw.ordinal), slowest.map(|draw| draw.start_offset.as_micros()),
        slowest.map(|draw| draw.call.name()), slowest.map(|draw| draw.call.mode),
        slowest.map(|draw| draw.call.count), slowest.and_then(|draw| draw.call.index_type),
        slowest.map(|draw| draw.call.guest_lr),
        slowest.and_then(|draw| draw.cpu_elapsed.map(|elapsed| elapsed.as_micros())),
    );
    if let Some(first) = timing.first {
        log!(
            "[IOSPerf] {source} first native draw generation={generation} previous_present={previous_present} \
             ordinal={} start_us={} wall_us={} thread_cpu_us={:?} call={} mode={:#x} count={} \
             index_type={:x?} guest_lr={:#x}",
            first.ordinal,
            first.start_offset.as_micros(),
            first.elapsed.as_micros(),
            first.cpu_elapsed.map(|elapsed| elapsed.as_micros()),
            first.call.name(),
            first.call.mode,
            first.call.count,
            first.call.index_type,
            first.call.guest_lr,
        );
    }
}

static LIVE_DRAW_TIMING: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct DirectAttachmentKey {
    pub(crate) context: u32,
    pub(crate) drawable: u32,
    pub(crate) framebuffer: u32,
    pub(crate) color: u32,
    pub(crate) generation: u64,
    pub(crate) dimensions: (i32, i32),
    /// Drawable color format and sample count, so a sampled/format change can
    /// never reuse an attachment surface from the previous layout.
    pub(crate) color_format: u32,
    pub(crate) samples: u32,
    /// Host drawable/fold/scene epoch. Safe-area-only changes do not bump it.
    pub(crate) surface_generation: u64,
}

#[derive(Clone, Copy)]
struct DirectRetry {
    key: DirectAttachmentKey,
    arm_at: u64,
    warmed: bool,
}

thread_local! {
    static LIVE_DIRECT_FRAME: RefCell<Option<LiveDirectFrame>> = const { RefCell::new(None) };
    static STOCK_DRAW_FRAME: RefCell<Option<StockDrawFrame>> = const { RefCell::new(None) };
    static VERIFIED_DIRECT_ATTACHMENT: Cell<Option<DirectAttachmentKey>> = const { Cell::new(None) };
    static WARMED_DIRECT_ATTACHMENT: RefCell<Option<(DirectAttachmentKey, Rc<Surface>)>> =
        const { RefCell::new(None) };
    static WARM_BURST: RefCell<WarmBurst<Rc<Surface>>> =
        const { RefCell::new(WarmBurst::new()) };
    static DIRECT_RETRY: Cell<Option<DirectRetry>> = const { Cell::new(None) };
    static DIRECT_RETRY_USED: Cell<bool> = const { Cell::new(false) };
    // Keep the original pool alive independently of the new pool. A UIKit
    // redraw may have pending GPU reads even after a successful copyback.
    static RETIRED_DIRECT_SLOTS: RefCell<[Option<Rc<Surface>>; 3]> =
        const { RefCell::new([None, None, None]) };
}

// The pool pins its slots so a fallback cannot free an image with GPU work
// pending. Reuse also requires that the layer has released its reference and
// that the native bridge has finished the previous GLES1 reader.
struct WarmBurst<S> {
    key: Option<DirectAttachmentKey>,
    ready: [Option<S>; 2],
    pinned: [Option<S>; 3],
}

impl<S> WarmBurst<S> {
    const fn new() -> Self {
        Self {
            key: None,
            ready: [None, None],
            pinned: [None, None, None],
        }
    }

    fn first_step(&self, key: DirectAttachmentKey) -> usize {
        usize::from(self.key == Some(key) && self.ready[0].is_some())
    }

    fn take_next(
        &mut self,
        key: DirectAttachmentKey,
        step: usize,
        previous: u64,
        next: u64,
    ) -> Option<S> {
        if self.key != Some(key) || previous.checked_add(1) != Some(next) {
            self.disarm(None);
            return None;
        }
        self.ready
            .get_mut(step.checked_sub(1)?)
            .and_then(Option::take)
    }

    fn disarm(&mut self, context: Option<u32>) {
        if self
            .key
            .is_some_and(|key| context.is_none_or(|context| key.context == context))
        {
            self.key = None;
            self.ready = [None, None];
        }
    }
}

impl<S> WarmBurst<Rc<S>> {
    fn take_recycled(
        &self,
        key: DirectAttachmentKey,
        next_step: usize,
        previous: u64,
        next: u64,
    ) -> Option<Rc<S>> {
        if next_step <= self.pinned.len()
            || self.key != Some(key)
            || previous.checked_add(1) != Some(next)
        {
            return None;
        }
        let slot = self.pinned[(next_step - 1) % self.pinned.len()].as_ref()?;
        (Rc::strong_count(slot) == 1).then(|| slot.clone())
    }
}

#[cfg(test)]
mod warm_burst_tests {
    use super::*;

    const KEY: DirectAttachmentKey = DirectAttachmentKey {
        context: 1,
        drawable: 2,
        framebuffer: 3,
        color: 3,
        generation: 9,
        dimensions: (1170, 2532),
        color_format: crate::ds_drawable_topology::DRAWABLE_COLOR_FORMAT_RGBA8,
        samples: crate::ds_drawable_topology::DRAWABLE_SAMPLES_RESOLVED,
        surface_generation: 1,
    };

    #[test]
    fn only_three_distinct_slots_can_be_used() {
        let mut burst = WarmBurst::new();
        burst.key = Some(KEY);
        burst.ready = [Some(2), Some(3)];
        assert_eq!(burst.first_step(KEY), 1);
        burst.pinned[0] = Some(1);
        assert_eq!(burst.take_next(KEY, 1, 6346, 6347), Some(2));
        assert_eq!(burst.take_next(KEY, 1, 6346, 6347), None);
        assert_eq!(burst.take_next(KEY, 2, 6347, 6348), Some(3));
        assert_eq!(burst.take_next(KEY, 3, 6348, 6349), None);
    }

    #[test]
    fn cached_attachment_is_not_eligible_for_different_drawables_or_extents() {
        let cached = RefCell::new(Some((KEY, 3)));
        assert_eq!(take_warmed_attachment(&cached, KEY), Some(3));
        for key in [
            DirectAttachmentKey { drawable: 4, ..KEY },
            DirectAttachmentKey { dimensions: (1170, 2556), ..KEY },
            DirectAttachmentKey { dimensions: (2532, 1170), ..KEY },
            DirectAttachmentKey { color_format: 0x8056, ..KEY },
            DirectAttachmentKey { samples: 4, ..KEY },
            DirectAttachmentKey { surface_generation: 2, ..KEY },
        ] {
            cached.replace(Some((KEY, 3)));
            assert_eq!(take_warmed_attachment(&cached, key), None);
        }
    }

    #[test]
    fn rejected_sequence_or_new_generation_disarms_without_releasing_pins() {
        for (key, next) in [
            (KEY, 6350),
            (
                DirectAttachmentKey {
                    generation: 10,
                    ..KEY
                },
                6347,
            ),
        ] {
            let mut burst = WarmBurst::new();
            burst.key = Some(KEY);
            burst.ready = [Some(2), Some(3)];
            burst.pinned[0] = Some(1);
            assert_eq!(burst.take_next(key, 1, 6346, next), None);
            assert_eq!(burst.first_step(KEY), 0);
            assert_eq!(burst.take_next(KEY, 1, 6346, 6347), None);
            assert_eq!(burst.pinned[0], Some(1));
        }
    }

    #[test]
    fn reuse_waits_until_the_layer_releases_its_reference() {
        let mut burst = WarmBurst::new();
        burst.key = Some(KEY);
        let layer = Rc::new(1);
        burst.pinned[0] = Some(layer.clone());
        burst.pinned[1] = Some(Rc::new(2));
        assert!(burst.take_recycled(KEY, 4, 6348, 6349).is_none());
        drop(layer);
        assert_eq!(*burst.take_recycled(KEY, 4, 6348, 6349).unwrap(), 1);
        assert_eq!(*burst.take_recycled(KEY, 5, 6349, 6350).unwrap(), 2);
        assert!(burst.take_recycled(KEY, 4, 6348, 6350).is_none());
        assert!(burst
            .take_recycled(
                DirectAttachmentKey {
                    generation: 10,
                    ..KEY
                },
                4,
                6348,
                6349
            )
            .is_none());
    }
}

fn warm_burst_frames() -> usize {
    static FRAMES: OnceLock<usize> = OnceLock::new();
    *FRAMES.get_or_init(|| {
        std::env::var("TOUCHHLE_IOS_SURFACE_WARM_BURST_FRAMES")
            .ok()
            .and_then(|value| value.parse().ok())
            .filter(|frames| (2..=3_600).contains(frames))
            .unwrap_or_else(|| if normal_direct() { usize::MAX } else { 1 })
    })
}

fn trace_direct_step(step: usize) -> bool {
    step <= 4 || step % 30 == 0 || step == warm_burst_frames()
}

fn live_direct_after_present() -> Option<u64> {
    static AFTER: OnceLock<Option<u64>> = OnceLock::new();
    *AFTER.get_or_init(|| {
        std::env::var("TOUCHHLE_IOS_SURFACE_LIVE_DIRECT_AFTER_PRESENT")
            .ok()
            .and_then(|value| value.parse().ok())
            .or_else(|| normal_direct().then_some(0))
    })
}

fn normal_direct() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        std::env::var_os("TOUCHHLE_IOS_SURFACE_LIVE_DIRECT_AFTER_PRESENT").is_none()
            && std::env::var_os("TOUCHHLE_IOS_STOCK_RB_DRAW_AFTER_PRESENT").is_none()
            && std::env::var("TOUCHHLE_IOS_NORMAL_DIRECT").as_deref() != Ok("0")
    })
}

// Simulator ES2 can lack both IOSurface and GPU layer copy. EAGL tries
// those paths first. Keep hardware ES2 readback opt-in and evaluate the
// renderer on each call, even when ES1 and ES2 share a process.
fn readback_policy(setting: Option<bool>, es1: bool, simulator: bool) -> bool {
    setting.unwrap_or(es1 || simulator)
}

pub(crate) fn allow_cpu_readback(es1: bool) -> bool {
    static OVERRIDE: OnceLock<Option<bool>> = OnceLock::new();
    let setting = OVERRIDE.get_or_init(|| {
        std::env::var_os("TOUCHHLE_IOS_ALLOW_CPU_READBACK").map(|value| value == "1")
    });
    readback_policy(*setting, es1, cfg!(target_abi = "sim"))
}

#[cfg(test)]
mod readback_tests {
    use super::readback_policy;

    #[test]
    fn only_simulator_and_es1_have_an_implicit_fallback() {
        assert!(readback_policy(None, true, false));
        assert!(!readback_policy(None, false, false));
        assert!(readback_policy(None, false, true));
        assert!(readback_policy(None, true, true));
    }

    #[test]
    fn explicit_override_wins_for_each_renderer() {
        for simulator in [false, true] {
            for es1 in [false, true] {
                for enabled in [false, true] {
                    assert_eq!(readback_policy(Some(enabled), es1, simulator), enabled);
                }
            }
        }
    }
}

fn reuse_direct_attachment_probe_surface() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        // Warm attachments are the normal path. Explicit =0 keeps the old
        // allocation-per-burst diagnostic available.
        std::env::var("TOUCHHLE_IOS_SURFACE_REUSE_ATTACHMENT_PROBE").as_deref() != Ok("0")
            && live_direct_after_present().is_some()
    })
}

fn take_warmed_attachment<T>(
    slot: &RefCell<Option<(DirectAttachmentKey, T)>>,
    key: DirectAttachmentKey,
) -> Option<T> {
    slot.take()
        .filter(|(stored_key, _)| *stored_key == key)
        .map(|(_, surface)| surface)
}

static PRESENT_DIRECT: AtomicU64 = AtomicU64::new(0);
static PRESENT_MSAA_RESOLVE: AtomicU64 = AtomicU64::new(0);
static PRESENT_GPU_COPY: AtomicU64 = AtomicU64::new(0);
static PRESENT_CPU_READBACK: AtomicU64 = AtomicU64::new(0);
static PRESENT_REFUSED: AtomicU64 = AtomicU64::new(0);
static PRESENT_GPU_COPYBACK: AtomicU64 = AtomicU64::new(0);
static DIRECT_KEPT_TEXTURE_DELETES: AtomicU64 = AtomicU64::new(0);
static LAST_PRESENT_PATH: AtomicU64 = AtomicU64::new(0);

/// Low-frequency, same-process presentation provenance. This is deliberately
/// separate from per-frame IOSurface events so long runs can be audited without
/// grepping a multi-hundred-megabyte host log.
pub(crate) fn note_presentation_path(
    frame: u64,
    direct: bool,
    gpu_copy: bool,
    cpu_readback: bool,
    refused: bool,
    msaa_resolved: bool,
) {
    let path = if msaa_resolved {
        PRESENT_MSAA_RESOLVE.fetch_add(1, Ordering::Relaxed);
        5
    } else if direct {
        PRESENT_DIRECT.fetch_add(1, Ordering::Relaxed);
        1
    } else if gpu_copy {
        PRESENT_GPU_COPY.fetch_add(1, Ordering::Relaxed);
        2
    } else if cpu_readback {
        PRESENT_CPU_READBACK.fetch_add(1, Ordering::Relaxed);
        3
    } else if refused {
        PRESENT_REFUSED.fetch_add(1, Ordering::Relaxed);
        4
    } else {
        0
    };
    if path != 0 {
        let previous = LAST_PRESENT_PATH.swap(path, Ordering::Relaxed);
        if path != previous {
            let name = ["none", "direct", "gpu-copy", "cpu-readback", "refused", "msaa-resolve"];
            log!(
                "[IOSPerf] presentation switch frame={frame} pid={} from={} to={} direct_rearm_after={}",
                std::process::id(), name[previous as usize], name[path as usize],
                DIRECT_REARM_AFTER.load(Ordering::Relaxed),
            );
        }
    }
    if frame > 0 && frame % 120 == 0 {
        log!(
            "[IOSPerf] presentation stats frame={frame} pid={} direct={} gpu_copy={} \
             cpu_readback={} refused={} gpu_copyback={} kept_texture_deletes={} msaa_resolve={}",
            std::process::id(),
            PRESENT_DIRECT.load(Ordering::Relaxed),
            PRESENT_GPU_COPY.load(Ordering::Relaxed),
            PRESENT_CPU_READBACK.load(Ordering::Relaxed),
            PRESENT_REFUSED.load(Ordering::Relaxed),
            PRESENT_GPU_COPYBACK.load(Ordering::Relaxed),
            DIRECT_KEPT_TEXTURE_DELETES.load(Ordering::Relaxed),
            PRESENT_MSAA_RESOLVE.load(Ordering::Relaxed),
        );
    }
}

pub(crate) fn discard_warmed_direct_attachment(context: Option<u32>) {
    DIRECT_RETRY.with(|retry| {
        if retry
            .get()
            .is_some_and(|plan| context.is_none_or(|id| plan.key.context == id))
        {
            retry.set(None);
        }
    });
    WARM_BURST.with(|burst| burst.borrow_mut().disarm(context));
    WARMED_DIRECT_ATTACHMENT.with(|slot| {
        let matches = slot
            .borrow()
            .as_ref()
            .is_some_and(|(key, _)| context.is_none_or(|context| key.context == context));
        if matches {
            slot.take();
        }
    });
}

fn rearm_normal_direct(after: u64) {
    if normal_direct() {
        DIRECT_REARM_AFTER.store(after, Ordering::Relaxed);
        ATTACHMENT_PROBED.store(false, Ordering::Relaxed);
        DIRECT_FRAME_ATTEMPTED.store(false, Ordering::Relaxed);
        VERIFIED_DIRECT_ATTACHMENT.with(|verified| verified.set(None));
    }
}

pub(crate) fn direct_drawable_changed() {
    if DRAW_PROBE.load(Ordering::Relaxed) == NO_DRAW_PROBE {
        discard_warmed_direct_attachment(None);
        rearm_normal_direct(0);
    }
}

/// The real scene/drawable/fold changed. Drop every attachment/surface keyed
/// to the old layout and allow the next matching guest frame to re-enter the
/// direct path without waiting for the ordinary retry interval.
pub(crate) fn on_display_surface_changed(reason: &str) {
    log!(
        "[IOSPerf] display surface change reason={reason}; invalidating direct-present caches"
    );
    if DRAW_PROBE.load(Ordering::Relaxed) == NO_DRAW_PROBE {
        discard_warmed_direct_attachment(None);
        rearm_normal_direct(0);
        // `rearm_normal_direct` only touches these for the ordinary direct
        // mode; a live-after-present run must also be allowed to re-enter as
        // soon as the new drawable extent matches.
        DIRECT_REARM_AFTER.store(0, Ordering::Relaxed);
        ATTACHMENT_PROBED.store(false, Ordering::Relaxed);
        DIRECT_FRAME_ATTEMPTED.store(false, Ordering::Relaxed);
        VERIFIED_DIRECT_ATTACHMENT.with(|verified| verified.set(None));
    }
}

pub(crate) fn stock_draw_timing_requested(previous_present: u64) -> bool {
    static ANCHOR: OnceLock<Option<u64>> = OnceLock::new();
    let anchor = ANCHOR.get_or_init(|| {
        let anchor = std::env::var("TOUCHHLE_IOS_STOCK_RB_DRAW_AFTER_PRESENT")
            .ok()?
            .parse::<u64>()
            .ok()?;
        let other_surface_path = std::env::var_os("TOUCHHLE_IOS_SURFACE_LIVE_DIRECT_AFTER_PRESENT")
            .is_some()
            || [
                "TOUCHHLE_IOS_SURFACE_PRESENT",
                "TOUCHHLE_IOS_GPU_LAYER_PRESENT",
                "TOUCHHLE_IOS_SURFACE_FBO_PROBE",
                "TOUCHHLE_IOS_SURFACE_COPYBACK_PROBE",
                "TOUCHHLE_IOS_SURFACE_DIRECT_ATTACHMENT_PROBE",
            ]
            .iter()
            .any(|name| std::env::var(name).as_deref() == Ok("1"));
        (anchor != 0 && !other_surface_path).then_some(anchor)
    });
    *anchor == Some(previous_present) && gl_context_trusted() && async_foreground()
}

pub(crate) fn begin_stock_draw_timing(target: StockDrawTarget, previous_present: u64) {
    static ATTEMPTED: AtomicBool = AtomicBool::new(false);
    if DRAW_PROBE.load(Ordering::Relaxed) != NO_DRAW_PROBE
        || ATTEMPTED.swap(true, Ordering::Relaxed)
    {
        return;
    }
    STOCK_DRAW_FRAME.with(|active| {
        *active.borrow_mut() = Some(StockDrawFrame::new(
            target,
            previous_present,
            Instant::now(),
        ));
    });
    DRAW_PROBE.store(STOCK_DRAW_PROBE, Ordering::Relaxed);
    LIVE_DRAW_TIMING.store(true, Ordering::Relaxed);
}

fn with_stock_draw_frame<R>(f: impl FnOnce(&mut StockDrawFrame) -> R) -> Option<R> {
    STOCK_DRAW_FRAME.with(|active| active.borrow_mut().as_mut().map(f))
}

fn finish_stock_draw_timing(reason: &str, present: bool) {
    let Some(frame) = STOCK_DRAW_FRAME.with(|active| active.borrow_mut().take()) else {
        return;
    };
    DRAW_PROBE.store(NO_DRAW_PROBE, Ordering::Relaxed);
    LIVE_DRAW_TIMING.store(false, Ordering::Relaxed);
    log_native_draw_timing(
        "stock renderbuffer",
        reason,
        u32::from(present),
        (frame.target.generation, frame.previous_present),
        frame.draws,
        frame.timing.summary(
            frame.started,
            frame.present_entry.unwrap_or_else(Instant::now),
        ),
    );
}

pub(crate) fn observe_stock_draw_present(target: Option<StockDrawTarget>, frame_number: u64) {
    if DRAW_PROBE.load(Ordering::Relaxed) != STOCK_DRAW_PROBE {
        return;
    }
    let valid = with_stock_draw_frame(|frame| {
        target.is_some_and(|target| frame.matches_present(target, frame_number))
    }) == Some(true);
    if valid && async_foreground() && gl_context_trusted() {
        finish_stock_draw_timing("present", true);
    } else {
        finish_stock_draw_timing("present-mismatch", false);
    }
}

pub(crate) fn cancel_draw_probes_on_background() {
    discard_warmed_direct_attachment(None);
    if DRAW_PROBE.load(Ordering::Relaxed) == STOCK_DRAW_PROBE {
        finish_stock_draw_timing("background", false);
    }
    // A backgrounded run must re-verify the drawable and re-warm its direct
    // attachments when it returns. Never reset an in-flight frame here; the
    // normal present/restore path owns that lease.
    if DRAW_PROBE.load(Ordering::Relaxed) == NO_DRAW_PROBE {
        rearm_normal_direct(0);
    }
}

fn fbo_probes() -> (bool, bool) {
    static ENABLED: OnceLock<(bool, bool)> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        // A live direct trial requires both safety checks before it can
        // replace an attachment or fall back to its original renderbuffer.
        let live = live_direct_after_present();
        if let Some(after_present) = live {
            let max_frames = warm_burst_frames();
            let budget = (max_frames != usize::MAX).then_some(max_frames);
            log!("[IOSPerf] IOSurface direct requested after_present={after_present} frame_budget={budget:?}");
        }
        // Direct attachment verification is self-contained and does not need
        // the one-shot CPU copyback probe. Keep that probe diagnostic-only.
        (
            std::env::var("TOUCHHLE_IOS_SURFACE_FBO_PROBE").as_deref() == Ok("1"),
            std::env::var("TOUCHHLE_IOS_SURFACE_COPYBACK_PROBE").as_deref() == Ok("1"),
        )
    })
}

pub(crate) fn fbo_renderability_probe_pending() -> bool {
    let (render, copyback) = fbo_probes();
    (render || copyback) && !FBO_PROBED.is_completed() && async_foreground()
}

/// The caller checks the pinned game's GLES2 single-sample drawable. Only a
/// failed restoration of the actual game context disables subsequent GL work.
pub(crate) fn probe_fbo_renderability(dimensions: (i32, i32)) -> bool {
    FBO_PROBED.call_once(|| {
        let (width, height) = dimensions;
        if width <= 0 || height <= 0 {
            log!("[IOSPerf] IOSurface renderability probe skipped size={width}x{height}");
            return;
        }
        let (render, copyback) = fbo_probes();
        if render {
            let mut proof = RenderabilityProof::default();
            unsafe { touchhle_ios_surface_renderability_probe(width, height, &mut proof) };
            if !unsafe { touchhle_ios_surface_context_trusted() } {
                mark_context_untrusted();
            }
            let producer = proof.producer;
            let consumer = proof.consumer;
            FBO_VERIFIED.store(
                producer.status == 1
                    && consumer.status == 1
                    && proof.prior_context_verified != 0
                    && gl_context_trusted(),
                Ordering::Relaxed,
            );
            log!(
                "[IOSPerf] IOSurface renderability probe size={width}x{height} \
                 producer_status={} producer_fbo={:#x} producer_gl_error={:#x} \
                 producer_cv_status={} producer_rgba={:?} depth_bits={} depth_size={}x{} \
                 consumer_status={} consumer_fbo={:#x} consumer_gl_error={:#x} \
                 consumer_cv_status={} consumer_rgba={:?} restore_status={:#x} prior_context_verified={}",
                producer.status, producer.framebuffer_status, producer.gl_error,
                producer.texture_status, producer.rgba, proof.depth_bits, proof.depth_width, proof.depth_height,
                consumer.status, consumer.framebuffer_status, consumer.gl_error,
                consumer.texture_status, consumer.rgba, proof.restore_status, proof.prior_context_verified,
            );
        }
        if copyback && gl_context_trusted() {
            let mut proof = CopybackProof::default();
            unsafe { touchhle_ios_surface_copyback_probe(width, height, &mut proof) };
            if !unsafe { touchhle_ios_surface_context_trusted() } {
                mark_context_untrusted();
            }
            COPYBACK_VERIFIED.store(
                proof.status == 1 && proof.prior_context_verified != 0 && gl_context_trusted(),
                Ordering::Relaxed,
            );
            log!(
                "[IOSPerf] IOSurface copyback probe size={width}x{height} status={} \
                 source_fbo={:#x} destination_fbo={:#x} gl_error={:#x} \
                 lower_rgba={:?} upper_rgba={:?} restore_status={:#x} prior_context_verified={}",
                proof.status, proof.source_fbo, proof.destination_fbo, proof.gl_error,
                proof.lower_rgba, proof.upper_rgba, proof.restore_status, proof.prior_context_verified,
            );
        }
    });
    gl_context_trusted()
}

pub(crate) fn direct_attachment_probe_pending(previous_present: u64) -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        live_direct_after_present().is_some()
            || std::env::var("TOUCHHLE_IOS_SURFACE_DIRECT_ATTACHMENT_PROBE").as_deref() == Ok("1")
    }) && !ATTACHMENT_PROBED.load(Ordering::Relaxed)
        && (!normal_direct() || previous_present >= DIRECT_REARM_AFTER.load(Ordering::Relaxed))
        && gl_context_trusted()
        && async_foreground()
}

fn inspect_attachment(
    key: DirectAttachmentKey,
    retain: bool,
) -> (AttachmentProof, Option<Rc<Surface>>) {
    let mut proof = AttachmentProof::default();
    let mut retained = std::ptr::null_mut();
    unsafe {
        touchhle_ios_surface_attachment_probe(
            key.framebuffer,
            key.color,
            key.dimensions.0,
            key.dimensions.1,
            &mut proof,
            if retain {
                &mut retained
            } else {
                std::ptr::null_mut()
            },
        );
    }
    let surface = NonNull::new(retained).map(|pointer| Rc::new(Surface(pointer)));
    if !unsafe { touchhle_ios_surface_context_trusted() } {
        mark_context_untrusted();
    }
    (proof, surface)
}

fn attachment_restored(proof: &AttachmentProof) -> bool {
    proof.status == 1
        && proof.attachment_restored != 0
        && proof.bindings_restored != 0
        && proof.prior_context_verified != 0
        && gl_context_trusted()
}

fn prepare_burst_followups(key: DirectAttachmentKey, depth: u32) -> bool {
    let frames = warm_burst_frames();
    if frames == 1 {
        return false;
    }
    let mut ready = [None, None];
    for (index, next) in ready.iter_mut().take(frames - 1).enumerate() {
        let (proof, surface) = inspect_attachment(key, true);
        if !attachment_restored(&proof) || proof.depth_renderbuffer != depth || surface.is_none() {
            log!(
                "[IOSPerf] IOSurface warm burst prepare-rejected generation={} slot={} status={:#x}",
                key.generation, index + 2, proof.status,
            );
            return false;
        }
        *next = surface;
    }
    WARM_BURST.with(|burst| {
        let mut burst = burst.borrow_mut();
        burst.key = Some(key);
        burst.ready = ready;
    });
    log!(
        "[IOSPerf] IOSurface warm burst prepared generation={} fbo={} color_rb={} depth_rb={} slots={}",
        key.generation, key.framebuffer, key.color, depth, frames.min(3),
    );
    true
}

fn schedule_direct_retry(frame: &LiveDirectFrame, reason: &str, now: Instant) {
    // The caller has completed native copyback. A burst can safely try once
    // more even if its first rendered frame ran over the compositor deadline.
    if reason != "compositor"
        || frame.sealed
        || frame.burst_step == 0
        || frame.draws == 0
        || !frame
            .compositor_defer_until
            .is_some_and(|deadline| now >= deadline)
    {
        return;
    }
    static ENABLED: OnceLock<bool> = OnceLock::new();
    if !*ENABLED
        .get_or_init(|| std::env::var("TOUCHHLE_IOS_SURFACE_DIRECT_RETRY").as_deref() == Ok("1"))
        || DIRECT_RETRY_USED.with(|used| used.replace(true))
    {
        return;
    }
    let key = frame.attachment_key();
    // Let the stock path submit a few frames after restoring the original
    // color. Prepare new slots on a safe full clear before the new attempt.
    let arm_at = frame.previous_present.saturating_add(8);
    DIRECT_RETRY.with(|retry| {
        retry.set(Some(DirectRetry {
            key,
            arm_at,
            warmed: false,
        }))
    });
    log!(
        "[IOSPerf] IOSurface direct retry scheduled generation={} after_present={arm_at} previous_slot={}",
        key.generation, frame.burst_step,
    );
}

fn direct_retry_ready(key: DirectAttachmentKey, previous_present: u64) -> bool {
    DIRECT_RETRY.with(|retry| {
        let Some(mut plan) = retry.get() else { return false };
        if key != plan.key {
            retry.set(None);
            return false;
        }
        if !plan.warmed {
            let (proof, surface) = inspect_attachment(key, true);
            let Some(surface) = surface.filter(|_| attachment_restored(&proof)) else {
                retry.set(None);
                log!("[IOSPerf] IOSurface direct retry prepare rejected status={:#x}", proof.status);
                return false;
            };
            if !prepare_burst_followups(key, proof.depth_renderbuffer) {
                retry.set(None);
                return false;
            }
            let slots = WARM_BURST.with(|burst| std::mem::take(&mut burst.borrow_mut().pinned));
            RETIRED_DIRECT_SLOTS.with(|retired| *retired.borrow_mut() = slots);
            WARMED_DIRECT_ATTACHMENT.with(|slot| *slot.borrow_mut() = Some((key, surface)));
            plan.warmed = true;
            retry.set(Some(plan));
            return false;
        }
        if previous_present < plan.arm_at {
            return false;
        }
        retry.set(None);
        log!("[IOSPerf] IOSurface direct retry starting generation={} previous_present={previous_present}", key.generation);
        true
    })
}

/// The caller has verified that the upcoming operation is the first full
/// color clear. The attachment is always restored before returning to GL.
pub(crate) fn probe_direct_attachment(
    key: DirectAttachmentKey,
    previous_present: u64,
) {
    if ATTACHMENT_PROBED.swap(true, Ordering::Relaxed) {
        return;
    }
    {
        let DirectAttachmentKey {
            framebuffer, color, generation, dimensions: (width, height), ..
        } = key;
        if !crate::ios_display::presentation_matches((width.max(0) as u32, height.max(0) as u32)) {
            crate::ios_display::note_direct_refusal(
                "destination-mismatch",
                crate::ios_display::drawable_pixels().unwrap_or((0, 0)),
                (width.max(0) as u32, height.max(0) as u32),
            );
            // The guest may still allocate matching storage later (fold or
            // scene relayout). Allow a bounded retry instead of latching the
            // probe off for the rest of the process.
            rearm_normal_direct(previous_present.saturating_add(120));
            return;
        }
        let (proof, surface) = inspect_attachment(key, reuse_direct_attachment_probe_surface());
        if attachment_restored(&proof) {
            VERIFIED_DIRECT_ATTACHMENT.with(|verified| verified.set(Some(key)));
            if let Some(surface) = surface {
                WARMED_DIRECT_ATTACHMENT.with(|slot| *slot.borrow_mut() = Some((key, surface)));
                log!("[IOSPerf] IOSurface attachment probe slot retained generation={generation} fbo={framebuffer}");
                prepare_burst_followups(key, proof.depth_renderbuffer);
            }
        } else if gl_context_trusted() {
            rearm_normal_direct(previous_present.saturating_add(120));
        }
        log!(
            "[IOSPerf] IOSurface direct attachment probe fbo={framebuffer} color_rb={color} size={width}x{height} \
             status={:#x} original={:#x} attached={:#x} restored={:#x} depth_rb={} \
             color_format={:#x} depth_bits={} attachment_restored={} bindings_restored={} \
             prior_context_verified={}",
            proof.status,
            proof.original_fbo_status,
            proof.attached_fbo_status,
            proof.restored_fbo_status,
            proof.depth_renderbuffer,
            proof.color_format,
            proof.depth_bits,
            proof.attachment_restored,
            proof.bindings_restored,
            proof.prior_context_verified,
        );
    }
}

fn accept_live_frame(
    active: &mut Option<LiveDirectFrame>,
    surface: Rc<Surface>,
    key: DirectAttachmentKey,
    previous_present: u64,
    prepare_started: Instant,
    warm: bool,
    burst_step: usize,
) {
    let DirectAttachmentKey {
        context,
        drawable,
        framebuffer,
        color,
        generation,
        dimensions,
        ..
    } = key;
    static DEFER_UNFORCED: OnceLock<bool> = OnceLock::new();
    let accepted_at = Instant::now();
    let time_draws = std::env::var("TOUCHHLE_IOS_SURFACE_LIVE_DRAW_TIMING").as_deref() == Ok("1");
    let compositor_defer_until = DEFER_UNFORCED
        .get_or_init(|| {
            std::env::var("TOUCHHLE_IOS_SURFACE_LIVE_DEFER_UNFORCED").as_deref() == Ok("1")
        })
        .then(|| accepted_at + Duration::from_millis(200));
    *active = Some(LiveDirectFrame {
        surface,
        context,
        drawable,
        framebuffer,
        color,
        generation,
        dimensions,
        previous_present,
        burst_step,
        submitted_guest_frame: 0,
        draws: 0,
        accepted_at,
        sealed: false,
        composing: false,
        publication: Submission::default(),
        compositor_defer_until,
        draw_timing: time_draws.then(DrawTiming::default),
        phase_timing: sample_direct_phases(burst_step).then(|| DirectPhaseTiming {
            prepare: accepted_at - prepare_started,
            accepted_cpu: host_thread_cpu_time(),
            seal_start: None,
            seal_start_cpu: None,
            seal_end: None,
            swap_start: None,
            swap_end: None,
        }),
    });
    LIVE_DRAW_TIMING.store(time_draws, Ordering::Relaxed);
    DRAW_PROBE.store(DIRECT_DRAW_PROBE, Ordering::Relaxed);
    if trace_direct_step(burst_step) {
        log!(
            "[IOSPerf] IOSurface live event=accepted accepted=1 retired=0 aborted=0 \
              generation={generation} previous_present={previous_present} fbo={framebuffer} \
              color_rb={color} prepare_us={}",
            (accepted_at - prepare_started).as_micros()
        );
        if warm {
            log!("[IOSPerf] IOSurface live reused attachment probe slot generation={generation} previous_present={previous_present}");
        }
        if burst_step != 0 {
            log!("[IOSPerf] IOSurface warm burst accepted slot={burst_step} generation={generation} previous_present={previous_present}");
        }
    }
}

/// True means native consumed the clear, or the guest is stopped after a
/// fatal native failure. Only a recoverable rejection may run the old clear.
pub(crate) fn begin_live_direct_frame(
    key: DirectAttachmentKey,
    previous_present: u64,
    mask: u32,
) -> bool {
    if !live_direct_after_present().is_some_and(|minimum| previous_present >= minimum)
        || DRAW_PROBE.load(Ordering::Relaxed) != NO_DRAW_PROBE
        || normal_direct() && previous_present < DIRECT_REARM_AFTER.load(Ordering::Relaxed)
    {
        return false;
    }
    let DirectAttachmentKey { framebuffer, color, generation, dimensions: (width, height), .. } = key;
    if !crate::ios_display::presentation_matches((width.max(0) as u32, height.max(0) as u32)) {
        crate::ios_display::note_direct_refusal(
            "destination-mismatch",
            crate::ios_display::drawable_pixels().unwrap_or((0, 0)),
            (width.max(0) as u32, height.max(0) as u32),
        );
        rearm_normal_direct(previous_present.saturating_add(30));
        return false;
    }
    let reuse_probe_surface = reuse_direct_attachment_probe_surface();
    let verified = VERIFIED_DIRECT_ATTACHMENT.with(Cell::get);
    if verified != Some(key) {
        if reuse_probe_surface
            && verified.is_some()
            && !DIRECT_FRAME_ATTEMPTED.swap(true, Ordering::Relaxed)
        {
            discard_warmed_direct_attachment(None);
            log!("[IOSPerf] IOSurface live event=rejected reason=warmed-attachment-key accepted=0 retired=0 aborted=0");
        }
        return false;
    }
    if !gl_context_trusted() || !async_foreground() {
        return false;
    }
    if DIRECT_FRAME_ATTEMPTED.swap(true, Ordering::Relaxed)
        && !direct_retry_ready(key, previous_present)
    {
        return false;
    }
    let prepare_started = Instant::now();
    let surface = if reuse_probe_surface {
        WARMED_DIRECT_ATTACHMENT.with(|slot| take_warmed_attachment(slot, key))
    } else {
        Surface::new((width as u32, height as u32))
    };
    let Some(surface) = surface else {
        discard_warmed_direct_attachment(None);
        rearm_normal_direct(previous_present.saturating_add(60));
        if reuse_probe_surface {
            log!("[IOSPerf] IOSurface live event=rejected reason=warmed-attachment-missing accepted=0 retired=0 aborted=0");
            return false;
        }
        log!("[IOSPerf] IOSurface live event=rejected reason=allocation accepted=0 retired=0 aborted=0");
        return false;
    };
    let burst_step = if reuse_probe_surface && warm_burst_frames() > 1 {
        WARM_BURST.with(|burst| {
            let mut burst = burst.borrow_mut();
            let step = burst.first_step(key);
            if step != 0 {
                burst.pinned[0] = Some(surface.clone());
            }
            step
        })
    } else {
        0
    };
    let status = unsafe {
        touchhle_ios_surface_direct_frame_begin(
            surface.0.as_ptr(),
            framebuffer,
            color,
            width,
            height,
            generation,
            previous_present,
            mask,
            reuse_probe_surface,
            false,
        )
    };
    match status {
        1 => {
            LIVE_DIRECT_FRAME.with(|active| {
                accept_live_frame(
                    &mut active.borrow_mut(),
                    surface,
                    key,
                    previous_present,
                    prepare_started,
                    reuse_probe_surface,
                    burst_step,
                );
            });
            true
        }
        0xd502 | 0xd504 => {
            mark_context_untrusted();
            log!("[IOSPerf] IOSurface live event=begin-failed status={status:#x} accepted=0 retired=0 aborted=0");
            true
        }
        _ => {
            discard_warmed_direct_attachment(None);
            rearm_normal_direct(previous_present.saturating_add(60));
            log!("[IOSPerf] IOSurface live event=rejected status={status:#x} accepted=0 retired=0 aborted=0");
            false
        }
    }
}

/// One deadline per accepted producer frame. Repeated unforced calls cannot
/// extend it, and a forced composition always takes its normal path.
pub(crate) fn live_direct_compositor_deadline(force: bool, now: Instant) -> Option<Instant> {
    if force || !direct_frame_open() || !gl_context_trusted() {
        return None;
    }
    let deadline =
        LIVE_DIRECT_FRAME.with(|active| active.borrow().as_ref()?.compositor_defer_until)?;
    if now >= deadline {
        log_once!("[IOSPerf] IOSurface live unforced composition hold expired");
        return None;
    }
    if !unsafe { touchhle_ios_surface_direct_frame_current() } {
        return None;
    }
    log_once!("[IOSPerf] IOSurface live deferred unforced composition for the accepted frame (200 ms limit)");
    Some(deadline)
}

pub(crate) fn live_direct_draw_timing_pending() -> bool {
    LIVE_DRAW_TIMING.load(Ordering::Relaxed)
}

pub(crate) fn arm_live_direct_draw_timing(context: u32, framebuffer: Option<u32>, guest_lr: u32) {
    if DRAW_PROBE.load(Ordering::Relaxed) == STOCK_DRAW_PROBE {
        with_stock_draw_frame(|frame| {
            if frame.tracks_draw(context, framebuffer) {
                frame.timing.armed_guest_lr = Some(guest_lr);
            }
        });
        return;
    }
    LIVE_DIRECT_FRAME.with(|active| {
        let mut active = active.borrow_mut();
        if let Some(frame) = active.as_mut().filter(|frame| {
            !frame.sealed && frame.context == context && Some(frame.framebuffer) == framebuffer
        }) {
            if let Some(timing) = &mut frame.draw_timing {
                timing.armed_guest_lr = Some(guest_lr);
            }
        }
    });
}

fn with_native_draw_timing<R>(
    probe: u8,
    f: impl FnOnce(Instant, &mut DrawTiming) -> R,
) -> Option<R> {
    match probe {
        DIRECT_DRAW_PROBE => LIVE_DIRECT_FRAME.with(|active| {
            let mut active = active.borrow_mut();
            let frame = active.as_mut()?;
            Some(f(frame.accepted_at, frame.draw_timing.as_mut()?))
        }),
        STOCK_DRAW_PROBE => with_stock_draw_frame(|frame| {
            frame
                .present_entry
                .is_none()
                .then(|| f(frame.started, &mut frame.timing))
        })
        .flatten(),
        _ => None,
    }
}

pub(crate) struct NativeDrawStart {
    wall: Instant,
    cpu: Option<Duration>,
    guest_lr: u32,
}

fn host_thread_cpu_time() -> Option<Duration> {
    let mut time = std::mem::MaybeUninit::<libc::timespec>::uninit();
    let time = unsafe {
        if libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, time.as_mut_ptr()) != 0 {
            return None;
        }
        time.assume_init()
    };
    let seconds = u64::try_from(time.tv_sec).ok()?;
    let nanoseconds = u32::try_from(time.tv_nsec).ok()?;
    (nanoseconds < 1_000_000_000).then(|| Duration::new(seconds, nanoseconds))
}

pub(crate) fn live_direct_native_draw_start() -> Option<NativeDrawStart> {
    if !live_direct_draw_timing_pending() {
        return None;
    }
    let probe = DRAW_PROBE.load(Ordering::Relaxed);
    let guest_lr = with_native_draw_timing(probe, |_, timing| timing.armed_guest_lr.take())??;
    let cpu = host_thread_cpu_time();
    let wall = Instant::now();
    if probe == STOCK_DRAW_PROBE && stock_draw_expired(wall) {
        finish_stock_draw_timing("deadline", false);
        return None;
    }
    Some(NativeDrawStart {
        wall,
        cpu,
        guest_lr,
    })
}

pub(crate) fn live_direct_native_draw_end(
    start: Option<NativeDrawStart>,
    mode: u32,
    count: i32,
    index_type: Option<u32>,
) {
    let Some(start) = start else { return };
    let end = Instant::now();
    let cpu_elapsed = start
        .cpu
        .and_then(|begin| host_thread_cpu_time()?.checked_sub(begin));
    let probe = DRAW_PROBE.load(Ordering::Relaxed);
    with_native_draw_timing(probe, |accepted, timing| {
        timing.record(
            accepted,
            start.wall,
            end,
            DrawCall {
                mode,
                count,
                index_type,
                guest_lr: start.guest_lr,
            },
            cpu_elapsed,
        );
    });
    if probe == STOCK_DRAW_PROBE && stock_draw_expired(end) {
        finish_stock_draw_timing("deadline", false);
    }
}

fn stock_draw_expired(now: Instant) -> bool {
    with_stock_draw_frame(|frame| frame.expired(now)) == Some(true)
}

pub(crate) fn live_direct_draw(context: u32, framebuffer: Option<u32>) {
    let probe = DRAW_PROBE.load(Ordering::Relaxed);
    if probe == DIRECT_DRAW_PROBE {
        LIVE_DIRECT_FRAME.with(|active| {
            if let Some(frame) = active.borrow_mut().as_mut() {
                if frame.context == context && Some(frame.framebuffer) == framebuffer {
                    if let Some(timing) = &mut frame.draw_timing {
                        timing.armed_guest_lr = None;
                    }
                    frame.draws += 1;
                }
            }
        });
    } else if probe == STOCK_DRAW_PROBE {
        with_stock_draw_frame(|frame| {
            if frame.tracks_draw(context, framebuffer) {
                frame.timing.armed_guest_lr = None;
                frame.draws += 1;
            }
        });
    }
}

fn direct_frame_is_sealed() -> bool {
    direct_frame_open()
        && LIVE_DIRECT_FRAME.with(|active| active.borrow().as_ref().is_some_and(|f| f.sealed))
}

pub(crate) fn live_direct_can_publish(context: u32) -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    direct_frame_open()
        && *ENABLED.get_or_init(|| {
            // Sealed direct publication is the default. Explicit =0 keeps the
            // old diagnostic path for A/B.
            std::env::var("TOUCHHLE_IOS_SURFACE_SEALED_PUBLISH").as_deref() != Ok("0")
        })
        && LIVE_DIRECT_FRAME.with(|active| {
            active
                .borrow()
                .as_ref()
                .is_some_and(|frame| !frame.sealed && frame.context == context && frame.draws > 0)
        })
}

pub(crate) struct SealedFrame {
    pub(crate) surface: Rc<Surface>,
    pub(crate) dimensions: (u32, u32),
    generation: u64,
    previous_present: u64,
}

impl SealedFrame {
    pub(crate) fn consumer_texture(&self) -> Result<NonZeroU32, i32> {
        let mut status = 0;
        let name = unsafe {
            touchhle_ios_surface_direct_frame_consumer_texture(
                self.surface.0.as_ptr(),
                self.generation,
                self.previous_present,
                &mut status,
            )
        };
        NonZeroU32::new(name).ok_or(status)
    }
}

pub(crate) fn seal_live_direct_frame(
    context: u32,
    drawable: u32,
    color: u32,
    guest_frame: u64,
) -> Option<SealedFrame> {
    if !live_direct_can_publish(context) {
        return None;
    }
    LIVE_DIRECT_FRAME.with(|active| {
        let mut active = active.borrow_mut();
        let frame = active.as_mut()?;
        if frame.drawable != drawable || frame.color != color {
            return None;
        }
        if frame.burst_step != 0 && frame.previous_present.checked_add(1) != Some(guest_frame) {
            WARM_BURST.with(|burst| burst.borrow_mut().disarm(None));
            log!(
                "[IOSPerf] IOSurface warm burst present-mismatch slot={} previous_present={} guest_frame={guest_frame}",
                frame.burst_step, frame.previous_present,
            );
            return None;
        }
        let mut producer_finishes = 0;
        let timing_enabled = frame.draw_timing.is_some();
        let trace = trace_direct_step(frame.burst_step);
        let mut finish_us = u64::MAX;
        let finish_out: *mut u64 = if timing_enabled || (frame.burst_step > 3 && trace) {
            &mut finish_us
        } else {
            std::ptr::null_mut()
        };
        let start = Instant::now();
        if let Some(timing) = &mut frame.phase_timing {
            timing.seal_start = Some(start);
            timing.seal_start_cpu = host_thread_cpu_time();
        }
        let status = unsafe {
            touchhle_ios_surface_direct_frame_seal(
                frame.surface.0.as_ptr(), frame.generation, frame.previous_present,
                &mut producer_finishes, finish_out,
            )
        };
        if let Some(timing) = &mut frame.phase_timing {
            timing.seal_end = Some(Instant::now());
        }
        let producer_finish_us = (finish_us != u64::MAX).then_some(finish_us);
        let seal_us = (status == 1 || timing_enabled).then(|| start.elapsed().as_micros());
        if status == 0xd502 {
            frame.report_draw_timing(start, "seal-restore-failed", status);
            mark_context_untrusted();
        }
        if status != 1 {
            log!(
                "[IOSPerf] IOSurface publish event=seal-failed status={status:#x} \
                 generation={} previous_present={} producer_finishes={producer_finishes} \
                 seal_us={seal_us:?} producer_finish_us={producer_finish_us:?}",
                frame.generation, frame.previous_present,
            );
            return None;
        }
        frame.sealed = true;
        frame.composing = true;
        frame.submitted_guest_frame = guest_frame;
        if frame.burst_step != 0 {
            if trace {
                log!(
                    "[IOSPerf] IOSurface warm burst sealed slot={} generation={} guest_frame={guest_frame}",
                    frame.burst_step, frame.generation,
                );
            }
        }
        if trace {
            log!(
                "[IOSPerf] IOSurface publish event=sealed accepted=1 sealed=1 consumed=0 reverse_copies=0 \
                 generation={} previous_present={} draws={} producer_finishes={producer_finishes} \
                 seal_us={} producer_finish_us={producer_finish_us:?}",
                frame.generation, frame.previous_present, frame.draws, seal_us.unwrap(),
            );
        }
        frame.report_draw_timing(start, "seal", status);
        Some(SealedFrame {
            surface: frame.surface.clone(),
            dimensions: (frame.dimensions.0 as u32, frame.dimensions.1 as u32),
            generation: frame.generation,
            previous_present: frame.previous_present,
        })
    })
}

pub(crate) fn live_direct_before_compositor() -> bool {
    let composing = direct_frame_open()
        && LIVE_DIRECT_FRAME.with(|active| active.borrow().as_ref().is_some_and(|f| f.composing));
    if composing {
        gl_context_trusted()
    } else {
        live_direct_before_change("compositor")
    }
}

pub(crate) type LiveDirectDraw = DrawnSurface<Surface>;

// During direct publication the visible layer can still carry the previous
// frame ID until the swap returns. Inspect the sealed, pending frame only.
pub(crate) fn pending_compositor_frame() -> Option<u64> {
    LIVE_DIRECT_FRAME.with(|active| {
        let active = active.try_borrow().ok()?;
        let pending = active.as_ref().filter(|f| f.composing)?.submitted_guest_frame;
        (pending != 0).then_some(pending)
    })
}

pub(crate) fn live_direct_compositor_draw(surface: &Rc<Surface>) -> Option<LiveDirectDraw> {
    if !direct_frame_open() {
        return None;
    }
    LIVE_DIRECT_FRAME.with(|active| {
        let mut active = active.borrow_mut();
        let frame = active.as_mut().filter(|frame| frame.composing)?;
        let (draw, first) = frame.publication.draw(&frame.surface, surface)?;
        if first && trace_direct_step(frame.burst_step) {
            log!(
                "[IOSPerf] IOSurface publish event=first-compositor-draw \
                 accepted=1 sealed=1 consumed=1 reverse_copies=0 ca_swap_returned=0 \
                 generation={} previous_present={}",
                frame.generation,
                frame.previous_present,
            );
        }
        Some(draw)
    })
}

pub(crate) fn live_direct_compositor_swap_returned(draw: LiveDirectDraw) -> u64 {
    LIVE_DIRECT_FRAME.with(|active| {
        let mut active = active.borrow_mut();
        if let Some(frame) = active.as_mut().filter(|frame| frame.composing) {
            if frame.publication.record_swap(&frame.surface, draw) {
                if let Some(timing) = &mut frame.phase_timing {
                    timing.swap_end = Some(Instant::now());
                }
                if trace_direct_step(frame.burst_step) {
                    log!(
                        "[IOSPerf] IOSurface publish event=ca-swap-returned \
                         accepted=1 sealed=1 consumed=1 reverse_copies=0 ca_swap_returned=1 \
                         generation={} previous_present={}",
                        frame.generation, frame.previous_present,
                    );
                }
                if frame.submitted_guest_frame != 0 {
                    if trace_direct_step(frame.burst_step) {
                        log!(
                            "[IOSPerf] IOSurface warm burst swap-returned slot={} generation={} guest_frame={}",
                            frame.burst_step, frame.generation, frame.submitted_guest_frame,
                        );
                    }
                    if crate::ios_gameplay_swaps::enabled() {
                        return frame.submitted_guest_frame;
                    }
                }
            }
        }
        0
    })
}

pub(crate) fn live_direct_compositor_swap_started() {
    LIVE_DIRECT_FRAME.with(|active| {
        let mut active = active.borrow_mut();
        let timing = active
            .as_mut()
            .filter(|frame| frame.composing)
            .and_then(|frame| frame.phase_timing.as_mut());
        if let Some(timing) = timing {
            timing.swap_start = Some(Instant::now());
        }
    });
}

fn return_to_live_producer(frame: &LiveDirectFrame) -> bool {
    let status = unsafe {
        touchhle_ios_surface_direct_frame_return_to_producer(
            frame.generation,
            frame.previous_present,
        )
    };
    if status != 1 && status != 0xd503 {
        mark_context_untrusted();
        log!("[IOSPerf] IOSurface publish event=producer-restore-failed status={status:#x}");
    }
    status == 1
}

pub(crate) fn complete_live_direct_composition() -> bool {
    let (restored, submitted) = LIVE_DIRECT_FRAME.with(|active| {
        let mut active = active.borrow_mut();
        let Some(frame) = active.as_mut().filter(|frame| frame.composing) else {
            return (false, false);
        };
        frame.composing = false;
        let restored = return_to_live_producer(frame);
        let submitted = frame.publication.swap_returned();
        if restored && submitted && frame.phase_timing.is_some() {
            frame.report_phase_timing(Instant::now());
        }
        if restored && submitted && trace_direct_step(frame.burst_step) {
            log!(
                "[IOSPerf] IOSurface publish event=ca-submission-complete ca_swap_returned=1 \
                 producer_restored=1 generation={} previous_present={}",
                frame.generation,
                frame.previous_present,
            );
        }
        (restored, submitted)
    });
    if !(restored && submitted) {
        WARM_BURST.with(|burst| burst.borrow_mut().disarm(None));
    }
    if restored && !submitted {
        // The native original renderbuffer still holds the previous frame.
        // Preserve the pending color before letting legacy rendering proceed.
        let materialized = live_direct_before_change("publish-no-ca-swap");
        log!(
            "[IOSPerf] IOSurface publish event=ca-submission-incomplete ca_swap_returned=0 \
             producer_restored=1 materialized={}",
            u32::from(materialized),
        );
    }
    restored && submitted
}

pub(crate) fn live_direct_before_draw() -> bool {
    !direct_frame_is_sealed() || live_direct_before_change("draw-first")
}

pub(crate) fn live_direct_before_untracked_clear() -> bool {
    !direct_frame_is_sealed() || live_direct_before_change("non-full-clear")
}

/// True consumes or suppresses the pending guest clear.
pub(crate) fn consume_sealed_clear(
    key: DirectAttachmentKey,
    previous_present: u64,
    mask: u32,
) -> bool {
    if !direct_frame_is_sealed() {
        return false;
    }
    let status = LIVE_DIRECT_FRAME.with(|active| {
        let mut active = active.borrow_mut();
        let frame = active.as_ref().unwrap();
        if frame.composing {
            WARM_BURST.with(|burst| burst.borrow_mut().disarm(None));
            return 0xd503;
        }
        if frame.attachment_key() != key {
            return 0;
        }
        if !frame.publication.swap_returned() {
            return 0;
        }
        if !return_to_live_producer(frame) {
            WARM_BURST.with(|burst| burst.borrow_mut().disarm(None));
            return 0xd503;
        }
        let generation = key.generation;
        if frame.burst_step != 0 {
            let from = frame.previous_present;
            let slot = frame.burst_step + 1;
            let recycle = slot > 3;
            let next = WARM_BURST.with(|burst| {
                let mut burst = burst.borrow_mut();
                if slot > warm_burst_frames() {
                    return None;
                }
                if recycle {
                    return burst.take_recycled(key, slot, from, previous_present);
                }
                let next = burst.take_next(key, frame.burst_step, from, previous_present)?;
                burst.pinned[slot - 1] = Some(next.clone());
                Some(next)
            });
            if let Some(surface) = next {
                let started = Instant::now();
                let mut consumer_finish_us = u64::MAX;
                let status = unsafe {
                    touchhle_ios_surface_direct_frame_roll(
                        surface.0.as_ptr(),
                        generation,
                        from,
                        previous_present,
                        mask,
                        recycle,
                        &mut consumer_finish_us,
                    )
                };
                if status == 1 {
                    if trace_direct_step(slot) {
                        log!(
                            "[IOSPerf] IOSurface warm burst clear-turnover generation={generation} from_previous_present={from} to_previous_present={previous_present} next_slot={slot} reverse_copies=0"
                        );
                        if recycle {
                            let finish = (consumer_finish_us != u64::MAX).then_some(consumer_finish_us);
                            log!("[IOSPerf] IOSurface direct slot reused step={slot} consumer_finish_us={finish:?}");
                        }
                    }
                    accept_live_frame(&mut active, surface, key, previous_present, started, true, slot);
                    return 1;
                }
                log!(
                    "[IOSPerf] IOSurface warm burst turnover-rejected generation={generation} next_slot={slot} status={status:#x}"
                );
                if matches!(status, 0xd502 | 0xd503 | 0xd504) {
                    WARM_BURST.with(|burst| burst.borrow_mut().disarm(None));
                    return if status == 0xd504 { 0xd502 } else { status };
                }
            }
            if recycle && slot <= warm_burst_frames() {
                log!("[IOSPerf] IOSurface warm burst recycling unavailable generation={generation} next_slot={slot}");
            }
            WARM_BURST.with(|burst| burst.borrow_mut().disarm(None));
        }
        let status = unsafe {
            touchhle_ios_surface_direct_frame_clear_sealed(
                frame.generation,
                frame.previous_present,
                mask,
            )
        };
        if status == 1 {
            log!(
                "[IOSPerf] IOSurface publish event=clear-exit accepted=1 sealed=1 consumed=1 \
                 reverse_copies=0 ca_swap_returned=1 generation={} previous_present={}",
                frame.generation,
                frame.previous_present,
            );
            if frame.burst_step != 0 {
                log!(
                    "[IOSPerf] IOSurface warm burst clear-exit slot={} generation={generation} previous_present={}",
                    frame.burst_step, frame.previous_present,
                );
            }
            *active = None;
            DRAW_PROBE.store(NO_DRAW_PROBE, Ordering::Relaxed);
            rearm_normal_direct(previous_present.saturating_add(30));
        }
        status
    });
    match status {
        1 | 0xd503 => true,
        0xd502 => {
            mark_context_untrusted();
            true
        }
        _ => !live_direct_before_change("non-full-clear"),
    }
}

fn finish_live_direct_frame(reason: &str, present_owner: Option<u32>) -> bool {
    LIVE_DIRECT_FRAME.with(|active| {
        let mut active = active.borrow_mut();
        let Some(frame) = active.as_ref() else {
            mark_context_untrusted();
            return false;
        };
        if frame.burst_step != 0 {
            WARM_BURST.with(|burst| burst.borrow_mut().disarm(None));
        }
        if frame.composing || !gl_context_trusted() {
            return false;
        }
        if frame.sealed && !return_to_live_producer(frame) {
            return false;
        }
        let started = Instant::now();
        let mut proof = CopybackProof::default();
        let status = unsafe {
            touchhle_ios_surface_direct_frame_finish(frame.generation, frame.previous_present, &mut proof)
        };
        let generation = frame.generation;
        let previous_present = frame.previous_present;
        let draws = frame.draws;
        match status {
            1 => {
                PRESENT_GPU_COPYBACK.fetch_add(1, Ordering::Relaxed);
                if normal_direct() {
                    discard_warmed_direct_attachment(None);
                    // An established burst has already recycled its IOSurface
                    // slots. Retry after one stock frame and a newly verified
                    // full clear. Keep the longer backoff for early failures.
                    let retry_frames = if frame.burst_step > 3 { 2 } else { 60 };
                    rearm_normal_direct(previous_present.saturating_add(retry_frames));
                } else {
                    schedule_direct_retry(frame, reason, started);
                }
                if frame.sealed {
                    log!(
                        "[IOSPerf] IOSurface publish event=legacy-exit reason={reason} accepted=1 \
                         sealed=1 consumed={} reverse_copies=1 ca_swap_returned={} copyback_us={}",
                        u32::from(frame.publication.drew_surface()),
                        u32::from(frame.publication.swap_returned()),
                        started.elapsed().as_micros(),
                    );
                }
                let retired = u32::from(present_owner == Some(frame.context) && draws > 0);
                let aborted = 1 - retired;
                log!(
                    "[IOSPerf] IOSurface live event=restored reason={reason} accepted=1 \
                     retired={retired} aborted={aborted} generation={generation} \
                     previous_present={previous_present} draws={draws} \
                     copy_fbo={:#x} context_restored={} held_us={}",
                    proof.destination_fbo, proof.prior_context_verified,
                    (started - frame.accepted_at).as_micros(),
                );
                frame.report_draw_timing(started, reason, status);
                *active = None;
                DRAW_PROBE.store(NO_DRAW_PROBE, Ordering::Relaxed);
                true
            }
            0xd503 => {
                log_once!("[IOSPerf] IOSurface live event=deferred accepted=1 retired=0 aborted=0");
                false
            }
            _ => {
                mark_context_untrusted();
                log!(
                    "[IOSPerf] IOSurface live event=restore-failed reason={reason} accepted=1 \
                     retired=0 aborted=1 generation={generation} previous_present={previous_present} \
                     draws={draws} status={status:#x} copy_error={:#x} context_restored={}",
                    proof.gl_error, proof.prior_context_verified,
                );
                frame.report_draw_timing(started, reason, status);
                false
            }
        }
    })
}

pub(crate) fn live_direct_before_change(reason: &str) -> bool {
    match DRAW_PROBE.load(Ordering::Relaxed) {
        DIRECT_DRAW_PROBE => return finish_live_direct_frame(reason, None),
        // An unforced UIKit composite can temporarily select the internal
        // host context. The unchanged guest drawable has no IOSurface lease.
        STOCK_DRAW_PROBE if reason != "compositor" => finish_stock_draw_timing(reason, false),
        _ => {}
    }
    gl_context_trusted()
}

pub(crate) fn live_direct_before_texture_delete(context: Option<u32>, names: Option<&[u8]>) -> bool {
    let same_owner = LIVE_DIRECT_FRAME.with(|active| {
        active.borrow().as_ref().is_some_and(|frame| {
            Some(frame.context) == context && !frame.composing
        })
    });
    if let Some(names) = names.filter(|_| same_owner && gl_context_trusted()) {
        let count = names.len() / std::mem::size_of::<u32>();
        if unsafe { touchhle_ios_surface_direct_can_delete_textures(names.as_ptr(), count) } {
            if count != 0 {
                DIRECT_KEPT_TEXTURE_DELETES.fetch_add(1, Ordering::Relaxed);
                log_once!("[IOSPerf] IOSurface direct retained across guest texture deletion");
            }
            return true;
        }
    }
    live_direct_before_change("delete-textures")
}

pub(crate) fn live_direct_before_present(context: u32) -> bool {
    match DRAW_PROBE.load(Ordering::Relaxed) {
        DIRECT_DRAW_PROBE => return finish_live_direct_frame("present", Some(context)),
        STOCK_DRAW_PROBE => {
            let now = Instant::now();
            let invalid = with_stock_draw_frame(|frame| {
                if frame.target.context != context {
                    return Some("present-context");
                }
                if frame.expired(now) {
                    return Some("deadline");
                }
                frame.present_entry.get_or_insert(now);
                None
            })
            .unwrap_or(Some("present-mismatch"));
            LIVE_DRAW_TIMING.store(false, Ordering::Relaxed);
            if let Some(reason) = invalid {
                finish_stock_draw_timing(reason, false);
            }
        }
        _ => {}
    }
    gl_context_trusted()
}

pub(crate) fn live_direct_before_context(context: u32) -> bool {
    let probe = DRAW_PROBE.load(Ordering::Relaxed);
    if probe == STOCK_DRAW_PROBE {
        let same = with_stock_draw_frame(|frame| frame.target.context == context) == Some(true);
        if !same {
            finish_stock_draw_timing("context", false);
        }
    }
    if probe != DIRECT_DRAW_PROBE {
        return gl_context_trusted();
    }
    let same = LIVE_DIRECT_FRAME.with(|active| {
        active
            .borrow()
            .as_ref()
            .is_some_and(|f| f.context == context)
    });
    if same {
        gl_context_trusted()
            && unsafe {
                if direct_frame_is_sealed() {
                    sealed_guest_access()
                } else {
                    check_live_direct_current(ContextCheck::BeforeContext)
                }
            }
    } else {
        finish_live_direct_frame("context", None)
    }
}

pub(crate) fn live_direct_before_bind(target: u32, framebuffer: u32) -> bool {
    let probe = DRAW_PROBE.load(Ordering::Relaxed);
    if probe == STOCK_DRAW_PROBE {
        let same = matches!(target, 0x8d40 | 0x8ca8 | 0x8ca9)
            && with_stock_draw_frame(|frame| frame.target.framebuffer == framebuffer) == Some(true);
        if !same {
            finish_stock_draw_timing("bind", false);
        }
    }
    if probe != DIRECT_DRAW_PROBE {
        return gl_context_trusted();
    }
    let same = target == 0x8d40
        && LIVE_DIRECT_FRAME.with(|active| {
            active
                .borrow()
                .as_ref()
                .is_some_and(|f| f.framebuffer == framebuffer)
        });
    if same {
        gl_context_trusted()
            && unsafe {
                if direct_frame_is_sealed() {
                    sealed_guest_access()
                } else {
                    check_live_direct_current(ContextCheck::BeforeBind)
                }
            }
    } else {
        let restored = finish_live_direct_frame("bind", None);
        if restored {
            log!("[IOSPerf] IOSurface direct exit binding target={target:#x} framebuffer={framebuffer}");
        }
        restored
    }
}

/// Time the existing native identity check only, outside the Rust state
/// lookup and the sealed/restore paths. With timing disabled, call the
/// required check directly and return its result.
unsafe fn check_live_direct_current(check: ContextCheck) -> bool {
    if !live_direct_draw_timing_pending() {
        return touchhle_ios_surface_direct_frame_current();
    }
    let start = Instant::now();
    let current = touchhle_ios_surface_direct_frame_current();
    let elapsed = start.elapsed();
    LIVE_DIRECT_FRAME.with(|active| {
        if let Some(frame) = active.borrow_mut().as_mut().filter(|frame| !frame.sealed) {
            if let Some(timing) = &mut frame.draw_timing {
                timing.record_context_check(check, elapsed, current);
            }
        }
    });
    current
}

fn sealed_guest_access() -> bool {
    let composing = LIVE_DIRECT_FRAME.with(|active| {
        active
            .borrow()
            .as_ref()
            .is_some_and(|frame| frame.composing)
    });
    !composing && unsafe { touchhle_ios_surface_sealed_owner_current() }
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

    pub(crate) fn can_recycle_for_producer(&self) -> bool {
        unsafe { touchhle_ios_surface_allows_producer_view(self.0.as_ptr()) }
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
    pub(crate) guest_frame: u64,
    pub(crate) msaa_resolved: bool,
}

pub(crate) struct FrameTrace {
    id: u64,
    submitted: Instant,
    promoted: Cell<Option<Instant>>,
    consumed: Cell<bool>,
    queued: bool,
    dropped: Cell<bool>,
}

impl FrameTrace {
    pub(crate) fn begin(guest_present: u64, submitted: Instant, queued: bool) -> Option<Rc<Self>> {
        let trace_enabled = async_trace_enabled();
        if !trace_enabled && !async_aggregate_enabled() {
            return None;
        }
        static NEXT_FRAME: AtomicU64 = AtomicU64::new(1);
        let id = NEXT_FRAME.fetch_add(1, Ordering::Relaxed);
        if trace_enabled {
            let state = if queued { "queued" } else { "synchronous" };
            log!(
                "[IOSPerf] IOSurface async frame={id} event={state} guest_present={guest_present}"
            );
        }
        record_aggregate(
            submitted,
            if queued {
                Event::Queued
            } else {
                Event::Synchronous
            },
        );
        Some(Rc::new(Self {
            id,
            submitted,
            promoted: Cell::new(None),
            consumed: Cell::new(false),
            queued,
            dropped: Cell::new(false),
        }))
    }

    pub(crate) fn promoted(&self, now: Instant) {
        if self.promoted.get().is_some() {
            return;
        }
        self.promoted.set(Some(now));
        let age = now.saturating_duration_since(self.submitted);
        record_aggregate(now, Event::Promoted(age));
        if async_trace_enabled() {
            log!(
                "[IOSPerf] IOSurface async frame={} event=promoted submit_to_promote_us={}",
                self.id,
                age.as_micros()
            );
        }
    }

    pub(crate) fn consumed(&self, now: Instant) {
        let Some(promoted) = self.promoted.get() else {
            return;
        };
        if self.consumed.replace(true) {
            return;
        }
        let age = now.saturating_duration_since(self.submitted);
        record_aggregate(now, Event::FirstDraw { id: self.id, age });
        if async_trace_enabled() {
            log!(
                "[IOSPerf] IOSurface async frame={} event=first_compositor_draw \
                 submit_to_draw_us={} promote_to_draw_us={}",
                self.id,
                age.as_micros(),
                now.saturating_duration_since(promoted).as_micros(),
            );
        }
    }

    pub(crate) fn dropped(&self, now: Instant, reason: &str) {
        if self.dropped.replace(true) {
            return;
        }
        let age = now.saturating_duration_since(self.submitted);
        let kind = match reason {
            "producer-timeout" => DropReason::Timeout,
            "context-restored-through-sdl" => DropReason::Rebound,
            _ => DropReason::Other,
        };
        record_aggregate(now, Event::Dropped { reason: kind, age });
        if async_trace_enabled() {
            log!(
                "[IOSPerf] IOSurface async frame={} event=drop reason={reason} pending_us={}",
                self.id,
                age.as_micros(),
            );
        }
    }
}

impl Drop for FrameTrace {
    fn drop(&mut self) {
        // A resize or lifecycle reset can discard a pending copy without an
        // explicit poll error. Its final Rc still accounts for it once.
        if self.queued
            && self.promoted.get().is_none()
            && !self.dropped.get()
            && async_aggregate_enabled()
        {
            let now = Instant::now();
            record_aggregate(
                now,
                Event::Dropped {
                    reason: DropReason::Other,
                    age: now.saturating_duration_since(self.submitted),
                },
            );
        }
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

pub(crate) fn record_async_busy() {
    if async_aggregate_enabled() {
        record_aggregate(Instant::now(), Event::Busy);
    }
}

fn async_aggregate_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    async_producer_enabled()
        && *ENABLED.get_or_init(|| {
            std::env::var("TOUCHHLE_IOS_SURFACE_ASYNC_AGGREGATE").as_deref() == Ok("1")
        })
}

fn record_aggregate(now: Instant, event: Event) {
    if !async_aggregate_enabled() {
        return;
    }
    thread_local! {
        static AGGREGATE: RefCell<Aggregate> = RefCell::new(Aggregate::default());
    }
    let Ok(Some(report)) =
        AGGREGATE.try_with(|aggregate| aggregate.borrow_mut().record(now, event))
    else {
        return;
    };
    let unix_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_millis());
    let window = report.window;
    let counts = window.counts;
    let totals = report.totals;
    log!(
        "[IOSPerf] IOSurface async aggregate unix_ms={unix_ms} window_ms={:.3} \
         queued={} synchronous={} promoted={} first_draws={} first_draw_id={} last_draw_id={} \
         busy_attempts={} dropped_frames={} timeouts={} rebounds={} \
         promote_mean_us={} promote_max_us={} draw_mean_us={} draw_max_us={} \
         drop_mean_us={} drop_max_us={} total_queued={} total_synchronous={} \
         total_promoted={} total_first_draws={} total_busy_attempts={} \
         total_dropped_frames={} total_timeouts={} total_rebounds={}",
        report.elapsed.as_secs_f64() * 1000.0,
        counts.queued,
        counts.synchronous,
        counts.promoted,
        counts.first_draws,
        window.first_draw_id.unwrap_or(0),
        window.last_draw_id.unwrap_or(0),
        counts.busy,
        counts.dropped,
        counts.timeouts,
        counts.rebounds,
        window.promote_age.mean_micros(),
        window.promote_age.max_micros,
        window.draw_age.mean_micros(),
        window.draw_age.max_micros,
        window.drop_age.mean_micros(),
        window.drop_age.max_micros,
        totals.queued,
        totals.synchronous,
        totals.promoted,
        totals.first_draws,
        totals.busy,
        totals.dropped,
        totals.timeouts,
        totals.rebounds,
    );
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
