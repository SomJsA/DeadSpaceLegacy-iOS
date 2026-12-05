/* This Source Code Form is subject to the Mozilla Public License, v. 2.0. */

//! Bounded observation of the PC station-hull rule on the native ES 2 guest.

use std::ffi::CStr;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::OnceLock;

use touchHLE_gl_bindings::gles2 as gl;

pub(crate) const DRAW_COUNT: i32 = 405;
pub(crate) const SOURCE_KEY: u32 = 0x02d3_486c;

pub(crate) fn enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var("TOUCHHLE_DS_ES2_STATION_PROBE").as_deref() == Ok("1"))
}

extern "C" {
    fn touchhle_ios_station_probe_identity(context: *mut usize, sharegroup: *mut usize) -> bool;
}

fn native_identity() -> Option<(usize, usize)> {
    let mut context = 0;
    let mut sharegroup = 0;
    unsafe { touchhle_ios_station_probe_identity(&mut context, &mut sharegroup) }
        .then_some((context, sharegroup))
}

pub(crate) fn source(guest_context: u32, frame: u64, texture: i32) {
    static REMAINING: AtomicU32 = AtomicU32::new(8);
    if texture <= 0 {
        return;
    }
    let Some((context, group)) = native_identity() else {
        return;
    };
    if take_sample(&REMAINING) {
        log!(
            "[DSes2-station] original-pvrtc-input frame={frame} guest_ctx=0x{guest_context:x} native_ctx=0x{context:x} sharegroup=0x{group:x} texture={texture} key={SOURCE_KEY:08x}"
        );
    }
}

fn take_sample(remaining: &AtomicU32) -> bool {
    remaining
        .try_update(Ordering::Relaxed, Ordering::Relaxed, |count| {
            count.checked_sub(1)
        })
        .is_ok()
}

pub(crate) fn draw(guest_context: u32, frame: u64, kind: &str, mode: u32) {
    static REMAINING: AtomicU32 = AtomicU32::new(32);
    if REMAINING.load(Ordering::Relaxed) == 0 {
        return;
    }
    let Some((context, group)) = native_identity() else {
        return;
    };
    if !take_sample(&REMAINING) || !core_queries_loaded() {
        return;
    }
    let evidence = unsafe { draw_state() };
    // A source row logs the original input, not a lifetime proof for the
    // texture object. It cannot certify that a later draw still uses that key.
    log!(
        "[DSes2-station] draw frame={frame} guest_ctx=0x{guest_context:x} native_ctx=0x{context:x} sharegroup=0x{group:x} {kind} mode=0x{mode:x} count={DRAW_COUNT} program={} fbo={} cull={} samplers_complete={} samplers={:?} g_fog={:?} current_texture_key=unproven",
        evidence.program, evidence.framebuffer, evidence.cull, evidence.samplers_complete,
        evidence.samplers, evidence.fog,
    );
}

fn core_queries_loaded() -> bool {
    gl::GetIntegerv::is_loaded()
        && gl::IsEnabled::is_loaded()
        && gl::GetProgramiv::is_loaded()
        && gl::GetActiveUniform::is_loaded()
        && gl::GetUniformLocation::is_loaded()
        && gl::GetUniformiv::is_loaded()
        && gl::GetUniformfv::is_loaded()
        && gl::ActiveTexture::is_loaded()
}

#[derive(Default)]
struct DrawState {
    program: i32,
    framebuffer: i32,
    cull: bool,
    samplers_complete: bool,
    // Uniform name, shader sampler unit, GL target, actual bound texture.
    samplers: Vec<(String, i32, u32, i32)>,
    fog: Option<[f32; 2]>,
}

