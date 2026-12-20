/* This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. */
//! The iOS launcher uses SDL's existing UIKit loop and a native document picker.
use crate::gles::gles11_raw as gl;
use crate::ios_launcher_storage::{self as storage, LaunchResource};
use crate::ios_data_folder::{self as data, ActiveData, HostPreferences};
use crate::ios_save_editor;
use crate::ios_display_policy::{DisplayGeometry, PlayOrientation};
use crate::ios_settings::current_fps_limit_setting;
use std::ffi::{c_char, c_void, CStr, CString, OsStr};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

extern "C" {
    fn touchhle_ios_text_is_chinese() -> bool;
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
    fn touchhle_ios_landing_sync_window(
        window: *mut sdl2_sys::SDL_Window,
        phase: *const c_char,
    ) -> bool;
    fn touchhle_ios_landing_diagnose(window: *mut sdl2_sys::SDL_Window, phase: *const c_char);
    fn touchhle_ios_landing_required_axis(window: *mut sdl2_sys::SDL_Window) -> u32;
    fn touchhle_ios_landing_request_orientation(window: *mut sdl2_sys::SDL_Window);
    fn touchhle_ios_landing_capture_display(
        window: *mut sdl2_sys::SDL_Window,
        display: *mut crate::ios_display::RawSnapshot,
    ) -> bool;
    fn touchhle_ios_pump_runloop(seconds: f64);
    fn touchhle_ios_landing_tier() -> i32;
    fn touchhle_ios_landing_take_settings() -> bool;
    fn touchhle_ios_landing_sources(included: bool, local: bool);
    fn touchhle_ios_marker_menu(window: *mut sdl2_sys::SDL_Window, mask: i32, selected: i32, busy: bool);
    fn touchhle_ios_landing_take_source() -> i32;
    fn touchhle_ios_landing_take_test_saves(window: *mut sdl2_sys::SDL_Window) -> bool;
    fn touchhle_ios_landing_take_save_slot() -> i32;
    fn touchhle_ios_take_folder(action: *mut i32, handle: *mut *mut c_void) -> bool;
    fn touchhle_ios_coordinate_folder(
        handle: *mut c_void,
        writing: bool,
        context: *mut c_void,
        callback: unsafe extern "C" fn(*const c_char, *mut c_void) -> bool,
    ) -> i32;
    fn touchhle_ios_get_portable_preferences(values: *mut HostPreferences);
    fn touchhle_ios_set_portable_preferences(values: *const HostPreferences) -> bool;
    fn touchhle_ios_landing_take_save_change(slot: *mut u32, json: *mut c_char, capacity: usize) -> bool;
    fn touchhle_ios_landing_show_save(window: *mut sdl2_sys::SDL_Window, slot: u32, json: *const c_char);
    #[cfg(target_abi = "sim")]
    fn touchhle_ios_validate_landing_overlay(
        window: *mut sdl2_sys::SDL_Window,
        text: *const c_char,
        subtitle: *const c_char,
    ) -> bool;
}

#[no_mangle]
pub unsafe extern "C" fn touchhle_graphics_guide(length: *mut usize) -> *const u8 {
    let html = include_bytes!("graphics-guide.html");
    unsafe { *length = html.len(); }
    html.as_ptr()
}

type ImportJob = JoinHandle<Result<LaunchResource, String>>;

fn localized<'a>(english: &'a str, chinese: &'a str) -> &'a str {
    if unsafe { touchhle_ios_text_is_chinese() } { chinese } else { english }
}

/// Keep the launcher's SDL UIWindow on the active UIWindowScene. Duo can
/// connect/activate a different scene when the launcher is opened directly on
/// the inner panel or when the user folds after the launcher appears.
pub(crate) fn sync_launcher_window(window: &sdl2::video::Window) -> bool {
    unsafe { touchhle_ios_landing_sync_window(window.raw(), c"launcher".as_ptr()) }
}

