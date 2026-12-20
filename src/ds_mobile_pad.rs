// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Android controller policy. Direction is a level, firing is an edge.
//! The window owns physical state. The game thread owns the selected weapon.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Primary,
    Secondary,
    Current,
}

#[derive(Default, Debug, Clone, Copy)]
pub struct Input {
    pub stick: (f32, f32),
    pub aim: bool,
    pub raise: bool,
    pub melee: bool,
    pub interact: bool,
    pub kinesis: bool,
    pub reload: bool,
    pub stasis: bool,
    pub toggle: bool,
    pub locate: bool,
    pub turn: bool,
    pub weapon: Option<usize>,
    pub fire: Option<Mode>,
    pub press: Option<Mode>,
    // A Bluetooth packet can report RT before LT. Retain the edge only
    // until this input sample; never turn a previously held trigger into fire.
    pub unarmed: Option<Mode>,
}

impl Input {
    pub fn idle(self) -> bool {
        self.stick == (0., 0.)
            && !self.aim
            && !self.melee
            && !self.interact
            && !self.kinesis
            && !self.reload
            && !self.stasis
            && !self.locate
            && !self.turn
            && self.weapon.is_none()
    }
    pub fn take_frame(&mut self) -> Self {
        let input = *self;
        self.raise = false;
        self.melee = false;
        self.interact = false;
        self.kinesis = false;
        self.reload = false;
        self.stasis = false;
        self.toggle = false;
        self.locate = false;
        self.turn = false;
        self.weapon = None;
        self.unarmed = None;
        self.press = None;
        input
    }
    pub fn set_aim(&mut self, down: bool) {
        self.raise |= down && !self.aim;
        self.aim = down;
        if let Some(mode) = self.unarmed.take().filter(|_| down) {
            self.button(mode, true)
        }
        if !down {
            self.raise = false;
            self.toggle = false;
            self.fire = None;
            self.press = None;
        }
    }
    pub fn button(&mut self, mode: Mode, down: bool) {
        if !self.aim {
            self.unarmed = down.then_some(mode);
            return;
        }
        if down && self.aim && self.fire != Some(mode) {
            self.fire = Some(mode);
            self.press = Some(mode);
        } else if !down && self.fire == Some(mode) {
            self.fire = None;
        }
    }
    pub fn direction(&mut self, stick: (f32, f32)) {
        self.stick = stick;
    }
    pub fn lt_edge(&mut self, down: bool, toggle_aim: bool) {
        if !toggle_aim {
            self.set_aim(down);
        } else if down {
            self.set_aim(!self.aim);
        }
    }
    pub fn fire_control(&mut self, trigger: bool, toggle_fire: bool, down: bool) {
        match (trigger, toggle_fire) {
            (false, true) => {
                if down && self.aim {
                    self.toggle = !self.toggle;
                }
            }
            (true, true) => self.button(Mode::Current, down),
            (false, false) => self.button(Mode::Primary, down),
            (true, false) => self.button(Mode::Secondary, down),
        }
    }
}

// Shared behaviour with desktop ds_pc_input. The Android port has one
// verified armv7 profile and intentionally keeps touch and look independent.
pub fn station_owns_input(state: u32) -> bool {
    (19..=24).contains(&state)
}
pub const DEFAULT_AIM_WALK_LIMIT: f32 = 1.0;
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Movement {
    pub x: f32,
    pub y: f32,
    pub sprint: bool,
    pub limited: bool,
}
pub fn movement(x: f32, y: f32, aiming: bool, limit: f32) -> Movement {
    if !x.is_finite() || !y.is_finite() {
        return Movement {
            x: 0.0,
            y: 0.0,
            sprint: false,
            limited: false,
        };
    }
    let length = x.hypot(y);
    let scale = 1.0 / length.max(1.0);
    let (mut x, mut y) = (x * scale, y * scale);
    let limited = aiming && y < 0.0;
    // Native TouchDPad normalizes a below-sprint drag to length 1 and sends
    // a separate sprint flag. Length 1 with sprint=false is maximum walking,
    // not sprinting. Retain small analogue input and allow a slower user cap.
    if limited {
        let cap = if limit.is_finite() {
            limit.clamp(0.05, 1.0)
        } else {
            DEFAULT_AIM_WALK_LIMIT
        };
        let norm = x.hypot(y);
        if norm > cap {
            x *= cap / norm;
            y *= cap / norm;
        }
    }
    Movement {
        x,
        y,
        sprint: !limited && y < -0.7,
        limited,
    }
}
pub fn vector_event(kind: u32, x: f32, y: f32, sprint: bool) -> [u32; 6] {
    [
        0x00a62e18,
        1006,
        kind,
        x.to_bits(),
        y.to_bits(),
        sprint as u32,
    ]
}

