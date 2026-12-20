/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! Real UIKit scene / drawable / safe-area coordinator for the iOS host.
//!
//! The Objective-C bridge samples `UIWindowScene`, `UIScreen.nativeBounds`,
//! the window's point bounds, its safe-area insets and the actual SDL/EAGL
//! drawable pixels. The **source** geometry is locked once, when the guest is
//! started by Play, and never follows a later fold or output-screen change.
//! The **destination** geometry keeps following the real current output so the
//! presenter can aspect-fit the locked source into it with black bars.
//!
//! This distinction is deliberate: changing the guest canvas or camera aspect
//! at runtime would crop or stretch the original frame. A fold only changes
//! where that frame is presented. Cold start, exit and Play again create a new
//! source lock from the then-current active screen.
//!
//! This module never requests a readback. The renderer's chapter-one probe
//! is separate from display geometry and direct presentation.

use crate::ios_display_policy::{
    diff, DisplayGeometry, OrientationRequests, PlayOrientation, SafeInsets,
};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(crate) struct RawSnapshot {
    version: u32,
    scene_available: u32,
    orientation: u32,
    generation: u32,
    display_id: u32,
    panel_width: u32,
    panel_height: u32,
    drawable_width: u32,
    drawable_height: u32,
    point_width: u32,
    point_height: u32,
    native_scale: f32,
    content_scale: f32,
    safe_top: f32,
    safe_left: f32,
    safe_bottom: f32,
    safe_right: f32,
}

extern "C" {
    fn touchhle_ios_display_snapshot(
        window: *mut sdl2_sys::SDL_Window,
        out: *mut RawSnapshot,
    ) -> i32;
    fn touchhle_ios_display_generation() -> u32;
    fn touchhle_ios_resolution_mode() -> u32;
    fn touchhle_ios_render_scale() -> u32;
    fn touchhle_ios_display_activate_scene();
    fn touchhle_ios_landing_sync_window(window: *mut sdl2_sys::SDL_Window, phase: *const std::ffi::c_char) -> bool;
}

static ACTIVE: AtomicBool = AtomicBool::new(false);
static GUARDED_AXIS: AtomicU32 = AtomicU32::new(0);
static ORIENTATION_REQUESTS: Mutex<OrientationRequests> = Mutex::new(OrientationRequests::new());
/// Locked Play source. Never touched by `refresh`.
static SOURCE: Mutex<Option<DisplayGeometry>> = Mutex::new(None);
/// Locked guest canvas and drawable extent selected at Play.
static RENDER_SOURCE: Mutex<Option<DisplayGeometry>> = Mutex::new(None);
/// Live current output. Updated by refresh only.
static DESTINATION: Mutex<Option<DisplayGeometry>> = Mutex::new(None);
static SOURCE_CAMERA_ASPECT_BITS: AtomicU32 = AtomicU32::new(0);


static DESTINATION_WIDTH: AtomicU32 = AtomicU32::new(0);
static DESTINATION_HEIGHT: AtomicU32 = AtomicU32::new(0);
static SURFACE_GENERATION: AtomicU64 = AtomicU64::new(0);
static LAST_REFUSAL_GENERATION: AtomicU64 = AtomicU64::new(u64::MAX);
static LAST_POLL: Mutex<Option<Instant>> = Mutex::new(None);

const REFRESH_INTERVAL: Duration = Duration::from_millis(200);

fn read_snapshot(window: *mut sdl2_sys::SDL_Window) -> Option<DisplayGeometry> {
    let mut raw = RawSnapshot::default();
    let status = unsafe { touchhle_ios_display_snapshot(window, &mut raw) };
    if status != 0 {
        return None;
    }
    raw.geometry()
}

impl RawSnapshot {
    pub(crate) fn geometry(&self) -> Option<DisplayGeometry> {
        if self.version != 1 {
            return None;
        }
        DisplayGeometry::new(
            self.scene_available != 0,
            self.orientation,
            self.generation,
            self.display_id,
            (self.panel_width as f32, self.panel_height as f32),
            (self.drawable_width as f32, self.drawable_height as f32),
            (self.point_width as f32, self.point_height as f32),
            self.native_scale,
            self.content_scale,
            SafeInsets {
                top: self.safe_top,
                left: self.safe_left,
                bottom: self.safe_bottom,
                right: self.safe_right,
            },
        )
    }
}

