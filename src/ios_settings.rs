/* This Source Code Form is subject to the Mozilla Public License, v. 2.0. */
//! Options selected in the iOS Settings app and applied on the next launch.

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct FrameRateSetting {
    pub(crate) argument: Option<&'static str>,
    pub(crate) subtitle: &'static str,
}

fn fps_limit_setting(preference: i32) -> FrameRateSetting {
    let (argument, subtitle) = match preference {
        30 => (Some("--fps-limit=30"), "30 FPS on next launch"),
        60 => (Some("--fps-limit=60"), "60 FPS on next launch"),
        70 => (Some("--fps-limit=70"), "70 FPS on next launch"),
        90 => (Some("--fps-limit=90"), "90 FPS on next launch"),
        120 => (Some("--fps-limit=120"), "120 FPS on next launch"),
        -1 => (Some("--fps-limit=off"), "No Software Limit on next launch"),
        // Omit the override so the existing per-game and Documents options apply.
        _ => (None, "Use Game Options on next launch"),
    };
    FrameRateSetting { argument, subtitle }
}

#[cfg(target_os = "ios")]
extern "C" {
    fn touchhle_ios_fps_limit_preference() -> i32;
}

#[cfg(target_os = "ios")]
pub(crate) fn current_fps_limit_setting() -> FrameRateSetting {
    fps_limit_setting(unsafe { touchhle_ios_fps_limit_preference() })
}

#[cfg(target_os = "ios")]
pub fn current_ios_fps_limit_argument() -> Option<&'static str> {
    current_fps_limit_setting().argument
}

#[cfg(test)]
mod tests {
    use super::{fps_limit_setting, FrameRateSetting};

    #[test]
    fn explicit_preferences_share_the_launch_argument_and_setup_subtitle() {
        for (preference, argument, subtitle) in [
            (30, "--fps-limit=30", "30 FPS on next launch"),
            (60, "--fps-limit=60", "60 FPS on next launch"),
            (70, "--fps-limit=70", "70 FPS on next launch"),
            (90, "--fps-limit=90", "90 FPS on next launch"),
            (120, "--fps-limit=120", "120 FPS on next launch"),
            (-1, "--fps-limit=off", "No Software Limit on next launch"),
        ] {
            assert_eq!(
                fps_limit_setting(preference),
                FrameRateSetting {
                    argument: Some(argument),
                    subtitle,
                }
            );
        }
    }

    #[test]
    fn game_options_and_unknown_preferences_describe_the_existing_game_options() {
        for preference in [0, 1, 29, 71, -2, i32::MIN, i32::MAX] {
            assert_eq!(
                fps_limit_setting(preference),
                FrameRateSetting {
                    argument: None,
                    subtitle: "Use Game Options on next launch",
                }
            );
        }
    }
}
