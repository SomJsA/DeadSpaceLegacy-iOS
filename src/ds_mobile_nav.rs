// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Android front-end policy. Follow the PC 1.3.34 widget selection model.
//! The game owns the buttons and performs activation. No fixed screen taps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Left,
    Right,
    Up,
    Down,
    Confirm,
    Back,
}

#[derive(Debug, Clone, Default)]
pub struct Button {
    pub id: String,
    pub widget: u32,
    pub vtable: u32,
    pub rect: [f32; 4],
    pub cancel_focus: bool,
}

impl Button {
    pub fn selectable(&self) -> bool {
        let [_, _, w, h] = self.rect;
        self.rect.iter().all(|v| v.is_finite())
            && w > 0.
            && h > 0.
            && navigable_id(&self.id)
            && (self.cancel_focus || !matches!(self.id.as_str(), "BTN_NO" | "BTN_CANCEL"))
            && !matches!(
                self.id.as_str(),
                // Generic confirmation controls are real focus targets.  The
                // old list excluded BTN_OK, which made a hand-held-only
                // Continue/Confirm page impossible to activate.  Destructive
                // confirmation buttons remain excluded below.
                "BTN_BACK"
                    | "BTN_PURCHASE"
                    | "BTN_UPGRADE"
                    | "BTN_DELETE"
                    | "BTN_HOME"
                    | "BTN_ARROW_LEFT"
                    | "BTN_ARROW_RIGHT"
            )
    }
    pub fn center(&self) -> (f32, f32) {
        let [x, y, w, h] = self.rect;
        (x + w * 0.5, y + h * 0.5)
    }
}

pub fn navigable_id(id: &str) -> bool {
    id.starts_with("BTN_")
}

pub const CHAPTER_PAGE: u32 = 12;
pub const LOADING_PAGE: u32 = u32::MAX;
pub const HUD_PAUSE_PAGE: u32 = u32::MAX - 1;
pub const HUD_POPUP_PAGE: u32 = u32::MAX - 2;
pub const HUD_LAYOUT_PAGE: u32 = u32::MAX - 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChapterPage {
    pub index: usize,
    pub columns: usize,
    pub count: usize,
}

impl ChapterPage {
    pub fn from_native(index: u32, stride: u32, pages: u32, count: u32) -> Option<Self> {
        let columns = stride / 154;
        if !(1..=64).contains(&count)
            || !(1..=17).contains(&columns)
            || stride != columns * 154
            || pages != count.div_ceil(columns)
            || index >= pages
        {
            return None;
        }
        Some(Self {
            index: index as usize,
            columns: columns as usize,
            count: count as usize,
        })
    }

    pub fn contains(self, card: usize) -> bool {
        card < self.count && card / self.columns == self.index
    }

    pub fn first(self) -> usize {
        self.index * self.columns
    }

    pub fn adjacent(self, focus: usize, direction: Action) -> Option<usize> {
        if !self.contains(focus) {
            return None;
        }
        match direction {
            Action::Left => focus.checked_sub(1),
            Action::Right => (focus + 1 < self.count).then_some(focus + 1),
            _ => None,
        }
    }
}

#[derive(Clone, Copy)]
pub struct ChapterTurn {
    pub window: u32,
    pub target: usize,
    pub started: u64,
}
impl ChapterTurn {
    pub fn settled(self, window: u32, page: ChapterPage, frame: u64) -> Option<usize> {
        (window == self.window
            && page.contains(self.target)
            && frame.saturating_sub(self.started) >= 6)
            .then_some(self.target)
    }
    pub fn expired(self, window: u32, frame: u64) -> bool {
        window != self.window || frame.saturating_sub(self.started) >= 24
    }
}

