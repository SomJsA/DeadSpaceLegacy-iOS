/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Dead Space's two PC fog exceptions apply only to the bound base sampler.
use crate::gles::{gles2_raw as gl, GLES};
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    rc::Rc,
};

const ATLAS_KEYS: [u32; 2] = [0x7027023c, 0x56c62e8a];
const SAMPLER: &[u8] = b"g_Texture0\0";
const OVERRIDE: &[u8] = b"touchHLE_DsFogDisabled\0";

#[derive(Clone, Copy, Default)]
pub(super) struct AtlasKeys(u8);

impl AtlasKeys {
    pub(super) fn from_env(value: &str) -> Option<Self> {
        let mut selected = 0;
        for value in value.split(',') {
            let value = value.trim();
            let value = value.strip_prefix("0x").unwrap_or(value);
            if let Ok(key) = u32::from_str_radix(value, 16) {
                if let Some(index) = ATLAS_KEYS.iter().position(|&atlas| atlas == key) {
                    selected |= 1 << index;
                }
            }
        }
        (selected != 0).then_some(Self(selected))
    }

    fn contains(self, key: u32) -> bool {
        ATLAS_KEYS
            .iter()
            .enumerate()
            .any(|(index, &atlas)| atlas == key && self.0 & (1 << index) != 0)
    }
}

#[cfg(all(target_os = "ios", feature = "cpu-aot-strict"))]
pub(crate) fn prime(env: &mut crate::Environment) {
    let game = env.bundle.bundle_identifier() == "com.ea.deadspace.bv"
        && env.bundle.bundle_version() == "1.3.34"
        && matches!(
            env.options.device_family,
            Some(crate::window::DeviceFamily::iPhone4s)
        )
        && env.bins.first().is_some_and(|main| {
            main.selected_slice_sha256 == super::ds_es2_opening_fog::EXECUTABLE_SHA256
        });
    if game
        && std::env::var("TOUCHHLE_DS_NATIVE_EFFECTS").as_deref() != Ok("0")
        && std::env::var("TOUCHHLE_DS_ES2_FOG_FIX").as_deref() == Ok("1")
        && std::env::var("TOUCHHLE_DS_ES2_SCOPED_FOG").as_deref() != Ok("0")
    {
        env.framework_state.opengles.ds_es2_scoped_fog = std::env::var("TOUCHHLE_DS_NO_FOG_HASH")
            .ok()
            .and_then(|keys| AtlasKeys::from_env(&keys));
    }
}

struct Texture {
    name: u32,
    target: u32,
    key: Cell<Option<u32>>,
}

#[derive(Clone, Copy)]
struct Uniforms {
    sampler: i32,
    toggle: i32,
}

#[derive(Default)]
struct Sharegroup {
    textures: HashMap<u32, Rc<Texture>>,
    programs: HashMap<u32, Option<Uniforms>>,
}

pub(super) type ContextRef = Rc<RefCell<Context>>;

pub(super) struct Context {
    keys: AtlasKeys,
    sharegroup: Rc<RefCell<Sharegroup>>,
    active_unit: Option<usize>,
    bindings: [Option<Rc<Texture>>; 8],
}

impl Context {
    pub(super) fn new(keys: AtlasKeys, shared: Option<&ContextRef>) -> ContextRef {
        Rc::new(RefCell::new(Self {
            keys,
            sharegroup: shared
                .map(|other| other.borrow().sharegroup.clone())
                .unwrap_or_default(),
            active_unit: Some(0),
            bindings: Default::default(),
        }))
    }

    pub(super) fn active(&mut self, unit: u32) {
        self.active_unit = unit
            .checked_sub(gl::TEXTURE0)
            .map(|unit| unit as usize)
            .filter(|&unit| unit < self.bindings.len());
        if self.active_unit.is_none() {
            self.bindings.fill(None);
        }
    }

    pub(super) fn bind(&mut self, target: u32, name: u32) {
        if !matches!(target, gl::TEXTURE_2D | gl::TEXTURE_CUBE_MAP) {
            return;
        }
        let texture = if name == 0 {
            None
        } else {
            let mut shared = self.sharegroup.borrow_mut();
            let texture = shared.textures.entry(name).or_insert_with(|| {
                Rc::new(Texture {
                    name,
                    target,
                    key: Cell::new(None),
                })
            });
            if texture.target != target {
                return;
            }
            Some(texture.clone())
        };
        if target == gl::TEXTURE_2D {
            if let Some(unit) = self.active_unit {
                self.bindings[unit] = texture;
            }
        }
    }

