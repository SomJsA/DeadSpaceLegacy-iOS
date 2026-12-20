/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! Pure geometry policy for the iOS host display.
//!
//! This module is intentionally free of UIKit/SDL/Objective-C so it can be
//! unit-tested on Windows. `ios_display` feeds it a snapshot of the real
//! `UIWindowScene`, window bounds, safe-area insets and drawable pixels.
//!
//! The host keeps the guest's **logical** coordinate system unchanged: the
//! original app lays out its EAGL view from `UIScreen.bounds` in points and
//! stores its camera aspect separately from the UIKit point bounds. We therefore:
//!
//! * report the panel's real portrait point size through `UIScreen.bounds`;
//! * force the EAGL renderbuffer to the real drawable's pixel extent when the
//!   drawable is the full-screen layer;
//! * present that frame through the existing rotation matrix, so the displayed
//!   aspect equals the physical panel and no app-added bars are required;
//! * keep the camera and viewport on the same ordered width-to-height ratio.
//!
//! Safe-area insets do not shrink the 3D background. They are exported so
//! interactive host overlays can stay inside the usable rectangle. Guest
//! UIKit menus are mapped 1:1 by the existing viewport/touch transform.
//!
//! A fold, external-screen or scene swap may change the drawable while the
//! guest has not yet recreated its EAGL storage. The policy reports that as a
//! surface change; the present path then refuses direct publication with a
//! concrete reason instead of presenting stale/extrapolated pixels. Once the
//! guest's storage matches the new drawable again, the direct path re-enters.

use crate::ds_aspect_policy::{aspect_class, display_aspect};
use std::time::{Duration, Instant};

/// Place the original 480×320 shop layout at the center of the guest's
/// logical screen, then project it through the live presentation viewport.
/// The guest keeps the shop art in point units as the screen gets wider.
pub(crate) fn store_canvas(
    (x, y, w, h): (u32, u32, u32, u32),
    (drawable_w, drawable_h): (u32, u32),
    (guest_w, guest_h): (u32, u32),
) -> Option<[f32; 4]> {
    if w == 0 || h == 0 || guest_w == 0 || guest_h == 0
        || x.checked_add(w)? > drawable_w || y.checked_add(h)? > drawable_h
    {
        return None;
    }
    let (guest_w, guest_h) = if (w >= h) == (guest_w >= guest_h) {
        (guest_w as f32, guest_h as f32)
    } else {
        (guest_h as f32, guest_w as f32)
    };
    let scale = (guest_w / 480.0).min(guest_h / 320.0).min(1.0);
    let width = w as f32 * (480.0 * scale / guest_w);
    let height = h as f32 * (320.0 * scale / guest_h);
    let left = x as f32 + (w as f32 - width) * 0.5;
    let top = (drawable_h - y - h) as f32 + (h as f32 - height) * 0.5;
    Some([
        left / drawable_w as f32,
        top / drawable_h as f32,
        width / drawable_w as f32,
        height / drawable_h as f32,
    ])
}

/// Safe-area insets in logical points.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SafeInsets {
    pub top: f32,
    pub left: f32,
    pub bottom: f32,
    pub right: f32,
}

impl SafeInsets {
    pub fn is_zero(self) -> bool {
        self.top <= 0.0 && self.left <= 0.0 && self.bottom <= 0.0 && self.right <= 0.0
    }

