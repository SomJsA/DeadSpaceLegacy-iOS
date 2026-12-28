/* This Source Code Form is subject to the Mozilla Public License, v. 2.0. */
//! SDL owns UIKit and the main thread; the ordinary HLE entry runs inside it.
use std::ffi::{c_char, c_void, CStr};
use std::io::Write;
use std::os::fd::AsRawFd;
use std::path::PathBuf;

#[link(name = "Foundation", kind = "framework")]
extern "C" {
    fn NSHomeDirectory() -> *mut c_void;
}
#[link(name = "objc")]
extern "C" {
    fn sel_registerName(name: *const c_char) -> *mut c_void;
    fn objc_msgSend();
}
extern "C" {
    fn touchhle_ios_audio_begin();
    fn touchhle_ios_audio_end();
    fn touchhle_ios_advanced_lighting_preference() -> bool;
    fn touchhle_ios_supersample() -> u32;
    fn touchhle_ios_render_edge() -> u32;
    fn touchhle_ios_audio_blocks() -> u32;
    fn touchhle_ios_pad_gyro() -> bool;
    fn touchhle_ios_classic_hd() -> bool;
    fn touchhle_ios_msaa_samples() -> u32;
    fn touchhle_ios_anisotropy() -> u32;
    fn SDL_UIKitRunApp(
        argc: i32,
        argv: *mut *mut c_char,
        callback: Option<unsafe extern "C" fn(i32, *mut *mut c_char) -> i32>,
    ) -> i32;
}

fn documents() -> Result<PathBuf, String> {
    unsafe {
        let string = NSHomeDirectory();
        if string.is_null() {
            return Err("NSHomeDirectory returned nil".into());
        }
        let f: unsafe extern "C" fn(*mut c_void, *mut c_void) -> *const c_char =
            std::mem::transmute(objc_msgSend as *const ());
        let value = f(string, sel_registerName(b"UTF8String\0".as_ptr().cast()));
        if value.is_null() {
            return Err("Home directory UTF8String returned nil".into());
        }
        Ok(PathBuf::from(CStr::from_ptr(value).to_string_lossy().as_ref()).join("Documents"))
    }
}

fn initialize() -> Result<PathBuf, String> {
    let docs = documents()?;
    std::fs::create_dir_all(&docs).map_err(|e| e.to_string())?;
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(docs.join("host-log.txt"))
        .map_err(|e| e.to_string())?;
    unsafe {
        if libc::dup2(log.as_raw_fd(), libc::STDOUT_FILENO) < 0
            || libc::dup2(log.as_raw_fd(), libc::STDERR_FILENO) < 0
        {
            return Err(std::io::Error::last_os_error().to_string());
        }
    }
    std::env::set_var("TOUCHHLE_USER_DATA_DIR", &docs);
    #[cfg(not(feature = "cpu-aot-strict"))]
    std::env::set_var("TOUCHHLE_CPU_BACKEND", "interpreter");
    std::env::set_var("RUST_BACKTRACE", "1");
    let bundle = std::env::current_exe().map_err(|e| e.to_string())?;
    let base = bundle.parent().ok_or("Executable has no parent")?;
    let library = docs
        .parent()
        .ok_or("Documents has no parent")?
        .join("Library");
    let resources = crate::host_resource_cache::prepare(base, &library)?;
    std::env::set_var("TOUCHHLE_IOS_RESOURCES_DIR", &resources);
    std::env::set_current_dir(&resources).map_err(|e| e.to_string())?;
    let backend = if cfg!(feature = "cpu-aot-strict") {
        "strict static AOT"
    } else {
        "ARMv7 interpreter"
    };
    eprintln!("\n[IOSHost] Dead Space Mobile HLE host / {backend} / no JIT");
    eprintln!(
        "[IOSHost] bundle={} documents={}",
        base.display(),
        docs.display()
    );
    eprintln!("[IOSHost] HLE resource data={}", resources.display());
    eprintln!("[IOSHost] native page bytes={}", unsafe {
        libc::sysconf(libc::_SC_PAGESIZE)
    });
    match std::fs::OpenOptions::new().write(true).create_new(true).open(docs.join("START-HERE.txt")) {
        Ok(mut file) => file.write_all(b"Tap Play to use the game included with DATA or HD. The Import button accepts an original Dead Space 1.3.34 IPA or vandal.marker. A copy named DeadSpace.ipa in this Documents directory is also recognized.\nhost-log.txt contains startup and runtime messages. Performance contains per-session startup.json and captures. Attach the latest session when reporting a crash.\nBefore deleting the app or switching signing identities, use Saves > Game Data Folder > Rescue Saves and Settings and select a folder outside this app. You can restore the folder from the same menu.\n").map_err(|e| e.to_string())?,
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => (),
        Err(error) => return Err(error.to_string()),
    }
    Ok(docs)
}

