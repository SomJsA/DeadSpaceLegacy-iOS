/* This Source Code Form is subject to the Mozilla Public License, v. 2.0. */
//! Options selected in the iOS Settings app and applied on the next launch.

pub(crate) fn fps_limit_argument(preference: i32) -> Option<&'static str> {
    match preference {
        30 => Some("--fps-limit=30"),
        60 => Some("--fps-limit=60"),
        70 => Some("--fps-limit=70"),
        -1 => Some("--fps-limit=off"),
        // Zero is the Settings bundle's default. Omit the override so the
        // existing per-game defaults and Documents options still apply.
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::fps_limit_argument;

    #[test]
    fn explicit_frame_rate_limits_use_existing_runtime_arguments() {
        assert_eq!(fps_limit_argument(30), Some("--fps-limit=30"));
        assert_eq!(fps_limit_argument(60), Some("--fps-limit=60"));
        assert_eq!(fps_limit_argument(70), Some("--fps-limit=70"));
        assert_eq!(fps_limit_argument(-1), Some("--fps-limit=off"));
    }

    #[test]
    fn unset_and_unknown_preferences_preserve_game_options() {
        for preference in [0, 1, 29, 71, -2, i32::MIN, i32::MAX] {
            assert_eq!(fps_limit_argument(preference), None);
        }
    }
}