    /// Clamp to a sane rectangle. A bogus inset must never make the usable
    /// rectangle negative or steal more than 49% of an axis.
    pub fn clamped(self, points: (u32, u32)) -> Self {
        let (w, h) = (points.0.max(1) as f32, points.1.max(1) as f32);
        let clamp = |value: f32, limit: f32| {
            if value.is_finite() && value > 0.0 {
                value.min(limit)
            } else {
                0.0
            }
        };
        Self {
            top: clamp(self.top, h * 0.49),
            left: clamp(self.left, w * 0.49),
            bottom: clamp(self.bottom, h * 0.49),
            right: clamp(self.right, w * 0.49),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub(crate) enum PlayOrientation {
    Landscape = 1,
    Portrait = 2,
}

impl PlayOrientation {
    pub(crate) fn required(code: u32) -> Option<Self> {
        match code {
            1 => Some(Self::Landscape),
            2 => Some(Self::Portrait),
            _ => None,
        }
    }

    pub(crate) fn accepts(required: Option<Self>, geometry: &DisplayGeometry) -> bool {
        geometry.play_orientation().is_some_and(|orientation| {
            required.is_none_or(|required| required == orientation)
        })
    }
}

/// Refresh UIKit's orientation policy when the active panel changes. Retry a
/// requested axis at most once per second while the same panel is still settling.
pub(crate) struct OrientationRequests {
    last: Option<((u32, u32, u32), Instant)>,
}

impl OrientationRequests {
    pub(crate) const fn new() -> Self {
        Self { last: None }
    }

    pub(crate) fn update(
        &mut self,
        geometry: &DisplayGeometry,
        required: Option<PlayOrientation>,
        now: Instant,
    ) -> bool {
        let (width, height) = geometry.panel_pixels;
        // The logical orientation can swap width and height without switching
        // panels. A fold can also resize an existing UIKit scene.
        let panel = (geometry.display_id, width.min(height), width.max(height));
        let settling = required.is_some() && !PlayOrientation::accepts(required, geometry);
        if self.last.is_some_and(|(previous, at)| {
            previous == panel && (!settling || now.duration_since(at) < Duration::from_secs(1))
        }) {
            return false;
        }
        self.last = Some((panel, now));
        true
    }
}

/// One sample of the real host display.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DisplayGeometry {
    pub scene_available: bool,
    /// `UIInterfaceOrientation`: 1 portrait, 2 upside down, 3 landscape right,
    /// 4 landscape left. Kept numeric to avoid UIKit dependencies.
    pub orientation: u32,
    /// Monotonic notification/hash generation from the Objective-C bridge.
    pub generation: u32,
    /// Stable identity of the screen/window scene (hashed pointer).
    pub display_id: u32,
    /// `UIScreen.nativeBounds` in physical pixels.
    pub panel_pixels: (u32, u32),
    /// Actual EAGL/SDL drawable pixels for the current window.
    pub drawable_pixels: (u32, u32),
    /// `UIWindow.bounds` in logical points (current orientation).
    pub window_points: (u32, u32),
    pub native_scale: f32,
    pub content_scale: f32,
    pub safe_points: SafeInsets,
}

fn valid_extent(value: f32) -> Option<u32> {
    if value.is_finite() && (1.0..(u32::MAX as f32)).contains(&value) {
        Some(value.round() as u32)
    } else {
        None
    }
}

/// User-selected guest canvas. UIKit output always keeps the active panel size.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ResolutionMode {
    Smart,
    Original,
    Custom(u32),
}

impl ResolutionMode {
    pub(crate) fn from_preferences(mode: u32, scale: u32) -> Self {
        match mode {
            1 => Self::Original,
            2 => Self::Custom(scale.clamp(1, 4)),
            _ => Self::Smart,
        }
    }

    pub(crate) fn render_geometry(self, screen: DisplayGeometry) -> DisplayGeometry {
        let mut render = screen;
        let (short, long) = match self {
            Self::Smart => return screen,
            Self::Original => (320, 480),
            Self::Custom(scale) => {
                let (short, long) = screen.portrait_points();
                (short.saturating_mul(scale), long.saturating_mul(scale))
            }
        };
        if self == Self::Original {
            render.window_points = if screen.window_points.0 <= screen.window_points.1 {
                (320, 480)
            } else {
                (480, 320)
            };
        }
        render.drawable_pixels = if screen.drawable_pixels.0 <= screen.drawable_pixels.1 {
            (short, long)
        } else {
            (long, short)
        };
        render
    }
}

impl DisplayGeometry {
    /// Validate a raw snapshot. Returns `None` when even the drawable extent is
    /// unusable; the caller must then keep the previous/legacy path.
    pub fn new(
        scene_available: bool,
        orientation: u32,
        generation: u32,
        display_id: u32,
        panel_pixels: (f32, f32),
        drawable_pixels: (f32, f32),
        window_points: (f32, f32),
        native_scale: f32,
        content_scale: f32,
        safe_points: SafeInsets,
    ) -> Option<Self> {
        let drawable = (
            valid_extent(drawable_pixels.0)?,
            valid_extent(drawable_pixels.1)?,
        );
        let panel = (
            valid_extent(panel_pixels.0).unwrap_or(drawable.0),
            valid_extent(panel_pixels.1).unwrap_or(drawable.1),
        );
        let native_scale = if native_scale.is_finite() && native_scale > 0.0 {
            native_scale
        } else {
            1.0
        };
        let panel_points = (
            (panel.0 as f32 / native_scale).round().max(1.0) as u32,
            (panel.1 as f32 / native_scale).round().max(1.0) as u32,
        );
        // A window that has not completed its first layout can report an empty
        // bounds while the drawable is already valid. Never promote physical
        // pixels to logical points in that case; derive points from the panel.
        let points = (
            valid_extent(window_points.0).unwrap_or(panel_points.0),
            valid_extent(window_points.1).unwrap_or(panel_points.1),
        );
        let content_scale = if content_scale.is_finite() && content_scale > 0.0 {
            content_scale
        } else {
            native_scale
        };
        Some(Self {
            scene_available,
            orientation: orientation.clamp(1, 4),
            generation,
            display_id,
            panel_pixels: panel,
            drawable_pixels: drawable,
            window_points: points,
            native_scale,
            content_scale,
            safe_points: safe_points.clamped(points),
        })
    }

