// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! iOS 1.3.34 only. Run on the guest thread at present, including
//! frames without a colour clear. Leave the touch and camera paths alone.
use super::gles_guest::{
    ds_press_kinesis_action, ds_press_scene_action_any, ds_refresh_action_forwarders,
    ds_send_action, ds_try_current_prompt_gesture, ekey_codes, ekey_fwds,
};
use crate::abi::{CallFromHost, GuestFunction};
use crate::ds_chapter_overlay::word;
use crate::ds_mobile_pad::{self as pad, Firing, Input, Weapon};
use crate::mem::{ConstVoidPtr, MutPtr};
use crate::Environment;

struct PendingRelease {
    player: u32,
    weapon: Option<u32>,
    lower: bool,
    since: std::time::Instant,
}

#[derive(Default)]
pub(super) struct State {
    supported: Option<bool>,
    owner: Option<u32>,
    moving: bool,
    aim_owned: bool,
    // Compare only with a freshly resolved player. Never dereference a cached owner.
    pending_release: Option<PendingRelease>,
    raise_wait: u8,
    lease: Option<(u32, u32)>,
    firing: Firing,
    forwarder: Option<u32>,
}

fn supported(env: &Environment) -> bool {
    if env.bundle.bundle_identifier() != "com.ea.deadspace.bv"
        || env.bundle.bundle_version() != "1.3.34"
    {
        return false;
    }
    let Some(bin) = env.bins.first() else {
        return false;
    };
    [
        ("__ZN10GameObject6GetHudEv", 0x30474, 0xe92d4080),
        (
            "__ZN18GameObjectPlayable7OnEventERKN2im5EventE",
            0x53dc8,
            0xe92d40f0,
        ),
        ("__ZN18GameObjectPlayable9SetAimingEb", 0x3f884, 0xe92d40f0),
        (
            "__ZN25InputForwarderTapToAction10SendActionEv",
            0xe55cc,
            0xe92d4080,
        ),
        (
            "__ZN18GameObjectPlayable10StartSlashEv",
            0x4fa4c,
            0xe92d40f0,
        ),
        (
            "__ZN18GameObjectPlayable10StartStompEv",
            0x4fc64,
            0xe92d40f0,
        ),
    ]
    .iter()
    .all(|&(sym, addr, op)| {
        bin.exported_symbols.get(sym) == Some(&addr) && word(env, addr) == Some(op)
    }) && word(env, 0xa62e14) == Some(0xa61e98)
        && word(env, 0xa7a500) == Some(0x53dc8)
        && word(env, 0x5d520) == Some(0xe5900030)
        && word(env, 0x5d660) == Some(0xed902a0b)
}

fn byte(env: &Environment, base: u32, at: u32) -> Option<u8> {
    env.mem
        .get_bytes_fallible(ConstVoidPtr::from_bits(base.checked_add(at)?), 1)?
        .first()
        .copied()
}
fn field(env: &Environment, base: u32, at: u32) -> Option<u32> {
    word(env, base.checked_add(at)?)
}
fn ptr(env: &Environment, base: u32, at: u32) -> Option<u32> {
    field(env, base, at).filter(|p| (0x1000..=0xffff_e000).contains(p) && p & 3 == 0)
}
fn hud_player(env: &mut Environment) -> Option<(u32, u32)> {
    let hud: u32 = GuestFunction::from_addr_and_thumb_flag(0x30474, false).call_from_host(env, ());
    if hud < 0x1000 {
        return None;
    }
    let world = ptr(env, hud, 4)?;
    let p = ptr(env, world, 0xe0)?;
    (word(env, p) == Some(0xa7a4f8)).then_some((hud, p))
}