// The simulator's software renderer may unwind twice. Record the first
// panic before delegating to stderr/backtrace, without calling UIKit, GL,
// the shared logger or the allocator on the failure path.
#[cfg(target_abi = "sim")]
fn install_first_panic_probe(docs: &std::path::Path) {
    use std::sync::atomic::{AtomicBool, Ordering};
    if std::env::var("TOUCHHLE_DS_SIM_FIRST_PANIC").as_deref() != Ok("1") {
        return;
    }
    let pid = std::process::id();
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let path = docs.join(format!("sim-first-panic-{pid}-{stamp}.txt"));
    let Ok(file) = std::fs::OpenOptions::new().create_new(true).write(true).open(path) else {
        eprintln!("[DSsim] first-panic file unavailable pid={pid}");
        return;
    };
    let previous = std::panic::take_hook();
    let seen = AtomicBool::new(false);
    std::panic::set_hook(Box::new(move |info| {
        if !seen.swap(true, Ordering::Relaxed) {
            let mut bytes = [0u8; 4096];
            let mut dst = &mut bytes[..];
            let _ = writeln!(dst, "pid={pid}");
            if let Some(loc) = info.location() {
                let _ = writeln!(dst, "at {}:{}:{}", loc.file(), loc.line(), loc.column());
            }
            let msg = info.payload().downcast_ref::<&str>().copied()
                .or_else(|| info.payload().downcast_ref::<String>().map(String::as_str))
                .unwrap_or("(non-string payload)");
            let _ = dst.write_all(b"message=");
            let _ = dst.write_all(msg.as_bytes());
            let _ = dst.write_all(b"\n");
            let used = 4096 - dst.len();
            let _ = (&file).write_all(&bytes[..used]);
            let _ = file.sync_data();
        }
        previous(info);
    }));
    eprintln!("[DSsim] first-panic probe armed pid={pid}");
}