fn install_destination_atomics(geometry: &DisplayGeometry) {
    DESTINATION_WIDTH.store(geometry.drawable_pixels.0, Ordering::Relaxed);
    DESTINATION_HEIGHT.store(geometry.drawable_pixels.1, Ordering::Relaxed);
}

fn parse_scale(geometry: &DisplayGeometry) -> u32 {
    std::env::var("TOUCHHLE_IOS_DISPLAY_SCALE")
        .ok()
        .and_then(|value| value.trim().parse::<f32>().ok())
        .filter(|value| value.is_finite() && *value > 0.0)
        .unwrap_or(geometry.native_scale)
        .round()
        .clamp(1.0, 4.0) as u32
}

/// Called once before the guest starts, i.e. at Play. The sampled active
/// screen becomes the immutable source for this guest run. Returns whether the
/// real display was installed; on failure the caller keeps the legacy path.
pub(crate) fn enabled() -> bool {
    std::env::var("TOUCHHLE_IOS_DISPLAY").as_deref() != Ok("0")
}

pub(crate) fn configure(
    args: &mut Vec<String>,
    geometry: Option<DisplayGeometry>,
    required: Option<PlayOrientation>,
) -> bool {
    if !enabled() {
        echo!("[IOSDisplay] disabled by TOUCHHLE_IOS_DISPLAY=0");
        return false;
    }
    let Some(geometry) = geometry.filter(|geometry| geometry.play_orientation().is_some()) else {
        echo!("[IOSDisplay] no usable display at Play; keeping the legacy screen path");
        return false;
    };
    // SDL opens an output window on the scene that is active now. The
    // captured Play geometry remains the guest source if the panel changed.
    unsafe { touchhle_ios_display_activate_scene() };
    use crate::ios_display_policy::ResolutionMode;
    let mode = unsafe {
        ResolutionMode::from_preferences(touchhle_ios_resolution_mode(), touchhle_ios_render_scale())
    };
    let render = mode.render_geometry(geometry);
    *RENDER_SOURCE.lock().unwrap() = Some(render);
    let points = render.portrait_points();
    let scale = match mode {
        ResolutionMode::Smart => parse_scale(&geometry),
        ResolutionMode::Original => 1,
        ResolutionMode::Custom(scale) => scale,
    };
    let aspect = render.camera_aspect().unwrap_or(0.0);
    SOURCE_CAMERA_ASPECT_BITS.store(aspect.to_bits(), Ordering::Relaxed);
    install_destination_atomics(&geometry);
    GUARDED_AXIS.store(
        required.filter(|_| !geometry.is_duo_panel()).map_or(0, |axis| axis as u32),
        Ordering::Relaxed,
    );
    if let Ok(mut requests) = ORIENTATION_REQUESTS.lock() {
        *requests = OrientationRequests::new();
    }
    ACTIVE.store(true, Ordering::Relaxed);
    SURFACE_GENERATION.store(1, Ordering::Relaxed);
    if let Ok(mut source) = SOURCE.lock() {
        *source = Some(geometry);
    }
    if let Ok(mut destination) = DESTINATION.lock() {
        *destination = Some(geometry);
    }
    if !args.iter().any(|arg| arg.starts_with("--screen-size=")) {
        args.push(format!("--screen-size={}x{}", points.0, points.1));
    }
    // Must come after the performance pipeline's diagnostic `--scale-hack=3`
    // so the chosen resolution mode wins for the normal launch.
    args.push(format!("--scale-hack={scale}"));
    eprintln!(
        "[IOSDisplay] source-locked {} guest_points={}x{} scale_hack={} camera={:.5} class={}",
        geometry.summary(),
        points.0,
        points.1,
        scale,
        aspect,
        render.camera_class(),
    );
    eprintln!("[IOSDisplay] launcher resolution mode={mode:?} render={}x{}",
        render.drawable_pixels.0, render.drawable_pixels.1);
    log_composition(&render, &geometry);
    true
}

fn refresh_orientation(
    window: *mut sdl2_sys::SDL_Window,
    current: &DisplayGeometry,
    required: Option<PlayOrientation>,
) {
    let request = ORIENTATION_REQUESTS
        .lock()
        .is_ok_and(|mut requests| requests.update(current, required, Instant::now()));
    if request {
        eprintln!(
            "[IOSDisplay] refresh output orientation required={required:?} {}",
            current.summary(),
        );
        crate::ios_landing::request_orientation(window);
    }
}

pub fn active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

