/* This Source Code Form is subject to the Mozilla Public License, v. 2.0. */
//! Mobile setup screen: SDL owns the sole UIKit loop; no desktop app picker.
use crate::gles::gles11_raw as gl;
use crate::ios_settings::current_fps_limit_setting;
use std::ffi::{c_char, CStr, CString};

extern "C" {
    fn touchhle_ios_landing_set(
        window: *mut sdl2_sys::SDL_Window,
        text: *const c_char,
        subtitle: *const c_char,
    ) -> bool;
    #[cfg(target_abi = "sim")]
    fn touchhle_ios_validate_landing_overlay(
        window: *mut sdl2_sys::SDL_Window,
        text: *const c_char,
        subtitle: *const c_char,
    ) -> bool;
}

fn refresh_landing(window: &sdl2::video::Window, message: &CStr) -> Result<(), String> {
    let setting = current_fps_limit_setting();
    let subtitle = CString::new(setting.subtitle).map_err(|e| e.to_string())?;
    if !unsafe { touchhle_ios_landing_set(window.raw(), message.as_ptr(), subtitle.as_ptr()) } {
        return Err("Could not attach the mobile setup view".into());
    }
    eprintln!(
        "[IOSHost] setup frame-rate preference: {}",
        setting.subtitle
    );
    Ok(())
}

pub fn show(message: &str) -> Result<(), String> {
    let sdl = sdl2::init()?;
    let video = sdl.video()?;
    video
        .gl_attr()
        .set_context_profile(sdl2::video::GLProfile::GLES);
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
    let message = CString::new(message).map_err(|e| e.to_string())?;
    refresh_landing(&window, &message)?;
    #[cfg(target_abi = "sim")]
    if std::env::var_os("TOUCHHLE_IOS_VALIDATE_LANDING_OVERLAY").is_some() {
        let subtitle =
            CString::new(current_fps_limit_setting().subtitle).map_err(|e| e.to_string())?;
        if !unsafe {
            touchhle_ios_validate_landing_overlay(window.raw(), message.as_ptr(), subtitle.as_ptr())
        } {
            return Err("Simulator UIKit host overlay validation failed".into());
        }
        eprintln!(
            "[IOSHost] setup overlay passed safe area, hit testing and SDL drawable restoration"
        );
    }
    eprintln!("[IOSHost] mobile-landing-ready; Android baseline; desktop mappings disabled");
    let mut events = sdl.event_pump()?;
    let mut dirty = true;
    loop {
        for event in events.poll_iter() {
            match event {
                sdl2::event::Event::Quit { .. } => return Ok(()),
                sdl2::event::Event::Window { .. } => dirty = true,
                sdl2::event::Event::AppDidEnterForeground { .. } => {
                    refresh_landing(&window, &message)?;
                    dirty = true;
                }
                _ => (),
            }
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