// Side effects are applied by the guest thread only after validating both
// the menu and the current widget. Never confirm a different profile/mode.
pub fn selection(page: u32, id: &str) -> Option<(u32, u32, Option<u32>)> {
    Some(match (page, id) {
        (6, "BTN_PROFILE1") => (0x1a8, 0, None),
        (6, "BTN_PROFILE2") => (0x1a8, 1, None),
        (6, "BTN_PROFILE3") => (0x1a8, 2, None),
        (9, "BTN_STORY") => (0x350, 2, None),
        (9, "BTN_CHAPTER") => (0x350, 3, None),
        (9, "BTN_ENDLESS") => (0x350, 1, Some(1)),
        (9, "BTN_TIMED") => (0x350, 1, Some(2)),
        _ => return None,
    })
}
pub fn difficulty(id: &str) -> Option<u32> {
    match id {
        "BTN_NORMAL" => Some(0),
        "BTN_HARD" => Some(1),
        "BTN_EASY" => Some(2),
        "BTN_NIGHTMARE" => Some(3),
        _ => None,
    }
}
pub fn initial(list: &[Button], prior: &str) -> Option<usize> {
    list.iter()
        .position(|b| b.id == prior && b.selectable())
        .or_else(|| {
            list.iter().position(|b| {
                b.selectable()
                    && matches!(
                        b.id.as_str(),
                        "BTN_PLAY" | "BTN_NORMAL" | "BTN_STORY" | "BTN_PROFILE1"
                    )
            })
        })
        .or_else(|| list.iter().position(Button::selectable))
}
pub fn nearest(list: &[Button], focus: usize, action: Action) -> usize {
    let at = list[focus].center();
    list.iter()
        .enumerate()
        .filter(|(_, b)| b.selectable())
        .filter_map(|(i, b)| {
            let (x, y) = b.center();
            let (dx, dy) = (x - at.0, y - at.1);
            let (along, across) = match action {
                Action::Up => (-dy, dx.abs()),
                Action::Down => (dy, dx.abs()),
                Action::Left => (-dx, dy.abs()),
                Action::Right => (dx, dy.abs()),
                _ => return None,
            };
            (along > 4. && along >= across * 0.5).then_some((i, along + across * 2.))
        })
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(i, _)| i)
        .unwrap_or(focus)
}

