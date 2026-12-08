/* This Source Code Form is subject to the Mozilla Public License, v. 2.0. */

//! Observation only. A frame classification describes calls seen by the
//! pinned guest's GL wrappers, without reading or clearing the GL error queue.

use std::collections::{HashMap, HashSet};

const FRAMEBUFFER: u32 = 0x8d40;
const DRAW_FRAMEBUFFER: u32 = 0x8ca9;
const READ_FRAMEBUFFER: u32 = 0x8ca8;
const RENDERBUFFER: u32 = 0x8d41;
const TEXTURE: u32 = 0x1702;
const COLOR_ATTACHMENT0: u32 = 0x8ce0;
#[cfg(target_os = "ios")]
const CLEAR_BUFFER_BITS: u32 = 0x4000 | 0x0100 | 0x0400; // color, depth, stencil
const QUERY_LIMIT: usize = 32;

/// The verified original game path resolves to a single-sample RGBA8 drawable.
/// These are part of the direct-attachment cache identity so a future sampled
/// or format-changed attachment cannot reuse a surface from this one.
pub(crate) const DRAWABLE_COLOR_FORMAT_RGBA8: u32 = 0x8058;
pub(crate) const DRAWABLE_SAMPLES_RESOLVED: u32 = 1;

pub(crate) fn drawable_color_format() -> u32 {
    DRAWABLE_COLOR_FORMAT_RGBA8
}

