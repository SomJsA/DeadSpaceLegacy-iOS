/* This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. */
//! The iOS launcher uses SDL's existing UIKit loop and a native document picker.
use crate::gles::gles11_raw as gl;
use crate::ios_launcher_storage::{self as storage, LaunchResource};
use crate::ios_save_editor;
use crate::ios_settings::current_fps_limit_setting;
use std::ffi::{c_char, CStr, CString};
use std::path::{Path, PathBuf};
use std::thread::{self, JoinHandle};

extern "C" {
    fn touchhle_ios_landing_set(
        window: *mut sdl2_sys::SDL_Window,
        text: *const c_char,
        subtitle: *const c_char,
    ) -> bool;
    fn touchhle_ios_landing_controls(
        window: *mut sdl2_sys::SDL_Window,
        ready: bool,
        importing: bool,
    );
    fn touchhle_ios_landing_take_path(
        window: *mut sdl2_sys::SDL_Window,
        path: *mut c_char,
        capacity: usize,
    ) -> bool;
    fn touchhle_ios_landing_take_play(window: *mut sdl2_sys::SDL_Window) -> bool;
    fn touchhle_ios_landing_tier() -> i32;
    fn touchhle_ios_landing_take_settings() -> bool;
    fn touchhle_ios_landing_take_save_slot() -> i32;
    fn touchhle_ios_landing_take_save_change(change: *mut SaveChange) -> bool;
    fn touchhle_ios_landing_show_save(
        window: *mut sdl2_sys::SDL_Window,
        slot: u32,
        present: u32,
        values: *const u32,
    );
    #[cfg(target_abi = "sim")]
    fn touchhle_ios_validate_landing_overlay(
        window: *mut sdl2_sys::SDL_Window,
        text: *const c_char,
        subtitle: *const c_char,
    ) -> bool;
}

type ImportJob = JoinHandle<Result<LaunchResource, String>>;

#[repr(C)]
#[derive(Default)]
struct SaveChange {
    slot: u32,
    mask: u32,
    values: [u32; 3],
}

fn save_event(window: &sdl2::video::Window, documents: &Path) -> Option<String> {
    let root = documents.join(crate::paths::SANDBOX_DIR)
        .join("com.ea.deadspace.bv").join("Documents").join("var");
    let mut change = SaveChange::default();
    if unsafe { touchhle_ios_landing_take_save_change(&mut change) } {
        let mask = change.mask;
        let values = std::array::from_fn(|i| (mask & (1 << i) != 0).then_some(change.values[i]));
        return Some(match ios_save_editor::edit(
            &root,
            &documents.join("save-editor-backups"),
            change.slot as u8,
            values,
        ) {
            Ok(()) => "Save updated. The original is in save-editor-backups.".to_owned(),
            Err(error) => format!("Save edit failed: {error}"),
        });
    }

    let slot = unsafe { touchhle_ios_landing_take_save_slot() };
    if !(0..3).contains(&slot) {
        return None;
    }
    match ios_save_editor::read(&root, slot as u8) {
        Ok(fields) => {
            let mask = fields.iter().enumerate().fold(0, |mask, (index, value)| {
                mask | (u32::from(value.is_some()) << index)
            });
            if mask == 0 {
                return Some(format!("Story slot {} has no editable save.", slot + 1));
            }
            let values = fields.map(|value| value.unwrap_or_default());
            unsafe { touchhle_ios_landing_show_save(window.raw(), slot as u32, mask, values.as_ptr()) };
            None
        }
        Err(error) => Some(format!("Could not read story slot {}: {error}", slot + 1)),
    }
}

fn refresh(
    window: &sdl2::video::Window,
    resource: Option<&LaunchResource>,
    notice: &str,
    importing: bool,
) -> Result<(), String> {
    let asset = match resource {
        Some(resource) if resource.textures.is_some() => "1.3.34 + HD textures",
        Some(_) => "Dead Space 1.3.34",
        None => "Import an original 1.3.34 IPA or vandal.marker.",
    };
    let message = format!("Dead Space No-JIT Host 0.4.2\n\n{asset}\n{notice}");
    let message = CString::new(message.replace('\0', " ")).map_err(|e| e.to_string())?;
    let setting = current_fps_limit_setting();
    let subtitle = CString::new(setting.subtitle).map_err(|e| e.to_string())?;
    unsafe {
        if !touchhle_ios_landing_set(window.raw(), message.as_ptr(), subtitle.as_ptr()) {
            return Err("Could not attach the mobile launcher".into());
        }
        touchhle_ios_landing_controls(window.raw(), resource.is_some(), importing);
    }
    eprintln!("[IOSHost] setup frame-rate preference: {}", setting.subtitle);
    Ok(())
}

fn picked_path(window: &sdl2::video::Window) -> Option<PathBuf> {
    let mut buffer = [0 as c_char; 4096];
    if !unsafe { touchhle_ios_landing_take_path(window.raw(), buffer.as_mut_ptr(), buffer.len()) } {
        return None;
    }
    let path = unsafe { CStr::from_ptr(buffer.as_ptr()) };
    Some(PathBuf::from(path.to_string_lossy().into_owned()))
}

