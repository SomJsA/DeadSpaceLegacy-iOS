/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! Platform-agnostic arbitrary-aspect / field-of-view policy.
//!
//! The original Dead Space 1.3.34 panel is 3:2 (`480x320` landscape). The
//! engine's camera stores a vertical field of view and derives
//! `m00 = cot(fov/2) / aspect`, `m11 = cot(fov/2)`, where `aspect` is the
//! displayed landscape ratio. Consequently:
//!
//! * at or wider than 3:2 the original projection already keeps the displayed
//!   vertical FOV and exposes more to the sides, so no guest change is needed;
//! * narrower than 3:2 the original would shrink the displayed horizontal
//!   range. Widening the stored vertical FOV by
//!   `2*atan(tan(fov/2) * base/aspect)` keeps the 3:2 horizontal FOV and adds
//!   scene above and below.
//!
//! The policy is a continuous function of the **displayed** aspect ratio. It
//! deliberately has no platform API, device name, fold state or aspect bucket.
//! Integer render scale only changes pixel density and must not be passed here.
//!
//! Platform responsibilities (see `ios_display_policy` on iOS): the real
//! drawable and its conservative recreation, the system-reported safe area,
//! the present/touch mapping, and HUD placement inside the safe rect.

/// Original Dead Space 1.3.34 panel: 480x320 landscape = 3:2.
pub(crate) const DEAD_SPACE_BASE_ASPECT: f32 = 1.5;

/// Tolerance used when comparing the guest's stored camera aspect with the
/// host display aspect. Both sides derive their value from integer extents, so
/// a one-pixel rounding difference is expected.
pub(crate) const ASPECT_TOLERANCE: f32 = 0.01;

/// Aspect ratio of a viewport rectangle. `None` for degenerate, non-finite or
/// non-positive extents.
pub(crate) fn display_aspect(width: u32, height: u32) -> Option<f32> {
    if width == 0 || height == 0 {
        return None;
    }
    let aspect = width as f32 / height as f32;
    aspect.is_finite().then_some(aspect)
}

/// Landscape presentation aspect of a rectangle whose physical axes may be
/// portrait (the iOS EAGL drawable is portrait even while the game presents a
/// landscape frame). This is the aspect the engine's camera uses.
pub(crate) fn landscape_aspect(width: u32, height: u32) -> Option<f32> {
    if width == 0 || height == 0 {
        return None;
    }
    let (long, short) = if width >= height {
        (width, height)
    } else {
        (height, width)
    };
    display_aspect(long, short)
}

/// The vertical FOV the projection should use for this displayed aspect.
///
/// Returns `None` when the original FOV must be kept (display at or wider than
/// `base_aspect`, or invalid input). Returns `Some(widened)` only for displays
/// narrower than `base_aspect`.
///
/// `original_fov_deg` is in degrees, matching the original camera storage.
pub(crate) fn fov_degrees_for_display(
    original_fov_deg: f32,
    base_aspect: f32,
    display_aspect: f32,
) -> Option<f32> {
    if !original_fov_deg.is_finite()
        || original_fov_deg <= 0.0
        || !base_aspect.is_finite()
        || base_aspect <= 0.0
        || !display_aspect.is_finite()
        || display_aspect <= 0.0
    {
        return None;
    }
    if display_aspect >= base_aspect - 0.0005 {
        return None;
    }
    let tan_half = (original_fov_deg.to_radians() * 0.5).tan();
    if !tan_half.is_finite() || tan_half <= 0.0 {
        return None;
    }
    let widened = 2.0
        * (tan_half * (base_aspect / display_aspect))
            .atan()
            .to_degrees();
    if widened.is_finite() && widened > original_fov_deg && widened < 170.0 {
        Some(widened)
    } else {
        None
    }
}

