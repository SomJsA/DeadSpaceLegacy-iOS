/* This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. */
use super::{Coords, Event, FingerId, Window};
use crate::ds_ios_controller::{Button, LookEvent};
use sdl2::{
    controller::{Axis, Button as SdlButton},
    event::Event as SdlEvent,
};
use std::collections::HashMap;

const BUTTONS: [(SdlButton, Button); 14] = [
    (SdlButton::A, Button::A),
    (SdlButton::B, Button::B),
    (SdlButton::X, Button::X),
    (SdlButton::Y, Button::Y),
    (SdlButton::LeftShoulder, Button::Melee),
    (SdlButton::RightShoulder, Button::FireMode),
    (SdlButton::Start, Button::Start),
    (SdlButton::Back, Button::Back),
    (SdlButton::LeftStick, Button::Turn),
    (SdlButton::RightStick, Button::Locator),
    (SdlButton::DPadUp, Button::Up),
    (SdlButton::DPadRight, Button::Right),
    (SdlButton::DPadDown, Button::Down),
    (SdlButton::DPadLeft, Button::Left),
];

type Viewport = (u32, u32, u32, u32);
type TouchTransform = fn(&Window, Coords, Viewport) -> Coords;

extern "C" {
    fn touchhle_ios_gamepad_focus(
        window: *mut sdl2_sys::SDL_Window,
        x: f32,
        y: f32,
        width: f32,
        height: f32,
    );
}

impl Window {
    pub(super) fn refresh_ios_controllers(&mut self) {
        self.controllers.retain(|p| p.attached());
        if let Ok(count) = self.controller_ctx.num_joysticks() {
            for index in 0..count {
                self.controller_added(index);
            }
        }
    }

    pub(crate) fn ios_pad_connected(&self) -> bool {
        self.controllers
            .first()
            .is_some_and(|controller| controller.attached())
    }

    pub(crate) fn ios_menu_allowed(&self) -> bool {
        self.ios_pad_connected() && !self.ds_capture_suspended && !self.backgrounded
    }

    pub(super) fn ios_pad_event(&mut self, event: &SdlEvent) -> bool {
        match *event {
            SdlEvent::ControllerDeviceAdded { which, .. } => {
                self.controller_added(which);
                true
            }
            SdlEvent::ControllerDeviceRemoved { which, .. } => {
                let active = self
                    .controllers
                    .first()
                    .is_some_and(|p| p.instance_id() == which);
                self.controller_removed(which);
                if active {
                    self.cancel_ios_controller();
                }
                true
            }
            SdlEvent::ControllerButtonDown { which, button, .. }
            | SdlEvent::ControllerButtonUp { which, button, .. } => {
                if self.ios_menu_allowed()
                    && self
                        .controllers
                        .first()
                        .is_some_and(|p| p.instance_id() == which)
                {
                    if let Some((_, binding)) = BUTTONS.iter().find(|p| p.0 == button) {
                        let down = matches!(event, SdlEvent::ControllerButtonDown { .. });
                        if crate::ds_ios_iap::pad(button, down) {
                            return true;
                        }
                        let mask = 1u16 << BUTTONS.iter().position(|p| p.0 == button).unwrap();
                        let was_down = self.ios_pad_buttons & mask != 0;
                        if was_down != down {
                            if down {
                                self.ios_pad_buttons |= mask;
                            } else {
                                self.ios_pad_buttons &= !mask;
                            }
                            self.ios_controller
                                .button(*binding, down, crate::ds_mobile_pad::ms());
                        }
                    }
                }
                true
            }
            SdlEvent::ControllerAxisMotion { .. } => true,
            _ => false,
        }
    }

    fn cancel_ios_finger(&mut self, id: FingerId, point: Option<Coords>) {
        if let Some(point) = point {
            self.event_queue
                .push_back(Event::TouchesCancelled(HashMap::from([(id, point)])));
        }
    }

    pub(super) fn cancel_ios_controller(&mut self) {
        self.ios_controller.reset();
        self.ios_pad_buttons = 0;
        self.ios_controller.look.cancel();
        let look = self.ios_pad_look_point.take();
        let confirm = self.ios_pad_confirm_point.take();
        self.cancel_ios_finger(FingerId::IosPadLook, look);
        self.cancel_ios_finger(FingerId::IosPadConfirm, confirm);
        self.ios_update_pad_focus(None);
    }

    pub(super) fn track_ios_touch(&mut self, event: &Event) {
        match event {
            Event::TouchesDown(touches) => {
                for &id in touches.keys() {
                    self.ios_physical_touches.insert(id);
                }
                self.ios_controller.menu.hide();
                self.ios_controller.focus = None;
                self.ios_controller.look.cancel();
                let look = self.ios_pad_look_point.take();
                let confirm = self.ios_pad_confirm_point.take();
                self.ios_controller.request_loading_tap = false;
                self.cancel_ios_finger(FingerId::IosPadLook, look);
                self.cancel_ios_finger(FingerId::IosPadConfirm, confirm);
            }
            Event::TouchesUp(touches) | Event::TouchesCancelled(touches) => {
                for id in touches.keys() {
                    self.ios_physical_touches.remove(id);
                }
            }
            _ => {}
        }
    }