// Original SendDPadEvent layout, identical to the PC 1.3.34 profile.
fn direction(env: &mut Environment, p: u32, (x, y): (f32, f32), aim: bool) {
    let v = pad::movement(x, y, aim, pad::DEFAULT_AIM_WALK_LIMIT);
    let buf = env.mem.alloc(24);
    for (i, bits) in pad::vector_event(1, v.x, v.y, v.sprint)
        .into_iter()
        .enumerate()
    {
        env.mem
            .write(MutPtr::<u32>::from_bits(buf.to_bits() + 4 * i as u32), bits);
    }
    let _: u32 = GuestFunction::from_addr_and_thumb_flag(0x53dc8, false)
        .call_from_host(env, (p, buf.to_bits()));
    env.mem.free(buf);
}

fn forwarder(env: &Environment, f: u32, p: u32) -> bool {
    word(env, f) == Some(0xa7d1e8) && field(env, f, 8) == Some(p) && field(env, f, 0x1c) == Some(6)
}
fn action(env: &mut Environment, s: &mut State, p: u32) -> bool {
    // Match the currently owned player, never another action-6 target. Do
    // not hold a lock over guest execution or re-scan the heap on each shot.
    fn find(env: &Environment, p: u32) -> Option<u32> {
        ekey_fwds()
            .lock()
            .ok()?
            .iter()
            .copied()
            .find(|&f| forwarder(env, f, p) && byte(env, f, 4).is_some_and(|v| v != 0))
    }
    let mut f = s
        .forwarder
        .filter(|&f| forwarder(env, f, p) && byte(env, f, 4).is_some_and(|v| v != 0))
        .or_else(|| find(env, p));
    if f.is_none() && ds_refresh_action_forwarders(env, 30) {
        f = find(env, p);
    }
    s.forwarder = f;
    let Some(f) = f else {
        return false;
    };
    let _: () = GuestFunction::from_addr_and_thumb_flag(0xe55cc, false).call_from_host(env, (f,));
    true
}

// PC persistent aim temporarily changes only the original idle timeout.
// Restore it when the input or owner ends, including pause and disconnect.
const HELD: u32 = 0x7fff_ffff;
fn hold(env: &mut Environment, s: &mut State, yes: bool) {
    if !yes {
        if let Some((addr, old)) = s.lease.take() {
            if word(env, addr) == Some(HELD) {
                env.mem.write(MutPtr::<u32>::from_bits(addr), old);
            }
        }
    } else if s.lease.is_none()
        && word(env, 0x55514) == Some(0xeb00a3cb)
        && word(env, 0x55518) == Some(0xe59001bc)
        && word(env, 0x7e448) == Some(0xe92d40f0)
    {
        let tweaks: u32 =
            GuestFunction::from_addr_and_thumb_flag(0x7e448, false).call_from_host(env, ());
        let Some(addr) = tweaks.checked_add(0x1bc).filter(|_| tweaks >= 0x1000) else {
            return;
        };
        if let Some(old) = word(env, addr).filter(|v| (1..=600000).contains(v)) {
            env.mem.write(MutPtr::<u32>::from_bits(addr), HELD);
            s.lease = Some((addr, old));
        }
    }
}

// PC STANDARD_WEAPON_ABI, with the four slots checked against the bundled
// game's actual vtables. They are OnTilt, OnAbort, IsHolding and IsAlt.
fn weapon(env: &Environment, p: u32) -> Option<(u32, u32, [u32; 4])> {
    let index = field(env, p, 0x2ec).filter(|&v| v <= 5)?;
    let w = ptr(env, p, 0x2d4 + 4 * index)?;
    let vt = word(env, w)?;
    let calls = match vt {
        0xa7ace8 => [0x739f4, 0x72904, 0x72238, 0x72940],
        0xa7b9f8 => [0xba034, 0xb9da0, 0xb78b0, 0xbb230],
        0xa7c1c8 => [0xd06a0, 0xd0654, 0xcece4, 0xcef2c],
        0xa7dea8 => [0x124c5c, 0x1241a4, 0x72238, 0x1243c0],
        0xa8a498 => [0x307788, 0x3096d8, 0x30778c, 0x3079d0],
        _ => return None,
    };
    [0x180, 0x188, 0x190, 0x19c]
        .into_iter()
        .zip(calls)
        .all(|(offset, entry)| field(env, vt, offset) == Some(entry))
        .then_some((w, vt, calls))
}

