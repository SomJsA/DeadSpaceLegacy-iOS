// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this file,
// You can obtain one at https://mozilla.org/MPL/2.0/.
//! Local module settings for the verified 1.3.34 station. UIKit queues input
//! on the main stack and original engine calls run on the guest at present.

use crate::abi::{CallFromHost, GuestFunction};
use crate::mem::{ConstVoidPtr, MutPtr};
use crate::Environment;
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
    open: bool,
    loading: bool,
    applied: bool,
    failed: bool,
    focus: u8,
    modules: u8,
    queued: Option<u8>,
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
        let flags = 1 | (u32::from(self.open) << 1) | (u32::from(self.loading) << 2)
            | (u32::from(self.applied) << 3) | (u32::from(self.failed) << 4)
            | (u32::from(self.modules) << 5) | (u32::from(self.focus) << 8)
            | (u32::from(self.tab_focused) << 10);
        ((u64::from(self.token) << 32) | u64::from(flags)) as i64
    }

    fn action(&mut self, token: u32, action: i32) {
        if self.owner == 0 || token != self.token { return; }
        if action == 0 && !self.open {
            self.open = true;
            self.loading = true;
            self.applied = false;
            self.failed = false;
            self.focus = 0;
            echo!("[DSIosIap] opened store={:#x}", self.owner);
        } else if action == 1 {
            self.open = false;
            self.queued = None;
            self.token = self.token.wrapping_add(1);
        } else if self.open && !self.loading && !self.failed && self.queued.is_none() {
            match action {
                2..=4 => { self.focus = (action - 2) as u8; self.activate(); }
                5 => { self.focus = 3; self.activate(); }
                6 => self.focus = self.focus.saturating_sub(1),
                7 => self.focus = (self.focus + 1).min(3),
                8 => self.activate(),
                9 | 10 if self.focus < 3 => {
                    self.modules &= !(1 << self.focus);
                    self.modules |= u8::from(action == 10) << self.focus;
                    self.applied = false;
                }
                _ => {}
            }
        }
    }

    fn activate(&mut self) {
        if self.focus == 3 { self.queued = Some(self.modules); }
        else { self.modules ^= 1 << self.focus; self.applied = false; }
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

pub(crate) fn draw(window: *mut sdl2_sys::SDL_Window, (x, y, w, h): (u32, u32, u32, u32), (sw, sh): (u32, u32)) {
    if w == 0 || h == 0 || sw == 0 || sh == 0 || x.saturating_add(w) > sw || y.saturating_add(h) > sh { return; }
    let state = STATE.lock().unwrap().snapshot() as u64;
    if state == 0 && !VERIFIED.get().copied().unwrap_or(false) { return; }
    static TEXT: OnceLock<CString> = OnceLock::new();
    let text = TEXT.get_or_init(|| {
        let key = match crate::ios_text::play_bank().unwrap_or("ENG_US") {
            "CHS_CN" => "zh", "FRE_FR" => "fr", "GER_DE" => "de",
            "ITA_IT" => "it", "KOR_KR" => "ko", "SPA_ES" => "es",
            _ => "en",
        };
        let bank: serde_json::Value = serde_json::from_str(include_str!("ds_offline_iap_text.json"))
            .expect("checked module text bank");
        CString::new(bank[key].to_string()).expect("JSON escapes null bytes")
    });
    unsafe {
        touchhle_ios_iap_view(window, state, text.as_ptr(), x as f32 / sw as f32,
            (sh - y - h) as f32 / sh as f32, w as f32 / sw as f32, h as f32 / sh as f32);
    }
}

pub(crate) fn in_store() -> bool { STATE.lock().unwrap().owner != 0 }

pub(crate) fn pad(button: Button, down: bool) -> bool {
    let mut state = STATE.lock().unwrap();
    if state.owner == 0 { return false; }
    let command = if state.open {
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
    if !state.open {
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
    if !*VERIFIED.get_or_init(|| verified(env)) { return; }
    if frame % 4 != 0 && !in_store() { return; }
    let Some((owner, player)) = active_station(env) else {
        STATE.lock().unwrap().observe(0);
        return;
    };
    let (token, command) = {
        let mut state = STATE.lock().unwrap();
        state.observe(owner);
        if !state.open || (!state.loading && state.queued.is_none()) { return; }
        let command = state.queued.take();
        state.loading = true;
        (state.token, command)
    };
    let actual = settings(env, player, command);
    let mut state = STATE.lock().unwrap();
    if state.owner != owner || state.token != token { return; }
    state.loading = false;
    if let Some(actual) = actual { state.modules = actual; }
    state.applied = command.is_some() && command == actual;
    state.failed = actual.is_none() || (command.is_some() && command != actual);
}