unsafe fn draw_state() -> DrawState {
    let mut state = DrawState {
        program: integer(gl::CURRENT_PROGRAM),
        framebuffer: integer(gl::FRAMEBUFFER_BINDING),
        cull: gl::IsEnabled(gl::CULL_FACE) != gl::FALSE,
        ..Default::default()
    };
    if state.program <= 0 {
        return state;
    }

    let program = state.program as u32;
    let mut linked = 0;
    gl::GetProgramiv(program, gl::LINK_STATUS, &mut linked);
    if linked == 0 {
        return state;
    }
    let mut uniform_count = 0;
    gl::GetProgramiv(program, gl::ACTIVE_UNIFORMS, &mut uniform_count);
    if !(0..=64).contains(&uniform_count) {
        return state;
    }

    let active_texture = integer(gl::ACTIVE_TEXTURE);
    let unit_count = integer(gl::MAX_COMBINED_TEXTURE_IMAGE_UNITS);
    let first_unit = gl::TEXTURE0 as i32;
    if !valid_unit(active_texture - first_unit, unit_count) {
        return state;
    }
    state.samplers_complete = true;
    for index in 0..uniform_count as u32 {
        let mut name = [0u8; 128];
        let (mut length, mut size, mut ty) = (0, 0, 0);
        gl::GetActiveUniform(
            program,
            index,
            name.len() as i32,
            &mut length,
            &mut size,
            &mut ty,
            name.as_mut_ptr().cast(),
        );
        if !(1..127).contains(&length) {
            state.samplers_complete = false;
            continue;
        }
        let Ok(name) = CStr::from_bytes_with_nul(&name[..=length as usize]) else {
            state.samplers_complete = false;
            continue;
        };
        if ty == gl::FLOAT_VEC2 && size == 1 && name.to_bytes() == b"g_Fog" {
            let location = gl::GetUniformLocation(program, name.as_ptr());
            if location >= 0 {
                let mut value = [0.0; 2];
                gl::GetUniformfv(program, location, value.as_mut_ptr());
                state.fog = Some(value);
            }
        }
        let (target, binding) = match ty {
            gl::SAMPLER_2D => (gl::TEXTURE_2D, gl::TEXTURE_BINDING_2D),
            gl::SAMPLER_CUBE => (gl::TEXTURE_CUBE_MAP, gl::TEXTURE_BINDING_CUBE_MAP),
            _ => continue,
        };
        if size != 1 {
            state.samplers_complete = false;
            continue;
        }
        let location = gl::GetUniformLocation(program, name.as_ptr());
        if location < 0 {
            state.samplers_complete = false;
            continue;
        }
        let mut unit = -1;
        gl::GetUniformiv(program, location, &mut unit);
        if !valid_unit(unit, unit_count) {
            state.samplers_complete = false;
            continue;
        }
        let selected = first_unit + unit;
        if selected != active_texture {
            gl::ActiveTexture(selected as u32);
        }
        let texture = integer(binding);
        if selected != active_texture {
            gl::ActiveTexture(active_texture as u32);
        }
        state
            .samplers
            .push((name.to_string_lossy().into_owned(), unit, target, texture));
    }
    state
}

unsafe fn integer(pname: u32) -> i32 {
    let mut value = 0;
    gl::GetIntegerv(pname, &mut value);
    value
}