    /// Portrait point extent used for `UIScreen.bounds` / `--screen-size`.
    ///
    /// The window bounds are the authoritative UIKit layout extent. If they
    /// are temporarily unavailable, derive points from the physical panel.
    pub fn portrait_points(&self) -> (u32, u32) {
        let mut points = self.window_points;
        if points.0 == 0 || points.1 == 0 {
            let scale = self.native_scale.max(1.0);
            points = (
                (self.panel_pixels.0 as f32 / scale).round().max(1.0) as u32,
                (self.panel_pixels.1 as f32 / scale).round().max(1.0) as u32,
            );
        }
        if points.0 <= points.1 {
            points
        } else {
            (points.1, points.0)
        }
    }

    /// The Play framebuffer width-to-height ratio the camera must use.
    pub fn camera_aspect(&self) -> Option<f32> {
        display_aspect(self.drawable_pixels.0, self.drawable_pixels.1)
    }

    pub fn camera_class(&self) -> &'static str {
        match self.camera_aspect() {
            Some(_) if self.drawable_pixels.0 < self.drawable_pixels.1 => "portrait",
            Some(aspect) => aspect_class(aspect),
            None => "invalid",
        }
    }

    /// Normalised safe-area fractions in the drawable's point space. Host
    /// text/control overlays use these; the 3D viewport deliberately ignores
    /// them so the scene can reach the continuous physical edge.
    pub fn safe_fractions(&self) -> SafeInsets {
        let w = self.window_points.0.max(1) as f32;
        let h = self.window_points.1.max(1) as f32;
        let safe = self.safe_points.clamped(self.window_points);
        SafeInsets {
            top: safe.top / h,
            left: safe.left / w,
            bottom: safe.bottom / h,
            right: safe.right / w,
        }
    }

    /// Identity of everything that requires a new drawable/surface layout.
    pub fn surface_key(&self) -> (u32, (u32, u32), (u32, u32), (u32, u32)) {
        (
            self.display_id,
            self.panel_pixels,
            self.drawable_pixels,
            self.portrait_points(),
        )
    }

    /// Whether a frame with these pixels can be published directly to the
    /// current drawable without scaling or rotating the pixel buffer.
    pub fn presentation_matches(&self, dimensions: (u32, u32)) -> bool {
        dimensions == self.drawable_pixels
    }

    /// Accept full-screen Play geometry only when the scene points and pixels
    /// describe the same axes and the panel agrees on the physical ratio.
    pub fn is_usable_source(&self) -> bool {
        let (width, height) = self.drawable_pixels;
        let (points_w, points_h) = self.window_points;
        let (panel_w, panel_h) = self.panel_pixels;
        let same_aspect = |(w, h): (u32, u32), (other_w, other_h): (u32, u32)| {
            // Point bounds and drawable dimensions are independently rounded.
            let w = u64::from(w);
            let h = u64::from(h);
            (w * u64::from(other_h)).abs_diff(h * u64::from(other_w)) <= 4 * w.max(h)
        };
        self.scene_available
            && self.display_id != 0
            && width > 0
            && height > 0
            && points_w > 0
            && points_h > 0
            && panel_w > 0
            && panel_h > 0
            && self.native_scale.is_finite()
            && self.native_scale > 0.0
            && same_aspect((points_w, points_h), (width, height))
            && same_aspect(
                (panel_w.min(panel_h), panel_w.max(panel_h)),
                (width.min(height), width.max(height)),
            )
    }

    /// A Play snapshot must agree with UIKit's ordering of the drawable axes.
    pub(crate) fn play_orientation(&self) -> Option<PlayOrientation> {
        if !self.is_usable_source() {
            return None;
        }
        match self.orientation {
            1 | 2 if self.drawable_pixels.0 < self.drawable_pixels.1
                && self.window_points.0 < self.window_points.1 => Some(PlayOrientation::Portrait),
            3 | 4 if self.drawable_pixels.0 > self.drawable_pixels.1
                && self.window_points.0 > self.window_points.1 => Some(PlayOrientation::Landscape),
            _ => None,
        }
    }

    pub(crate) fn is_duo_panel(&self) -> bool {
        let (w, h) = self.panel_pixels;
        matches!((w.min(h), w.max(h)), (1398, 2034) | (2007, 2853))
    }