unsafe extern "C" fn run_core(_: i32, _: *mut *mut c_char) -> i32 {
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let docs = documents()?;
        #[cfg(target_abi = "sim")]
        install_first_panic_probe(&docs);
        // SDLUIKitDelegate resets cwd after initialize(), before this callback.
        let resources = std::env::var_os("TOUCHHLE_IOS_RESOURCES_DIR")
            .ok_or("iOS host resource directory is missing after SDL launch")?;
        std::env::set_current_dir(&resources).map_err(|e| e.to_string())?;
        eprintln!("[IOSHost] resource directory restored after SDL UIKit bootstrap");
        let Some(game) = touchHLE::show_ios_launcher(&docs)? else {
            return Ok(());
        };
        std::env::set_var("TOUCHHLE_USER_DATA_DIR", &game.data_root);
        eprintln!("[IOSHost] attempting original guest {}", game.resource.ipa.display());
        let mut args = vec![
            "DSNoJITHost".to_owned(),
            game.resource.ipa.to_string_lossy().into_owned(),
        ];
        if let Some(textures) = &game.resource.textures {
            eprintln!("[IOSHost] using {}x textures from {}", textures.tier, textures.path.display());
            std::env::set_var("TOUCHHLE_DS_TEX_OVERRIDE", &textures.path);
            // The guest can re-enable mip filtering after the initial upload.
            // Supplying the full chain keeps the replacement texture complete.
            std::env::set_var("TOUCHHLE_DS_TEX_MIP", "1");
        }
        let (edge, blocks, gyro, classic) = unsafe {
            (touchhle_ios_render_edge(), touchhle_ios_audio_blocks(),
             touchhle_ios_pad_gyro(), touchhle_ios_classic_hd())
        };
        std::env::set_var("TOUCHHLE_DS_RENDER_SHORT_EDGE", edge.to_string());
        std::env::set_var("TOUCHHLE_DS_AUDIO_BUFFER_BLOCKS", blocks.to_string());
        std::env::set_var("TOUCHHLE_DS_PAD_GYRO", if gyro { "1" } else { "0" });
        std::env::set_var("TOUCHHLE_DS_NATIVE_SUBTITLE_LAYOUT", if classic { "1" } else { "0" });
        eprintln!("[IOSHost] short_edge={edge} audio_blocks={blocks} pad_gyro={gyro} classic_hd={classic}");
        touchHLE::configure_ios_text();
        args.push(touchHLE::ios_preferred_text_languages_argument());
        if std::env::var_os("TOUCHHLE_DS_NATIVE_EFFECTS").is_none() {
            let enabled = touchhle_ios_advanced_lighting_preference();
            std::env::set_var("TOUCHHLE_DS_NATIVE_EFFECTS", if enabled { "1" } else { "0" });
        }
        let percent = unsafe { touchhle_ios_supersample() };
        std::env::set_var("TOUCHHLE_DS_SUPERSAMPLE", percent.to_string());
        if std::env::var_os("TOUCHHLE_DS_MSAA").is_none() {
            let samples = unsafe { touchhle_ios_msaa_samples() };
            std::env::set_var("TOUCHHLE_DS_MSAA", samples.to_string());
        }
        if std::env::var_os("TOUCHHLE_DS_ANISO").is_none() {
            let anisotropy = unsafe { touchhle_ios_anisotropy() };
            std::env::set_var("TOUCHHLE_DS_ANISO", anisotropy.to_string());
        }
        args.push("--gles1=gles1_native".to_owned());
        #[cfg(feature = "ios-perf-3x")]
        {
            args.push("--scale-hack=3".to_owned());
            // Keep the presentation viewport independent of the renderbuffer size.
            std::env::set_var("TOUCHHLE_DS_PRESENT_SCALE", "1");
            // The basic profile creates an ES1 guest. Its color buffer cannot
            // use the ES2 IOSurface path. Establish the compositor sharegroup
            // before the first EAGL context, preserving explicit test overrides.
            if std::env::var("TOUCHHLE_DS_NATIVE_EFFECTS").as_deref() == Ok("0")
                && std::env::var_os("TOUCHHLE_IOS_GPU_LAYER_PRESENT").is_none()
            {
                std::env::set_var("TOUCHHLE_IOS_GPU_LAYER_PRESENT", "1");
            }
            for key in [
                "TOUCHHLE_IOS_PRESENT_DRIVEN_COMPOSITE",
                "TOUCHHLE_IOS_DRAWABLE_TOPOLOGY",
                "TOUCHHLE_IOS_SURFACE_PRESENT",
                "TOUCHHLE_IOS_SURFACE_LIVE_DEFER_UNFORCED",
                "TOUCHHLE_IOS_SURFACE_DIRECT_RETRY",
            ] {
                if std::env::var_os(key).is_none() {
                    std::env::set_var(key, "1");
                }
            }
            if std::env::var("TOUCHHLE_IOS_TEST_FAST_PRESENT").as_deref() == Ok("1") {
                args.push("--fast-present".to_owned());
            }
        }
        if let Some(argument) = touchHLE::current_ios_fps_limit_argument() {
            eprintln!("[IOSHost] applying system settings preference {argument}");
            args.push(argument.to_owned());
        }
        #[cfg(not(feature = "ios-perf-capture"))]
        if std::env::var_os("TOUCHHLE_DS_STARTUP_REPORT").is_none() {
            std::env::set_var("TOUCHHLE_DS_STARTUP_REPORT", docs.join("Startup.json"));
        }
        #[cfg(feature = "ios-perf-capture")]
        let _capture = match crate::ios_perf_capture::start(&docs) {
            Ok(capture) => Some(capture),
            Err(error) => {
                eprintln!("[IOSPerf] capture unavailable: {error}");
                None
            }
        };
        #[cfg(feature = "ios-perf-3x")]
        touchHLE::start_ios_execution_capture_window();
        // Install the real UIWindowScene/drawable geometry before the guest
        // creates its EAGL view. This appends --screen-size and the physical
        // scale after the diagnostic performance defaults above.
        game.configure_display(&mut args);
        // SDL has finished setting up the host. Configure playback before
        // the first OpenAL context, never while the launcher is idle.
        unsafe { touchhle_ios_audio_begin() };
        touchHLE::main(args.into_iter())
    }));
    // Also remove observers when a guest error crosses the panic boundary.
    unsafe { touchhle_ios_audio_end() };
    let code = match outcome {
        Ok(Ok(())) => {
            eprintln!("[IOSHost] core returned normally");
            0
        }
        Ok(Err(error)) => {
            eprintln!("[IOSHost] core failed: {error}");
            1
        }
        Err(_) => {
            eprintln!("[IOSHost] panic caught before the UIKit C boundary");
            2
        }
    };
    let _ = std::io::stdout().flush();
    let _ = std::io::stderr().flush();
    code
}

pub fn main() {
    if let Err(error) = initialize() {
        eprintln!("[IOSHost] setup failed: {error}");
        return;
    }
    // SDL 2.26 owns the UIApplication delegate. Do not create a second UIKit loop.
    let mut name = b"DSNoJITHost\0".to_vec();
    let mut argv = [name.as_mut_ptr().cast::<c_char>(), std::ptr::null_mut()];
    unsafe {
        SDL_UIKitRunApp(1, argv.as_mut_ptr(), Some(run_core));
    }
}