    pub(super) fn delete(&mut self, name: u32) {
        let Some(deleted) = self.sharegroup.borrow_mut().textures.remove(&name) else {
            return;
        };
        for binding in &mut self.bindings {
            if binding
                .as_ref()
                .is_some_and(|texture| Rc::ptr_eq(texture, &deleted))
            {
                *binding = None;
            }
        }
    }

    pub(super) fn invalidate(&self, target: u32, level: i32) {
        if target != gl::TEXTURE_2D || level != 0 {
            return;
        }
        if let Some(unit) = self.active_unit {
            if let Some(texture) = &self.bindings[unit] {
                texture.key.set(None);
            }
        } else {
            // This upload may address any object in the shared namespace.
            for texture in self.sharegroup.borrow().textures.values() {
                texture.key.set(None);
            }
        }
    }

    /// Use the existing base-upload identity only if it agrees with this binding.
    pub(super) fn record(&self, target: u32, level: i32, name: i32, key: u32) {
        if target == gl::TEXTURE_2D && level == 0 && name > 0 && self.keys.contains(key) {
            if let Some(texture) = self
                .active_unit
                .and_then(|unit| self.bindings[unit].as_ref())
            {
                texture
                    .key
                    .set((texture.name == name as u32).then_some(key));
            }
        }
    }

    fn selected(&self) -> Option<(u32, u32)> {
        let texture = self.bindings[0].as_ref()?;
        let key = texture.key.get()?;
        self.keys.contains(key).then_some((texture.name, key))
    }

    pub(super) fn invalidate_framebuffer_texture(&self, target: u32, level: i32, name: u32) {
        if target == gl::TEXTURE_2D && level == 0 {
            if let Some(texture) = self.sharegroup.borrow().textures.get(&name) {
                texture.key.set(None);
            }
        }
    }

    pub(super) fn forget_program(&self, program: u32) {
        self.sharegroup.borrow_mut().programs.remove(&program);
    }

    unsafe fn uniform_locations(&self, gl: &mut dyn GLES, program: u32) -> Option<Uniforms> {
        let mut shared = self.sharegroup.borrow_mut();
        if let Some(cached) = shared.programs.get(&program) {
            return *cached;
        }
        if shared.programs.len() >= 128 {
            return None;
        }
        let result = find_uniforms(gl, program);
        shared.programs.insert(program, result);
        result
    }

    unsafe fn prepare_draw(&self, gl: &mut dyn GLES) -> Option<(i32, i32, u32)> {
        let (texture, key) = self.selected()?;
        if !gl.is_es2() {
            return None;
        }

        let program = integer(gl, gl::CURRENT_PROGRAM);
        if program <= 0 {
            return None;
        }
        let program = program as u32;
        let uniforms = self.uniform_locations(gl, program)?;

        let mut sampler = -1;
        gl.GetUniformiv(program, uniforms.sampler, &mut sampler);
        if sampler != 0 {
            return None;
        }
        // Confirm the driver's unit zero binding only for a possible hit.
        // ActiveTexture is restored before issuing any draw or changing a uniform.
        let active = integer(gl, gl::ACTIVE_TEXTURE);
        if active < gl::TEXTURE0 as i32 {
            return None;
        }
        if active != gl::TEXTURE0 as i32 {
            gl.ActiveTexture(gl::TEXTURE0);
        }
        let binding = integer(gl, gl::TEXTURE_BINDING_2D);
        if active != gl::TEXTURE0 as i32 {
            gl.ActiveTexture(active as u32);
        }
        if binding as u32 != texture {
            return None;
        }

        let mut original = -1;
        gl.GetUniformiv(program, uniforms.toggle, &mut original);
        matches!(original, 0 | 1).then_some((uniforms.toggle, original, key))
    }
}

unsafe fn integer(gl: &mut dyn GLES, name: u32) -> i32 {
    let mut value = -1;
    gl.GetIntegerv(name, &mut value);
    value
}

