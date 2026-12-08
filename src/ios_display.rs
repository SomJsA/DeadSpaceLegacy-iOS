/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! Real UIKit scene / drawable / safe-area coordinator for the iOS host.
//!
//! The Objective-C bridge samples `UIWindowScene`, `UIScreen.nativeBounds`,
//! the window's point bounds, its safe-area insets and the actual SDL/EAGL
//! drawable pixels. Notifications bump a generation, but every refresh reads
//! the values again, so a missed notification cannot install stale geometry.
//!
//! Registration only changes the guest's *logical* screen size (portrait
//! points) and forces a full-screen EAGL renderbuffer to the real drawable
//! pixels. The existing viewport/rotation/touch transform then maps the same
//! frame in both directions. We deliberately do not resize or relayout guest
//! UIKit objects mid-run: if a fold/scene swap changes the drawable before the
//! guest recreates its storage, the direct-present path refuses with a reason
//! and the safe path keeps the previous frame. When the guest storage matches
//! the new drawable again, direct presentation re-enters automatically.
//!
//! Normal game presentation keeps CPU readback disabled. This module never
//! requests a readback.

use crate::ios_display_policy::{diff, DisplayGeometry, SafeInsets};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct RawSnapshot {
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
}

static ACTIVE: AtomicBool = AtomicBool::new(false);
static CAMERA_ASPECT_BITS: AtomicU32 = AtomicU32::new(0);
static DRAWABLE_WIDTH: AtomicU32 = AtomicU32::new(0);
static DRAWABLE_HEIGHT: AtomicU32 = AtomicU32::new(0);
static SURFACE_GENERATION: AtomicU64 = AtomicU64::new(0);
static LAST_REFUSAL_GENERATION: AtomicU64 = AtomicU64::new(u64::MAX);
static STATE: Mutex<Option<DisplayGeometry>> = Mutex::new(None);
static LAST_POLL: Mutex<Option<Instant>> = Mutex::new(None);

const REFRESH_INTERVAL: Duration = Duration::from_millis(200);

fn read_snapshot(window: *mut sdl2_sys::SDL_Window) -> Option<DisplayGeometry> {
    let mut raw = RawSnapshot::default();
    let status = unsafe { touchhle_ios_display_snapshot(window, &mut raw) };
    if status != 0 || raw.version != 1 {
        return None;
    }
    DisplayGeometry::new(
        raw.scene_available != 0,
        raw.orientation,
        raw.generation,
        raw.display_id,
        (raw.panel_width as f32, raw.panel_height as f32),
        (raw.drawable_width as f32, raw.drawable_height as f32),
        (raw.point_width as f32, raw.point_height as f32),
        raw.native_scale,
        raw.content_scale,
        SafeInsets {
            top: raw.safe_top,
            left: raw.safe_left,
            bottom: raw.safe_bottom,
            right: raw.safe_right,
        },
    )
}

