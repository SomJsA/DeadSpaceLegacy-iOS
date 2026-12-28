/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! One station menu for desktop, Android and iOS. Each page owns its draft.
//! Only an explicit Apply can produce a guest write or a fitting animation.
use crate::ds_wardrobe::{self, Choice};
use crate::Environment;

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum Page {
    #[default]
    Home = 0,
    Modules = 1,
    Wardrobe = 2,
}
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub(crate) enum Status {
    #[default]
    Ready,
    Loading,
    Applied,
    Error,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Request {
    Read,
    Modules([bool; 3]),
    Wardrobe(Choice),
}
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub(crate) struct View {
    pub open: bool,
    pub page: Page,
    pub focus: usize,
    pub modules: [bool; 3],
    pub rig: Option<Choice>,
    pub status: Status,
    initial: Option<[bool; 3]>,
}

#[cfg(any(test, target_os = "android", target_os = "ios"))]
pub(crate) fn bits(values: [bool; 3]) -> u8 {
    u8::from(values[0]) | (u8::from(values[1]) << 1) | (u8::from(values[2]) << 2)
}
#[cfg(any(test, target_os = "android", target_os = "ios"))]
pub(crate) fn flags(mask: u8) -> [bool; 3] {
    [mask & 1 != 0, mask & 2 != 0, mask & 4 != 0]
}

impl View {
    pub(crate) fn opening() -> Self {
        Self {
            open: true,
            status: Status::Loading,
            ..Self::default()
        }
    }
    fn loaded(&mut self, modules: Option<[bool; 3]>, rig: Option<Choice>) {
        self.initial = modules;
        self.modules = modules.unwrap_or_default();
        self.rig = rig;
        self.status = if rig.is_none() && modules.is_none() {
            Status::Error
        } else {
            Status::Ready
        };
    }
    // The low 11 bits retain the native tab and three module bits. Bits 13–16
    // hold the zero-based preview/owned tiers. 17–18 select the page, 19 the flag.
    /// Bits 20–21 give the one-based profile, 22 warns about a failed save.
    #[cfg(any(test, target_os = "android", target_os = "ios"))]
    pub(crate) fn pack(&self, tab_focused: bool) -> u32 {
        let flags = 1
            | (u32::from(self.open) << 1)
            | (u32::from(self.status == Status::Loading) << 2)
            | (u32::from(self.status == Status::Applied) << 3)
            | (u32::from(self.status == Status::Error) << 4)
            | (u32::from(bits(self.modules)) << 5)
            | (((self.focus & 3) as u32) << 8)
            | (u32::from(tab_focused) << 10)
            | ((self.page as u32) << 17);
        flags
            | self.rig.filter(|_| self.open).map_or(0, |c| {
                (1 << 11)
                    | (c.selected << 13)
                    | (c.owned << 15)
                    | (u32::from(c.inherit) << 19)
                    | (c.slot_number() << 20)
                    | (u32::from(c.session_only) << 22)
            })
    }
    pub(crate) fn back(&mut self) {
        if self.page == Page::Home {
            *self = Self::default();
        } else {
            let focus = usize::from(self.page == Page::Wardrobe);
            let mut rig = self.rig;
            if let Some(c) = &mut rig {
                c.reset();
            }
            self.page = Page::Home;
            self.loaded(self.initial, rig);
            self.focus = focus;
        }
    }
    fn enter(&mut self, page: Page) {
        self.page = page;
        self.focus = 0;
        self.status = if (page == Page::Modules && self.initial.is_none())
            || (page == Page::Wardrobe && self.rig.is_none())
        {
            Status::Error
        } else {
            Status::Ready
        };
        echo!("[DSExtras] page={page:?}");
    }
    fn last(&self) -> usize {
        match self.page {
            Page::Home => 1,
            Page::Modules => 3,
            Page::Wardrobe => 2,
        }
    }
    fn modify(&mut self, forward: Option<bool>) {
        match self.page {
            Page::Home => match forward {
                Some(to_wardrobe) => self.focus = usize::from(to_wardrobe),
                None => self.enter(if self.focus == 0 {
                    Page::Modules
                } else {
                    Page::Wardrobe
                }),
            },
            Page::Modules if self.focus < 3 => {
                let value = &mut self.modules[self.focus];
                *value = forward.unwrap_or(!*value);
                self.status = Status::Ready;
            }
            Page::Wardrobe if self.focus < 2 => {
                if let Some(c) = &mut self.rig {
                    if self.focus == 0 {
                        c.step(forward.unwrap_or(true));
                    } else {
                        c.inherit = forward.unwrap_or(!c.inherit);
                    }
                    self.status = Status::Ready;
                    echo!(
                        "[DSwardrobe] preview {}/{} inherit={} armor={}",
                        c.selected + 1,
                        c.owned + 1,
                        c.inherit,
                        c.defense() + 1
                    );
                }
            }
            _ => {}
        }
    }
    /// Native touch controls use distinct tags per page. A late module event
    /// cannot become a suit change, and Confirm never applies from the home page.
    pub(crate) fn input(&mut self, command: i32) -> Option<Request> {
        if !self.open || !matches!(self.status, Status::Ready | Status::Applied) {
            return None;
        }
        match command {
            13 | 14 if self.page == Page::Home => {
                self.enter(if command == 13 {
                    Page::Modules
                } else {
                    Page::Wardrobe
                });
            }
            2..=4 if self.page == Page::Modules => {
                self.focus = (command - 2) as usize;
                self.modify(None);
            }
            11 | 12 if self.page == Page::Wardrobe => {
                self.focus = 0;
                self.modify(Some(command == 12));
            }
            15 if self.page == Page::Wardrobe => {
                self.focus = 1;
                self.modify(None);
            }
            6 => self.focus = self.focus.saturating_sub(1),
            7 => self.focus = (self.focus + 1).min(self.last()),
            9 | 10 => self.modify(Some(command == 10)),
            8 if self.page == Page::Home || self.focus != self.last() => self.modify(None),
            5 | 8 if self.page != Page::Home => {
                self.focus = self.last();
                match self.page {
                    Page::Modules => return Some(Request::Modules(self.modules)),
                    Page::Wardrobe => {
                        if let Some(c) = self.rig {
                            if c.changed() {
                                return Some(Request::Wardrobe(c));
                            }
                            self.status = Status::Applied;
                        }
                    }
                    Page::Home => unreachable!(),
                }
            }
            _ => {}
        }
        None
    }
    /// Work on a copy with all input locks dropped. Guest callbacks may be reentrant.
    pub(crate) fn run(
        &mut self,
        env: &mut Environment,
        owner: u32,
        player: u32,
        request: Request,
        access: impl FnOnce(&mut Environment, u32, Option<[bool; 3]>) -> Option<[bool; 3]>,
    ) {
        match request {
            Request::Read => {
                self.loaded(access(env, player, None), ds_wardrobe::choice(env, player))
            }
            Request::Modules(values) => {
                let readback = access(env, player, Some(values));
                self.initial = readback;
                self.modules = readback.unwrap_or_default();
                self.status = if readback == Some(values) {
                    Status::Applied
                } else {
                    Status::Error
                };
            }
            Request::Wardrobe(c) => {
                if !ds_wardrobe::apply(env, owner, player, c) {
                    self.status = Status::Error;
                } else if c.selected != c.applied {
                    *self = Self::default(); // native fitting now owns the screen
                } else {
                    self.rig = ds_wardrobe::choice(env, player);
                    self.status = Status::Applied;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn opened() -> View {
        let mut v = View::opening();
        v.loaded(Some([true, false, true]), Some(Choice::example(3)));
        v
    }
    #[test]
    fn every_touch_tag_is_scoped_to_its_page() {
        for (page, enter, invalid) in [
            (Page::Home, None, &[2, 3, 4, 5, 11, 12, 15][..]),
            (Page::Modules, Some(13), &[11, 12, 13, 14, 15][..]),
            (Page::Wardrobe, Some(14), &[2, 3, 4, 13, 14][..]),
        ] {
            let mut v = opened();
            if let Some(tag) = enter {
                v.input(tag);
            }
            assert_eq!(v.page, page);
            let before = v;
            for &tag in invalid {
                assert_eq!(v.input(tag), None);
                assert_eq!(v, before);
            }
        }
    }
    #[test]
    fn wardrobe_and_modules_do_not_share_writes() {
        let mut v = opened();
        v.input(8);
        v.input(3);
        assert_eq!(v.input(5), Some(Request::Modules([true; 3])));
        v.back();
        assert_eq!(v.modules, [true, false, true]);
        v.input(7);
        v.input(8);
        assert_eq!(v.page, Page::Wardrobe);
        v.input(11);
        v.input(11);
        assert_eq!(v.rig.unwrap().defense(), 3);
        v.input(15);
        assert_eq!(v.rig.unwrap().defense(), 1);
        assert_eq!(v.input(5), Some(Request::Wardrobe(v.rig.unwrap())));
        v.back();
        assert_eq!(v.page, Page::Home);
        assert_eq!(v.focus, 1);
        assert_eq!(v.rig, Some(Choice::example(3)));
        v.back();
        assert_eq!(v, View::default());
    }
    #[test]
    fn pad_toggle_alone_is_a_write_and_no_change_is_not() {
        let mut v = opened();
        v.input(10);
        v.input(8);
        v.input(7);
        v.input(9);
        v.input(7);
        assert_eq!(v.input(8), Some(Request::Wardrobe(v.rig.unwrap())));
        v.input(6);
        v.input(10);
        assert_eq!(v.input(5), None);
        assert_eq!(v.status, Status::Applied);
    }
    #[test]
    fn no_known_suits_or_modules_do_not_block_the_other_page() {
        let mut v = View::opening();
        assert_eq!(v.input(13), None);
        assert_eq!(v.page, Page::Home);
        v.loaded(None, Some(Choice::example(3)));
        v.input(13);
        assert_eq!(v.status, Status::Error);
        v.back();
        v.input(14);
        assert_eq!(v.status, Status::Ready);
        v.back();
        v.loaded(Some([false; 3]), None);
        v.input(14);
        assert_eq!(v.status, Status::Error);
        assert_eq!(v.input(12), None);
        v.back();
        v.input(13);
        assert_eq!(v.status, Status::Ready);
    }
    #[test]
    fn retry_session_only_is_scoped_to_the_active_wardrobe() {
        let mut v = opened();
        v.rig.as_mut().unwrap().session_only = true;
        assert_ne!(v.pack(false) & (1 << 22), 0);
        v.input(14);
        assert_eq!(v.input(5), Some(Request::Wardrobe(v.rig.unwrap())));
        v.back();
        assert_eq!(v.input(5), None);
    }

    #[test]
    fn snapshots_cover_all_levels_and_both_inheritance_modes() {
        for mask in 0..8 {
            for level in 0..4 {
                let mut v = opened();
                v.loaded(Some(flags(mask)), Some(Choice::example(level)));
                assert_eq!((v.pack(false) >> 17) & 3, 0);
                v.input(14);
                for _ in 0..=level {
                    for _ in 0..2 {
                        let value = v.pack(true);
                        let c = v.rig.unwrap();
                        assert_eq!((value >> 5) & 7, mask as u32);
                        assert_eq!((value >> 10) & 3, 3);
                        assert_eq!((value >> 13) & 3, c.selected);
                        assert_eq!((value >> 15) & 3, level);
                        assert_eq!((value >> 17) & 3, 2);
                        assert_eq!((value >> 19) & 1, u32::from(c.inherit));
                        assert_eq!((value >> 20) & 3, 1);
                        v.input(15);
                    }
                    v.input(12);
                }
            }
        }
    }
}