unsafe fn find_uniforms(gl: &mut dyn GLES, program: u32) -> Option<Uniforms> {
    let mut linked = 0;
    gl.GetProgramiv(program, gl::LINK_STATUS, &mut linked);
    if linked != 1 {
        return None;
    }
    let mut count = 0;
    gl.GetProgramiv(program, gl::ACTIVE_UNIFORMS, &mut count);
    if !(2..=512).contains(&count) {
        return None;
    }
    let mut found = [false; 2];
    for index in 0..count as u32 {
        let mut name = [0u8; 128];
        let mut length = 0;
        let mut size = 0;
        let mut kind = 0;
        gl.GetActiveUniform(
            program,
            index,
            name.len() as i32,
            &mut length,
            &mut size,
            &mut kind,
            name.as_mut_ptr().cast(),
        );
        let Some(name) = name.get(..usize::try_from(length).ok()?) else {
            return None;
        };
        if size == 1 && kind == gl::SAMPLER_2D && name == &SAMPLER[..SAMPLER.len() - 1] {
            found[0] = true;
        }
        if size == 1 && kind == gl::BOOL && name == &OVERRIDE[..OVERRIDE.len() - 1] {
            found[1] = true;
        }
        if found == [true; 2] {
            let sampler = gl.GetUniformLocation(program, SAMPLER.as_ptr().cast());
            let toggle = gl.GetUniformLocation(program, OVERRIDE.as_ptr().cast());
            return (sampler >= 0 && toggle >= 0 && sampler != toggle)
                .then_some(Uniforms { sampler, toggle });
        }
    }
    None
}

struct FogRestore<'a> {
    gl: &'a mut dyn GLES,
    location: i32,
    original: i32,
}

impl Drop for FogRestore<'_> {
    fn drop(&mut self) {
        // The callback issues exactly one native draw in the same program/context.
        unsafe { self.gl.Uniform1i(self.location, self.original) };
    }
}