    fn ios_update_pad_focus(&mut self, rect: Option<[f32; 4]>) {
        let (vx, vy, vw, vh) = self.viewport();
        let (dw, dh) = self.window.drawable_size();
        let rect = rect
            .filter(|_| dw != 0 && dh != 0 && vw != 0 && vh != 0)
            .map(|[x, y, w, h]| {
                [
                    (vx as f32 + x * vw as f32) / dw as f32,
                    (vy as f32 + y * vh as f32) / dh as f32,
                    w * vw as f32 / dw as f32,
                    h * vh as f32 / dh as f32,
                ]
            });
        if self.ios_pad_drawn_focus == rect {
            return;
        }
        self.ios_pad_drawn_focus = rect;
        let [x, y, w, h] = rect.unwrap_or([0.; 4]);
        // Window's SDL event pump and UIKit objects are on the main stack.
        unsafe { touchhle_ios_gamepad_focus(self.window.raw(), x, y, w, h) };
    }

    pub(super) fn sample_ios_controller(&mut self, elapsed: f32, transform: TouchTransform) {
        if !self.ios_menu_allowed() {
            self.cancel_ios_controller();
            return;
        }
        let Some(controller) = self.controllers.first() else {
            return;
        };
        let axis = |which| {
            let value = (f32::from(controller.axis(which)) / 32767.).clamp(-1., 1.);
            value.signum() * ((value.abs() - 0.14).max(0.) / 0.86)
        };
        let left = (axis(Axis::LeftX), axis(Axis::LeftY));
        let right = (axis(Axis::RightX), axis(Axis::RightY));
        let lt = controller.axis(Axis::TriggerLeft);
        let rt = controller.axis(Axis::TriggerRight);
        // Menu input remains raw, fine adjustment is gameplay-only.
        let look_input = super::ds_gyro::sample(controller, right).unwrap_or(right);
        let button_down = BUTTONS.iter().any(|(source, _)| controller.button(*source));
        if crate::ds_ios_iap::in_store() {
            crate::ds_ios_iap::stick(left.0, left.1);
            self.cancel_ios_controller();
            return;
        }
        let gameplay =
            self.ios_controller
                .axes(left, right, lt, rt, button_down, crate::ds_mobile_pad::ms());
        let rect = self.ios_controller.focus;
        self.ios_update_pad_focus(rect);
        let viewport = self.viewport();
        if viewport.2 == 0 || viewport.3 == 0 {
            return;
        }
        let (vx, vy, vw, vh) = viewport;
        let convert = |window: &Self, (x, y): Coords| {
            transform(
                window,
                (vx as f32 + x * vw as f32, vy as f32 + y * vh as f32),
                viewport,
            )
        };
        if let Some(point) = self.ios_pad_confirm_point.take() {
            self.event_queue.push_back(Event::TouchesUp(HashMap::from([(
                FingerId::IosPadConfirm,
                point,
            )])));
        }
        if std::mem::take(&mut self.ios_controller.request_loading_tap)
            && self.ios_physical_touches.is_empty()
            && self
                .ios_controller
                .menu
                .scene
                .is_some_and(|(_, page, _)| page == crate::ds_mobile_nav::LOADING_PAGE)
        {
            let point = convert(self, (0.5, 0.9375));
            self.event_queue
                .push_back(Event::TouchesDown(HashMap::from([(
                    FingerId::IosPadConfirm,
                    point,
                )])));
            self.ios_pad_confirm_point = Some(point);
        }
        let motions = if gameplay && self.ios_physical_touches.is_empty() {
            self.ios_controller.look.advance(look_input, elapsed)
        } else {
            self.ios_controller.look.cancel().into_iter().collect()
        };
        for motion in motions {
            match motion {
                LookEvent::Begin(at) => {
                    let point = convert(self, at);
                    self.event_queue
                        .push_back(Event::TouchesDown(HashMap::from([(
                            FingerId::IosPadLook,
                            point,
                        )])));
                    self.ios_pad_look_point = Some(point);
                }
                LookEvent::Move(at) => {
                    let point = convert(self, at);
                    self.event_queue
                        .push_back(Event::TouchesMove(HashMap::from([(
                            FingerId::IosPadLook,
                            point,
                        )])));
                    self.ios_pad_look_point = Some(point);
                }
                LookEvent::Cancel => {
                    let point = self.ios_pad_look_point.take();
                    self.cancel_ios_finger(FingerId::IosPadLook, point);
                }
            }
        }
    }
}