fn install_atomics(geometry: &DisplayGeometry) {
    let aspect = geometry.camera_aspect().unwrap_or(0.0);
    CAMERA_ASPECT_BITS.store(aspect.to_bits(), Ordering::Relaxed);
    DRAWABLE_WIDTH.store(geometry.drawable_pixels.0, Ordering::Relaxed);
    DRAWABLE_HEIGHT.store(geometry.drawable_pixels.1, Ordering::Relaxed);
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

/// Called once before the guest starts. Returns whether the real display was
/// installed. On failure the caller keeps the legacy device-family path.
pub fn configure(args: &mut Vec<String>) -> bool {
    if std::env::var("TOUCHHLE_IOS_DISPLAY").as_deref() == Ok("0") {
        echo!("[IOSDisplay] disabled by TOUCHHLE_IOS_DISPLAY=0");
        return false;
    }
    let deadline = Instant::now() + Duration::from_millis(1500);
    let mut geometry = read_snapshot(std::ptr::null_mut());
    while geometry.is_none() && Instant::now() < deadline {
        // The scene delegate schedules the host after the window is visible,
        // but a slow first layout can still leave `UIWindow.bounds` empty for
        // a moment. Keep the legacy path only if the scene never arrives.
        std::thread::sleep(Duration::from_millis(50));
        geometry = read_snapshot(std::ptr::null_mut());
    }
    let Some(geometry) = geometry else {
        echo!("[IOSDisplay] scene/drawable unavailable; keeping the legacy screen path");
        return false;
    };
    let points = geometry.portrait_points();
    let scale = parse_scale(&geometry);
    ACTIVE.store(true, Ordering::Relaxed);
    install_atomics(&geometry);
    SURFACE_GENERATION.store(1, Ordering::Relaxed);
    if let Ok(mut state) = STATE.lock() {
        *state = Some(geometry);
    }
    if !args.iter().any(|arg| arg.starts_with("--screen-size=")) {
        args.push(format!("--screen-size={}x{}", points.0, points.1));
    }
    // Must come after the performance pipeline's diagnostic `--scale-hack=3`
    // so the physical panel scale wins for the normal R7 candidate.
    args.push(format!("--scale-hack={scale}"));
    eprintln!(
        "[IOSDisplay] installed {} guest_points={}x{} scale_hack={} camera={:.5} class={} cpu_readback=disabled",
        geometry.summary(),
        points.0,
        points.1,
        scale,
        geometry.camera_aspect().unwrap_or(0.0),
        geometry.camera_class(),
    );
    true
}

pub fn active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

pub fn geometry() -> Option<DisplayGeometry> {
    STATE.lock().ok().and_then(|state| *state)
}

pub fn camera_aspect() -> Option<f32> {
    let bits = CAMERA_ASPECT_BITS.load(Ordering::Relaxed);
    (bits != 0).then(|| f32::from_bits(bits))
}

pub fn drawable_pixels() -> Option<(u32, u32)> {
    let width = DRAWABLE_WIDTH.load(Ordering::Relaxed);
    let height = DRAWABLE_HEIGHT.load(Ordering::Relaxed);
    (width != 0 && height != 0).then_some((width, height))
}

/// Monotonic identity for caches that must rebuild when the drawable/fold/
/// screen changes. Safe-area-only changes do not bump this.
pub fn surface_generation() -> u64 {
    SURFACE_GENERATION.load(Ordering::Relaxed)
}

/// Full-screen layer target in physical pixels, or `None` to keep the legacy
/// bounds-times-scale computation.
pub fn fullscreen_renderbuffer_pixels(layer_points: (u32, u32)) -> Option<(u32, u32)> {
    if !active() {
        return None;
    }
    geometry()?.fullscreen_renderbuffer_pixels(layer_points)
}

/// Whether the current guest frame can be published directly without any
/// stretch/crop. When the display is not installed we keep the legacy path.
pub fn presentation_matches(dimensions: (u32, u32)) -> bool {
    if !active() {
        return true;
    }
    geometry().is_none_or(|geometry| geometry.presentation_matches(dimensions))
}

/// Diagnostic stock-draw timing gate: no hard-coded 960x1440. On the R7 path it
/// only matches the real drawable; on the legacy path any non-degenerate extent
/// is accepted.
pub fn stock_draw_timing_matches(dimensions: (u32, u32)) -> bool {
    if dimensions.0 == 0 || dimensions.1 == 0 {
        return false;
    }
    if !active() {
        return true;
    }
    presentation_matches(dimensions)
}

/// Log a direct-present refusal once per surface generation. The reason is
/// deliberately concrete so a device report can distinguish a stale guest
/// canvas from an unsupported attachment.
pub fn note_direct_refusal(reason: &str, expected: (u32, u32), actual: (u32, u32)) {
    let generation = surface_generation();
    if LAST_REFUSAL_GENERATION.swap(generation, Ordering::Relaxed) == generation {
        return;
    }
    let geometry = geometry();
    eprintln!(
        "[IOSDisplay] direct-refused reason={reason} generation={generation} expected={}x{} actual={}x{} display={}",
        expected.0,
        expected.1,
        actual.0,
        actual.1,
        geometry.map_or_else(|| "unavailable".to_owned(), |g| g.summary()),
    );
}

/// Sample the scene at a bounded rate. Called from the main thread while
/// polling SDL events. A surface change invalidates direct-present caches and
/// re-arms them immediately; the guest's next matching frame can re-enter.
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
    let Some(current) = read_snapshot(window) else {
        return;
    };
    let previous = {
        let Ok(mut state) = STATE.lock() else {
            return;
        };
        let previous = *state;
        if previous == Some(current) {
            return;
        }
        *state = Some(current);
        previous
    };
    install_atomics(&current);
    let changes = previous.map_or_else(
        || crate::ios_display_policy::DisplayChanges {
            scene: true,
            ..Default::default()
        },
        |previous| diff(&previous, &current),
    );
    eprintln!(
        "[IOSDisplay] geometry event={} generation={} {}",
        changes.summary(),
        current.generation,
        current.summary(),
    );
    if changes.surface() {
        let surface_generation = SURFACE_GENERATION.fetch_add(1, Ordering::Relaxed) + 1;
        eprintln!(
            "[IOSDisplay] surface-rebuild generation={surface_generation} reason={}",
            changes.summary()
        );
        #[cfg(feature = "ios-perf-3x")]
        crate::ios_surface_present::on_display_surface_changed(&changes.summary());
    }
}

/// Convenience wrapper used by the window event loop.
pub fn refresh_window(window: &sdl2::video::Window) {
    refresh(window.raw());
}

/// Sampled notification generation, exposed for diagnostics.
pub fn notification_generation() -> u32 {
    unsafe { touchhle_ios_display_generation() }
}
