/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! Keep the accepted Android/PC handling of the verified linear fog fragment.

const ORIGINAL: &str = "uniform highp vec2 g_Fog;\n\
uniform highp vec3 g_FogColour;\n\
vec4 Fog(in float z)\n\
{\n\t\
highp float fog = clamp((g_Fog.y - z) * g_Fog.x, 0.0, 1.0);\n   \
return vec4((1.0 - fog) * g_FogColour, fog);\n\
}\n";

pub(super) fn patch(source: &str) -> Option<String> {
    if !source.contains(ORIGINAL) {
        return None;
    }
    let corrected = ORIGINAL.replacen(
        "{\n",
        "{\n    if (g_Fog.y <= 0.0) return vec4(0.0, 0.0, 0.0, 1.0);\n",
        1,
    );
    Some(source.replace(ORIGINAL, &corrected))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_verified_linear_fragment_is_patched() {
        assert!(patch("void main() {}").is_none());
        assert!(patch(&ORIGINAL.replace("highp vec2", "mediump vec2")).is_none());
        let source = format!("// prefix\n{ORIGINAL}// suffix");
        let patched = patch(&source).unwrap();
        assert!(patched.starts_with("// prefix\n") && patched.ends_with("// suffix"));
        assert!(patched.contains("g_Fog.y <= 0.0"));
        assert!(patched.contains("clamp((g_Fog.y - z) * g_Fog.x, 0.0, 1.0)"));
        assert!(patch(&patched).is_none());
    }
}