fn abort(env: &mut Environment, w: u32, calls: [u32; 4]) {
    let held: u32 = GuestFunction::from_addr_with_thumb_bit(calls[2]).call_from_host(env, (w,));
    if held != 0 {
        let _: () = GuestFunction::from_addr_with_thumb_bit(calls[1]).call_from_host(env, (w,));
    }
}

// Only a button-down we actually dispatched owns a stop. Check the live
// player weapon and its native hold state before touching that weapon.
fn stop_owned_fire(env: &mut Environment, p: u32, owned: Option<u32>) {
    if let Some(id) = owned {
        if let Some((w, _, calls)) = weapon(env, p).filter(|item| item.0 == id) {
            abort(env, w, calls);
        }
    }
}

fn shoot(env: &mut Environment, s: &mut State, p: u32, input: Input, aiming: bool) {
    if !input.toggle && input.press.is_none() && !s.firing.active() {
        return;
    }
    let Some((w, vt, calls)) = weapon(env, p) else {
        s.firing = Firing::default();
        return;
    };
    let alt: u32 = GuestFunction::from_addr_with_thumb_bit(calls[3]).call_from_host(env, (w,));
    let ready = aiming
        && (!matches!(vt, 0xa7b9f8 | 0xa7c1c8 | 0xa7dea8) || field(env, w, 0x23c) == Some(0));
    let settled = if vt == 0xa7ace8 && ready {
        let target: u32 = GuestFunction::from_addr_and_thumb_flag(0x5d520, false)
            .call_from_host(env, (w + 0x244,));
        let actual: u32 = GuestFunction::from_addr_and_thumb_flag(0x5d660, false)
            .call_from_host(env, (w + 0x244,));
        (f32::from_bits(target) - f32::from_bits(actual)).abs() <= 0.5
    } else {
        true
    };
    let effects = s.firing.update(
        Weapon {
            id: w,
            alt: alt != 0,
            has_mode: vt != 0xa8a498,
            ready,
            settled,
        },
        input,
    );
    if effects.stop {
        abort(env, w, calls);
    }
    if effects.tilt {
        let _: () = GuestFunction::from_addr_with_thumb_bit(calls[0]).call_from_host(env, (w,));
    }
    if effects.fire {
        if !weapon(env, p).is_some_and(|v| v.0 == w) || byte(env, p, 0x1e1) != Some(1) {
            s.firing = Firing::default();
            return;
        }
        let before = field(env, w, 0x168);
        let sent = action(env, s, p);
        if !sent && !effects.tap {
            s.firing.missed();
        }
        log!(
            "[DSiosPad] shot dispatched={} alt={} ammo={:?}->{:?}",
            sent,
            alt,
            before,
            field(env, w, 0x168)
        );
        if effects.tap && sent {
            abort(env, w, calls);
        }
    }
}

