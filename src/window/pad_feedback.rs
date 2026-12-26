/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! Controller motors only. No handset haptics, input synthesis or guest writes.
use crate::mem::ConstVoidPtr;
use sdl2::{
    controller::GameController,
    event::{Event, WindowEvent},
};
use std::time::Instant;

mod detector;
use detector::{Detector, Pulse};

fn enabled() -> bool {
    #[cfg(target_os = "ios")]
    {
        extern "C" {
            fn touchhle_ios_pad_rumble() -> bool;
        }
        // Same read-only preference getter as the other launcher switches.
        unsafe { touchhle_ios_pad_rumble() }
    }
    #[cfg(not(target_os = "ios"))]
    {
        std::env::var("TOUCHHLE_DS_PAD_RUMBLE").as_deref() == Ok("1")
    }
}

pub(super) struct Feedback {
    enabled: bool,
    checked: bool,
    active: Option<u32>,
    rejected: Option<u32>,
    playing: bool,
    detector: Detector,
    epoch: Instant,
}

impl Feedback {
    pub(super) fn new() -> Self {
        Self {
            enabled: enabled(),
            checked: false,
            active: None,
            rejected: None,
            playing: false,
            detector: Detector::default(),
            epoch: Instant::now(),
        }
    }

    fn stop(&mut self, controllers: &mut [GameController]) {
        self.detector.interrupt();
        if !self.playing {
            return;
        }
        self.playing = false;
        #[cfg(target_os = "android")]
        {
            let _ = controllers;
            android::clear();
        }
        #[cfg(not(target_os = "android"))]
        if let Some(id) = self.active {
            if let Some(pad) = find(controllers, id) {
                let _ = pad.set_rumble(0, 0, 0);
            }
        }
    }

    pub(super) fn observe(&mut self, event: &Event, controllers: &mut [GameController]) {
        if !self.enabled {
            return;
        }
        let next = match *event {
            Event::ControllerButtonDown { which, .. } => Some(which),
            Event::ControllerAxisMotion { which, value, .. } if i32::from(value).abs() >= 8192 => {
                Some(which)
            }
            Event::ControllerDeviceRemoved { which, .. }
            | Event::ControllerDeviceRemapped { which, .. } => {
                if self.rejected == Some(which) {
                    self.rejected = None;
                }
                if self.active != Some(which) {
                    return;
                }
                None
            }
            Event::Quit { .. }
            | Event::AppWillEnterBackground { .. }
            | Event::AppDidEnterBackground { .. }
            | Event::Window {
                win_event: WindowEvent::FocusLost | WindowEvent::Hidden | WindowEvent::Minimized,
                ..
            }
            | Event::FingerDown { .. }
            | Event::MouseButtonDown { .. }
            | Event::KeyDown { .. } => None,
            _ => return,
        };
        if next == self.active {
            return;
        }
        self.stop(controllers);
        self.active = None;
        let Some(id) = next else { return };
        if self.rejected == Some(id) {
            return;
        }
        let Some(pad) = find(controllers, id) else {
            return;
        };
        #[cfg(not(target_os = "android"))]
        if !pad.has_rumble() {
            self.rejected = Some(id);
            log!("[DSpadFeedback] controller {id} has no rumble");
            return;
        }
        #[cfg(target_os = "android")]
        let _ = pad;
        self.active = Some(id);
    }

    fn play(&mut self, controllers: &mut [GameController], id: u32, pulse: Pulse) {
        #[cfg(not(target_os = "android"))]
        {
            let Some(pad) = find(controllers, id) else {
                self.active = None;
                return;
            };
            let (low, high, duration) = pulse.motors();
            if pad.set_rumble(low, high, duration).is_err() {
                self.stop(controllers);
                self.active = None;
                self.rejected = Some(id);
                log!("[DSpadFeedback] controller {id} refused rumble");
                return;
            }
        }
        #[cfg(target_os = "android")]
        {
            // Android's SDL backend does not implement SDL_JoystickRumble.
            // Do not guess an InputDevice id from an SDL instance id.
            if controllers.len() != 1 || find(controllers, id).is_none() {
                self.stop(controllers);
                self.active = None;
                return;
            }
            android::post(pulse);
        }
        self.playing = true;
    }
}

fn find(controllers: &mut [GameController], id: u32) -> Option<&mut GameController> {
    controllers
        .iter_mut()
        .find(|pad| pad.attached() && pad.instance_id() == id)
}

pub(crate) fn present(env: &mut crate::Environment, frame: u64) {
    let Some(window) = env.window.as_deref_mut() else {
        return;
    };
    let feedback = &mut window.pad_feedback;
    let Some(id) = feedback.active else {
        return;
    };
    if window.backgrounded || window.ds_capture_suspended {
        feedback.stop(&mut window.controllers);
        feedback.active = None;
        return;
    }
    let read = |p| -> Option<u32> {
        let bytes = env.mem.get_bytes_fallible(ConstVoidPtr::from_bits(p), 4)?;
        Some(u32::from_le_bytes(bytes.try_into().ok()?))
    };
    if !feedback.checked {
        feedback.checked = true;
        if env.bundle.bundle_identifier() != "com.ea.deadspace.bv"
            || env
                .bins
                .first()
                .and_then(|b| b.exported_symbols.get("__ZN10GameObject6GetHudEv"))
                != Some(&0x30474)
            || !detector::supported(read)
        {
            feedback.enabled = false;
            feedback.active = None;
            log!("[DSpadFeedback] unsupported layout; output off");
            return;
        }
    }
    let Some(current) = detector::sample(frame, read) else {
        feedback.stop(&mut window.controllers);
        return;
    };
    let ms = feedback.epoch.elapsed().as_millis() as u64;
    if let Some(pulse) = feedback.detector.update(Some(current), ms) {
        feedback.play(&mut window.controllers, id, pulse);
    }
}

#[cfg(target_os = "android")]
mod android {
    use super::{Instant, Pulse};
    use std::sync::{
        atomic::{AtomicU64, Ordering},
        OnceLock,
    };

    // Coalesce instead of queuing vibrations while Java loses focus or stalls.
    static REQUEST: AtomicU64 = AtomicU64::new(0);
    fn elapsed() -> u64 {
        static EPOCH: OnceLock<Instant> = OnceLock::new();
        EPOCH.get_or_init(Instant::now).elapsed().as_millis() as u64
    }
    pub(super) fn clear() {
        REQUEST.store(0, Ordering::Release);
    }
    pub(super) fn post(pulse: Pulse) {
        let duration = pulse.motors().2;
        REQUEST.store((elapsed() << 8) | u64::from(duration), Ordering::Release);
    }
    #[no_mangle]
    pub extern "system" fn Java_org_touchhle_android_MainActivity_nativeTakePadPulse(
        _: *mut std::ffi::c_void,
        _: *mut std::ffi::c_void,
    ) -> i32 {
        let request = REQUEST.swap(0, Ordering::AcqRel);
        if request == 0 || elapsed().saturating_sub(request >> 8) > 100 {
            return 0;
        }
        (request & 0xff) as i32
    }
}