pub(crate) fn pump_runloop(seconds: f64) {
    unsafe { touchhle_ios_pump_runloop(seconds) };
}

fn prepare_play_display(
    window: &sdl2::video::Window,
) -> Option<(DisplayGeometry, Option<PlayOrientation>)> {
    sync_launcher_window(window);
    let mut last_required = required_axis(window.raw());
    request_orientation(window.raw());
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        sync_launcher_window(window);
        let required = required_axis(window.raw());
        if required != last_required {
            last_required = required;
            request_orientation(window.raw());
        }
        let mut display = crate::ios_display::RawSnapshot::default();
        if unsafe { touchhle_ios_landing_capture_display(window.raw(), &mut display) } {
            if let Some(geometry) = display.geometry().filter(|g| PlayOrientation::accepts(required, g)) {
                eprintln!("[IOSHost] play-display ready required={required:?} {}", geometry.summary());
                return Some((geometry, required));
            }
        }
        if Instant::now() >= deadline {
            eprintln!("[IOSHost] play-display unsettled required={required:?}");
            return None;
        }
        pump_runloop(0.025);
    }
}

pub(crate) fn required_axis(window: *mut sdl2_sys::SDL_Window) -> Option<PlayOrientation> {
    PlayOrientation::required(unsafe { touchhle_ios_landing_required_axis(window) })
}

pub(crate) fn request_orientation(window: *mut sdl2_sys::SDL_Window) {
    unsafe { touchhle_ios_landing_request_orientation(window) };
}

/// Align the guest output window before creating its EAGL view.
pub(crate) fn sync_guest_window(window: &sdl2::video::Window) {
    unsafe { touchhle_ios_landing_sync_window(window.raw(), c"guest-initial".as_ptr()) };
}

fn diagnose_launcher(window: &sdl2::video::Window, phase: &std::ffi::CStr) {
    unsafe { touchhle_ios_landing_diagnose(window.raw(), phase.as_ptr()) };
}
type FolderJob = JoinHandle<Result<FolderOutcome, String>>;

pub struct PreparedLaunch {
    pub resource: LaunchResource,
    pub data_root: PathBuf,
    play_display: Option<(DisplayGeometry, Option<PlayOrientation>)>,
}

impl PreparedLaunch {
    pub fn configure_display(&self, args: &mut Vec<String>) {
        let (display, required) = self.play_display.unzip();
        if !crate::ios_display::configure(args, display, required.flatten()) {
            return;
        }
        // Bind the guest's initial coordinate space to the Play snapshot.
        // Native scene rotation and fold transitions are independent of it.
        args.retain(|arg| {
            !matches!(arg.as_str(), "--landscape-left" | "--landscape-right" | "--upside-down")
        });
        if let Some(orientation) = display.and_then(|display| display.guest_orientation_argument()) {
            args.push(orientation.to_owned());
        }
    }
}

enum FolderOutcome {
    Exported(PathBuf),
    Restored(ActiveData),
    TestSaves(ActiveData, Option<PathBuf>),
}

struct FolderWork {
    action: i32,
    root: PathBuf,
    current: ActiveData,
    resource: Option<LaunchResource>,
    preferences: HostPreferences,
    outcome: Option<Result<FolderOutcome, String>>,
}

unsafe extern "C" fn perform_folder(path: *const c_char, context: *mut c_void) -> bool {
    let work = unsafe { &mut *context.cast::<FolderWork>() };
    let path = Path::new(OsStr::from_bytes(unsafe { CStr::from_ptr(path) }.to_bytes()));
    work.outcome = Some(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        match work.action {
            1..=2 => {
                let resource = work.resource.as_ref().ok_or("Import the original game first or use Rescue Saves and Settings.")?;
                data::export(&work.current, path, work.preferences, Some(resource), work.action == 2)
                    .map(FolderOutcome::Exported)
            }
            3 => data::export(&work.current, path, work.preferences, None, false)
                .map(FolderOutcome::Exported),
            4 => data::restore(&work.root, path, &work.current).map(FolderOutcome::Restored),
            _ => Err("Unknown data folder action".into()),
        }.map_err(|error| error.to_string())
    })).unwrap_or_else(|_| Err("A data folder operation failed.".to_owned())));
    work.outcome.as_ref().is_some_and(Result::is_ok)
}