    pub(crate) fn guest_orientation_argument(&self) -> Option<&'static str> {
        match self.orientation {
            2 => Some("--upside-down"),
            // Keep the stock guest's logical landscape pose on both Duo
            // panels. UIKit's physical landscape direction stays independent.
            3 if self.is_duo_panel() => Some("--landscape-left"),
            3 => Some("--landscape-right"),
            4 => Some("--landscape-left"),
            _ => None,
        }
    }

    /// Exact pixel identity of the play-locked source and the current output.
    /// Orientation is not preserved by a fold, so an axis swap is deliberately
    /// not a direct-publication match.
    pub fn destination_matches_source(&self, destination: &Self) -> bool {
        self.drawable_pixels == destination.drawable_pixels
    }

    /// Whether the source's displayed aspect fills the destination exactly.
    /// Axis swaps (portrait/landscape) and different aspect ratios fail.
    pub fn destination_aspect_matches_source(&self, destination: &Self) -> bool {
        let Some(source_aspect) = self.camera_aspect() else {
            return false;
        };
        Self::fit_rect(source_aspect, destination.drawable_pixels)
            == Some((0, 0, destination.drawable_pixels.0, destination.drawable_pixels.1))
    }

    /// Whether a frame with these pixels can be published directly to the
    /// current destination without any scale at all.
    pub fn direct_destination_matches(&self, dimensions: (u32, u32), destination: &Self) -> bool {
        self.presentation_matches(dimensions)
            && self.destination_matches_source(destination)
            && self.destination_aspect_matches_source(destination)
    }

    /// The renderbuffer extent to allocate for a full-screen EAGL layer.
    ///
    /// Returns `None` when the layer is not the full screen (the app may have
    /// a deliberately smaller EAGL surface); the caller keeps the legacy
    /// bounds-times-scale computation in that case.
    pub fn fullscreen_renderbuffer_pixels(&self, layer_points: (u32, u32)) -> Option<(u32, u32)> {
        let screen = self.portrait_points();
        let layer = if layer_points.0 <= layer_points.1 {
            layer_points
        } else {
            (layer_points.1, layer_points.0)
        };
        if layer != screen {
            return None;
        }
        let (drawable_w, drawable_h) = self.drawable_pixels;
        let (short, long) = if drawable_w <= drawable_h {
            (drawable_w, drawable_h)
        } else {
            (drawable_h, drawable_w)
        };
        // Match the layer's own orientation so the guest's viewport keeps the
        // same axes it laid out from `UIScreen.bounds`.
        if layer_points.0 <= layer_points.1 {
            Some((short, long))
        } else {
            Some((long, short))
        }
    }

    /// Full-screen storage for the play-locked source, even if the guest has
    /// already received a layout for a different output screen. A genuinely
    /// smaller (non-full-screen) layer still keeps the legacy path.
    pub fn locked_fullscreen_renderbuffer_pixels(
        &self,
        layer_points: (u32, u32),
        destination: Option<&Self>,
    ) -> Option<(u32, u32)> {
        let layer = if layer_points.0 <= layer_points.1 {
            layer_points
        } else {
            (layer_points.1, layer_points.0)
        };
        let source_screen = self.portrait_points();
        let destination_screen = destination.map_or(source_screen, |d| d.portrait_points());
        if layer != source_screen && layer != destination_screen {
            return None;
        }
        let (drawable_w, drawable_h) = self.drawable_pixels;
        let (short, long) = if drawable_w <= drawable_h {
            (drawable_w, drawable_h)
        } else {
            (drawable_h, drawable_w)
        };
        if self.window_points.0 <= self.window_points.1 {
            Some((short, long))
        } else {
            Some((long, short))
        }
    }

    /// Centred aspect-fit destination rectangle. The returned rectangle is in
    /// the destination's pixel space; anything outside it is compositor black.
    pub fn fit_rect(
        source_aspect: f32,
        destination: (u32, u32),
    ) -> Option<(u32, u32, u32, u32)> {
        if !source_aspect.is_finite()
            || source_aspect <= 0.0
            || destination.0 == 0
            || destination.1 == 0
        {
            return None;
        }
        let destination_aspect = destination.0 as f32 / destination.1 as f32;
        let (width, height) = if source_aspect < destination_aspect {
            (
                (destination.1 as f32 * source_aspect).round().max(1.0) as u32,
                destination.1,
            )
        } else {
            (
                destination.0,
                (destination.0 as f32 / source_aspect).round().max(1.0) as u32,
            )
        };
        let width = width.min(destination.0).max(1);
        let height = height.min(destination.1).max(1);
        Some((
            (destination.0 - width) / 2,
            (destination.1 - height) / 2,
            width,
            height,
        ))
    }

    pub fn point_in_rect(rect: (u32, u32, u32, u32), point: (f32, f32)) -> bool {
        point.0 >= rect.0 as f32
            && point.0 < (rect.0 + rect.2) as f32
            && point.1 >= rect.1 as f32
            && point.1 < (rect.1 + rect.3) as f32
    }

    /// Log-friendly one-line description.
    pub fn summary(&self) -> String {
        let aspect = self.camera_aspect().unwrap_or(0.0);
        format!(
            "scene={} display={:#x} orientation={} panel={}x{} drawable={}x{} points={}x{} safe={:.1},{:.1},{:.1},{:.1} scale={:.3}/{:.3} aspect={:.5} class={}",
            u8::from(self.scene_available),
            self.display_id,
            self.orientation,
            self.panel_pixels.0,
            self.panel_pixels.1,
            self.drawable_pixels.0,
            self.drawable_pixels.1,
            self.window_points.0,
            self.window_points.1,
            self.safe_points.left,
            self.safe_points.top,
            self.safe_points.right,
            self.safe_points.bottom,
            self.native_scale,
            self.content_scale,
            aspect,
            self.camera_class(),
        )
    }
}