/// Re-orient SDL's display-mode axes from the active UIWindowScene. This is
/// called at configure and again immediately before the guest fullscreen
/// window is built (SDL video may have initialized after configure in the
/// controlled auto-launch path).
pub(crate) fn activate_scene() {
    unsafe { touchhle_ios_display_activate_scene() };
}

/// The immutable Play source used by guest UIScreen, renderbuffer storage and
/// camera aspect.
pub fn source_geometry() -> Option<DisplayGeometry> {
    SOURCE.lock().ok().and_then(|source| *source)
}

/// Guest-only extent, which can differ from the physical Play snapshot.
pub(crate) fn render_source() -> Option<DisplayGeometry> {
    RENDER_SOURCE.lock().ok().and_then(|source| *source)
}

/// The live current output used only for presentation and touch composition.
pub fn destination_geometry() -> Option<DisplayGeometry> {
    DESTINATION.lock().ok().and_then(|destination| *destination)
}

/// Locked source camera aspect. Deliberately not updated by output changes.
pub fn camera_aspect() -> Option<f32> {
    let bits = SOURCE_CAMERA_ASPECT_BITS.load(Ordering::Relaxed);
    (bits != 0).then(|| f32::from_bits(bits))
}

/// Live destination drawable pixels, used by the direct-present guard.
pub fn drawable_pixels() -> Option<(u32, u32)> {
    let width = DESTINATION_WIDTH.load(Ordering::Relaxed);
    let height = DESTINATION_HEIGHT.load(Ordering::Relaxed);
    (width != 0 && height != 0).then_some((width, height))
}

/// Monotonic identity for caches that must rebuild when the output drawable
/// changes. The guest source is not changed by this counter.
pub fn surface_generation() -> u64 {
    SURFACE_GENERATION.load(Ordering::Relaxed)
}

/// Full-screen layer target in physical pixels, computed from the Play source,
/// or `None` to keep the legacy bounds-times-scale computation. A guest storage
/// call that arrives after a fold still gets the original source extent.
pub fn fullscreen_renderbuffer_pixels(layer_points: (u32, u32)) -> Option<(u32, u32)> {
    if !active() {
        return None;
    }
    let source = render_source()?;
    let destination = destination_geometry();
    source.locked_fullscreen_renderbuffer_pixels(layer_points, destination.as_ref())
}

/// Whether the live output has a different pixel extent from the Play source
/// and therefore needs the aspect-fit host presenter instead of the 1:1 direct
/// publication path.
pub fn destination_requires_composition() -> bool {
    match (render_source(), destination_geometry()) {
        (Some(source), Some(destination)) => {
            !source.destination_aspect_matches_source(&destination)
                || !source.destination_matches_source(&destination)
        }
        _ => false,
    }
}

/// Whether the current guest frame can be published directly to the current
/// output without scaling. The guest source is locked, so a fold that changes
/// the output makes this false and presentation goes through the aspect-fit
/// composition path instead.
pub fn presentation_matches(dimensions: (u32, u32)) -> bool {
    if !active() {
        return true;
    }
    match (render_source(), destination_geometry()) {
        (Some(source), Some(destination)) => {
            source.direct_destination_matches(dimensions, &destination)
        }
        _ => false,
    }
}

/// Diagnostic stock-draw timing gate: no hard-coded 960x1440. On the R7 path it
/// only matches the current destination; on the legacy path any non-degenerate
/// extent is accepted.
pub fn stock_draw_timing_matches(dimensions: (u32, u32)) -> bool {
    if dimensions.0 == 0 || dimensions.1 == 0 {
        return false;
    }
    if !active() {
        return true;
    }
    presentation_matches(dimensions)
}

/// Log a direct-present refusal once per output generation. The reason is
/// deliberately concrete so a device report can distinguish a destination
/// mismatch from an unsupported attachment.
pub fn note_direct_refusal(reason: &str, expected: (u32, u32), actual: (u32, u32)) {
    let generation = surface_generation();
    if LAST_REFUSAL_GENERATION.swap(generation, Ordering::Relaxed) == generation {
        return;
    }
    let source = source_geometry();
    let destination = destination_geometry();
    eprintln!(
        "[IOSDisplay] direct-refused reason={reason} generation={generation} expected={}x{} actual={}x{} source={} destination={}",
        expected.0,
        expected.1,
        actual.0,
        actual.1,
        source.map_or_else(|| "unavailable".to_owned(), |g| g.summary()),
        destination.map_or_else(|| "unavailable".to_owned(), |g| g.summary()),
    );
}