pub fn show(documents: &Path) -> Result<Option<LaunchResource>, String> {
    let (mut resource, mut notice) = match storage::selected(documents) {
        Ok(resource) => (resource, String::new()),
        Err(error) => (None, error.to_string()),
    };
    // The controlled simulator game workflow has no human to press Play.
    #[cfg(target_abi = "sim")]
    if std::env::var("TOUCHHLE_IOS_AUTO_LAUNCH").as_deref() == Ok("1") {
        if let Some(resource) = resource {
            storage::inspect_ipa(&resource.ipa).map_err(|e| e.to_string())?;
            return Ok(Some(resource));
        }
    }

    let sdl = sdl2::init()?;
    let video = sdl.video()?;
    video.gl_attr().set_context_profile(sdl2::video::GLProfile::GLES);
    video.gl_attr().set_context_version(1, 1);
    sdl2::hint::set("SDL_TOUCH_MOUSE_EVENTS", "0");
    sdl2::hint::set("SDL_MOUSE_TOUCH_EVENTS", "0");
    let window = video
        .window("Dead Space No-JIT", 768, 1024)
        .fullscreen()
        .opengl()
        .build()
        .map_err(|e| e.to_string())?;
    let context = window.gl_create_context()?;
    window.gl_make_current(&context)?;
    gl::load_with(|name| video.gl_get_proc_address(name).cast());
    refresh(&window, resource.as_ref(), &notice, false)?;
    #[cfg(target_abi = "sim")]
    if std::env::var_os("TOUCHHLE_IOS_VALIDATE_LANDING_OVERLAY").is_some() {
        let message = c"Dead Space No-JIT Host 0.4.2";
        let subtitle = CString::new(current_fps_limit_setting().subtitle).map_err(|e| e.to_string())?;
        if !unsafe {
            touchhle_ios_validate_landing_overlay(window.raw(), message.as_ptr(), subtitle.as_ptr())
        } {
            return Err("Simulator UIKit host overlay validation failed".into());
        }
        refresh(&window, resource.as_ref(), &notice, false)?;
        eprintln!("[IOSHost] setup overlay passed safe area, hit testing and SDL drawable restoration");
    }
    eprintln!("[IOSHost] mobile-landing-ready");
    let mut events = sdl.event_pump()?;
    let mut import: Option<ImportJob> = None;
    let mut dirty = true;
    loop {
        for event in events.poll_iter() {
            match event {
                sdl2::event::Event::Quit { .. } => {
                    if let Some(job) = import.take() {
                        let _ = job.join();
                    }
                    return Ok(None);
                }
                sdl2::event::Event::Window { .. } => dirty = true,
                sdl2::event::Event::AppDidEnterForeground { .. } => {
                    if import.is_none() {
                        match storage::selected(documents) {
                            Ok(found) => resource = found,
                            Err(error) => {
                                resource = None;
                                notice = error.to_string();
                            }
                        }
                    }
                    refresh(&window, resource.as_ref(), &notice, import.is_some())?;
                    dirty = true;
                }
                _ => (),
            }
        }

        if import.is_none() {
            if let Some(message) = save_event(&window, documents) {
                notice = message;
                refresh(&window, resource.as_ref(), &notice, false)?;
            }
            if let Some(path) = picked_path(&window) {
                let root = documents.to_path_buf();
                let tier = match unsafe { touchhle_ios_landing_tier() } {
                    0 => "original",
                    4 => "4",
                    6 => "6",
                    _ => "2",
                };
                import = Some(thread::spawn(move || {
                    storage::import_selected(&path, &root, tier).map_err(|e| e.to_string())
                }));
                notice = "Importing game resources…".to_owned();
                refresh(&window, resource.as_ref(), &notice, true)?;
            } else if unsafe { touchhle_ios_landing_take_play(window.raw()) } {
                if let Some(game) = resource.as_ref() {
                    match storage::inspect_ipa(&game.ipa) {
                        Ok(()) => return Ok(resource),
                        Err(error) => {
                            notice = error.to_string();
                            refresh(&window, resource.as_ref(), &notice, false)?;
                        }
                    }
                }
            }
        }
        if import.as_ref().is_some_and(JoinHandle::is_finished) {
            match import.take().unwrap().join() {
                Ok(Ok(installed)) => {
                    resource = Some(installed);
                    notice.clear();
                }
                Ok(Err(error)) => notice = error,
                Err(_) => notice = "The resource import failed.".to_owned(),
            }
            refresh(&window, resource.as_ref(), &notice, false)?;
        }

        if unsafe { touchhle_ios_landing_take_settings() } {
            refresh(&window, resource.as_ref(), &notice, import.is_some())?;
        }
        if dirty {
            let (width, height) = window.drawable_size();
            unsafe {
                gl::BindFramebufferOES(gl::FRAMEBUFFER_OES, crate::ios_sdl::default_framebuffer());
                gl::Viewport(0, 0, width as i32, height as i32);
                gl::ClearColor(0.025, 0.06, 0.11, 1.0);
                gl::Clear(gl::COLOR_BUFFER_BIT);
            }
            crate::ios_sdl::swap_window(window.raw());
            dirty = false;
        }
        std::thread::sleep(std::time::Duration::from_millis(16));
    }
}