fn begin_folder(documents: &Path, state: &ActiveData, resource: Option<&LaunchResource>) -> Option<FolderJob> {
    let mut action = 0;
    let mut raw = std::ptr::null_mut();
    if !unsafe { touchhle_ios_take_folder(&mut action, &mut raw) } || raw.is_null() {
        return None;
    }
    let handle = raw as usize;
    let mut preferences = HostPreferences::default();
    unsafe { touchhle_ios_get_portable_preferences(&mut preferences) };
    let work = FolderWork {
        action, root: documents.to_owned(), current: state.clone(), resource: resource.cloned(),
        preferences, outcome: None,
    };
    Some(thread::spawn(move || {
        let mut work = work;
        let result = unsafe {
            touchhle_ios_coordinate_folder(handle as *mut c_void, action != 4,
                (&mut work as *mut FolderWork).cast(), perform_folder)
        };
        work.outcome.unwrap_or_else(|| Err(match result {
            1 => "Files could not grant access to the selected folder.".to_owned(),
            2 => "Choose a Files folder outside this app, such as iCloud Drive.".to_owned(),
            _ => "The selected Files folder could not be coordinated.".to_owned(),
        }))
    }))
}

fn apply_pending_preferences(documents: &Path, state: &mut ActiveData) -> Result<(), String> {
    if let Some(preferences) = state.pending_preferences {
        if !unsafe { touchhle_ios_set_portable_preferences(&preferences) } {
            return Err("The restored settings will be retried on the next launch.".to_owned());
        }
        data::acknowledge_preferences(documents, state).map_err(|error| error.to_string())?;
    }
    Ok(())
}

fn save_event(window: &sdl2::video::Window, documents: &Path, saves: &Path) -> Option<String> {
    let root = saves.join(crate::paths::SANDBOX_DIR)
        .join("com.ea.deadspace.bv").join("Documents").join("var");
    let mut slot = 0;
    // The native editor's response is bounded; allocation happens only when
    // the launcher is polling for settings, not during guest execution.
    let mut input = [0 as c_char; 64 * 1024];
    if unsafe { touchhle_ios_landing_take_save_change(&mut slot, input.as_mut_ptr(), input.len()) } {
        let result = (|| -> std::io::Result<()> {
            let changes = serde_json::from_slice::<ios_save_editor::Edits>(unsafe {
                CStr::from_ptr(input.as_ptr()).to_bytes()
            })
            .map_err(std::io::Error::other)?;
            let slot = u8::try_from(slot).map_err(std::io::Error::other)?;
            ios_save_editor::edit(&root, &documents.join("save-editor-backups"), slot, &changes)
        })();
        return Some(match result {
            Ok(()) => localized("Save updated. The original is in save-editor-backups.",
                                "存档已更新，原档保存在 save-editor-backups 文件夹。").to_owned(),
            Err(error) => format!("{} {error}", localized("Save edit failed.", "存档编辑失败。")),
        });
    }

    let slot = unsafe { touchhle_ios_landing_take_save_slot() };
    if !(0..=3).contains(&slot) {
        return None;
    }
    match ios_save_editor::read(&root, slot as u8) {
        Ok(fields) if slot == 3 && fields.is_empty() => Some(localized(
            "No settings.sb yet. Start the game and save once, then reopen the editor.",
            "还没有 settings.sb。请先进游戏保存一次，再打开共享设置。",
        ).to_owned()),
        Ok(fields) if fields.is_empty() => Some(localized("No editable fields are present in this save.", "此存档没有已写入的可编辑字段。").to_owned()),
        Ok(fields) => {
            if let Ok(json) = serde_json::to_vec(&fields).map_err(std::io::Error::other)
                .and_then(|data| CString::new(data).map_err(std::io::Error::other))
            {
                unsafe { touchhle_ios_landing_show_save(window.raw(), slot as u32, json.as_ptr()) };
            }
            None
        }
        Err(error) => Some(format!("{} {error}", localized("Could not read the save.", "无法读取存档。"))),
    }
}

