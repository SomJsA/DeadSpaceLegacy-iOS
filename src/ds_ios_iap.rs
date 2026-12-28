// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this file,
// You can obtain one at https://mozilla.org/MPL/2.0/.
//! Local module settings for the verified 1.3.34 station. UIKit queues input
//! on the main stack and original engine calls run on the guest at present.

use crate::abi::{CallFromHost, GuestFunction};
use crate::mem::{ConstVoidPtr, MutPtr};
use crate::Environment;
use crate::ds_extras::{bits, flags, Request, Status, View};
use sdl2::controller::Button;
use std::ffi::{c_char, CString};
use std::sync::{LazyLock, Mutex, OnceLock};

const HUD: u32 = 0x30474;
const SETTINGS: u32 = 0x17e078;
const READ: u32 = 0x176a44;
const WRITE: u32 = 0x17a8d4;
const REFRESH: u32 = 0x49a8c;
const ENABLE: u32 = 0x1cd994;
const MODULES: [(u32, &str); 3] = [(0x8ebd80, "attack"), (0x8ebd9c, "defense"), (0x8ebdbc, "loot")];

#[derive(Default)]
struct Station {
    owner: u32,
    token: u32,
    view: View,
    queued: Option<Request>,
    tab_focused: bool,
    stick_active: bool,
}

static STATE: LazyLock<Mutex<Station>> = LazyLock::new(|| Mutex::new(Station::default()));
static VERIFIED: OnceLock<bool> = OnceLock::new();

impl Station {
    fn observe(&mut self, owner: u32) {
        if self.owner == owner { return; }
        let token = self.token.wrapping_add(1);
        *self = Self { owner, token, ..Self::default() };
    }

    fn snapshot(&self) -> i64 {
        if self.owner == 0 { return 0; }
        ((u64::from(self.token) << 32) | u64::from(self.view.pack(self.tab_focused))) as i64
    }

    fn action(&mut self, token: u32, action: i32) {
        if self.owner == 0 || token != self.token { return; }
        if action == 0 && !self.view.open {
            self.view = View::opening();
            self.queued = Some(Request::Read);
            self.token = self.token.wrapping_add(1);
            echo!("[DSIosIap] opened store={:#x}", self.owner);
        } else if action == 1 && self.view.open {
            self.view.back();
            self.queued = None;
            self.token = self.token.wrapping_add(1);
        } else if self.view.open && self.queued.is_none() {
            let page = self.view.page;
            self.queued = self.view.input(action);
            // Retire outstanding touches on a page transition, including finger-up
            // events delivered to the previous UIKit or Android layout.
            if self.view.page != page { self.token = self.token.wrapping_add(1); }
        }
    }
}

#[no_mangle]
pub extern "C" fn touchhle_ios_iap_action(token: u32, action: i32) {
    STATE.lock().unwrap().action(token, action);
}

extern "C" {
    fn touchhle_ios_iap_view(window: *mut sdl2_sys::SDL_Window, state: u64, text: *const c_char,
        x: f32, y: f32, width: f32, height: f32);
}

pub(crate) fn draw(
    window: *mut sdl2_sys::SDL_Window,
    viewport: (u32, u32, u32, u32),
    drawable: (u32, u32),
    guest_size: (u32, u32),
) {
    let state = STATE.lock().unwrap().snapshot() as u64;
    if state == 0 && !VERIFIED.get().copied().unwrap_or(false) { return; }
    let Some([x, y, width, height]) =
        crate::ios_display_policy::store_canvas(viewport, drawable, guest_size)
    else {
        return;
    };
    static TEXT: OnceLock<CString> = OnceLock::new();
    let text = TEXT.get_or_init(|| {
        let key = match crate::ios_text::play_bank().unwrap_or("ENG_US") {
            "CHS_CN" => "zh", "FRE_FR" => "fr", "GER_DE" => "de",
            "ITA_IT" => "it", "KOR_KR" => "ko", "SPA_ES" => "es", "JPN_JP" => "ja",
            _ => "en",
        };
        let bank: serde_json::Value = serde_json::from_str(include_str!("ds_offline_iap_text.json"))
            .expect("checked module text bank");
        CString::new(bank[key].to_string()).expect("JSON escapes null bytes")
    });
    unsafe {
        touchhle_ios_iap_view(window, state, text.as_ptr(), x, y, width, height);
    }
}

pub(crate) fn in_store() -> bool { STATE.lock().unwrap().owner != 0 }

