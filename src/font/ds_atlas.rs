/* This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. */
//! Raster size for the game's Core Graphics bitmap glyph atlas.
//!
//! The guest allocates fixed cells before calling CGContextShowGlyphsAtPoint.
//! At 1.0 the first row of capitals and digits extends past the cell edge.
//! Use the validated phone/PC scale even without a launcher. Keep the guest's
//! advances, text baseline, CoreText and output-resolution scaling independent.

pub(crate) fn scale(bundle_id: &str, configured: Option<&str>) -> f32 {
    let default = if bundle_id.starts_with("com.ea.deadspace.") {
        0.68
    } else {
        1.0
    };
    configured
        .and_then(|s| s.parse::<f32>().ok())
        .filter(|v| v.is_finite() && *v > 0.0)
        .unwrap_or(default)
}

#[cfg(test)]
mod tests {
    use super::scale;

    #[test]
    fn standalone_and_launcher_atlas_sizes_agree() {
        for id in ["com.ea.deadspace.bv", "com.ea.deadspace.inc", "com.ea.deadspace.ipad.bv"] {
            assert_eq!(scale(id, None), 0.68);
            assert_eq!(scale(id, Some("0.68")), scale(id, None));
        }
        for id in ["com.example.other", "com.ea.deadspaceother.bv", ""] {
            assert_eq!(scale(id, None), 1.0);
        }
    }

    #[test]
    fn explicit_diagnostics_override_only_the_current_draw() {
        let id = "com.ea.deadspace.bv";
        assert_eq!(scale(id, Some("1")), 1.0);
        assert_eq!(scale(id, Some("0.62")), 0.62);
        for value in ["", "0", "-1", "NaN", "inf", "bad"] {
            assert_eq!(scale(id, Some(value)), 0.68);
        }
        assert_eq!(scale(id, None), 0.68);
    }
}