/// What changed between two samples. Used only for logging and conservative
/// cache invalidation; it is not a device/fold classification.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DisplayChanges {
    pub scene: bool,
    pub screen: bool,
    pub drawable: bool,
    pub points: bool,
    pub orientation: bool,
    pub safe_area: bool,
}

impl DisplayChanges {
    pub fn any(self) -> bool {
        self.scene
            || self.screen
            || self.drawable
            || self.points
            || self.orientation
            || self.safe_area
    }

    /// A change that invalidates drawable/surface identity.
    pub fn surface(self) -> bool {
        self.scene || self.screen || self.drawable || self.points
    }

    pub fn summary(self) -> String {
        let mut parts = Vec::new();
        for (set, name) in [
            (self.scene, "scene"),
            (self.screen, "screen"),
            (self.drawable, "drawable"),
            (self.points, "points"),
            (self.orientation, "orientation"),
            (self.safe_area, "safe-area"),
        ] {
            if set {
                parts.push(name);
            }
        }
        if parts.is_empty() {
            "none".to_owned()
        } else {
            parts.join("+")
        }
    }
}

pub fn diff(previous: &DisplayGeometry, current: &DisplayGeometry) -> DisplayChanges {
    DisplayChanges {
        scene: previous.scene_available != current.scene_available
            || previous.display_id != current.display_id,
        screen: previous.panel_pixels != current.panel_pixels,
        drawable: previous.drawable_pixels != current.drawable_pixels,
        points: previous.portrait_points() != current.portrait_points(),
        orientation: previous.orientation != current.orientation,
        safe_area: previous.safe_points != current.safe_points,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn store_canvas_keeps_native_points_on_se3() {
        let [left, top, width, height] =
            store_canvas((0, 0, 1334, 750), (1334, 750), (375, 667)).unwrap();
        assert!((left * 1334.0 - 187.0).abs() < 0.01);
        assert!((top * 750.0 - 55.0).abs() < 0.01);
        assert!((width * 1334.0 - 960.0).abs() < 0.01);
        assert!((height * 750.0 - 640.0).abs() < 0.01);
        let tab_left = (left + width * 321.0 / 480.0) * 1334.0;
        let tab_right = (left + width * 467.0 / 480.0) * 1334.0;
        assert!((tab_left - 829.0).abs() < 0.01);
        assert!((tab_right - 1121.0).abs() < 0.01);
    }

    #[test]
    fn store_canvas_respects_drawable_offsets_and_narrow_guest() {
        assert_eq!(
            store_canvas((60, 30, 960, 640), (1080, 720), (320, 480)),
            Some([60.0 / 1080.0, 50.0 / 720.0, 960.0 / 1080.0, 640.0 / 720.0])
        );
        assert_eq!(
            store_canvas((0, 0, 750, 1334), (750, 1334), (375, 667)),
            Some([0.0, 417.0 / 1334.0, 1.0, 500.0 / 1334.0])
        );
        assert_eq!(store_canvas((2, 0, u32::MAX, 640), (1080, 720), (480, 320)), None);
    }

    fn geometry(
        panel: (u32, u32),
        drawable: (u32, u32),
        points: (u32, u32),
        safe: SafeInsets,
    ) -> DisplayGeometry {
        DisplayGeometry::new(
            true,
            3,
            1,
            0x1234,
            (panel.0 as f32, panel.1 as f32),
            (drawable.0 as f32, drawable.1 as f32),
            (points.0 as f32, points.1 as f32),
            3.0,
            3.0,
            safe,
        )
        .unwrap()
    }

    #[test]
    fn se3_smart_original_and_custom_have_distinct_guest_canvases() {
        let screen = geometry((750, 1334), (1334, 750), (667, 375), SafeInsets::default());
        assert_eq!(ResolutionMode::from_preferences(99, 0), ResolutionMode::Smart);
        assert_eq!(ResolutionMode::Smart.render_geometry(screen), screen);
        let original = ResolutionMode::Original.render_geometry(screen);
        assert_eq!(original.portrait_points(), (320, 480));
        assert_eq!(original.drawable_pixels, (480, 320));
        assert_eq!(original.camera_aspect(), Some(1.5));
        assert_eq!(DisplayGeometry::fit_rect(original.camera_aspect().unwrap(), screen.drawable_pixels), Some((104, 0, 1125, 750)));
        let custom = ResolutionMode::from_preferences(2, 3).render_geometry(screen);
        assert_eq!(custom.portrait_points(), (375, 667));
        assert_eq!(custom.drawable_pixels, (2001, 1125));
        assert_eq!(custom.camera_aspect(), screen.camera_aspect());
        assert!(!custom.destination_matches_source(&screen));
    }

    #[test]
    fn selected_resolution_keeps_play_axes_when_duo_changes_output() {
        let outer = geometry((1398, 2034), (1398, 2034), (466, 678), SafeInsets::default());
        let inner = geometry((2007, 2853), (2853, 2007), (951, 669), SafeInsets::default());
        let custom = ResolutionMode::Custom(2).render_geometry(outer);
        assert_eq!(custom.locked_fullscreen_renderbuffer_pixels((951, 669), Some(&inner)),
            Some((932, 1356)));
        let original = ResolutionMode::Original.render_geometry(inner);
        assert_eq!(original.locked_fullscreen_renderbuffer_pixels((466, 678), Some(&outer)),
            Some((480, 320)));
        assert_eq!(original.locked_fullscreen_renderbuffer_pixels((320, 240), Some(&outer)), None);
    }

    #[test]
    fn iphone_portrait_drawable_uses_its_own_camera_aspect() {
        let g = geometry(
            (1179, 2556),
            (1179, 2556),
            (393, 852),
            SafeInsets::default(),
        );
        assert_eq!(g.portrait_points(), (393, 852));
        assert_eq!(g.camera_aspect(), Some(1179.0 / 2556.0));
        assert_eq!(
            g.fullscreen_renderbuffer_pixels((393, 852)),
            Some((1179, 2556))
        );
        assert!(g.presentation_matches((1179, 2556)));
        assert!(!g.presentation_matches((2556, 1179)));
        assert!(!g.presentation_matches((960, 1440)));
    }

    #[test]
    fn ipad_4_3_portrait_keeps_its_own_pixel_extent() {
        let g = geometry(
            (2048, 2732),
            (2048, 2732),
            (1024, 1366),
            SafeInsets::default(),
        );
        assert_eq!(g.camera_class(), "portrait");
        assert_eq!(
            g.fullscreen_renderbuffer_pixels((1024, 1366)),
            Some((2048, 2732))
        );
    }

    #[test]
    fn smaller_guest_layer_keeps_legacy_bounds_path() {
        let g = geometry(
            (1179, 2556),
            (1179, 2556),
            (393, 852),
            SafeInsets::default(),
        );
        assert_eq!(g.fullscreen_renderbuffer_pixels((320, 480)), None);
    }

    #[test]
    fn safe_insets_are_clamped_and_do_not_change_camera_aspect() {
        let g = geometry(
            (1179, 2556),
            (1179, 2556),
            (393, 852),
            SafeInsets {
                top: 47.0,
                left: 10.0,
                bottom: 34.0,
                right: 10.0,
            },
        );
        let fractions = g.safe_fractions();
        assert!(fractions.top > 0.0 && fractions.top < 0.1);
        assert!(fractions.bottom > 0.0 && fractions.bottom < 0.1);
        assert_eq!(g.camera_aspect(), Some(1179.0 / 2556.0));
        let wild = SafeInsets {
            top: 10000.0,
            left: 10000.0,
            bottom: 10000.0,
            right: 10000.0,
        };
        let clamped = wild.clamped((393, 852));
        assert!(clamped.top < 852.0 * 0.5);
        assert!(clamped.left < 393.0 * 0.5);
    }

    #[test]
    fn fold_screen_swap_is_a_surface_change_but_safe_area_is_not() {
        let outer = geometry(
            (1080, 2340),
            (1080, 2340),
            (360, 780),
            SafeInsets::default(),
        );
        let mut inner = outer;
        inner.safe_points = SafeInsets {
            top: 0.0,
            left: 30.0,
            bottom: 20.0,
            right: 30.0,
        };
        let safe_only = diff(&outer, &inner);
        assert!(safe_only.safe_area);
        assert!(!safe_only.surface());

        let unfolded = geometry(
            (1768, 2208),
            (1768, 2208),
            (884, 1104),
            SafeInsets::default(),
        );
        let swap = diff(&outer, &unfolded);
        assert!(swap.screen && swap.drawable && swap.points);
        assert!(swap.surface());
    }

    #[test]
    fn portrait_point_derivation_handles_landscape_window_bounds() {
        let g = geometry(
            (2556, 1179),
            (1179, 2556),
            (852, 393),
            SafeInsets::default(),
        );
        assert_eq!(g.portrait_points(), (393, 852));
        assert_eq!(
            g.fullscreen_renderbuffer_pixels((852, 393)),
            Some((2556, 1179))
        );
    }

    #[test]
    fn empty_window_bounds_fall_back_to_panel_points() {
        let g = DisplayGeometry::new(
            true,
            3,
            1,
            1,
            (1170.0, 2532.0),
            (1170.0, 2532.0),
            (0.0, 0.0),
            3.0,
            3.0,
            SafeInsets::default(),
        )
        .unwrap();
        assert_eq!(g.window_points, (390, 844));
        assert_eq!(g.portrait_points(), (390, 844));
        assert_eq!(g.fullscreen_renderbuffer_pixels((390, 844)), Some((1170, 2532)));
    }

    fn fixed_source() -> DisplayGeometry {
        DisplayGeometry {
            orientation: 1,
            ..geometry((1398, 2034), (1398, 2034), (466, 678), SafeInsets::default())
        }
    }

    fn inner_destination() -> DisplayGeometry {
        geometry(
            (2853, 2007),
            (2853, 2007),
            (951, 669),
            SafeInsets {
                top: 0.0,
                left: 0.0,
                bottom: 34.0,
                right: 84.0,
            },
        )
    }

    #[test]
    fn outer_play_locks_source_when_folding_to_inner_and_back() {
        let source = fixed_source();
        let inner = inner_destination();
        let aspect = source.camera_aspect().unwrap();
        assert_eq!(aspect, 1398.0 / 2034.0);
        let rect @ (x, y, width, height) =
            DisplayGeometry::fit_rect(aspect, inner.drawable_pixels).unwrap();
        assert!(x > 0);
        assert_eq!(y, 0);
        assert!(width < inner.drawable_pixels.0);
        assert_eq!(height, inner.drawable_pixels.1);
        assert!(!DisplayGeometry::point_in_rect(rect, (10.0, 5.0)));
        assert!(DisplayGeometry::point_in_rect(
            rect, (x as f32 + width as f32 / 2.0, height as f32 / 2.0)
        ));
        let back = DisplayGeometry::fit_rect(aspect, source.drawable_pixels).unwrap();
        assert_eq!(back, (0, 0, 1398, 2034));
        assert!(source.direct_destination_matches(source.drawable_pixels, &source));
        assert!(!source.direct_destination_matches(source.drawable_pixels, &inner));
    }

    #[test]
    fn inner_play_locks_source_when_folding_to_outer_and_back() {
        let source = inner_destination();
        let outer = geometry(
            (2034, 1398),
            (2034, 1398),
            (678, 466),
            SafeInsets::default(),
        );
        let aspect = source.camera_aspect().unwrap();
        assert!((aspect - 2853.0 / 2007.0).abs() < 0.0001);

        let (x, y, width, height) = DisplayGeometry::fit_rect(aspect, outer.drawable_pixels).unwrap();
        assert!(x > 0, "outer output is narrower than the source");
        assert_eq!(y, 0);
        assert!(width < outer.drawable_pixels.0);
        assert_eq!(height, outer.drawable_pixels.1);
        assert!(!DisplayGeometry::point_in_rect((x, y, width, height), (5.0, 10.0)));
        assert!(DisplayGeometry::point_in_rect(
            (x, y, width, height),
            (x as f32 + width as f32 / 2.0, height as f32 / 2.0)
        ));

        let back = DisplayGeometry::fit_rect(aspect, source.drawable_pixels).unwrap();
        assert_eq!(back, (0, 0, 2853, 2007));
        assert!(source.destination_matches_source(&source));
        assert!(!source.destination_matches_source(&outer));
    }

    #[test]
    fn ordinary_iphone_play_is_full_screen() {
        let phone = DisplayGeometry {
            orientation: 1,
            ..geometry((750, 1334), (750, 1334), (375, 667), SafeInsets::default())
        };
        let landscape_output = geometry(
            (1334, 750),
            (1334, 750),
            (667, 375),
            SafeInsets::default(),
        );
        assert!(phone.is_usable_source());
        assert_eq!(
            DisplayGeometry::fit_rect(
                phone.camera_aspect().unwrap(),
                phone.drawable_pixels
            ),
            Some((0, 0, 750, 1334))
        );
        assert!(phone.direct_destination_matches(phone.drawable_pixels, &phone));
        assert!(!phone.direct_destination_matches(phone.drawable_pixels, &landscape_output));
    }

    #[test]
    fn physical_phone_play_waits_for_matching_landscape_orientation_and_pixels() {
        let portrait = DisplayGeometry {
            orientation: 1,
            ..geometry((750, 1334), (750, 1334), (375, 667), SafeInsets::default())
        };
        let mut landscape = DisplayGeometry {
            native_scale: 2.0,
            content_scale: 2.0,
            ..geometry((750, 1334), (1334, 750), (667, 375), SafeInsets::default())
        };
        let horizontal = PlayOrientation::required(1);
        let vertical = PlayOrientation::required(2);
        assert!(!PlayOrientation::accepts(horizontal, &portrait));
        assert!(PlayOrientation::accepts(vertical, &portrait));
        assert!(PlayOrientation::accepts(None, &portrait));
        assert!(!PlayOrientation::accepts(None, &DisplayGeometry { orientation: 1, ..landscape }));
        assert!(!PlayOrientation::accepts(None, &DisplayGeometry {
            drawable_pixels: portrait.drawable_pixels, ..landscape
        }));
        assert!(PlayOrientation::accepts(horizontal, &landscape));
        assert!(!PlayOrientation::accepts(vertical, &landscape));
        landscape.orientation = 4;
        assert!(PlayOrientation::accepts(horizontal, &landscape));
        assert!(PlayOrientation::accepts(None, &landscape));
        assert_eq!(portrait.guest_orientation_argument(), None);
        assert_eq!(landscape.guest_orientation_argument(), Some("--landscape-left"));
        assert_eq!(inner_destination().guest_orientation_argument(), Some("--landscape-left"));
        assert_eq!(landscape.portrait_points(), (375, 667));
        assert!(landscape.direct_destination_matches(landscape.drawable_pixels, &landscape));
    }

    #[test]
    fn duo_fold_refreshes_the_orientation_mask_even_in_the_same_scene() {
        let mut requests = OrientationRequests::new();
        let inner = inner_destination();
        let cover = DisplayGeometry {
            display_id: inner.display_id,
            orientation: 1,
            ..geometry((1398, 2034), (1398, 2034), (466, 678), SafeInsets::default())
        };
        let cover_landscape = DisplayGeometry {
            panel_pixels: (2034, 1398),
            drawable_pixels: (2034, 1398),
            window_points: (678, 466),
            orientation: 3,
            ..cover
        };
        let now = Instant::now();
        let after = |millis| now + Duration::from_millis(millis);
        let landscape = Some(PlayOrientation::Landscape);

        assert!(requests.update(&inner, None, now));
        assert!(requests.update(&cover, landscape, after(100)));
        assert!(!requests.update(&cover, landscape, after(500)));
        assert!(requests.update(&cover, landscape, after(1100)));
        assert!(!requests.update(&cover_landscape, landscape, after(1110)));
        assert!(requests.update(&inner, None, after(1120)));
        assert!(!requests.update(&inner, None, after(4000)));
    }

    #[test]
    fn duo_unrestricted_cover_does_not_retry_when_it_stays_portrait() {
        let mut requests = OrientationRequests::new();
        let cover = DisplayGeometry {
            orientation: 1,
            ..geometry((1398, 2034), (1398, 2034), (466, 678), SafeInsets::default())
        };
        let now = Instant::now();
        assert!(requests.update(&cover, None, now));
        assert!(!requests.update(&cover, None, now + Duration::from_secs(2)));
        assert!(!requests.update(
            &cover,
            Some(PlayOrientation::Portrait),
            now + Duration::from_secs(3),
        ));
    }

    #[test]
    fn same_screen_rotation_keeps_the_locked_source_and_letterboxes() {
        let source = inner_destination();
        let portrait = geometry(
            (2007, 2853),
            (2007, 2853),
            (669, 951),
            SafeInsets::default(),
        );
        let aspect = source.camera_aspect().unwrap();
        let (x, y, width, height) = DisplayGeometry::fit_rect(aspect, portrait.drawable_pixels).unwrap();
        assert_eq!(x, 0);
        assert!(y > 0);
        assert_eq!(width, 2007);
        assert!(height < 2853);
        assert_eq!(source.drawable_pixels, (2853, 2007));
        assert!(!source.destination_matches_source(&portrait));
    }

    #[test]
    fn invalid_or_lagging_active_screen_never_replaces_the_source() {
        let source = fixed_source();
        assert!(source.is_usable_source());
        let mut invalid = source;
        invalid.scene_available = false;
        assert!(!invalid.is_usable_source());
        let mut zero = source;
        zero.display_id = 0;
        assert!(!zero.is_usable_source());
        assert_eq!(source.drawable_pixels, (1398, 2034));
        assert_eq!(source.camera_aspect(), Some(1398.0 / 2034.0));
    }

    #[test]
    fn play_rejects_mixed_panel_and_window_axes() {
        let source = inner_destination();
        assert!(source.is_usable_source());
        let stale_axes = DisplayGeometry {
            window_points: (669, 951),
            ..source
        };
        assert!(!stale_axes.is_usable_source());
        let stale_panel = DisplayGeometry {
            panel_pixels: (1398, 2034),
            ..source
        };
        assert!(!stale_panel.is_usable_source());
        let thin_window = DisplayGeometry {
            window_points: (26, 951),
            drawable_pixels: (78, 2853),
            ..source
        };
        assert!(!thin_window.is_usable_source());
    }

    #[test]
    fn locked_fullscreen_storage_does_not_follow_the_output_screen() {
        let source = fixed_source();
        let inner = inner_destination();
        assert_eq!(
            source.locked_fullscreen_renderbuffer_pixels((466, 678), Some(&inner)),
            Some((1398, 2034))
        );
        assert_eq!(
            source.locked_fullscreen_renderbuffer_pixels((951, 669), Some(&inner)),
            Some((1398, 2034))
        );
        assert_eq!(
            source.locked_fullscreen_renderbuffer_pixels((320, 480), Some(&inner)),
            None
        );
    }

    #[test]
    fn invalid_drawable_is_rejected() {
        assert!(DisplayGeometry::new(
            true,
            3,
            1,
            1,
            (0.0, 0.0),
            (0.0, 0.0),
            (0.0, 0.0),
            0.0,
            0.0,
            SafeInsets::default(),
        )
        .is_none());
    }
}