fn log_composition(source: &DisplayGeometry, destination: &DisplayGeometry) {
    let Some(aspect) = source.camera_aspect() else {
        return;
    };
    let Some(rect) = crate::ios_display_policy::DisplayGeometry::fit_rect(
        aspect,
        destination.drawable_pixels,
    ) else {
        return;
    };
    static LAST: Mutex<Option<(u32, u32, u32, (u32, u32, u32, u32))>> = Mutex::new(None);
    let key = (
        aspect.to_bits(),
        destination.drawable_pixels.0,
        destination.drawable_pixels.1,
        rect,
    );
    let changed = LAST
        .lock()
        .map(|mut last| {
            if *last == Some(key) {
                false
            } else {
                *last = Some(key);
                true
            }
        })
        .unwrap_or(false);
    if changed {
        eprintln!(
            "[IOSDisplay] compose source_aspect={:.5} source=drawable {}x{} destination={}x{} rect={}x{}+{}+{} bars=left:{} right:{} top:{} bottom:{}",
            aspect,
            source.drawable_pixels.0,
            source.drawable_pixels.1,
            destination.drawable_pixels.0,
            destination.drawable_pixels.1,
            rect.2,
            rect.3,
            rect.0,
            rect.1,
            rect.0,
            destination.drawable_pixels.0.saturating_sub(rect.0 + rect.2),
            rect.1,
            destination.drawable_pixels.1.saturating_sub(rect.1 + rect.3),
        );
    }
}

/// Sample the live output at a bounded rate. This deliberately never updates
/// the Play source (screen points, drawable extent or camera aspect).
pub fn refresh(window: *mut sdl2_sys::SDL_Window) {
    if !active() {
        return;
    }
    {
        let Ok(mut last) = LAST_POLL.lock() else {
            return;
        };
        let now = Instant::now();
        if last.is_some_and(|last| now.duration_since(last) < REFRESH_INTERVAL) {
            return;
        }
        *last = Some(now);
    }
    // A fold can change the active scene or resize the existing one.
    // Rebind the host window before reading its drawable, even if guest
    // rendering has not touched SDL's display-mode list.
    unsafe { touchhle_ios_landing_sync_window(window, c"guest-output".as_ptr()) };
    let Some(current) = read_snapshot(window) else {
        return;
    };
    if current.is_duo_panel() && current.scene_available {
        // The Play axis remains the guest's. UIKit must follow the mask for
        // the active panel, including a fold into a portrait cover shell.
        let required = crate::ios_landing::required_axis(window);
        refresh_orientation(window, &current, required);
    }
    if current.play_orientation().is_none() {
        return;
    }
    if let Some(required) = guarded_axis() {
        if !PlayOrientation::accepts(Some(required), &current) {
            refresh_orientation(window, &current, Some(required));
            return;
        }
    }
    let previous = {
        let Ok(mut destination) = DESTINATION.lock() else {
            return;
        };
        let previous = *destination;
        if previous == Some(current) {
            return;
        }
        *destination = Some(current);
        previous
    };
    install_destination_atomics(&current);
    let changes = previous.map_or_else(
        || crate::ios_display_policy::DisplayChanges {
            scene: true,
            ..Default::default()
        },
        |previous| diff(&previous, &current),
    );
    if let Some(source) = render_source() {
        log_composition(&source, &current);
    }
    eprintln!(
        "[IOSDisplay] output-change event={} generation={} {}",
        changes.summary(),
        current.generation,
        current.summary(),
    );
    if changes.surface() {
        let surface_generation = SURFACE_GENERATION.fetch_add(1, Ordering::Relaxed) + 1;
        eprintln!(
            "[IOSDisplay] destination-generation generation={surface_generation} reason={}",
            changes.summary()
        );
        #[cfg(feature = "ios-perf-3x")]
        crate::ios_surface_present::on_display_surface_changed(&changes.summary());
    }
}

/// Keep ordinary phones from swapping on a transient, prohibited axis.
pub(crate) fn guarded_axis() -> Option<PlayOrientation> {
    PlayOrientation::required(GUARDED_AXIS.load(Ordering::Relaxed))
}

/// Convenience wrapper used by the window event loop.
pub fn refresh_window(window: &sdl2::video::Window) {
    refresh(window.raw());
}

/// Sampled notification generation, exposed for diagnostics.
pub fn notification_generation() -> u32 {
    unsafe { touchhle_ios_display_generation() }
}