#[derive(Default)]
pub struct Navigation {
    pub scene: Option<(u32, u32, bool)>,
    pub seen: bool,
    pub prior: String,
    pub chapter_focus: Option<(u32, usize)>,
    pub chapter_turn: Option<ChapterTurn>,
    pub world_hud: Option<(u32, u32)>,
    pub loading_pressed: Option<(u32, u64)>,
    pub visible: bool,
    pub commands: std::collections::VecDeque<Action>,
    pub refresh: bool,
    pub wait_neutral: bool,
    latch: bool,
}
impl Navigation {
    pub fn observe(&mut self, scene: Option<(u32, u32, bool)>) {
        self.seen = scene.is_some();
        if scene == self.scene {
            return;
        }
        self.wait_neutral = self.scene.is_some() && self.latch;
        self.scene = scene;
        self.chapter_focus = None;
        self.chapter_turn = None;
        self.loading_pressed = None;
        self.prior.clear();
        self.commands.clear();
        self.refresh = scene.is_some() && self.visible;
        if scene.is_none() {
            self.hide()
        }
    }
    pub fn hide(&mut self) {
        self.visible = false;
        self.refresh = false;
        self.commands.clear();
        self.prior.clear();
        self.chapter_focus = None;
        self.chapter_turn = None;
        self.latch = false;
    }
    pub fn push(&mut self, cmd: Action) {
        if self.scene.is_some() && self.commands.len() < 4 {
            self.commands.push_back(cmd);
            self.visible = true;
        }
    }
    pub fn sample(&mut self, x: f32, y: f32) {
        let distance = x.abs().max(y.abs());
        if distance < 0.32 {
            self.latch = false;
            self.wait_neutral = false;
        }
        if !self.latch && !self.wait_neutral && distance > 0.64 && self.scene.is_some() {
            self.latch = true;
            self.push(if x.abs() > y.abs() {
                if x < 0. {
                    Action::Left
                } else {
                    Action::Right
                }
            } else if y < 0. {
                Action::Up
            } else {
                Action::Down
            });
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn b(id: &str, x: f32, y: f32) -> Button {
        Button {
            id: id.into(),
            rect: [x, y, 40., 20.],
            ..Button::default()
        }
    }
    #[test]
    fn native_focus_and_navigation_exclude_destructive_actions() {
        let bs = [
            b("BTN_DELETE", 100., 35.),
            b("BTN_BACK", 0., 70.),
            b("BTN_PLAY", 100., 0.),
            b("BTN_OPTIONS", 100., 80.),
            b("BTN_INFO", 160., 0.),
        ];
        assert_eq!(initial(&bs, ""), Some(2));
        assert_eq!(nearest(&bs, 2, Action::Down), 3);
        assert_eq!(nearest(&bs, 2, Action::Right), 4);
        assert_eq!(nearest(&bs, 2, Action::Left), 2);
        assert_eq!(initial(&bs[..2], ""), None);
        assert_eq!(initial(&bs, "BTN_OPTIONS"), Some(3));
    }
    #[test]
    fn stick_one_step_until_return_and_no_confirm_leaks() {
        let mut nav = Navigation::default();
        nav.observe(Some((20, 5, false)));
        for _ in 0..120 {
            nav.sample(0.9, 0.3);
        }
        nav.sample(0.48, 0.);
        nav.sample(0.76, 0.);
        assert_eq!(nav.commands.len(), 1);
        nav.sample(0.21, 0.);
        nav.sample(0., -1.);
        assert_eq!(nav.commands.back(), Some(&Action::Up));
        nav.push(Action::Confirm);
        nav.observe(Some((20, 6, false)));
        assert!(nav.commands.is_empty());
        nav.observe(None);
        nav.push(Action::Confirm);
        assert!(!nav.visible && nav.commands.is_empty() && nav.wait_neutral);
        nav.sample(0., 0.);
        assert!(!nav.wait_neutral);
    }
    #[test]
    fn selectors_are_page_scoped() {
        assert_eq!(selection(6, "BTN_PROFILE3"), Some((0x1a8, 2, None)));
        assert_eq!(selection(9, "BTN_PROFILE3"), None);
        assert_eq!(selection(9, "BTN_TIMED"), Some((0x350, 1, Some(2))));
        assert_eq!(difficulty("BTN_NORMAL"), Some(0));
        assert_eq!(difficulty("BTN_EASY"), Some(2));
    }

    #[test]
    fn chapter_page_edges_follow_card_order_in_both_directions() {
        for columns in [1, 2, 3, 4, 5] {
            for card in 0..17 {
                let page = ChapterPage::from_native(
                    card / columns,
                    columns * 154,
                    17u32.div_ceil(columns),
                    17,
                )
                .unwrap();
                assert_eq!(
                    page.adjacent(card as usize, Action::Left),
                    (card as usize).checked_sub(1)
                );
                assert_eq!(
                    page.adjacent(card as usize, Action::Right),
                    (card < 16).then_some(card as usize + 1)
                );
                assert_eq!(page.adjacent(card as usize, Action::Down), None);
                assert!(!page.contains(17));
            }
        }
        assert!(ChapterPage::from_native(0, 459, 6, 17).is_none());
        assert!(ChapterPage::from_native(0, 462, 5, 17).is_none());
    }

    #[test]
    fn page_turn_waits_for_destination_and_live_window() {
        let before = ChapterPage::from_native(0, 462, 6, 17).unwrap();
        let after = ChapterPage { index: 1, ..before };
        let pending = ChapterTurn {
            window: 123,
            target: 3,
            started: 200,
        };
        assert_eq!(pending.settled(123, before, 206), None);
        assert_eq!(pending.settled(123, after, 205), None);
        assert_eq!(pending.settled(123, after, 206), Some(3));
        assert_eq!(pending.settled(124, after, 207), None);
        assert!(pending.expired(123, 224));
    }

    #[test]
    fn arrows_never_receive_focus_and_pause_resume_can() {
        let bs = [
            b("BTN_ARROW_LEFT", 0., 0.),
            b("BTN_ARROW_RIGHT", 100., 0.),
            b("BTN_PLAY_PAUSE", 50., 0.),
        ];
        assert_eq!(initial(&bs[..2], ""), None);
        assert_eq!(initial(&bs, "BTN_ARROW_LEFT"), Some(2));
        assert_eq!(nearest(&bs, 2, Action::Right), 2);
        assert!(b("BTN_CONTINUE", 0., 0.).selectable());
    }
}