pub(crate) fn pad(button: Button, down: bool) -> bool {
    let mut state = STATE.lock().unwrap();
    if state.owner == 0 { return false; }
    let command = if state.view.open {
        match button {
            Button::A => 8, Button::B | Button::Back => 1,
            Button::DPadUp => 6, Button::DPadDown => 7,
            Button::DPadLeft => 9, Button::DPadRight => 10,
            _ => return true,
        }
    } else {
        match button {
            Button::DPadRight => {
                if down { state.tab_focused = true; }
                return true;
            }
            Button::A if state.tab_focused => 0,
            Button::DPadLeft | Button::DPadUp | Button::DPadDown if state.tab_focused => {
                if down { state.tab_focused = false; }
                return true;
            }
            _ => return false,
        }
    };
    let token = state.token;
    if down { state.action(token, command); }
    true
}

pub(crate) fn stick(x: f32, y: f32) {
    let mut state = STATE.lock().unwrap();
    if state.owner == 0 { return; }
    let extent = x.abs().max(y.abs());
    if extent < 0.30 { state.stick_active = false; }
    if extent < 0.56 || state.stick_active { return; }
    state.stick_active = true;
    if !state.view.open {
        if x.abs() > y.abs() { state.tab_focused = x > 0.; }
        return;
    }
    let command = if y.abs() >= x.abs() {
        if y < 0. { 6 } else { 7 }
    } else if x < 0. { 9 } else { 10 };
    let token = state.token;
    state.action(token, command);
}

fn word(env: &Environment, address: u32) -> Option<u32> {
    Some(u32::from_le_bytes(env.mem.get_bytes_fallible(ConstVoidPtr::from_bits(address), 4)?.try_into().ok()?))
}

fn ptr(env: &Environment, address: u32) -> Option<u32> {
    word(env, address).filter(|p| (0x1000..=0xffffe000).contains(p) && p & 3 == 0)
}

fn verified(env: &Environment) -> bool {
    if env.bundle.bundle_identifier() != "com.ea.deadspace.bv" || env.bundle.bundle_version() != "1.3.34" { return false; }
    let Some(bin) = env.bins.first() else { return false; };
    let functions = [(HUD, "__ZN10GameObject6GetHudEv", 0xe92d4080),
        (SETTINGS, "__ZN8Settings11GetInstanceEv", 0xe92d40b0),
        (READ, "__ZN8Settings16IsModuleUnlockedERKN5eastl12basic_stringIwN2im20StringEASTLAllocatorEEE", 0xe92d40f0),
        (WRITE, "__ZN8Settings12UnlockModuleERKN5eastl12basic_stringIwN2im20StringEASTLAllocatorEEEb", 0xe92d40f0),
        (REFRESH, "__ZN18GameObjectPlayable15CheckDLCModulesEv", 0xe92d40f0),
        (ENABLE, "__ZN12LayoutWidget10SetEnabledEb", 0xe92d4080)];
    functions.iter().all(|&(pc, symbol, first)| bin.exported_symbols.get(symbol) == Some(&pc) && word(env, pc) == Some(first))
        && MODULES.iter().all(|&(address, name)| {
            name.chars().chain(['\0']).enumerate().all(|(i, c)| word(env, address + i as u32 * 4) == Some(c as u32))
        })
}

fn active_station(env: &mut Environment) -> Option<(u32, u32)> {
    let hud: u32 = GuestFunction::from_addr_with_thumb_bit(HUD).call_from_host(env, ());
    let world = ptr(env, hud.checked_add(4)?)?;
    let player = ptr(env, world + 0xe0).filter(|&p| word(env, p) == Some(0xa7a4f8))?;
    if !matches!(word(env, player + 0x208), Some(19 | 20)) { return None; }
    let store = ptr(env, player + 0x528).filter(|&p| word(env, p) == Some(0xa7b648))?;
    let window = ptr(env, store + 0x264).filter(|&p| word(env, p) == Some(0xa88468))?;
    let tabs = ptr(env, window + 0xa4).filter(|&p| word(env, p) == Some(0xa884a8))?;
    let widget = ptr(env, tabs + 0x68)?;
    let widget_class = ptr(env, widget)?;
    if word(env, widget_class + 0x2c) != Some(0x1d0b80) { return None; }
    if env.mem.get_bytes_fallible(ConstVoidPtr::from_bits(widget + 0x24), 1) == Some(&[1][..]) {
        let _: () = GuestFunction::from_addr_with_thumb_bit(ENABLE).call_from_host(env, (widget, false));
        echo!("[DSIosIap] disabled original network route");
    }
    let popup = store + 0x274;
    let confirmation = word(env, popup) == Some(0xa89128) && word(env, popup + 0x84).is_some_and(|mode| mode != 0);
    (word(env, store + 0x1d0) == Some(4) && !confirmation).then_some((store, player))
}