/// Classify a displayed aspect for diagnostics. The labels are descriptive,
/// not policy inputs; the camera only uses the continuous value above.
pub(crate) fn aspect_class(display_aspect: f32) -> &'static str {
    if !display_aspect.is_finite() || display_aspect <= 0.0 {
        "invalid"
    } else if display_aspect < 1.05 {
        "square"
    } else if display_aspect < DEAD_SPACE_BASE_ASPECT - 0.0005 {
        "narrow"
    } else if display_aspect < 1.60 {
        "base"
    } else if display_aspect < 2.05 {
        "wide-16:9"
    } else {
        "wide-21:9"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m00(fov_deg: f32, aspect: f32) -> f32 {
        (fov_deg.to_radians() * 0.5).tan().recip() / aspect
    }

    fn m11(fov_deg: f32) -> f32 {
        (fov_deg.to_radians() * 0.5).tan().recip()
    }

    #[test]
    fn wide_displays_keep_the_original_fov() {
        for aspect in [1.5, 1.6, 1.7778, 1.95, 2.0, 2.2222, 2.3333] {
            assert!(
                fov_degrees_for_display(55.0, DEAD_SPACE_BASE_ASPECT, aspect).is_none(),
                "{aspect}"
            );
        }
    }

    #[test]
    fn narrow_displays_preserve_horizontal_fov_and_extend_vertically() {
        for aspect in [1.4549, 1.4, 4.0 / 3.0, 1.25, 1.0, 0.75] {
            let widened = fov_degrees_for_display(55.0, DEAD_SPACE_BASE_ASPECT, aspect)
                .expect("narrow display must be corrected");
            assert!(widened > 55.0, "{aspect}: {widened}");
            assert!((m00(widened, aspect) - m00(55.0, DEAD_SPACE_BASE_ASPECT)).abs() < 1e-4);
            assert!(
                (m11(widened) - m11(55.0) * aspect / DEAD_SPACE_BASE_ASPECT).abs() < 1e-4,
                "{aspect}"
            );
        }
    }

    #[test]
    fn policy_is_continuous_around_the_base_aspect() {
        let base = DEAD_SPACE_BASE_ASPECT;
        let mut previous = f32::INFINITY;
        for eps in [0.02f32, 0.01, 0.005, 0.002, 0.001] {
            let widened = fov_degrees_for_display(55.0, base, base - eps).unwrap();
            let delta = widened - 55.0;
            assert!(delta > 0.0, "eps={eps} delta={delta}");
            assert!(
                delta < previous,
                "eps={eps} delta={delta} previous={previous}"
            );
            let slope = delta / eps;
            assert!((25.0..40.0).contains(&slope), "eps={eps} slope={slope}");
            previous = delta;
        }
        assert!(fov_degrees_for_display(55.0, base, base).is_none());
        assert!(fov_degrees_for_display(55.0, base, base + 0.002).is_none());
    }

    #[test]
    fn square_and_degenerate_inputs() {
        let square = fov_degrees_for_display(55.0, DEAD_SPACE_BASE_ASPECT, 1.0).unwrap();
        assert!(square > 55.0);
        assert_eq!(display_aspect(640, 640), Some(1.0));
        assert_eq!(display_aspect(0, 640), None);
        assert_eq!(display_aspect(640, 0), None);
        for (fov, aspect) in [
            (f32::NAN, 1.0),
            (f32::INFINITY, 1.0),
            (0.0, 1.0),
            (-1.0, 1.0),
            (55.0, 0.0),
            (55.0, f32::NAN),
            (55.0, -0.5),
        ] {
            assert!(fov_degrees_for_display(fov, DEAD_SPACE_BASE_ASPECT, aspect).is_none());
        }
    }

    #[test]
    fn landscape_aspect_uses_the_long_axis_regardless_of_panel_orientation() {
        assert_eq!(landscape_aspect(1170, 2532), Some(2532.0 / 1170.0));
        assert_eq!(landscape_aspect(2532, 1170), Some(2532.0 / 1170.0));
        assert_eq!(landscape_aspect(2048, 2732), Some(2732.0 / 2048.0));
        assert_eq!(landscape_aspect(0, 2732), None);
    }

    #[test]
    fn aspect_classes_are_descriptive_only() {
        assert_eq!(aspect_class(1.0), "square");
        assert_eq!(aspect_class(4.0 / 3.0), "narrow");
        assert_eq!(aspect_class(1.5), "base");
        assert_eq!(aspect_class(16.0 / 9.0), "wide-16:9");
        assert_eq!(aspect_class(64.0 / 27.0), "wide-21:9");
        assert_eq!(aspect_class(f32::NAN), "invalid");
    }
}