/// No driver queries occur unless the context already has a matching atlas bound
/// to unit zero. The one native DrawArrays/DrawElements call does not change the program.
pub(super) unsafe fn draw(
    gl: &mut dyn GLES,
    context: Option<&ContextRef>,
    call: impl FnOnce(&mut dyn GLES),
) {
    let prepared = context.and_then(|context| context.borrow().prepare_draw(gl));
    if let Some((location, 0, key)) = prepared {
        gl.Uniform1i(location, 1);
        let restore = FogRestore {
            gl,
            location,
            original: 0,
        };
        static REPORTED: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
        let bit = if key == ATLAS_KEYS[0] { 1 } else { 2 };
        if REPORTED.fetch_or(bit, std::sync::atomic::Ordering::Relaxed) & bit == 0 {
            log!("[DSes2-fog-scope] applied texture exception key={key:08x}");
        }
        call(&mut *restore.gl);
    } else {
        call(gl);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::{c_char, CStr};

    const KEY_A: u32 = ATLAS_KEYS[0];
    const KEY_B: u32 = ATLAS_KEYS[1];

    fn context(shared: Option<&ContextRef>) -> ContextRef {
        Context::new(AtlasKeys::from_env("7027023c,56c62e8a").unwrap(), shared)
    }

    fn upload(context: &ContextRef, unit: u32, name: u32, key: u32) {
        let mut context = context.borrow_mut();
        context.active(gl::TEXTURE0 + unit);
        context.bind(gl::TEXTURE_2D, name);
        context.invalidate(gl::TEXTURE_2D, 0);
        context.record(gl::TEXTURE_2D, 0, name as i32, key);
    }

    struct FakeGl {
        native_es: bool,
        program: i32,
        active: u32,
        bindings: [i32; 2],
        sampler_unit: i32,
        toggle_value: i32,
        toggle_type: u32,
        sampler_type: u32,
        queries: usize,
        inspections: usize,
        writes: Vec<i32>,
    }

    impl Default for FakeGl {
        fn default() -> Self {
            Self {
                native_es: true,
                program: 17,
                active: gl::TEXTURE0,
                bindings: [12, 13],
                sampler_unit: 0,
                toggle_value: 0,
                toggle_type: gl::BOOL,
                sampler_type: gl::SAMPLER_2D,
                queries: 0,
                inspections: 0,
                writes: Vec::new(),
            }
        }
    }

    impl GLES for FakeGl {
        fn is_es2(&self) -> bool {
            self.native_es
        }

        unsafe fn ActiveTexture(&mut self, unit: u32) {
            self.active = unit;
        }

        unsafe fn GetIntegerv(&mut self, pname: u32, value: *mut i32) {
            self.queries += 1;
            *value = match pname {
                gl::CURRENT_PROGRAM => self.program,
                gl::ACTIVE_TEXTURE => self.active as i32,
                gl::TEXTURE_BINDING_2D => self.bindings[(self.active - gl::TEXTURE0) as usize],
                _ => panic!("unexpected query {pname:#x}"),
            };
        }

        unsafe fn GetProgramiv(&mut self, program: u32, pname: u32, value: *mut i32) {
            assert_eq!(program, self.program as u32);
            self.queries += 1;
            self.inspections += 1;
            *value = match pname {
                gl::LINK_STATUS => 1,
                gl::ACTIVE_UNIFORMS => 2,
                _ => panic!("unexpected query {pname:#x}"),
            };
        }

        unsafe fn GetActiveUniform(
            &mut self,
            program: u32,
            index: u32,
            capacity: i32,
            length: *mut i32,
            size: *mut i32,
            kind: *mut u32,
            name: *mut c_char,
        ) {
            assert_eq!(program, self.program as u32);
            self.queries += 1;
            let (uniform, uniform_type) = match index {
                0 => (SAMPLER, self.sampler_type),
                1 => (OVERRIDE, self.toggle_type),
                _ => panic!("unexpected uniform"),
            };
            assert!(uniform.len() <= capacity as usize);
            std::ptr::copy_nonoverlapping(uniform.as_ptr().cast(), name, uniform.len());
            *length = uniform.len() as i32 - 1;
            *size = 1;
            *kind = uniform_type;
        }

        unsafe fn GetUniformLocation(&mut self, program: u32, name: *const c_char) -> i32 {
            assert_eq!(program, self.program as u32);
            self.queries += 1;
            match CStr::from_ptr(name).to_bytes_with_nul() {
                SAMPLER => 5,
                OVERRIDE => 7,
                _ => -1,
            }
        }

        unsafe fn GetUniformiv(&mut self, program: u32, location: i32, value: *mut i32) {
            assert_eq!(program, self.program as u32);
            self.queries += 1;
            *value = match location {
                5 => self.sampler_unit,
                7 => self.toggle_value,
                _ => panic!("unexpected location"),
            };
        }

        unsafe fn Uniform1i(&mut self, location: i32, value: i32) {
            assert_eq!(location, 7);
            self.writes.push(value);
            self.toggle_value = value;
        }
    }

    #[test]
    fn actual_base_sampler_drives_the_exception_not_active_texture() {
        let ctx = context(None);
        upload(&ctx, 0, 12, KEY_A);
        upload(&ctx, 1, 13, KEY_B);
        let mut gl = FakeGl {
            active: gl::TEXTURE0 + 1,
            ..Default::default()
        };

        unsafe {
            draw(&mut gl, Some(&ctx), |gl| {
                assert_eq!(integer(gl, gl::ACTIVE_TEXTURE), (gl::TEXTURE0 + 1) as i32);
                let mut toggle = 0;
                gl.GetUniformiv(17, 7, &mut toggle);
                assert_eq!(toggle, 1);
            });
        }
        assert_eq!(gl.active, gl::TEXTURE0 + 1);
        assert_eq!(gl.writes, [1, 0]);
        assert_eq!(gl.toggle_value, 0);

        gl.sampler_unit = 1;
        gl.writes.clear();
        let inspections = gl.inspections;
        unsafe { draw(&mut gl, Some(&ctx), |_| {}) };
        assert!(gl.writes.is_empty());
        assert_eq!(gl.inspections, inspections);

        gl.sampler_unit = 0;
        gl.bindings[0] = 99;
        unsafe { draw(&mut gl, Some(&ctx), |_| {}) };
        assert!(gl.writes.is_empty());
        assert_eq!(gl.active, gl::TEXTURE0 + 1);
    }

    #[test]
    fn no_queries_for_a_different_texture_missing_scope_or_non_native_backend() {
        let ctx = context(None);
        upload(&ctx, 0, 12, 0x7653bdf2);
        upload(&ctx, 1, 13, KEY_B);
        let mut gl = FakeGl::default();
        let mut drawn = 0;
        unsafe { draw(&mut gl, Some(&ctx), |_| drawn += 1) };
        assert_eq!((drawn, gl.queries), (1, 0));
        upload(&ctx, 0, 12, KEY_A);
        unsafe { draw(&mut gl, None, |_| drawn += 1) };
        assert_eq!((drawn, gl.queries), (2, 0));
        gl.native_es = false;
        unsafe { draw(&mut gl, Some(&ctx), |_| drawn += 1) };
        assert_eq!((drawn, gl.queries), (3, 0));
        assert!(gl.writes.is_empty());
    }

    #[test]
    fn shares_texture_identity_but_not_bindings_and_handles_name_reuse() {
        let loader = context(None);
        let render = context(Some(&loader));
        let unrelated = context(None);
        upload(&loader, 4, 12, KEY_A);
        assert_eq!(render.borrow().selected(), None);
        render.borrow_mut().bind(gl::TEXTURE_2D, 12);
        unrelated.borrow_mut().bind(gl::TEXTURE_2D, 12);
        assert_eq!(render.borrow().selected(), Some((12, KEY_A)));
        assert_eq!(unrelated.borrow().selected(), None);

        loader.borrow_mut().delete(12);
        upload(&loader, 0, 12, KEY_B);
        assert_eq!(render.borrow().selected(), Some((12, KEY_A)));
        render.borrow_mut().bind(gl::TEXTURE_2D, 12);
        assert_eq!(render.borrow().selected(), Some((12, KEY_B)));
        render.borrow().invalidate(gl::TEXTURE_2D, 1);
        assert_eq!(render.borrow().selected(), Some((12, KEY_B)));
        loader
            .borrow()
            .invalidate_framebuffer_texture(gl::TEXTURE_2D, 0, 12);
        assert_eq!(render.borrow().selected(), None);
    }

    #[test]
    fn invalid_program_or_uniform_never_writes_and_relink_resets_the_cache() {
        let ctx = context(None);
        upload(&ctx, 0, 12, KEY_A);
        let mut gl = FakeGl {
            toggle_type: gl::SAMPLER_2D,
            ..Default::default()
        };
        unsafe { draw(&mut gl, Some(&ctx), |_| {}) };
        assert!(gl.writes.is_empty());
        let inspections = gl.inspections;

        gl.toggle_type = gl::BOOL;
        unsafe { draw(&mut gl, Some(&ctx), |_| {}) };
        assert!(gl.writes.is_empty());
        assert_eq!(gl.inspections, inspections);

        ctx.borrow().forget_program(17);
        unsafe { draw(&mut gl, Some(&ctx), |_| {}) };
        assert_eq!(gl.writes, [1, 0]);

        gl.writes.clear();
        gl.toggle_value = 1;
        unsafe { draw(&mut gl, Some(&ctx), |_| {}) };
        assert!(gl.writes.is_empty());
        assert_eq!(gl.toggle_value, 1);
    }

    #[test]
    fn restoration_runs_after_a_test_draw_unwinds() {
        let ctx = context(None);
        upload(&ctx, 0, 12, KEY_A);
        let mut gl = FakeGl::default();
        let error = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            unsafe { draw(&mut gl, Some(&ctx), |_| panic!("test draw")) };
        }));
        assert!(error.is_err());
        assert_eq!(gl.writes, [1, 0]);
        assert_eq!(gl.toggle_value, 0);
    }

    #[test]
    fn rules_ignore_unlisted_keys_and_unknown_uploads() {
        let keys = AtlasKeys::from_env("0x56c62e8a,40747d28,garbage").unwrap();
        assert!(!keys.contains(KEY_A));
        assert!(keys.contains(KEY_B));
        assert!(!keys.contains(0x40747d28));
        assert!(AtlasKeys::from_env("40747d28").is_none());

        let ctx = Context::new(keys, None);
        upload(&ctx, 0, 12, KEY_A);
        assert_eq!(ctx.borrow().selected(), None);
        ctx.borrow().record(gl::TEXTURE_2D, 0, 99, KEY_B);
        assert_eq!(ctx.borrow().selected(), None);
        upload(&ctx, 0, 12, KEY_B);
        assert_eq!(ctx.borrow().selected(), Some((12, KEY_B)));
        let shared = context(Some(&ctx));
        shared.borrow_mut().active(gl::TEXTURE0 + 8);
        shared.borrow().invalidate(gl::TEXTURE_2D, 0);
        assert_eq!(ctx.borrow().selected(), None);
    }
}