fn valid_unit(unit: i32, count: i32) -> bool {
    (1..=256).contains(&count) && (0..count).contains(&unit)
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::ffi::c_void;
    use std::sync::atomic::AtomicI32;

    static ACTIVE: AtomicU32 = AtomicU32::new(gl::TEXTURE0 + 5);
    static SWITCHES: AtomicU32 = AtomicU32::new(0);
    static SAMPLER_UNIT: AtomicI32 = AtomicI32::new(2);

    unsafe extern "system" fn get_integer(pname: u32, value: *mut i32) {
        *value = match pname {
            gl::CURRENT_PROGRAM => 12,
            gl::FRAMEBUFFER_BINDING => 3,
            gl::ACTIVE_TEXTURE => ACTIVE.load(Ordering::Relaxed) as i32,
            gl::MAX_COMBINED_TEXTURE_IMAGE_UNITS => 8,
            gl::TEXTURE_BINDING_2D => 100 + (ACTIVE.load(Ordering::Relaxed) - gl::TEXTURE0) as i32,
            _ => -1,
        };
    }

    unsafe extern "system" fn is_enabled(cap: u32) -> u8 {
        u8::from(cap == gl::CULL_FACE)
    }

    unsafe extern "system" fn get_program(_program: u32, pname: u32, value: *mut i32) {
        *value = match pname {
            gl::LINK_STATUS => 1,
            gl::ACTIVE_UNIFORMS => 2,
            _ => 0,
        };
    }

    unsafe extern "system" fn active_uniform(
        _program: u32,
        index: u32,
        _capacity: i32,
        length: *mut i32,
        size: *mut i32,
        ty: *mut u32,
        name: *mut std::ffi::c_char,
    ) {
        let (value, uniform_type): (&[u8], _) = if index == 0 {
            (b"g_Diffuse\0", gl::SAMPLER_2D)
        } else {
            (b"g_Fog\0", gl::FLOAT_VEC2)
        };
        std::ptr::copy_nonoverlapping(value.as_ptr(), name.cast(), value.len());
        *length = (value.len() - 1) as i32;
        *size = 1;
        *ty = uniform_type;
    }

    unsafe extern "system" fn uniform_location(
        _program: u32,
        name: *const std::ffi::c_char,
    ) -> i32 {
        i32::from(CStr::from_ptr(name).to_bytes() == b"g_Fog")
    }

    unsafe extern "system" fn uniform_int(_program: u32, _loc: i32, value: *mut i32) {
        *value = SAMPLER_UNIT.load(Ordering::Relaxed);
    }

    unsafe extern "system" fn uniform_float(_program: u32, _loc: i32, value: *mut f32) {
        *value = 42.0;
        *value.add(1) = 0.125;
    }

    unsafe extern "system" fn active_texture(texture: u32) {
        ACTIVE.store(texture, Ordering::Relaxed);
        SWITCHES.fetch_add(1, Ordering::Relaxed);
    }

    #[test]
    fn snapshots_sampler_unit_instead_of_active_unit_and_restores_selection() {
        gl::load_with(|name| -> *const c_void {
            match name {
                "glGetIntegerv" => get_integer as *const c_void,
                "glIsEnabled" => is_enabled as *const c_void,
                "glGetProgramiv" => get_program as *const c_void,
                "glGetActiveUniform" => active_uniform as *const c_void,
                "glGetUniformLocation" => uniform_location as *const c_void,
                "glGetUniformiv" => uniform_int as *const c_void,
                "glGetUniformfv" => uniform_float as *const c_void,
                "glActiveTexture" => active_texture as *const c_void,
                _ => std::ptr::null(),
            }
        });
        assert!(core_queries_loaded());
        let state = unsafe { draw_state() };
        assert_eq!(
            (state.program, state.framebuffer, state.cull),
            (12, 3, true)
        );
        assert_eq!(state.fog, Some([42.0, 0.125]));
        assert_eq!(
            state.samplers,
            vec![("g_Diffuse".into(), 2, gl::TEXTURE_2D, 102)]
        );
        assert!(state.samplers_complete);
        assert_eq!(ACTIVE.load(Ordering::Relaxed), gl::TEXTURE0 + 5);
        assert_eq!(SWITCHES.load(Ordering::Relaxed), 2);

        SAMPLER_UNIT.store(8, Ordering::Relaxed);
        let unsupported = unsafe { draw_state() };
        assert!(!unsupported.samplers_complete);
        assert!(unsupported.samplers.is_empty());
        assert_eq!(ACTIVE.load(Ordering::Relaxed), gl::TEXTURE0 + 5);
        assert_eq!(SWITCHES.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn sampling_budgets_stop_at_zero_and_units_are_bounded() {
        let budget = AtomicU32::new(1);
        assert!(take_sample(&budget));
        assert!(!take_sample(&budget));
        assert_eq!(budget.load(Ordering::Relaxed), 0);
        assert!(valid_unit(3, 4));
        assert!(!valid_unit(4, 4));
        assert!(!valid_unit(-1, 4));
        assert!(!valid_unit(0, 257));
    }
}