pub(crate) fn drawable_samples() -> u32 {
    DRAWABLE_SAMPLES_RESOLVED
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum FirstColorOp {
    None,
    FullClear,
    PartialClear,
    Draw,
    Resolve,
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum DirectEvidence {
    NoDrawableWrite,
    NoInitialFullClear,
    UnverifiedBinding,
    MultipleDrawableFbos,
    DrawableReadBeforeClear,
    DrawableReadViaOtherFbo,
    DrawableAttachmentQuery,
    DrawableAttachmentChanged,
    Resolve,
    ObservedFullClear(u32),
}

// Evidence for the completed frame only. A full clear on a verified FBO does
// not authorize changing its attachment in a later frame.
#[derive(Default)]
struct DirectFrame {
    fbo: Option<u32>,
    blocker: Option<DirectEvidence>,
}

impl DirectFrame {
    fn block(&mut self, reason: DirectEvidence) {
        self.blocker.get_or_insert(reason);
    }

    fn write(&mut self, fbo: u32, first: bool, op: FirstColorOp) {
        if *self.fbo.get_or_insert(fbo) != fbo {
            self.block(DirectEvidence::MultipleDrawableFbos);
        }
        if first && op != FirstColorOp::FullClear {
            self.block(DirectEvidence::NoInitialFullClear);
        }
    }

    fn evidence(&self) -> DirectEvidence {
        self.blocker
            .or_else(|| self.fbo.map(DirectEvidence::ObservedFullClear))
            .unwrap_or(DirectEvidence::NoDrawableWrite)
    }
}

#[derive(Default)]
struct Topology {
    generation: u64,
    context: u32,
    drawable: u32,
    drawable_rb: u32,
    dimensions: Option<(i32, i32)>,
    unverified_host_alias: Option<u32>,
    draw: Option<u32>,
    read: Option<u32>,
    verified_binds: HashMap<(u32, u32), u32>,
    // FBO -> (requested type/name, observed type/name).
    attachments: HashMap<u32, ((u32, u32), (u32, u32))>,
    bind_queries: usize,
    attachment_queries: usize,
    separate_read_supported: Option<bool>,
    observed_reads: HashSet<(&'static str, Option<u32>, Option<u32>)>,
    observed_attachment_queries: HashSet<(u32, u32, Option<u32>)>,
    transitions: HashSet<(FirstColorOp, FirstColorOp)>,
    first: Option<FirstColorOp>,
    previous: Option<FirstColorOp>,
    scissor: Option<bool>,
    color_mask: Option<bool>,
    stock_draw_timing: bool,
    frames: u64,
    first_counts: [u64; 6],
    direct_frame: DirectFrame,
    direct_outcomes: HashSet<DirectEvidence>,
    direct_full_clear_frames: u64,
}

impl Topology {
    fn reset(&mut self, context: u32, drawable: u32, drawable_rb: u32, alias: u32) {
        let generation = self.generation + 1;
        *self = Self {
            generation,
            context,
            drawable,
            drawable_rb,
            unverified_host_alias: (alias != 0).then_some(alias),
            ..Self::default()
        };
        if alias != 0 {
            self.attachments.insert(
                alias,
                ((RENDERBUFFER, drawable_rb), (RENDERBUFFER, drawable_rb)),
            );
        }
    }

    fn update_bind(&mut self, target: u32, mapped: u32, actual: Option<u32>) {
        if let Some(actual) = actual {
            if actual == mapped {
                self.verified_binds.insert((target, mapped), actual);
            }
        }
        let observed = actual.or_else(|| self.verified_binds.get(&(target, mapped)).copied());
        if target == FRAMEBUFFER || target == DRAW_FRAMEBUFFER {
            self.draw = observed;
        }
        if target == FRAMEBUFFER || target == READ_FRAMEBUFFER {
            self.read = observed;
        }
    }

    fn is_drawable(&self, fbo: Option<u32>) -> Option<bool> {
        let (_, (kind, name)) = self.attachments.get(&fbo?)?;
        Some(*kind == RENDERBUFFER && *name == self.drawable_rb)
    }

    fn note_color(&mut self, op: FirstColorOp) {
        match (self.draw, self.is_drawable(self.draw)) {
            (Some(fbo), Some(true)) if self.unverified_host_alias != Some(fbo) => {
                self.direct_frame.write(fbo, self.first.is_none(), op);
            }
            (_, Some(false)) => {}
            _ => self.direct_frame.block(DirectEvidence::UnverifiedBinding),
        }
        if self.first.is_none() {
            match self.is_drawable(self.draw) {
                Some(true) => self.first = Some(op),
                Some(false) => {}
                None => self.first = Some(FirstColorOp::Unknown),
            }
        }
    }

    fn note_read(&mut self, resolves: bool) {
        if resolves {
            if self.is_drawable(self.read) != Some(false)
                || self.is_drawable(self.draw) != Some(false)
            {
                self.direct_frame.block(DirectEvidence::Resolve);
            }
            self.note_color(FirstColorOp::Resolve);
        } else if self.is_drawable(self.read) != Some(false) {
            if self.first != Some(FirstColorOp::FullClear) {
                self.direct_frame
                    .block(DirectEvidence::DrawableReadBeforeClear);
            } else if self.read != self.direct_frame.fbo
                || self.is_drawable(self.read) != Some(true)
            {
                self.direct_frame
                    .block(DirectEvidence::DrawableReadViaOtherFbo);
            }
        }
    }

    fn note_attachment_query(&mut self, target: u32) -> Option<u32> {
        let fbo = match target {
            FRAMEBUFFER | DRAW_FRAMEBUFFER => self.draw,
            READ_FRAMEBUFFER => self.read,
            _ => return None,
        };
        if self.is_drawable(fbo) != Some(false) {
            self.direct_frame
                .block(DirectEvidence::DrawableAttachmentQuery);
        }
        fbo
    }

    fn note_attachment_change(&mut self, fbo: u32) {
        if self.direct_frame.fbo == Some(fbo) {
            self.direct_frame
                .block(DirectEvidence::DrawableAttachmentChanged);
        }
    }

    fn clear_op(&self) -> FirstColorOp {
        match (self.scissor, self.color_mask) {
            (Some(false), Some(true)) => FirstColorOp::FullClear,
            (Some(true), _) | (_, Some(false)) => FirstColorOp::PartialClear,
            _ => FirstColorOp::Unknown,
        }
    }

    fn direct_attachment_target(&self) -> Option<u32> {
        let fbo = self.draw?;
        (self.first.is_none()
            && self.direct_frame.blocker.is_none()
            && self.clear_op() == FirstColorOp::FullClear
            && self.read == Some(fbo)
            && self.unverified_host_alias != Some(fbo)
            && self.is_drawable(Some(fbo)) == Some(true))
        .then_some(fbo)
    }

    fn present(&mut self) -> (FirstColorOp, bool) {
        let first = self.first.take().unwrap_or(FirstColorOp::None);
        let transition = self.previous.replace(first).unwrap_or(FirstColorOp::None);
        let changed = self.frames == 0
            || (transition != first && self.transitions.insert((transition, first)));
        self.frames += 1;
        self.first_counts[first as usize] += 1;
        (first, changed)
    }
}

#[cfg(target_os = "ios")]
mod ios {
    use super::*;
    use crate::gles::GLES;
    use crate::ios_surface_present::{DirectAttachmentKey, StockDrawTarget};
    use crate::{objc::id, Environment};
    use std::cell::RefCell;
    use std::sync::OnceLock;

    thread_local! {
        static ACTIVE: RefCell<Topology> = RefCell::new(Topology::default());
    }

    pub(crate) fn enabled() -> bool {
        static ENABLED: OnceLock<bool> = OnceLock::new();
        *ENABLED
            .get_or_init(|| std::env::var("TOUCHHLE_IOS_DRAWABLE_TOPOLOGY").as_deref() == Ok("1"))
    }

    pub(crate) fn invalidate(context: id) {
        if enabled() {
            crate::ios_surface_present::discard_warmed_direct_attachment(Some(context.to_bits()));
            with_context(Some(context.to_bits()), |state| {
                state.context = 0;
                state.first = None;
            });
        }
    }

    pub(crate) fn start(
        env: &Environment,
        context: id,
        drawable: id,
        rb: u32,
        alias: u32,
        dimensions: (u32, u32),
    ) {
        if !enabled()
            || env.bundle.bundle_identifier() != "com.ea.deadspace.bv"
            || env.bundle.bundle_version() != "1.3.34"
            || std::env::var_os("TOUCHHLE_POTATO_NATIVE_GLES2_PC_STATE").is_some()
        {
            return;
        }
        crate::ios_surface_present::direct_drawable_changed();
        ACTIVE.with(|active| {
            let mut state = active.borrow_mut();
            state.reset(context.to_bits(), drawable.to_bits(), rb, alias);
            state.dimensions = i32::try_from(dimensions.0).ok()
                .zip(i32::try_from(dimensions.1).ok())
                .filter(|&(width, height)| width > 0 && height > 0);
            state.stock_draw_timing = crate::ios_display::stock_draw_timing_matches(dimensions)
                && env.options.force_composition
                && !env.options.fast_present;
            log!(
                "[IODrawable] start gen={} context={:#x} drawable={:#x} rb={} host_alias_setup={} \
                 size={}x{} api=GLES2 msaa=1",
                state.generation,
                state.context,
                state.drawable,
                rb,
                alias,
                dimensions.0,
                dimensions.1,
            );
        });
    }

    pub(crate) fn guest_context(effective: id) -> Option<u32> {
        ACTIVE.with(|active| {
            let context = effective.to_bits();
            (context != 0 && active.borrow().context == context).then_some(context)
        })
    }

    fn with_context(context: Option<u32>, inspect: impl FnOnce(&mut Topology)) {
        if let Some(context) = context {
            ACTIVE.with(|active| {
                let mut state = active.borrow_mut();
                if state.context == context {
                    inspect(&mut state);
                }
            });
        }
    }

    pub(crate) fn bind(
        context: Option<u32>,
        gles: &mut dyn GLES,
        target: u32,
        guest: u32,
        mapped: u32,
    ) {
        let mut verify_host_alias = None;
        with_context(context, |state| {
            let known = state.verified_binds.contains_key(&(target, mapped));
            let binding = match target {
                FRAMEBUFFER | DRAW_FRAMEBUFFER => Some(0x8ca6),
                READ_FRAMEBUFFER => {
                    let supported = *state.separate_read_supported.get_or_insert_with(|| {
                        let extensions = unsafe { gles.GetString(0x1f03) };
                        !extensions.is_null()
                            && unsafe {
                                std::ffi::CStr::from_ptr(extensions.cast())
                                    .to_bytes()
                                    .split(|&x| x == b' ')
                                    .any(|extension| {
                                        extension == b"GL_APPLE_framebuffer_multisample"
                                    })
                            }
                    });
                    supported.then_some(0x8caa)
                }
                _ => None,
            };
            let mut actual = None;
            if !known && state.bind_queries < QUERY_LIMIT {
                if let Some(binding) = binding {
                    state.bind_queries += 1;
                    let mut value: i32 = 0;
                    unsafe { gles.GetIntegerv(binding, &mut value) };
                    actual = Some(value as u32);
                    log!("[IODrawable] bind gen={} target={target:#x} guest={guest} mapped={mapped} actual={value}", state.generation);
                }
            }
            state.update_bind(target, mapped, actual);
            if (target == FRAMEBUFFER || target == DRAW_FRAMEBUFFER)
                && state.draw.is_some()
                && state.draw == state.unverified_host_alias
            {
                let alias = state.unverified_host_alias.take().unwrap();
                state.attachments.remove(&alias);
                verify_host_alias = Some((alias, state.drawable_rb));
            }
        });
        if let Some((alias, rb)) = verify_host_alias {
            renderbuffer(context, gles, alias, FRAMEBUFFER, COLOR_ATTACHMENT0, rb);
        }
    }

    fn attachment(
        context: Option<u32>,
        gles: &mut dyn GLES,
        actual_fbo: Option<u32>,
        target: u32,
        attachment: u32,
        requested: (u32, u32),
    ) {
        if attachment != COLOR_ATTACHMENT0 || target != FRAMEBUFFER {
            return;
        }
        with_context(context, |state| {
            if let Some(actual) = actual_fbo {
                state.draw = Some(actual);
            }
            if state
                .draw
                .and_then(|fbo| state.attachments.get(&fbo))
                .is_some_and(|&(prior, actual)| {
                    prior == requested
                        && (actual == requested || (requested.1 == 0 && actual.0 == 0))
                })
            {
                return;
            }
            if state.attachment_queries >= QUERY_LIMIT {
                if let Some(fbo) = state.draw {
                    state.note_attachment_change(fbo);
                    state.attachments.remove(&fbo);
                }
                return;
            }
            state.attachment_queries += 1;
            // glFramebufferRenderbuffer already queried its active FBO. For
            // a texture change, confirm the actual binding before naming it.
            if actual_fbo.is_none() {
                let mut binding = 0;
                unsafe { gles.GetIntegerv(0x8ca6, &mut binding) };
                state.draw = Some(binding as u32);
            }
            let Some(fbo) = state.draw.filter(|&fbo| fbo != 0) else {
                return;
            };
            state.note_attachment_change(fbo);
            let mut kind = 0;
            let mut name = 0;
            unsafe {
                gles.GetFramebufferAttachmentParameterivOES(target, attachment, 0x8cd0, &mut kind);
                if kind as u32 == RENDERBUFFER || kind as u32 == TEXTURE {
                    gles.GetFramebufferAttachmentParameterivOES(
                        target, attachment, 0x8cd1, &mut name,
                    );
                }
            }
            state
                .attachments
                .insert(fbo, (requested, (kind as u32, name as u32)));
            let aliases = state.is_drawable(Some(fbo));
            log!("[IODrawable] color gen={} fbo={fbo} request={requested:?} kind={kind:#x} name={name} aliases={aliases:?}", state.generation);
        });
    }

    pub(crate) fn renderbuffer(
        context: Option<u32>,
        gles: &mut dyn GLES,
        fbo: u32,
        target: u32,
        color: u32,
        name: u32,
    ) {
        attachment(
            context,
            gles,
            Some(fbo),
            target,
            color,
            (RENDERBUFFER, name),
        );
    }

    pub(crate) fn texture(
        context: Option<u32>,
        gles: &mut dyn GLES,
        target: u32,
        color: u32,
        name: u32,
    ) {
        attachment(context, gles, None, target, color, (TEXTURE, name));
    }

    pub(crate) fn scissor(context: Option<u32>, value: bool) {
        with_context(context, |state| state.scissor = Some(value));
    }

    pub(crate) fn color_mask(context: Option<u32>, all: bool) {
        with_context(context, |state| state.color_mask = Some(all));
    }

    fn stock_draw_target(state: &Topology, framebuffer: u32) -> StockDrawTarget {
        StockDrawTarget {
            context: state.context,
            drawable: state.drawable,
            framebuffer,
            color: state.drawable_rb,
            generation: state.generation,
        }
    }

    pub(crate) fn clear(
        context: Option<u32>,
        gles: &mut dyn GLES,
        mask: u32,
    ) -> (bool, Option<(StockDrawTarget, u64)>) {
        let mut consumed = false;
        let mut stock = None;
        with_context(context, |state| {
            if state.first.is_none() && state.is_drawable(state.draw) == Some(true) {
                if state.scissor.is_none() || state.color_mask.is_none() {
                    let mut mask = [0; 4];
                    unsafe {
                        state.scissor = Some(gles.IsEnabled(0x0c11) != 0);
                        gles.GetBooleanv(0x0c23, mask.as_mut_ptr());
                    }
                    state.color_mask = Some(mask.into_iter().all(|v| v != 0));
                }
            }
            if let Some((fbo, dimensions)) = state.direct_attachment_target().zip(state.dimensions) {
                let key = DirectAttachmentKey {
                    context: state.context,
                    drawable: state.drawable,
                    framebuffer: fbo,
                    color: state.drawable_rb,
                    generation: state.generation,
                    dimensions,
                    color_format: drawable_color_format(),
                    samples: drawable_samples(),
                    surface_generation: crate::ios_display::surface_generation(),
                };
                let previous_present =
                    crate::window::DS_FRAME_COUNTER.load(std::sync::atomic::Ordering::Relaxed);
                if crate::ios_surface_present::consume_sealed_clear(
                    key,
                    previous_present,
                    mask,
                ) {
                    consumed = true;
                    state.note_color(state.clear_op());
                    return;
                }
                if state.stock_draw_timing
                    && mask & !CLEAR_BUFFER_BITS == 0
                    && crate::ios_surface_present::stock_draw_timing_requested(previous_present)
                {
                    stock = Some((stock_draw_target(state, fbo), previous_present));
                } else {
                    if crate::ios_surface_present::direct_attachment_probe_pending(previous_present) {
                        crate::ios_surface_present::probe_direct_attachment(key, previous_present);
                    }
                    consumed = crate::ios_surface_present::begin_live_direct_frame(
                        key,
                        previous_present,
                        mask,
                    );
                }
            }
            state.note_color(state.clear_op());
        });
        (consumed, stock)
    }

    pub(crate) fn arm_native_draw_timing(context: Option<u32>, guest_lr: Option<u32>) {
        if let Some(guest_lr) = guest_lr {
            with_context(context, |state| {
                crate::ios_surface_present::arm_live_direct_draw_timing(
                    state.context,
                    state.draw,
                    guest_lr,
                );
            });
        }
    }

    pub(crate) fn draw(context: Option<u32>) {
        with_context(context, |state| {
            crate::ios_surface_present::live_direct_draw(state.context, state.draw);
            state.note_color(FirstColorOp::Draw);
        });
    }

    pub(crate) fn read(context: Option<u32>, operation: &'static str, resolves: bool) {
        with_context(context, |state| {
            if state.observed_reads.len() < QUERY_LIMIT
                && state
                    .observed_reads
                    .insert((operation, state.read, state.draw))
            {
                log!("[IODrawable] read gen={} op={operation} read_fbo={:?} draw_fbo={:?} read_alias={:?} draw_alias={:?}",
                    state.generation, state.read, state.draw, state.is_drawable(state.read), state.is_drawable(state.draw));
            }
            // The guest discard wrapper is a no-op. Include it in the log
            // without treating it as a framebuffer read.
            if operation != "discard-hint" {
                state.note_read(resolves);
            }
        });
    }

    pub(crate) fn guest_attachment_query(
        context: Option<u32>,
        target: u32,
        attachment: u32,
        pname: u32,
    ) {
        if attachment != COLOR_ATTACHMENT0 {
            return;
        }
        with_context(context, |state| {
            let fbo = state.note_attachment_query(target);
            if state.observed_attachment_queries.len() < QUERY_LIMIT
                && state
                    .observed_attachment_queries
                    .insert((target, pname, fbo))
            {
                log!("[IODrawable] guest-color-query gen={} fbo={fbo:?} target={target:#x} pname={pname:#x} aliases={:?}",
                    state.generation, state.is_drawable(fbo));
            }
        });
    }

    pub(crate) fn delete_fbos(context: Option<u32>, fbos: &[u32]) {
        with_context(context, |state| {
            for &fbo in fbos {
                state.note_attachment_change(fbo);
                state.attachments.remove(&fbo);
                state
                    .verified_binds
                    .retain(|&(_, requested), &mut actual| requested != fbo && actual != fbo);
                if state.draw == Some(fbo) {
                    state.draw = None;
                }
                if state.read == Some(fbo) {
                    state.read = None;
                }
            }
        });
    }

    pub(crate) fn forget_rb(context: Option<u32>, rbs: &[u32]) {
        with_context(context, |state| {
            if rbs.contains(&state.drawable_rb) {
                if let Some(fbo) = state.direct_frame.fbo {
                    state.note_attachment_change(fbo);
                }
            }
            state.attachments.retain(|_, &mut (requested, actual)| {
                ![requested, actual]
                    .iter()
                    .any(|(kind, name)| *kind == RENDERBUFFER && rbs.contains(name))
            });
        });
    }

    pub(crate) fn present(context: id, drawable: id, rb: u32, frame: u64) {
        if enabled() {
            let mut stock = None;
            with_context(Some(context.to_bits()), |state| {
                if state.drawable != drawable.to_bits() || state.drawable_rb != rb {
                    log!(
                        "[IODrawable] present-mismatch gen={} frame={frame} drawable={:#x} rb={rb}",
                        state.generation,
                        drawable.to_bits()
                    );
                    state.context = 0;
                    return;
                }
                let direct = std::mem::take(&mut state.direct_frame).evidence();
                if state.stock_draw_timing {
                    if let DirectEvidence::ObservedFullClear(fbo) = direct {
                        if state.draw == Some(fbo) && state.read == Some(fbo) {
                            stock = Some(stock_draw_target(state, fbo));
                        }
                    }
                }
                if matches!(direct, DirectEvidence::ObservedFullClear(_)) {
                    state.direct_full_clear_frames += 1;
                }
                let first_direct_outcome = state.direct_outcomes.len() < QUERY_LIMIT
                    && state.direct_outcomes.insert(direct);
                let (first, changed) = state.present();
                if changed || first_direct_outcome || state.frames % 120 == 0 {
                    log!("[IODrawable] present gen={} frame={frame} rb={rb} read_fbo={:?} draw_fbo={:?} first={first:?} direct_render_evidence={direct:?} direct_full_clear_frames={} frames={} first_counts_none_full_partial_draw_resolve_unknown={:?}",
                        state.generation, state.read, state.draw, state.direct_full_clear_frames, state.frames, state.first_counts);
                }
            });
            crate::ios_surface_present::observe_stock_draw_present(stock, frame);
        }
    }
}

#[cfg(target_os = "ios")]
pub(crate) use ios::*;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_clear_is_only_full_on_the_tracked_drawable() {
        let mut state = Topology::default();
        state.reset(1, 2, 7, 10);
        state.attachments.insert(12, ((TEXTURE, 9), (TEXTURE, 9)));
        state.update_bind(FRAMEBUFFER, 12, Some(12));
        state.note_color(FirstColorOp::Draw);
        state.update_bind(FRAMEBUFFER, 10, Some(10));
        state.scissor = Some(false);
        state.color_mask = Some(true);
        state.note_color(state.clear_op());
        state.note_color(FirstColorOp::Draw);
        assert_eq!(state.present(), (FirstColorOp::FullClear, true));
        state.scissor = Some(true);
        state.note_color(state.clear_op());
        assert_eq!(state.present(), (FirstColorOp::PartialClear, true));
    }

    #[test]
    fn unknown_attachment_cannot_be_reported_as_a_full_clear() {
        let mut state = Topology::default();
        state.reset(1, 2, 7, 10);
        state.update_bind(FRAMEBUFFER, 12, Some(12));
        state.note_color(FirstColorOp::FullClear);
        assert_eq!(state.present(), (FirstColorOp::Unknown, true));
        state.reset(1, 2, 8, 11);
        assert!(state.attachments.get(&10).is_none());
        assert_eq!(state.generation, 2);
    }

    #[test]
    fn split_read_targets_do_not_replace_the_drawable_draw_binding() {
        let mut state = Topology::default();
        state.reset(1, 2, 7, 10);
        state.update_bind(FRAMEBUFFER, 10, Some(10));
        state.update_bind(READ_FRAMEBUFFER, 12, Some(12));
        assert_eq!(state.draw, Some(10));
        assert_eq!(state.read, Some(12));
        state.note_color(FirstColorOp::Resolve);
        assert_eq!(state.present(), (FirstColorOp::Resolve, true));
        state.update_bind(FRAMEBUFFER, 4, Some(10));
        assert_eq!(state.draw, Some(10));
        assert!(!state.verified_binds.contains_key(&(FRAMEBUFFER, 4)));
    }

    fn verified_drawable() -> Topology {
        let mut state = Topology::default();
        state.reset(1, 2, 7, 0);
        state
            .attachments
            .insert(10, ((RENDERBUFFER, 7), (RENDERBUFFER, 7)));
        state.update_bind(FRAMEBUFFER, 10, Some(10));
        state
    }

    #[test]
    fn direct_evidence_requires_a_full_clear_on_the_verified_drawable() {
        let mut state = verified_drawable();
        state.note_color(FirstColorOp::FullClear);
        state.note_color(FirstColorOp::Draw);
        assert_eq!(
            state.direct_frame.evidence(),
            DirectEvidence::ObservedFullClear(10)
        );
        let mut state = verified_drawable();
        state.note_color(FirstColorOp::PartialClear);
        state.note_color(FirstColorOp::FullClear);
        assert_eq!(
            state.direct_frame.evidence(),
            DirectEvidence::NoInitialFullClear
        );
        let mut state = Topology::default();
        state.reset(1, 2, 7, 10);
        state.update_bind(FRAMEBUFFER, 10, Some(10));
        state.note_color(FirstColorOp::FullClear);
        assert_eq!(
            state.direct_frame.evidence(),
            DirectEvidence::UnverifiedBinding
        );
    }

    #[test]
    fn direct_evidence_does_not_conflate_two_drawable_aliases() {
        let mut state = verified_drawable();
        state.note_color(FirstColorOp::FullClear);
        state
            .attachments
            .insert(11, ((RENDERBUFFER, 7), (RENDERBUFFER, 7)));
        state.update_bind(FRAMEBUFFER, 11, Some(11));
        state.note_color(FirstColorOp::Draw);
        assert_eq!(
            state.direct_frame.evidence(),
            DirectEvidence::MultipleDrawableFbos
        );
    }

    #[test]
    fn read_and_query_evidence_is_specific_to_the_drawable() {
        let mut state = verified_drawable();
        state.attachments.insert(12, ((TEXTURE, 8), (TEXTURE, 8)));
        state.update_bind(READ_FRAMEBUFFER, 12, Some(12));
        state.note_read(false);
        state.note_attachment_query(READ_FRAMEBUFFER);
        state.note_color(FirstColorOp::FullClear);
        assert_eq!(
            state.direct_frame.evidence(),
            DirectEvidence::ObservedFullClear(10)
        );
        state.note_attachment_query(FRAMEBUFFER);
        assert_eq!(
            state.direct_frame.evidence(),
            DirectEvidence::DrawableAttachmentQuery
        );
        let mut state = verified_drawable();
        state.note_read(false);
        state.note_color(FirstColorOp::FullClear);
        assert_eq!(
            state.direct_frame.evidence(),
            DirectEvidence::DrawableReadBeforeClear
        );

        let mut state = verified_drawable();
        state.note_color(FirstColorOp::FullClear);
        state.note_read(false);
        assert_eq!(
            state.direct_frame.evidence(),
            DirectEvidence::ObservedFullClear(10)
        );
        state
            .attachments
            .insert(11, ((RENDERBUFFER, 7), (RENDERBUFFER, 7)));
        state.update_bind(READ_FRAMEBUFFER, 11, Some(11));
        state.note_read(false);
        assert_eq!(
            state.direct_frame.evidence(),
            DirectEvidence::DrawableReadViaOtherFbo
        );
    }

    #[test]
    fn changes_and_resolves_do_not_prove_safely_rotatable_color_storage() {
        let mut state = verified_drawable();
        state.note_color(FirstColorOp::FullClear);
        state.note_attachment_change(10);
        assert_eq!(
            state.direct_frame.evidence(),
            DirectEvidence::DrawableAttachmentChanged
        );
        let mut state = verified_drawable();
        state.note_read(true);
        assert_eq!(state.direct_frame.evidence(), DirectEvidence::Resolve);
    }

    #[test]
    fn direct_attachment_requires_first_full_clear_and_matching_read_binding() {
        let mut state = verified_drawable();
        state.scissor = Some(false);
        assert_eq!(state.direct_attachment_target(), None);
        state.color_mask = Some(true);
        assert_eq!(state.direct_attachment_target(), Some(10));
        state.update_bind(READ_FRAMEBUFFER, 12, Some(12));
        assert_eq!(state.direct_attachment_target(), None);
        state.update_bind(FRAMEBUFFER, 10, Some(10));
        state.note_read(false);
        assert_eq!(state.direct_attachment_target(), None);

        let mut state = verified_drawable();
        state.scissor = Some(false);
        state.color_mask = Some(true);
        state.note_color(FirstColorOp::Draw);
        assert_eq!(state.direct_attachment_target(), None);
    }
}