fn settings(env: &mut Environment, player: u32, requested: Option<u8>) -> Option<u8> {
    let settings: u32 = GuestFunction::from_addr_with_thumb_bit(SETTINGS).call_from_host(env, ());
    ptr(env, settings.checked_add(0x18)?)?;
    let read = GuestFunction::from_addr_with_thumb_bit(READ);
    let write = GuestFunction::from_addr_with_thumb_bit(WRITE);
    let (mut before, mut after) = (0, 0);
    for (i, (start, name)) in MODULES.into_iter().enumerate() {
        let end = start + name.len() as u32 * 4;
        let string = env.mem.alloc(20);
        for (j, word) in [start, end, end + 4, 0, 0].into_iter().enumerate() {
            env.mem.write(MutPtr::from_bits(string.to_bits() + j as u32 * 4), word);
        }
        let original: bool = read.call_from_host(env, (settings, string.to_bits()));
        before |= u8::from(original) << i;
        if let Some(value) = requested.map(|mask| mask & (1 << i) != 0).filter(|&value| value != original) {
            let _: () = write.call_from_host(env, (settings, string.to_bits(), value));
        }
        let actual: bool = read.call_from_host(env, (settings, string.to_bits()));
        after |= u8::from(actual) << i;
        env.mem.free(string);
    }
    if before != after {
        let _: () = GuestFunction::from_addr_with_thumb_bit(REFRESH).call_from_host(env, (player,));
        echo!("[DSIosIap] live modules {before:03b} -> {after:03b} player={player:#x}");
    }
    Some(after)
}

pub(crate) fn present(env: &mut Environment, frame: u64) {
    crate::ds_wardrobe::flush();
    if !*VERIFIED.get_or_init(|| verified(env)) { return; }
    if frame % 4 != 0 && !in_store() { return; }
    let Some((owner, player)) = active_station(env) else {
        STATE.lock().unwrap().observe(0);
        return;
    };
    crate::ds_wardrobe::ready(env, owner, player);
    let (token, request, mut view) = {
        let mut state = STATE.lock().unwrap();
        state.observe(owner);
        let Some(request) = state.queued.take() else { return; };
        let view = state.view;
        state.view.status = Status::Loading;
        (state.token, request, view)
    };
    // Settings and fitting can re-enter the host. Never hold the UI lock here.
    view.run(env, owner, player, request, |env, player, values| {
        settings(env, player, values.map(bits)).map(flags)
    });
    let mut state = STATE.lock().unwrap();
    if state.owner != owner || state.token != token { return; }
    if view.open {
        state.view = view;
    } else {
        state.observe(0);
    }
}

#[cfg(test)]
mod appearance_tests {
    use super::*;
    use crate::ds_extras::Page;
    use crate::ds_wardrobe::Choice;

    #[test]
    fn old_touches_cannot_cross_pages_or_queue_module_writes() {
        let mut station = Station { owner: 1, view: View::opening(), ..Station::default() };
        station.view.status = Status::Ready;
        station.view.rig = Some(Choice::example(3));
        station.action(0, 14);
        assert_eq!(station.view.page, Page::Wardrobe);
        assert_eq!(station.token, 1);
        station.action(0, 11);
        assert!(!station.view.rig.unwrap().changed());
        for tag in [11, 11, 15] { station.action(1, tag); }
        let packed = station.snapshot() as u32;
        assert_eq!((packed >> 5) & 7, 0);
        assert_eq!((packed >> 10) & 3, 2);
        assert_eq!((packed >> 13) & 3, 1);
        assert_eq!((packed >> 15) & 3, 3);
        assert_eq!((packed >> 17) & 3, 2);
        assert_eq!((packed >> 19) & 1, 0);
        station.action(1, 5);
        assert_eq!(station.queued, Some(Request::Wardrobe(station.view.rig.unwrap())));
        station.action(1, 1);
        assert_eq!(station.queued, None);
        assert_eq!(station.view.page, Page::Home);
        assert_eq!(station.view.rig, Some(Choice::example(3)));
        station.action(1, 1); // stale
        assert!(station.view.open);
        station.action(2, 1);
        assert!(!station.view.open);
    }
}