// The PC fire controller waits for the native OnTilt animation and keeps
// ownership of held fire tied to both player and weapon. Android uses its
// split primary/secondary bindings, with no desktop keyboard mode toggles.
#[derive(Clone, Copy, Debug)]
pub struct Weapon {
    pub id: u32,
    pub alt: bool,
    pub has_mode: bool,
    pub ready: bool,
    pub settled: bool,
}
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Effects {
    pub stop: bool,
    pub tilt: bool,
    pub fire: bool,
    pub tap: bool,
}

#[derive(Default)]
pub struct Firing {
    weapon: Option<u32>,
    held: Option<Mode>,
    pending: bool,
    tilted: bool,
    target: Option<bool>,
    fired: bool,
    // A single tap is allowed to survive only a short native raise/tilt.
    deadline: Option<std::time::Instant>,
    wait_raise: bool,
}
impl Firing {
    // Retry only a missed forwarder while the same physical control is held.
    pub fn missed(&mut self) {
        if self.held.is_some() {
            self.pending = true;
            self.fired = false;
            self.deadline = None;
        }
    }
    /// Only a dispatched, still-held shot can require a delayed abort.
    pub fn held_weapon(&self) -> Option<u32> {
        self.weapon.filter(|_| self.fired && self.held.is_some())
    }

    /// Consume the fire session exactly once, discarding any buffered shot.
    pub fn take_held_weapon(&mut self) -> Option<u32> {
        std::mem::take(self).held_weapon()
    }