// The PC 1.3.34 HUD reads a synchronous borrowed wchar32 view, never a
// host-owned string. Only close the RIG opened for this request.
fn select_weapon(env: &mut Environment, hud: u32, index: usize) {
    const BUTTONS: [(&str, u32); 5] = [
        ("BTN_PLASMA", 0x8ee68c),
        ("BTN_RIPPER", 0x8ee6b8),
        ("BTN_LINEGUN", 0x8ee6e4),
        ("BTN_CORER", 0x8ee714),
        ("BTN_BURST", 0x8ee73c),
    ];
    const RIG: (&str, u32) = ("BTN_RIG", 0x8ee380);
    let Some(&button) = BUTTONS.get(index) else {
        return;
    };
    let matches = |(name, addr): (&str, u32)| {
        name.bytes()
            .enumerate()
            .all(|(i, b)| word(env, addr + 4 * i as u32) == Some(b as u32))
    };
    if !matches(RIG)
        || !matches(button)
        || ![0xe92d40f0, 0xe28d700c, 0xe92d0d00, 0xe24ddf42]
            .into_iter()
            .enumerate()
            .all(|(i, v)| word(env, 0x194158 + 4 * i as u32) == Some(v))
        || word(env, 0x18b9ec) != Some(0xe92d4090)
    {
        return;
    }
    let allowed: u32 =
        GuestFunction::from_addr_and_thumb_flag(0x18b9ec, false).call_from_host(env, (hud,));
    if allowed == 0 || field(env, hud, 0x234) != Some(0) {
        return;
    }
    let send = |env: &mut Environment, (name, start): (&str, u32)| {
        let end = start + name.len() as u32 * 4;
        let buf = env.mem.alloc(24);
        for (i, v) in [0, 0, start, end, end, 0].into_iter().enumerate() {
            env.mem
                .write(MutPtr::<u32>::from_bits(buf.to_bits() + 4 * i as u32), v);
        }
        let result: u32 = GuestFunction::from_addr_and_thumb_flag(0x194158, false)
            .call_from_host(env, (hud, buf.to_bits()));
        env.mem.free(buf);
        result
    };
    send(env, RIG);
    if field(env, hud, 0x234) == Some(1) {
        let result = send(env, button);
        if field(env, hud, 0x234) == Some(1) {
            send(env, RIG);
        }
        log!("[DSiosPad] weapon={} native={}", button.0, result);
    }
}
fn shortcut(env: &mut Environment, hud: u32, p: u32, state: u32, turn: bool) {
    if ![
        (0x3ae60, 0xe59001a4),
        (0x3aee8, 0xe5d011a4),
        (0x4af1c, 0xe92d40f0),
        (0x2f7e64, 0xe92d4080),
    ]
    .into_iter()
    .all(|(a, v)| word(env, a) == Some(v))
    {
        return;
    }
    if turn && state == 0 {
        let allowed: u32 =
            GuestFunction::from_addr_and_thumb_flag(0x3aee8, false).call_from_host(env, (p,));
        if allowed == 0 {
            return;
        }
        for refresh in [false, true] {
            if refresh {
                ds_refresh_action_forwarders(env, 0);
            }
            let found = ekey_fwds().lock().ok().and_then(|items| {
                items.iter().copied().find(|&f| {
                    word(env, f) == Some(0xa7d1e8)
                        && field(env, f, 8) == Some(p)
                        && field(env, f, 0x1c) == Some(8)
                        && byte(env, f, 4).is_some_and(|v| v != 0)
                })
            });
            if let Some(f) = found {
                let _: () = GuestFunction::from_addr_and_thumb_flag(0xe55cc, false)
                    .call_from_host(env, (f,));
                log!("[DSiosPad] quick turn requested");
                break;
            }
        }
    } else if !turn && matches!(state, 0 | 18) {
        let allowed: u32 =
            GuestFunction::from_addr_and_thumb_flag(0x3ae60, false).call_from_host(env, (p,));
        let accepted: u32 = if allowed == 0 {
            0
        } else {
            GuestFunction::from_addr_and_thumb_flag(0x4af1c, false).call_from_host(env, (p, 0u32))
        };
        if (allowed == 0 || accepted != 0) && field(env, hud, 0xf08).is_some() {
            let _: () = GuestFunction::from_addr_and_thumb_flag(0x2f7e64, false)
                .call_from_host(env, (hud + 0xf08,));
        }
        log!("[DSiosPad] locator allowed={} result={}", allowed, accepted);
    }
}

impl State {
    fn request_release(&mut self) {
        let weapon = self.firing.take_held_weapon();
        if self.aim_owned || weapon.is_some() {
            log!(
                "[DSiosPad] t_ms={} release=request lower={} stop={}",
                pad::ms(),
                self.aim_owned,
                weapon.is_some()
            );
            self.pending_release = self.owner.map(|player| PendingRelease {
                player,
                weapon,
                lower: self.aim_owned,
                since: std::time::Instant::now(),
            });
        }
        self.aim_owned = false;
    }