fn refresh(
    window: &sdl2::video::Window,
    resource: Option<&LaunchResource>,
    notice: &str,
    importing: bool,
    included: Option<&LaunchResource>,
    asset_root: &Path,
) -> Result<(), String> {
    let asset = match resource {
        Some(resource) => {
            let from_app = included.is_some_and(|included| included.ipa == resource.ipa);
            match (&resource.textures, from_app) {
                (Some(textures), true) => format!("{} {}×", localized("Included 1.3.34 · HD", "内置 1.3.34 · 高清纹理"), textures.tier),
                (None, true) => localized("Included 1.3.34 · DATA", "内置 1.3.34 · 原版纹理").to_owned(),
                (Some(textures), false) => format!("{} {}×", localized("Local 1.3.34 · HD", "本地 1.3.34 · 高清纹理"), textures.tier),
                (None, false) => localized("Local Dead Space 1.3.34", "本地 1.3.34 · 原版纹理").to_owned(),
            }
        }
        None => localized("Import an original 1.3.34 IPA or vandal.marker.",
            "请导入原版 1.3.34 IPA 或 vandal.marker。").to_owned(),
    };
    let title = if cfg!(feature = "ios-perf-3x") {
        localized("Display settings apply when you tap Play.", "显示设置在下次启动游戏时生效。")
    } else if cfg!(feature = "ios-perf-capture") {
        localized("Performance Capture", "性能采集")
    } else {
        "No-JIT Host 0.4.2"
    };
    let message = if notice.is_empty() {
        format!("{asset}\n{title}")
    } else {
        format!("{asset}\n{title}\n\n{notice}")
    };
    let message = CString::new(message.replace('\0', " ")).map_err(|e| e.to_string())?;
    let setting = current_fps_limit_setting();
    let subtitle = if unsafe { touchhle_ios_text_is_chinese() } {
        match setting.argument {
            Some("--fps-limit=30") => "下次启动使用 30 FPS",
            Some("--fps-limit=60") => "下次启动使用 60 FPS",
            Some("--fps-limit=70") => "下次启动使用 70 FPS",
            Some("--fps-limit=90") => "下次启动使用 90 FPS",
            Some("--fps-limit=120") => "下次启动使用 120 FPS",
            Some("--fps-limit=off") => "下次启动使用无上限",
            _ => "下次启动沿用游戏设置",
        }
    } else {
        setting.subtitle
    };
    let subtitle = CString::new(subtitle).map_err(|e| e.to_string())?;
    unsafe {
        if !touchhle_ios_landing_set(window.raw(), message.as_ptr(), subtitle.as_ptr()) {
            return Err("Could not attach the mobile launcher".into());
        }
        touchhle_ios_landing_controls(window.raw(), resource.is_some(), importing);
        let active = resource.and_then(|r| r.textures.as_ref()).and_then(|t| t.tier.parse().ok()).unwrap_or(0);
        touchhle_ios_marker_menu(window.raw(), if included.is_some() { storage::marker_levels(asset_root) } else { -1 }, active, importing);
        touchhle_ios_landing_sources(
            included.is_some(),
            storage::selected(asset_root).is_ok_and(|resource| resource.is_some()),
        );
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

pub fn show(documents: &Path) -> Result<Option<PreparedLaunch>, String> {
    #[cfg(feature = "ios-perf-3x")]
    {
        extern "C" { fn touchhle_ios_allow_frame_dump_control(); }
        unsafe { touchhle_ios_allow_frame_dump_control() };
    }
    let (mut state, mut notice) = match data::active(documents) {
        Ok(state) => (state, String::new()),
        Err(error) => (
            ActiveData { saves: documents.to_owned(), assets: documents.to_owned(), pending_preferences: None },
            error.to_string(),
        ),
    };
    if let Err(error) = apply_pending_preferences(documents, &mut state) {
        notice = error;
    }
    let executable = std::env::current_exe().map_err(|e| e.to_string())?;
    let bundle = executable.parent().ok_or("App bundle is missing")?;
    let included = match storage::bundled(bundle) {
        Ok(resource) => resource,
        Err(error) => {
            notice = error.to_string();
            None
        }
    };
    let mut resource = match storage::selected_for_host(&state.assets, included.as_ref()) {
        Ok(resource) => resource,
        Err(error) => {
            notice = error.to_string();
            included.clone()
        }
    };
    let sdl = sdl2::init()?;
    let video = sdl.video()?;
    video.gl_attr().set_context_profile(sdl2::video::GLProfile::GLES);
    video.gl_attr().set_context_version(1, 1);
    sdl2::hint::set("SDL_TOUCH_MOUSE_EVENTS", "0");
    sdl2::hint::set("SDL_MOUSE_TOUCH_EVENTS", "0");
    let display_enabled = crate::ios_display::enabled();
    let mut builder = video.window("Dead Space No-JIT", 768, 1024);
    if display_enabled {
        crate::ios_display::activate_scene();
        builder.fullscreen_desktop().allow_highdpi();
    } else {
        builder.fullscreen();
    }
    let window = builder
        .opengl()
        .build()
        .map_err(|e| e.to_string())?;
    let _ = sync_launcher_window(&window);
    // The simulator automation uses the same settled Play geometry as the
    // interactive path and can still opt out of the R7 display explicitly.
    #[cfg(target_abi = "sim")]
    if std::env::var("TOUCHHLE_IOS_AUTO_LAUNCH").as_deref() == Ok("1") {
        if let Some(resource) = resource {
            storage::inspect_ipa(&resource.ipa).map_err(|e| e.to_string())?;
            let play_display = if display_enabled {
                Some(prepare_play_display(&window).ok_or("Simulator launch display did not settle")?)
            } else {
                None
            };
            #[cfg(feature = "ios-perf-3x")]
            crate::ios_frame_dump::configure(documents);
            return Ok(Some(PreparedLaunch {resource, data_root: state.saves, play_display}));
        }
    }
    let context = window.gl_create_context()?;
    window.gl_make_current(&context)?;
    gl::load_with(|name| video.gl_get_proc_address(name).cast());
    refresh(&window, resource.as_ref(), &notice, false, included.as_ref(), &state.assets)?;
    #[cfg(target_abi = "sim")]
    if std::env::var_os("TOUCHHLE_IOS_VALIDATE_LANDING_OVERLAY").is_some() {
        let message = c"Dead Space No-JIT Host 0.4.2";
        let subtitle = CString::new(current_fps_limit_setting().subtitle).map_err(|e| e.to_string())?;
        if !unsafe {
            touchhle_ios_validate_landing_overlay(window.raw(), message.as_ptr(), subtitle.as_ptr())
        } {
            return Err("Simulator UIKit host overlay validation failed".into());
        }
        refresh(&window, resource.as_ref(), &notice, false, included.as_ref(), &state.assets)?;
        eprintln!("[IOSHost] setup overlay passed safe area, hit testing and SDL drawable restoration");
    }
    diagnose_launcher(&window, c"ready");
    eprintln!("[IOSHost] mobile-landing-ready");
    let mut events = sdl.event_pump()?;
    let mut import: Option<ImportJob> = None;
    let mut folder: Option<FolderJob> = None;
    let mut dirty = true;
    loop {
        for event in events.poll_iter() {
            match event {
                sdl2::event::Event::Quit { .. } => {
                    if let Some(job) = import.take() {
                        let _ = job.join();
                    }
                    if let Some(job) = folder.take() {
                        let _ = job.join();
                    }
                    return Ok(None);
                }
                sdl2::event::Event::Window { .. } => dirty = true,
                sdl2::event::Event::AppDidEnterForeground { .. } => {
                    if import.is_none() && folder.is_none() {
                        match storage::selected_for_host(&state.assets, included.as_ref()) {
                            Ok(found) => resource = found,
                            Err(error) => {
                                resource = included.clone();
                                notice = error.to_string();
                            }
                        }
                    }
                    refresh(&window, resource.as_ref(), &notice, import.is_some() || folder.is_some(), included.as_ref(), &state.assets)?;
                    dirty = true;
                }
                _ => (),
            }
        }

        if import.is_none() && folder.is_none() {
            let source = unsafe { touchhle_ios_landing_take_source() };
            if source != 0 {
                let choice = if source >= 10 {
                    let tier = match source { 12 => "2", 14 => "4", _ => "original" };
                    included.as_ref().ok_or_else(|| Box::<dyn std::error::Error>::from("No bundled IPA"))
                        .and_then(|base| storage::choose_mobile_tier(&state.assets, base, tier))
                } else {
                    storage::choose_source(&state.assets, included.as_ref(), source == 1)
                };
                notice = match choice {
                    Ok(chosen) => {
                        resource = Some(chosen);
                        String::new()
                    }
                    Err(error) => error.to_string(),
                };
                refresh(&window, resource.as_ref(), &notice, false, included.as_ref(), &state.assets)?;
            }
            if let Some(message) = save_event(&window, documents, &state.saves) {
                notice = message;
                refresh(&window, resource.as_ref(), &notice, false, included.as_ref(), &state.assets)?;
            }
                if unsafe { touchhle_ios_landing_take_test_saves(window.raw()) } {
                if included.is_some() {
                    let root = documents.to_owned();
                    let previous = state.clone();
                    let mut preferences = HostPreferences::default();
                    unsafe { touchhle_ios_get_portable_preferences(&mut preferences) };
                    folder = Some(thread::spawn(move || {
                        data::import_test_saves(&root, &previous, preferences)
                            .map(|(next, backup)| FolderOutcome::TestSaves(next, backup))
                            .map_err(|error| error.to_string())
                    }));
                    notice = localized("Importing completed test saves…", "正在导入通关测试存档…").to_owned();
                    refresh(&window, resource.as_ref(), &notice, true, included.as_ref(), &state.assets)?;
                }
            } else if let Some(job) = begin_folder(documents, &state, resource.as_ref()) {
                folder = Some(job);
                notice = localized("Working with the Files folder…", "正在处理游戏资料夹…").to_owned();
                refresh(&window, resource.as_ref(), &notice, true, included.as_ref(), &state.assets)?;
            } else if let Some(path) = picked_path(&window) {
                let root = state.assets.clone();
                let tier = match unsafe { touchhle_ios_landing_tier() } {
                    0 => "original",
                    4 => "4",
                    _ => "2",
                };
                let bundled = included.clone();
                let failed = localized("Import failed. Check the original vandal.marker and free space.",
                    "导入失败，请检查原版 vandal.marker 和可用空间。");
                import = Some(thread::spawn(move || {
                    if let Some(game) = bundled.filter(|_| path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("marker"))) {
                        return storage::import_mobile_marker(&path, &root, &game, tier).map_err(|e| {
                            eprintln!("[DSmarker] {e}");
                            failed.to_owned()
                        });
                    }
                    storage::import_selected(&path, &root, tier).map_err(|e| e.to_string())
                }));
                notice = localized("Importing game resources…", "正在导入游戏资源…").to_owned();
                refresh(&window, resource.as_ref(), &notice, true, included.as_ref(), &state.assets)?;
            } else if unsafe { touchhle_ios_landing_take_play(window.raw()) } {
                if let Some(game) = resource.as_ref() {
                    match storage::inspect_ipa(&game.ipa) {
                        Ok(()) => {
                            let play_display = if display_enabled {
                                prepare_play_display(&window)
                            } else {
                                None
                            };
                            if !display_enabled || play_display.is_some() {
                                #[cfg(feature = "ios-perf-3x")]
                                crate::ios_frame_dump::configure(documents);
                                eprintln!("[IOSHost] play-intent accepted resource={}", game.ipa.display());
                                return Ok(resource.map(|resource| PreparedLaunch {
                                    resource, data_root: state.saves, play_display,
                                }));
                            }
                            eprintln!("[IOSHost] play-intent deferred: display layout unavailable");
                            notice = localized(
                                "Wait for the screen to settle in the selected orientation, then tap Play again.",
                                "请等屏幕稳定在所选方向，再次点按启动游戏。",
                            ).to_owned();
                        }
                        Err(error) => notice = error.to_string(),
                    }
                    refresh(&window, resource.as_ref(), &notice, false, included.as_ref(), &state.assets)?;
                } else {
                    eprintln!("[IOSHost] play-intent ignored reason=no-resource");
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
                Err(_) => notice = localized("The resource import failed.", "游戏资源导入失败。").to_owned(),
            }
            refresh(&window, resource.as_ref(), &notice, false, included.as_ref(), &state.assets)?;
        }

        if folder.as_ref().is_some_and(JoinHandle::is_finished) {
            notice = match folder.take().unwrap().join() {
                Ok(Ok(FolderOutcome::Exported(path))) => format!("{} {}", localized("Exported to", "已导出至"), path.display()),
                Ok(Ok(FolderOutcome::TestSaves(next, backup))) => {
                    state = next;
                    eprintln!("[IOSHost] imported three completed test slots; backup={}", backup.is_some());
                    if let Some(path) = backup {
                        eprintln!("[IOSHost] original saves backup: {}", path.display());
                        localized(
                            "Three test slots are ready. Your previous saves are in Files → Test Save Backups.",
                            "三档通关测试存档已就绪。原存档已转存到「文件」中的 Test Save Backups。",
                        ).to_owned()
                    } else {
                        localized("Three completed test slots are ready.", "三档通关测试存档已就绪。").to_owned()
                    }
                }
                Ok(Ok(FolderOutcome::Restored(next))) => {
                    state = next;
                    let status = apply_pending_preferences(documents, &mut state);
                    match storage::selected_for_host(&state.assets, included.as_ref()) {
                        Ok(found) => {
                            resource = found;
                            status.err().unwrap_or_else(|| localized("Data folder restored. The previous data is retained.",
                                "游戏资料夹已恢复，原资料已保留。").to_owned())
                        }
                        Err(error) => {
                            resource = included.clone();
                            error.to_string()
                        }
                    }
                }
                Ok(Err(error)) => error,
                Err(_) => localized("The data folder operation failed.", "游戏资料夹操作失败。").to_owned(),
            };
            refresh(&window, resource.as_ref(), &notice, false, included.as_ref(), &state.assets)?;
        }
        if unsafe { touchhle_ios_landing_take_settings() } {
            refresh(&window, resource.as_ref(), &notice, import.is_some() || folder.is_some(), included.as_ref(), &state.assets)?;
        }
        if sync_launcher_window(&window) {
            refresh(&window, resource.as_ref(), &notice, import.is_some() || folder.is_some(), included.as_ref(), &state.assets)?;
            dirty = true;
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
        // UIKit can deliver scene changes and button actions without SDL events.
        pump_runloop(0.016);
    }
}