    pub fn active(&self) -> bool {
        self.held.is_some() || self.target.is_some()
    }
    pub fn update(&mut self, w: Weapon, input: Input) -> Effects {
        if self.weapon != Some(w.id) {
            *self = Self {
                weapon: Some(w.id),
                ..Self::default()
            };
        }
        let mut effect = Effects::default();
        let now = std::time::Instant::now();
        if !input.aim {
            self.target = None;
            self.tilted = false;
        }
        if input.toggle && input.aim && w.has_mode {
            self.target = Some(!self.target.unwrap_or(w.alt));
            self.tilted = false;
            if self.fired && input.fire.is_some() {
                effect.stop = true;
                self.fired = false;
                self.pending = true;
            }
        }
        let buffered = self.pending
            && input.aim
            && (w.ready || self.wait_raise)
            && self.deadline.is_some_and(|until| now <= until);
        if self.held.is_some()
            && ((self.held != input.fire && !buffered) || input.press.is_some() || !input.aim)
        {
            effect.stop |= self.fired;
            self.held = None;
            self.pending = false;
            self.fired = false;
        }
        if let Some(mode) = input.press.filter(|_| input.aim) {
            self.deadline = Some(now + std::time::Duration::from_millis(250));
            self.wait_raise = input.raise && !w.ready;
            self.held = Some(mode);
            self.pending = true;
            if mode != Mode::Current && w.has_mode {
                self.target = Some(mode == Mode::Secondary);
                self.tilted = false;
            }
        }
        if w.has_mode && self.target.is_some_and(|alt| alt != w.alt) {
            if w.ready && !self.tilted {
                effect.tilt = true;
                self.tilted = true;
            }
            // In split mode a very short press can start a tilt, but the shot
            // must expire if the player stops aiming or the transition stalls.
            if self.held.is_some()
                && input.fire.is_none()
                && (!w.ready && !self.wait_raise || self.deadline.is_none_or(|d| now > d))
            {
                self.held = None;
                self.pending = false;
            }
            return effect;
        }
        if w.ready && w.settled {
            self.target = None;
            self.tilted = false;
        }
        let Some(mode) = self.held else { return effect };
        let tap = input.fire != Some(mode);
        if self.pending && w.ready && w.settled {
            effect.fire = true;
            effect.tap = tap;
            self.pending = false;
            self.fired = true;
        }
        if tap
            && (effect.fire
                || (!w.ready && !self.wait_raise)
                || self.deadline.is_none_or(|until| now > until))
        {
            *self = Self::default();
        }
        effect
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Mode::*;
    fn gun() -> Weapon {
        Weapon {
            id: 10,
            alt: false,
            has_mode: true,
            ready: true,
            settled: true,
        }
    }
    fn aimed() -> Input {
        let mut a = Input::default();
        a.set_aim(true);
        a
    }
    #[test]
    fn delayed_stop_only_owns_a_dispatched_held_shot() {
        let mut fire = Firing::default();
        let mut input = aimed();
        input.fire_control(true, true, true);
        let busy = Weapon {
            ready: false,
            ..gun()
        };
        assert!(!fire.update(busy, input.take_frame()).fire);
        assert_eq!(fire.held_weapon(), None);
        assert!(fire.update(gun(), input.take_frame()).fire);
        assert_eq!(fire.held_weapon(), Some(gun().id));
        fire.missed();
        assert_eq!(fire.held_weapon(), None);
        assert!(fire.update(gun(), input.take_frame()).fire);
        input.set_aim(false);
        assert!(fire.update(gun(), input.take_frame()).stop);
        assert_eq!(fire.held_weapon(), None);
    }

    #[test]
    fn leaving_weapon_mode_stops_owned_fire_once_and_discards_buffered_taps() {
        for ready in [true, false] {
            let mut fire = Firing::default();
            let mut input = aimed();
            input.fire_control(true, true, true);
            assert_eq!(
                fire.update(Weapon { ready, ..gun() }, input.take_frame())
                    .fire,
                ready
            );
            assert_eq!(fire.take_held_weapon(), ready.then_some(gun().id));
            assert_eq!(fire.take_held_weapon(), None);
            assert!(!fire.active());
            // RT is still physically down. Returning to weapon mode cannot fire it.
            assert_eq!(fire.update(gun(), input.take_frame()), Effects::default());
            input.fire_control(true, true, false);
            assert_eq!(fire.update(gun(), input.take_frame()), Effects::default());
            input.fire_control(true, true, true);
            assert!(fire.update(gun(), input.take_frame()).fire);
        }
    }

    #[test]
    fn full_stick_stays_active_without_events() {
        let mut i = Input::default();
        i.direction((0., -1.));
        for _ in 0..60 {
            assert_eq!(i.take_frame().stick, (0., -1.));
        }
        i.direction((0., 0.));
        assert!(i.idle());
    }
    #[test]
    fn rt_and_lt_same_batch_both_orders_and_no_old_presses() {
        let mut i = Input::default();
        i.fire_control(true, true, true);
        i.set_aim(true);
        assert_eq!(i.take_frame().press, Some(Current));
        i.set_aim(false);
        i.fire_control(true, true, true);
        i.take_frame();
        i.set_aim(true);
        assert!(i.take_frame().press.is_none());
        i.fire_control(false, true, true);
        let t = i.take_frame();
        assert!(t.toggle && t.press.is_none());
        i.fire_control(false, false, true);
        assert_eq!(i.take_frame().press, Some(Primary));
    }
    #[test]
    fn lt_toggle_and_hold() {
        let mut i = Input::default();
        i.lt_edge(true, true);
        i.lt_edge(false, true);
        assert!(i.aim);
        i.lt_edge(true, true);
        assert!(!i.aim);
        i.lt_edge(false, true);
        i.lt_edge(true, false);
        i.lt_edge(false, false);
        assert!(!i.aim);
    }
    #[test]
    fn windows_default_rb_selects_and_rt_never_forces_another_mode() {
        let mut i = aimed();
        let mut f = Firing::default();
        i.fire_control(false, true, true);
        let first = f.update(gun(), i.take_frame());
        assert!(first.tilt && !first.fire);
        i.fire_control(false, true, false);
        i.fire_control(true, true, true);
        assert_eq!(f.update(gun(), i.take_frame()), Effects::default());
        let mut w = Weapon {
            alt: true,
            settled: false,
            ..gun()
        };
        assert_eq!(f.update(w, i.take_frame()), Effects::default());
        w.settled = true;
        let e = f.update(w, i.take_frame());
        assert!(e.fire && !e.tilt);
        assert_eq!(f.update(w, i.take_frame()), Effects::default());
        i.fire_control(true, true, false);
        assert!(f.update(w, i.take_frame()).stop);
        i.fire_control(true, true, true);
        assert!(f.update(gun(), i.take_frame()).fire);
    }
    #[test]
    fn sprint_walk_diagonals_and_neutral() {
        let v = movement(1., -1., false, 1.);
        assert!(v.sprint && (v.x.hypot(v.y) - 1.).abs() < 0.001);
        let v = movement(0., -1., true, 1.);
        assert!(v.limited && !v.sprint);
        assert_eq!(
            vector_event(1, v.x, v.y, v.sprint),
            [0xa62e18, 1006, 1, 0, (-1f32).to_bits(), 0]
        );
        assert_eq!(movement(0.2, -0.4, false, 1.).x, 0.2);
        assert_eq!(movement(f32::NAN, 0., false, 1.).x, 0.);
        assert!((19..=24).all(station_owns_input));
        assert!(!station_owns_input(3));
    }
    #[test]
    fn aim_then_one_shot_and_release() {
        let mut i = Input::default();
        let mut f = Firing::default();
        i.button(Primary, true);
        assert!(!f.update(gun(), i.take_frame()).fire);
        i.set_aim(true);
        assert!(i.take_frame().raise);
        assert!(!i.raise);
        i.button(Primary, true);
        assert!(f.update(gun(), i.take_frame()).fire);
        for _ in 0..60 {
            assert_eq!(f.update(gun(), i.take_frame()), Effects::default());
        }
        i.button(Secondary, false);
        assert!(!f.update(gun(), i.take_frame()).stop);
        i.button(Primary, false);
        assert!(f.update(gun(), i.take_frame()).stop);
        assert!(!f.active());
    }
    #[test]
    fn secondary_waits_for_native_tilt_and_settle() {
        let mut i = aimed();
        let mut f = Firing::default();
        let mut w = gun();
        i.button(Secondary, true);
        assert!(f.update(w, i.take_frame()).tilt);
        assert_eq!(f.update(w, i.take_frame()), Effects::default());
        w.alt = true;
        w.settled = false;
        assert!(!f.update(w, i.take_frame()).fire);
        w.settled = true;
        assert!(f.update(w, i.take_frame()).fire);
        i.set_aim(false);
        assert!(f.update(w, i.take_frame()).stop);
    }
    #[test]
    fn short_tap_during_rotation_fires_once_or_expires() {
        for expired in [false, true] {
            let mut i = aimed();
            let mut f = Firing::default();
            i.button(Secondary, true);
            assert!(f.update(gun(), i.take_frame()).tilt);
            i.button(Secondary, false);
            if expired {
                f.deadline = Some(std::time::Instant::now() - std::time::Duration::from_secs(1));
            }
            let w = Weapon { alt: true, ..gun() };
            let e = f.update(w, i.take_frame());
            assert_eq!((e.fire, e.tap), (!expired, !expired));
            assert_eq!(f.update(w, i.take_frame()), Effects::default());
        }
    }
    #[test]
    fn release_aim_cancels_buffer_and_missed_dispatch_retries_only_held() {
        let mut i = aimed();
        let mut f = Firing::default();
        i.button(Secondary, true);
        i.button(Secondary, false);
        assert!(f.update(gun(), i.take_frame()).tilt);
        i.set_aim(false);
        assert!(!f.update(gun(), i.take_frame()).fire);
        i.set_aim(true);
        i.button(Primary, true);
        assert!(f.update(gun(), i.take_frame()).fire);
        f.missed();
        assert!(f.update(gun(), i.take_frame()).fire);
        f.missed();
        i.button(Primary, false);
        assert!(!f.update(gun(), i.take_frame()).fire);
    }
    #[test]
    fn held_fire_does_not_transfer_to_a_new_weapon() {
        let mut i = aimed();
        let mut f = Firing::default();
        i.button(Primary, true);
        assert!(f.update(gun(), i.take_frame()).fire);
        assert_eq!(
            f.update(Weapon { id: 20, ..gun() }, i.take_frame()),
            Effects::default()
        );
        assert!(!f.active());
    }
    #[test]
    fn short_tap_when_ready_and_never_when_busy() {
        let mut i = aimed();
        let mut f = Firing::default();
        for ready in [true, false] {
            i.button(Primary, true);
            i.button(Primary, false);
            let e = f.update(Weapon { ready, ..gun() }, i.take_frame());
            assert_eq!((e.fire, e.tap), (ready, ready));
            assert!(!f.active());
        }
    }
    #[test]
    fn aim_and_fire_same_frame_waits_for_ready() {
        let mut i = aimed();
        let mut f = Firing::default();
        i.button(Primary, true);
        assert!(
            !f.update(
                Weapon {
                    ready: false,
                    ..gun()
                },
                i.take_frame()
            )
            .fire
        );
        assert!(f.update(gun(), i.take_frame()).fire);
        let e = f.update(gun(), Input::default());
        assert!(e.stop && !e.fire);
    }
    #[test]
    fn mode_less_weapon_and_release_while_switching() {
        let mut i = aimed();
        let mut f = Firing::default();
        i.button(Secondary, true);
        assert!(
            f.update(
                Weapon {
                    has_mode: false,
                    ..gun()
                },
                i.take_frame()
            )
            .fire
        );
        i.set_aim(false);
        assert!(f.update(gun(), i.take_frame()).stop);
        i.set_aim(true);
        assert!(!f.update(gun(), i.take_frame()).fire);
    }
}

// Same direction order, 450 ms hold and 120 ms weapon cooldown as PC.
#[derive(Default)]
pub struct Weapons {
    held: [bool; 4],
    last: Option<(usize, u64)>,
    pending: Option<usize>,
    sent: Option<u64>,
}
impl Weapons {
    pub fn update(&mut self, d: usize, down: bool, now: u64) {
        if self.held[d] == down {
            return;
        }
        self.held[d] = down;
        if down {
            self.last = Some((d, now));
            self.pending = Some(d);
        } else if self.last.is_some_and(|(k, _)| k == d) {
            self.last = None;
        }
    }
    pub fn poll(&mut self, now: u64) -> Option<usize> {
        if self
            .last
            .is_some_and(|(_, start)| now.saturating_sub(start) >= 450)
        {
            self.last = None;
            self.pending = Some(4);
        }
        if self.pending.is_some() && self.sent.is_none_or(|t| now.saturating_sub(t) >= 120) {
            self.sent = Some(now);
            self.pending.take()
        } else {
            None
        }
    }
}
pub fn ms() -> u64 {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    START
        .get_or_init(std::time::Instant::now)
        .elapsed()
        .as_millis() as u64
}
#[cfg(test)]
#[test]
fn dpad_debounced_and_long_hold_once() {
    let mut w = Weapons::default();
    w.update(0, true, 0);
    assert_eq!(w.poll(0), Some(0));
    w.update(1, true, 12);
    assert_eq!(w.poll(13), None);
    w.update(1, true, 45);
    assert_eq!(w.poll(120), Some(1));
    assert_eq!(w.poll(461), None);
    assert_eq!(w.poll(462), Some(4));
    assert_eq!(w.poll(990), None);
    w.update(1, false, 995);
    assert_eq!(w.poll(1300), None);
}