    fn release_if_live(&mut self, env: &mut Environment, live: Option<u32>, raising: bool) {
        let Some(mut pending) = self.pending_release.take() else {
            return;
        };
        // HUD transitions can hide the player at LT-up. Revalidate identity
        // before every call and bound retries across loading screens.
        if pending.since.elapsed() >= std::time::Duration::from_secs(3) {
            log!("[DSiosPad] t_ms={} release=timeout", pad::ms());
            return;
        }
        let Some(p) = live else {
            self.pending_release = Some(pending);
            return;
        };
        if pending.player != p {
            log!("[DSiosPad] t_ms={} release=owner_changed", pad::ms());
            return;
        }
        stop_owned_fire(env, p, pending.weapon.take());
        if !pending.lower || raising {
            log!(
                "[DSiosPad] t_ms={} release=no_lower raising={}",
                pad::ms(),
                raising
            );
            return;
        }
        let mut aim = byte(env, p, 0x1e1);
        if aim == Some(1) {
            let _: () = GuestFunction::from_addr_and_thumb_flag(0x3f884, false)
                .call_from_host(env, (p, 0u32));
            aim = byte(env, p, 0x1e1);
            if aim == Some(1) {
                self.pending_release = Some(pending);
                return;
            }
        }
        log!(
            "[DSiosPad] t_ms={} release=complete native_aim={:?}",
            pad::ms(),
            aim
        );
    }

