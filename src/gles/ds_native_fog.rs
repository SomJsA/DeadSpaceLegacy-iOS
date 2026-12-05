/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! Keep the accepted Android/PC handling of the verified linear fog function.
//! The 1.3.34 iPhone renderer can evaluate it per vertex and hand the result
//! to the pixel shader, which adds the fog RGB and multiplies by its alpha.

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

#[cfg(any(test, all(target_os = "ios", feature = "cpu-aot-strict")))]
pub(crate) fn patch_scoped(source: &str) -> Option<String> {
    if !source.contains(ORIGINAL) || source.contains("touchHLE_DsFogDisabled") {
        return None;
    }
    let corrected = ORIGINAL
        .replace(
            "vec4 Fog(in float z)",
            "uniform bool touchHLE_DsFogDisabled;\nvec4 Fog(in float z)",
        )
        .replacen(
            "{\n",
            "{\n    if (touchHLE_DsFogDisabled || g_Fog.y <= 0.0) return vec4(0.0, 0.0, 0.0, 1.0);\n",
            1,
        );
    Some(source.replace(ORIGINAL, &corrected))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_verified_linear_fog_function_is_patched() {
        assert!(patch("void main() {}").is_none());
        assert!(patch(&ORIGINAL.replace("highp vec2", "mediump vec2")).is_none());
        let source = format!("// prefix\n{ORIGINAL}// suffix");
        let patched = patch(&source).unwrap();
        assert!(patched.starts_with("// prefix\n") && patched.ends_with("// suffix"));
        assert!(patched.contains("g_Fog.y <= 0.0"));
        assert!(patched.contains("clamp((g_Fog.y - z) * g_Fog.x, 0.0, 1.0)"));
        assert!(patch(&patched).is_none());
    }

    #[test]
    fn scoped_patch_uses_same_zero_range_rule_and_does_not_inject_twice() {
        let scoped = patch_scoped(ORIGINAL).unwrap();
        assert!(scoped.contains("uniform bool touchHLE_DsFogDisabled;"));
        assert!(scoped.contains("touchHLE_DsFogDisabled || g_Fog.y <= 0.0"));
        assert!(patch_scoped(&scoped).is_none());
        assert!(patch_scoped("void main() {}").is_none());
        assert!(patch_scoped(&format!("// touchHLE_DsFogDisabled\n{ORIGINAL}")).is_none());
        assert!(!patch(ORIGINAL).unwrap().contains("touchHLE_DsFogDisabled"));
    }

    #[test]
    fn verified_iphone_vertex_shader_keeps_its_fog_varying() {
        let vertex = format!(
            "{ORIGINAL}varying lowp vec4 v_VertexFogColor;\n\
             void main() {{ v_VertexFogColor = Fog(gl_Position.w); }}\n"
        );
        let corrected = patch(&vertex).unwrap();
        assert!(corrected.contains("if (g_Fog.y <= 0.0) return vec4(0.0, 0.0, 0.0, 1.0);"));
        assert!(corrected.ends_with("void main() { v_VertexFogColor = Fog(gl_Position.w); }\n"));
    }
}
