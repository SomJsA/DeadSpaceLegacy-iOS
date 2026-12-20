/* This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. */
use crate::ds_mobile_nav::{Action, Navigation};
use crate::ds_mobile_pad::{Input, Weapons};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Button {
    A,
    B,
    X,
    Y,
    Melee,
    FireMode,
    Start,
    Back,
    Turn,
    Locator,
    Up,
    Right,
    Down,
    Left,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Route {
    Menu(Action),
    Pause,
    Weapon(usize),
    Combat(Button),
    Ignore,
}

fn route(button: Button, in_menu: bool, in_game: bool) -> Route {
    use Button::*;
    use Route::*;
    if button == Start {
        return Pause;
    }
    if in_menu {
        return match button {
            A => Menu(Action::Confirm),
            B | Back => Menu(Action::Back),
            Up => Menu(Action::Up),
            Right => Menu(Action::Right),
            Down => Menu(Action::Down),
            Left => Menu(Action::Left),
            _ => Ignore,
        };
    }
    if !in_game {
        return Ignore;
    }
    match button {
        Up => Weapon(0),
        Right => Weapon(1),
        Down => Weapon(2),
        Left => Weapon(3),
        A | B | X | Y | Melee | FireMode | Turn | Locator => Combat(button),
        _ => Ignore,
    }
}

#[derive(Default)]
pub struct Controller {
    pub menu: Navigation,
    pub input: Input,
    weapons: Weapons,
    pub gameplay: bool,
    pub pause: bool,
    pub request_loading_tap: bool,
    pub focus: Option<[f32; 4]>,
    pub look: Look,
    ready: bool,
    lt: bool,
    rt: bool,
}

impl Controller {
    pub fn reset(&mut self) {
        self.input = Input::default();
        self.weapons = Weapons::default();
        self.pause = false;
        self.ready = false;
        self.lt = false;
        self.rt = false;
        self.request_loading_tap = false;
        self.menu.hide();
        self.focus = None;
    }

    pub fn set_gameplay(&mut self, gameplay: bool) {
        if self.gameplay == gameplay {
            return;
        }
        self.gameplay = gameplay;
        self.input = Input::default();
        self.weapons = Weapons::default();
        self.lt = false;
        self.rt = false;
        self.ready = false;
    }

    pub fn button(&mut self, button: Button, down: bool, now: u64) {
        use Button::*;
        if !self.ready {
            return;
        }
        match route(button, self.menu.scene.is_some(), self.gameplay) {
            Route::Menu(action) if down => self.menu.push(action),
            Route::Pause if down => {
                if self.gameplay
                    || self
                        .menu
                        .scene
                        .is_some_and(|(_, page, _)| page == crate::ds_mobile_nav::HUD_PAUSE_PAGE)
                {
                    self.pause = true;
                }
            }
            Route::Weapon(slot) => self.weapons.update(slot, down, now),
            Route::Combat(FireMode) if down => self.input.fire_control(false, true, true),
            Route::Combat(button) if down => match button {
                A => self.input.interact = true,
                B => self.input.kinesis = true,
                X => self.input.reload = true,
                Y => self.input.stasis = true,
                Melee => self.input.melee = true,
                Turn => self.input.turn = true,
                Locator => self.input.locate = true,
                _ => {}
            },
            _ => {}
        }
    }

    pub fn axes(
        &mut self,
        left: (f32, f32),
        right: (f32, f32),
        lt: i16,
        rt: i16,
        buttons_down: bool,
        now: u64,
    ) -> bool {
        if !self.ready {
            self.ready = !buttons_down
                && lt < 6000
                && rt < 6000
                && [left.0, left.1, right.0, right.1]
                    .into_iter()
                    .all(|v| v.abs() < 0.18);
            return false;
        }
        self.menu.sample(left.0, left.1);
        if self.menu.scene.is_some() || !self.gameplay {
            return false;
        }
        // Consume LT before RT, even when both are reported in a single poll.
        let lt_pressed = trigger(self.lt, lt);
        let rt_pressed = trigger(self.rt, rt);
        if lt_pressed != self.lt {
            self.input.lt_edge(lt_pressed, false);
        }
        if rt_pressed != self.rt {
            self.input.fire_control(true, true, rt_pressed);
        }
        (self.lt, self.rt) = (lt_pressed, rt_pressed);
        if let Some(index) = self.weapons.poll(now) {
            self.input.weapon = Some(index);
        }
        self.input.direction(left);
        true
    }
}

fn trigger(held: bool, raw: i16) -> bool {
    if held {
        raw >= 6000
    } else {
        raw > 16000
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum LookEvent {
    Begin((f32, f32)),
    Move((f32, f32)),
    Cancel,
}

#[derive(Default)]
pub struct Look {
    point: Option<(f32, f32)>,
    rest: (f32, f32),
}

impl Look {
    pub fn cancel(&mut self) -> Option<LookEvent> {
        self.rest = (0.0, 0.0);
        self.point.take().map(|_| LookEvent::Cancel)
    }

    pub fn advance(&mut self, stick: (f32, f32), dt: f32) -> Vec<LookEvent> {
        const START: (f32, f32) = (0.72, 0.49);
        if stick == (0., 0.) {
            return self.cancel().into_iter().collect();
        }
        let beginning = self.point.is_none();
        let start = self.point.unwrap_or(START);
        let step = dt.clamp(0., 0.033);
        self.rest.0 += stick.0 * step * 0.56;
        self.rest.1 += stick.1 * step * 0.72;
        if self.rest.0.abs().max(self.rest.1.abs()) < 0.002 {
            return Vec::new();
        }
        let to = (start.0 + self.rest.0, start.1 + self.rest.1);
        if !(0.55..=0.90).contains(&to.0) || !(0.23..=0.75).contains(&to.1) {
            return self.cancel().into_iter().collect();
        }
        self.rest = (0., 0.);
        self.point = Some(to);
        if beginning {
            vec![LookEvent::Begin(START), LookEvent::Move(to)]
        } else {
            vec![LookEvent::Move(to)]
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ds_mobile_pad::Mode;

    fn ready() -> Controller {
        let mut pad = Controller::default();
        pad.set_gameplay(true);
        assert!(!pad.axes((0., 0.), (0., 0.), 0, 0, false, 0));
        pad
    }
    #[test]
    fn a_and_back_stay_with_the_current_scene() {
        assert_eq!(route(Button::A, true, true), Route::Menu(Action::Confirm));
        assert_eq!(route(Button::Back, true, false), Route::Menu(Action::Back));
        assert_eq!(route(Button::A, false, true), Route::Combat(Button::A));
        assert_eq!(route(Button::A, false, false), Route::Ignore);
        assert_eq!(route(Button::Right, false, true), Route::Weapon(1));
    }
    #[test]
    fn reconnect_or_background_cannot_inherit_held_trigger() {
        let mut pad = ready();
        assert!(pad.axes((0., 0.), (0., 0.), 27000, 32000, false, 9));
        assert_eq!(pad.input.fire, Some(Mode::Current));
        pad.reset();
        assert!(!pad.axes((0., 0.), (0., 0.), 26000, 32000, false, 10));
        assert!(!pad.axes((0., 0.), (0., 0.), 0, 0, false, 19));
        assert!(pad.axes((0., 0.), (0., 0.), 0, 0, false, 28));
        assert_eq!(pad.input.fire, None);
        assert!(!pad.input.aim);
    }
    #[test]
    fn triggers_are_independent_and_rb_does_not_shoot() {
        let mut pad = ready();
        pad.axes((0., 0.), (0., 0.), 32767, 0, false, 10);
        pad.button(Button::FireMode, true, 12);
        assert!(pad.input.toggle);
        assert_eq!(pad.input.fire, None);
        pad.axes((0., 0.), (0., 0.), 32767, 27000, false, 20);
        assert_eq!(pad.input.press, Some(Mode::Current));
        pad.input.take_frame();
        pad.axes((0., 0.), (0., 0.), 2000, 24000, false, 30);
        assert!(!pad.input.aim);
        assert_eq!(pad.input.fire, None);
    }
    #[test]
    fn entering_a_menu_drops_the_pending_shot_and_reroutes_a() {
        let mut pad = ready();
        pad.axes((0., 0.), (0., 0.), 32767, 32767, false, 10);
        assert_eq!(pad.input.press, Some(Mode::Current));
        pad.menu.observe(Some((0x3000, 12, false)));
        pad.set_gameplay(false);
        pad.button(Button::A, true, 14);
        assert!(pad.menu.commands.is_empty());
        assert!(pad.input.idle());
        pad.axes((0., 0.), (0., 0.), 0, 0, false, 17);
        pad.button(Button::A, true, 20);
        assert_eq!(pad.menu.commands.pop_front(), Some(Action::Confirm));
        assert!(!pad.input.interact && pad.input.press.is_none());
    }

    #[test]
    fn camera_accumulates_and_cancels_without_a_tap() {
        let mut look = Look::default();
        for _ in 0..3 {
            assert!(look.advance((0.1, 0.), 0.008).is_empty());
        }
        let mut step = Vec::new();
        for _ in 0..5 {
            step.extend(look.advance((0.1, 0.), 0.008));
        }
        assert_eq!(step.len(), 2);
        assert_eq!(step[0], LookEvent::Begin((0.72, 0.49)));
        assert!(matches!(step[1], LookEvent::Move(_)));
        assert_eq!(look.advance((0., 0.), 0.008), [LookEvent::Cancel]);
        assert!(look.advance((0., 0.), 0.008).is_empty());
    }
}