    fn end(&mut self, env: &mut Environment, live: Option<u32>) {
        hold(env, self, false);
        self.request_release();
        self.release_if_live(env, live, false);
        *self = Self {
            supported: self.supported,
            pending_release: self.pending_release.take(),
            ..Self::default()
        };
    }
    fn apply(&mut self, env: &mut Environment, mut input: Input) {
        if !*self.supported.get_or_insert_with(|| supported(env)) {
            return;
        }
        let Some((hud, p)) = hud_player(env) else {
            self.end(env, None);
            return;
        };
        let state = field(env, p, 0x208).unwrap_or(u32::MAX);
        let hud_state = field(env, hud, 0x234);
        if hud_state != Some(0)
            || pad::station_owns_input(state)
            || matches!(state, 9 | 10 | 29 | u32::MAX)
        {
            self.end(env, Some(p));
            if input.interact && hud_state == Some(0) && matches!(state, 9 | 10) {
                if let Some(result) = ds_try_current_prompt_gesture(env) {
                    echo!("{result}");
                }
            }
            return;
        }
        if self.owner != Some(p) {
            self.end(env, None);
            self.owner = Some(p);
        }
        // A fresh LT supersedes an earlier release. Release also takes
        // precedence over a shortcut that would otherwise return early.
        if !input.aim && (self.aim_owned || self.firing.active()) {
            hold(env, self, false);
            self.request_release();
        }
        self.release_if_live(env, Some(p), input.raise);
        // RT-up can arrive on the same frame as a grab or weapon switch.
        // End the old shot before the shortcut can consume that frame.
        if state == 0x12 || input.kinesis || input.weapon.is_some() {
            stop_owned_fire(env, p, self.firing.take_held_weapon());
        }
        if input.interact {
            ds_refresh_action_forwarders(env, 30);
            let (accepted, _) = ds_press_scene_action_any(env, &ekey_codes());
            echo!("[DSiosPad] interact dispatched={}", accepted.is_some());
            if accepted.is_some() {
                // Native interactions can replace this player or its HUD.
                return;
            }
        }
        if let Some(index) = input.weapon {
            select_weapon(env, hud, index);
            return;
        }
        if input.turn || input.locate {
            shortcut(env, hud, p, state, input.turn);
            return;
        }
        if input.reload {
            ds_send_action(env, 0x0a);
            return;
        }
        if input.stasis {
            ds_send_action(env, 0x0b);
            return;
        }
        if input.kinesis
            && state != 0x12
            && word(env, 0x0003_b058) == Some(0xe590_1208)
            && word(env, 0x0003_b05c) == Some(0xe351_0000)
        {
            let allowed: u32 = GuestFunction::from_addr_and_thumb_flag(0x0003_b058, false)
                .call_from_host(env, (p,));
            if allowed != 0 {
                let dispatched = ds_press_kinesis_action(env).is_some();
                echo!("[DSiosPad] kinesis grab dispatched={dispatched}");
            }
            // The press belongs to the grab, even if the call just changed
            // the player into the state where the same input throws.
            return;
        }
        let moving = input.stick != (0., 0.);
        let mut aiming = byte(env, p, 0x1e1) == Some(1);
        if moving || self.moving {
            direction(env, p, input.stick, aiming || input.aim);
            if self.moving != moving {
                log!("[DSiosPad] movement={:?}", input.stick);
            }
            self.moving = moving;
        }
        if input.melee {
            if let Some(selected) = byte(env, hud, 0x1cc) {
                let _: () = GuestFunction::from_addr_and_thumb_flag(
                    if selected != 0 { 0x4fc64 } else { 0x4fa4c },
                    false,
                )
                .call_from_host(env, (p,));
            }
        }
        if input.raise {
            // A deliberate LT press takes ownership of an already raised gun.
            // Sending another action 6 while raised would fire it instead.
            self.aim_owned = aiming;
            self.raise_wait = if aiming { 0 } else { 12 };
        }
        if !input.aim {
            self.raise_wait = 0;
        }
        if self.raise_wait != 0 {
            if aiming {
                self.aim_owned = true;
                self.raise_wait = 0;
            } else if matches!(state, 0 | 3) && action(env, self, p) {
                self.aim_owned = true;
                self.raise_wait = 0;
                aiming = byte(env, p, 0x1e1) == Some(1);
            } else {
                self.raise_wait -= 1;
            }
        }
        if input.raise || input.press.is_some() {
            log!(
                "[DSiosPad] t_ms={} raise={} press={:?} native_aim={} owned={} state={}",
                pad::ms(),
                input.raise,
                input.press,
                aiming,
                self.aim_owned,
                state
            );
        }
        hold(env, self, input.aim && self.aim_owned && aiming);
        // Match the B/F held-object action in gles_guest. A player can
        // already hold an object when LT is pressed, with no weapon aim.
        // Consume only a fresh RT edge, before filtering weapon presses.
        if state == 0x12 {
            self.raise_wait = 0;
            if input.kinesis || (input.aim && input.press == Some(pad::Mode::Current)) {
                // A guest call above may have already ended kinesis. Do not
                // reinterpret this edge as a weapon shot in the new state.
                let sent = field(env, p, 0x208) == Some(0x12) && action(env, self, p);
                log!(
                    "[DSiosPad] kinesis dispatched={} state={:#x} next_state={:?} t_ms={}",
                    sent,
                    state,
                    field(env, p, 0x208),
                    pad::ms()
                );
            }
            if input.idle() {
                self.owner = None;
                self.forwarder = None;
            }
            return;
        }
        if !aiming && self.raise_wait == 0 && !self.aim_owned {
            input.press = None;
        }
        shoot(env, self, p, input, aiming);
        if input.idle() {
            self.owner = None;
            self.forwarder = None;
        }
    }
}

pub(super) fn present(env: &mut Environment) {
    let input = env.window_mut().ios_controller.input.take_frame();
    let pad = &env.framework_state.opengles.ios_gamepad;
    if input.idle() && pad.owner.is_none() && pad.pending_release.is_none() {
        return;
    }
    let mut state = std::mem::take(&mut env.framework_state.opengles.ios_gamepad);
    state.apply(env, input);
    env.framework_state.opengles.ios_gamepad = state;
}
