// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! 1.3.34 LayoutButton adapter from the PC front end. Only inspect the game
//! on the guest thread, and only in response to navigation. No raw user taps.
use crate::ds_mobile_nav::{self as nav, Action, Button, ChapterPage, ChapterTurn};
use crate::{
    abi::{CallFromHost, GuestFunction},
    mem::{ConstVoidPtr, MutPtr},
    Environment,
};
use crate::{cpu::Cpu, ds_chapter_overlay::patch};
use std::sync::atomic::Ordering::Relaxed;

const DIFFICULTY: u32 = 0x002fe080;
const SELECT: u32 = 0x002fc298;
const RECT: u32 = 0x001e0488;
const SEND: u32 = 0x001d0b80;
const MENU_DRAW: u32 = 0x001b_d604;
const WORLD_DRAW: u32 = 0x0008_1968;

#[derive(Default)]
pub(crate) struct Hooks {
    checked: bool,
    addresses: Vec<u32>,
    presenting: bool,
}

fn word(env: &Environment, at: u32) -> Option<u32> {
    Some(u32::from_le_bytes(
        env.mem
            .get_bytes_fallible(ConstVoidPtr::from_bits(at), 4)?
            .try_into()
            .ok()?,
    ))
}
fn ptr(env: &Environment, at: u32) -> Option<u32> {
    word(env, at).filter(|v| (0x1000..=0xffffe000).contains(v) && v & 3 == 0)
}
fn install(env: &mut Environment) -> bool {
    if env.bundle.bundle_identifier() != "com.ea.deadspace.bv"
        || env.bundle.bundle_version() != "1.3.34"
        || std::env::var_os("TOUCHHLE_DS_IOS_CONTROLLER").as_deref()
            == Some(std::ffi::OsStr::new("0"))
    {
        return false;
    }
    let Some(bin) = env.bins.first() else {
        return false;
    };
    if ![
        (
            DIFFICULTY,
            "__ZN15LayerDifficulty8OnUpdateERKN2im11UpdateEventE",
            0xe92d40b0,
        ),
        (
            SELECT,
            "__ZN15LayerDifficulty13SetDifficultyEN8SaveGame10DifficultyE",
            0xe92d40f0,
        ),
        (RECT, "__ZN12LayoutButton13GetActiveRectEv", 0xe92d40f0),
        (SEND, "__ZN12LayoutButton10SendActionEv", 0xe92d40f0),
    ]
    .iter()
    .all(|&(addr, name, op)| {
        bin.exported_symbols.get(name) == Some(&addr) && word(env, addr) == Some(op)
    }) {
        return false;
    }
    let full_push = 0xe92d_40f0;
    let draw_hooks = [
        MENU_DRAW,
        WORLD_DRAW,
        LOADING_DRAW,
        WIDGET_DRAW[0],
        WIDGET_DRAW[1],
    ];
    if !draw_hooks
        .into_iter()
        .all(|pc| word(env, pc) == Some(full_push))
    {
        echo!("[DSiosMenu] guest draw fingerprint mismatch");
        return false;
    }
    let addresses = [
        DIFFICULTY,
        MENU_DRAW,
        WORLD_DRAW,
        LOADING_DRAW,
        WIDGET_DRAW[0],
        WIDGET_DRAW[1],
    ];
    for address in addresses {
        patch(env, address, 0xe120_0070);
    }
    env.framework_state
        .opengles
        .ios_menu
        .addresses
        .extend(addresses);
    echo!("[DSiosMenu] verified 1.3.34 controller hooks enabled");
    true
}

pub fn observe(env: &mut Environment, difficulty: bool) {
    let owner = env.cpu.regs()[0];
    if !(0x1000..=0xffffe000).contains(&owner) || owner & 3 != 0 {
        return;
    }
    let page = if difficulty {
        7
    } else {
        word(env, owner + 0x50).unwrap_or(0)
    };
    let scene = Some((owner, page, difficulty));
    let controller = &mut env.window_mut().ios_controller;
    if controller.menu.scene != scene {
        controller.focus = None;
    }
    controller.menu.observe(scene);
}
pub fn difficulty_break(env: &mut Environment, pc: u32) -> bool {
    if pc != DIFFICULTY {
        return false;
    }
    observe(env, true);
    // PUSH {r4,r5,r7,lr}, not the larger menu-draw prologue.
    use crate::cpu::Cpu;
    let r = *env.cpu.regs();
    let sp = r[Cpu::SP].wrapping_sub(16);
    for (i, reg) in [4, 5, 7, Cpu::LR].into_iter().enumerate() {
        env.mem.write(
            MutPtr::<u32>::from_bits(sp.wrapping_add(4 * i as u32)),
            r[reg],
        );
    }
    env.cpu.regs_mut()[Cpu::SP] = sp;
    env.cpu.regs_mut()[Cpu::PC] = pc + 4;
    true
}
fn clear_outline(env: &mut Environment) {
    env.window_mut().ios_controller.focus = None;
}

type Scene = (u32, u32, bool);
fn ready(env: &Environment, (owner, page, difficulty): Scene) -> bool {
    if page >= nav::HUD_LAYOUT_PAGE {
        return special_ready(env, owner, page);
    }
    if difficulty {
        word(env, owner + 0x48) == Some(0)
    } else {
        word(env, owner + 0x50) == Some(page) && word(env, owner + 0x140) == Some(2)
    }
}
fn valid(env: &Environment, b: &Button) -> bool {
    ptr(env, b.widget) == Some(b.vtable)
        && word(env, b.vtable + 0x2c) == Some(SEND)
        && env
            .mem
            .get_bytes_fallible(ConstVoidPtr::from_bits(b.widget + 0x24), 1)
            == Some(&[1][..])
}
fn name(env: &Environment, node: u32) -> Option<String> {
    let start = word(env, node)?;
    let len = word(env, node + 4)?.checked_sub(start)?;
    if !(20..=160).contains(&len) || len % 4 != 0 {
        return None;
    }
    let raw = env
        .mem
        .get_bytes_fallible(ConstVoidPtr::from_bits(start), len)?;
    let s: String = raw
        .chunks_exact(4)
        .map(|v| char::from_u32(u32::from_le_bytes(v.try_into().ok()?)))
        .collect::<Option<_>>()?;
    (nav::navigable_id(&s) || s == CHAPTER_WINDOW_NAME).then_some(s)
}
fn named(env: &Environment, handler: u32) -> Vec<Button> {
    let map = handler + 0x38;
    let mut list = Vec::new();
    let Some(table) = ptr(env, map) else {
        return list;
    };
    let Some(n) = word(env, map + 4).filter(|v| (1..=1024).contains(v)) else {
        return list;
    };
    let sentinel = word(env, table + 4 * n).unwrap_or(0);
    let mut visited = std::collections::HashSet::new();
    for i in 0..n {
        let mut next = ptr(env, table + 4 * i);
        while let Some(node) = next {
            if node == sentinel || !visited.insert(node) {
                break;
            }
            if visited.len() > 1024 || list.len() > 96 {
                return Vec::new();
            }
            next = ptr(env, node + 0x1c);
            let Some(widget) = ptr(env, node + 0x14) else {
                continue;
            };
            let Some(vtable) = ptr(env, widget) else {
                continue;
            };
            let Some(id) = name(env, node) else { continue };
            let b = Button {
                widget,
                vtable,
                id,
                rect: [0.; 4],
                cancel_focus: false,
            };
            list.push(b);
        }
    }
    list
}
fn scan(env: &mut Environment, scene: Scene) -> Vec<Button> {
    let (owner, page, difficulty) = scene;
    let handler = match page {
        nav::HUD_PAUSE_PAGE => owner + 0x1294,
        nav::HUD_LAYOUT_PAGE => owner + 0x24c,
        nav::HUD_POPUP_PAGE => owner,
        _ => owner + if difficulty { 0x50 } else { 0xb8 },
    };
    let mut list = named(env, handler);
    list.retain(|b| {
        nav::navigable_id(&b.id)
            && valid(env, b)
            && (b.id != "BTN_YES" || page == nav::HUD_POPUP_PAGE)
    });
    if !list.is_empty() {
        let buf = env.mem.alloc(16);
        let get = GuestFunction::from_addr_and_thumb_flag(RECT, false);
        for b in &mut list {
            b.cancel_focus = page == nav::HUD_POPUP_PAGE;
            if !ready(env, scene) || !valid(env, b) {
                continue;
            }
            let _: () = get.call_from_host(env, (buf.to_bits(), b.widget));
            for i in 0..4 {
                b.rect[i] = f32::from_bits(word(env, buf.to_bits() + 4 * i as u32).unwrap_or(0));
            }
        }
        env.mem.free(buf);
    }
    list.sort_by(|a, b| {
        a.rect[1]
            .total_cmp(&b.rect[1])
            .then(a.rect[0].total_cmp(&b.rect[0]))
            .then(a.id.cmp(&b.id))
    });
    list
}
fn send(env: &mut Environment, scene: Scene, b: &Button) {
    if !ready(env, scene)
        || !valid(env, b)
        || matches!(b.id.as_str(), "BTN_DELETE" | "BTN_PURCHASE" | "BTN_UPGRADE")
        || (b.id == "BTN_YES" && scene.1 != nav::HUD_POPUP_PAGE)
        || matches!(b.id.as_str(), "BTN_ARROW_LEFT" | "BTN_ARROW_RIGHT")
    {
        return;
    }
    echo!("[DSiosMenu] page={} action={}", scene.1, b.id);
    let _: () =
        GuestFunction::from_addr_and_thumb_flag(SEND, false).call_from_host(env, (b.widget,));
}
fn selected(env: &Environment, (owner, page, _): Scene, id: &str) -> bool {
    nav::selection(page, id).is_some_and(|(offset, value, sub)| {
        word(env, owner + offset) == Some(value)
            && sub.is_none_or(|s| word(env, owner + offset + 4) == Some(s))
    })
}
fn outline(env: &mut Environment, [x, y, w, h]: [f32; 4]) {
    let dims = env.window().size_unrotated_unscaled();
    let (width, height) = (dims.0.max(dims.1) as f32, dims.0.min(dims.1) as f32);
    let rect = [x / width, y / height, w / width, h / height];
    env.window_mut().ios_controller.focus =
        (rect.iter().all(|a| a.is_finite()) && rect[2] > 0. && rect[3] > 0.).then_some(rect);
}

pub(crate) fn present(env: &mut Environment) {
    if !env.framework_state.opengles.ios_menu.checked && env.window().ios_pad_connected() {
        env.framework_state.opengles.ios_menu.checked = true;
        install(env);
    }
    let hooks = &mut env.framework_state.opengles.ios_menu;
    if hooks.addresses.is_empty() || hooks.presenting {
        return;
    }
    hooks.presenting = true;
    present_owned(env);
    env.framework_state.opengles.ios_menu.presenting = false;
}

fn present_owned(env: &mut Environment) {
    let enabled = env.window().ios_menu_allowed();
    let seen = env.window().ios_controller.menu.seen;
    if !seen {
        env.window_mut().ios_controller.menu.observe(None);
        clear_outline(env);
    }
    let (scene, world, pause) = {
        let controller = &mut env.window_mut().ios_controller;
        controller.menu.seen = false;
        (
            controller.menu.scene,
            controller.menu.world_hud.take(),
            std::mem::take(&mut controller.pause),
        )
    };
    let game_ready = enabled
        && scene.is_none()
        && world.is_some_and(|(hud, _)| word(env, hud + 0x234) == Some(0));
    env.window_mut().ios_controller.set_gameplay(game_ready);
    if enabled && pause && (game_ready || scene.is_some_and(|(_, p, _)| p == nav::HUD_PAUSE_PAGE)) {
        env.window_mut().ios_controller.menu.commands.clear();
        apply_pause(env, world);
        return;
    }
    if !enabled {
        env.window_mut().ios_controller.menu.hide();
        clear_outline(env);
        return;
    }
    let n = &mut env.window_mut().ios_controller.menu;
    let Some(scene) = n.scene else { return };
    if !n.visible || (!n.refresh && n.commands.is_empty()) {
        return;
    }
    if scene.1 == nav::LOADING_PAGE {
        present_loading(env, scene.0);
        return;
    }
    if scene.1 == nav::CHAPTER_PAGE && !scene.2 {
        present_chapters(env, scene);
        return;
    }
    if !ready(env, scene) {
        // A during the transition must never become a click on the next page.
        env.window_mut().ios_controller.menu.commands.clear();
        clear_outline(env);
        return;
    }
    let list = scan(env, scene);
    let (owner, page, difficulty) = scene;
    let n = &mut env.window_mut().ios_controller.menu;
    if n.scene != Some(scene) {
        return;
    }
    let cmd = n.commands.pop_front();
    n.refresh = false;
    let prior = n.prior.clone();
    if cmd == Some(Action::Back) {
        n.commands.clear();
        if let Some(back) = list.iter().find(|b| {
            matches!(b.id.as_str(), "BTN_BACK" | "BTN_CANCEL" | "BTN_NO")
                || (page == nav::HUD_PAUSE_PAGE && b.id == "BTN_PLAY_PAUSE")
        }) {
            send(env, scene, back);
        }
        return;
    }
    let focus = if prior.is_empty() {
        match page {
            nav::HUD_PAUSE_PAGE => list.iter().position(|b| b.id == "BTN_PLAY_PAUSE"),
            nav::HUD_POPUP_PAGE => list
                .iter()
                .position(|b| matches!(b.id.as_str(), "BTN_NO" | "BTN_CANCEL" | "BTN_OK")),
            _ => list
                .iter()
                .position(|b| b.selectable() && selected(env, scene, &b.id)),
        }
    } else {
        None
    }
    .or_else(|| nav::initial(&list, &prior));
    let Some(i) = focus else {
        clear_outline(env);
        return;
    };
    let i = cmd
        .map(|action| nav::nearest(&list, i, action))
        .unwrap_or(i);
    let b = &list[i];
    let n = &mut env.window_mut().ios_controller.menu;
    n.prior = b.id.clone();
    if cmd == Some(Action::Confirm) {
        n.commands.clear();
    }
    outline(env, b.rect);
    if !ready(env, scene) || !valid(env, b) {
        return;
    }
    echo!("[DSiosMenu] page={} focus={} rect={:?}", page, b.id, b.rect);
    let selector = nav::selection(page, &b.id).is_some();
    let diff = nav::difficulty(&b.id).filter(|_| difficulty);
    if selector && !selected(env, scene, &b.id) {
        send(env, scene, b);
        return;
    }
    if let Some(value) = diff {
        if prior != b.id {
            let _: () = GuestFunction::from_addr_and_thumb_flag(SELECT, false)
                .call_from_host(env, (owner, value));
        }
    }
    if cmd == Some(Action::Confirm) {
        if selector || diff.is_some() {
            if let Some(ok) = list.iter().find(|v| v.id == "BTN_OK") {
                send(env, scene, ok)
            }
        } else {
            send(env, scene, b)
        }
    }
}

const CHAPTER_WINDOW_NAME: &str = "SURVIVAL_CHAPTER_WINDOW";
const CHAPTER_WINDOW: u32 = 0x00a8_49c8;
const CHAPTER_ITEM: u32 = 0x00a8_4418;
const CHAPTER_ACTION: u32 = 0x001d_7200;
const SET_SELECTED: u32 = 0x001c_da9c;
const LOADING_DRAW: u32 = 0x0026_af84;
const WIDGET_DRAW: [u32; 2] = [0x002c_1174, 0x002c_19f4];
const HUD_ACTION: u32 = 0x0019_4158;
fn opcode_matches(env: &Environment, address: u32, instructions: &[u32]) -> bool {
    instructions
        .iter()
        .enumerate()
        .all(|(i, instruction)| word(env, address + 4 * i as u32) == Some(*instruction))
}

pub(crate) fn breakpoint(env: &mut Environment) -> bool {
    let pc = env.cpu.regs()[Cpu::PC];
    if !env
        .framework_state
        .opengles
        .ios_menu
        .addresses
        .contains(&pc)
    {
        return false;
    }
    if pc == DIFFICULTY {
        return difficulty_break(env, pc);
    }
    match pc {
        MENU_DRAW => {
            let nav = &env.window().ios_controller.menu;
            if !nav.seen
                || !nav
                    .scene
                    .is_some_and(|(_, page, _)| page >= nav::HUD_LAYOUT_PAGE)
            {
                observe(env, false);
            }
        }
        WORLD_DRAW => observe_world(env),
        _ => {
            special_break(env, pc);
        }
    }
    let regs = *env.cpu.regs();
    let sp = regs[Cpu::SP].wrapping_sub(20);
    for (i, reg) in [4, 5, 6, 7, Cpu::LR].into_iter().enumerate() {
        env.mem.write(
            MutPtr::<u32>::from_bits(sp.wrapping_add(4 * i as u32)),
            regs[reg],
        );
    }
    env.cpu.regs_mut()[Cpu::SP] = sp;
    env.cpu.regs_mut()[Cpu::PC] = pc + 4;
    true
}

pub(crate) fn observe_world(env: &mut Environment) {
    let layer = env.cpu.regs()[0];
    let context = (|| {
        let hud = layer.checked_add(0x250)?;
        let world = ptr(env, hud + 4)?;
        let player = ptr(env, world + 0xe0)?;
        (word(env, player) == Some(0x00a7_a4f8)).then_some((hud, world))
    })();
    env.window_mut().ios_controller.menu.world_hud = context;
}

pub(crate) fn special_break(env: &mut Environment, pc: u32) -> bool {
    let owner = env.cpu.regs()[0];
    let scene = if pc == LOADING_DRAW {
        (word(env, owner) == Some(0x00a8_73b8)).then_some((owner, nav::LOADING_PAGE, false))
    } else if WIDGET_DRAW.contains(&pc) {
        let state = env.window().ios_controller.menu.world_hud;
        state.and_then(|(hud, _)| {
            if word(env, owner) == Some(0x00a8_9128) && word(env, owner + 0x7c).unwrap_or(0) != 0 {
                return Some((owner, nav::HUD_POPUP_PAGE, false));
            }
            match word(env, hud + 0x234) {
                Some(2 | 3) if owner == hud + 0x1294 => Some((hud, nav::HUD_PAUSE_PAGE, false)),
                Some(4 | 5) if owner == hud + 0x24c => Some((hud, nav::HUD_LAYOUT_PAGE, false)),
                _ => None,
            }
        })
    } else {
        return false;
    };
    if let Some(scene) = scene {
        let state = &mut env.window_mut().ios_controller.menu;
        // A confirmation popup overlays and owns input over the pause panel.
        let popup_seen = state.seen
            && state
                .scene
                .is_some_and(|(_, p, _)| p == nav::HUD_POPUP_PAGE);
        if !popup_seen || scene.1 == nav::LOADING_PAGE {
            state.observe(Some(scene));
        }
    }
    true
}

fn loading_ready(env: &Environment, owner: u32) -> bool {
    word(env, owner) == Some(0x00a8_73b8)
        && env
            .mem
            .get_bytes_fallible(ConstVoidPtr::from_bits(owner + 0x34), 1)
            .is_some_and(|value| value[0] != 0)
}

fn present_loading(env: &mut Environment, owner: u32) {
    clear_outline(env);
    let ready = loading_ready(env, owner);
    let frame = crate::window::DS_FRAME_COUNTER.load(Relaxed);
    let state = &mut env.window_mut().ios_controller.menu;
    let confirmed = state.commands.pop_front() == Some(Action::Confirm);
    state.commands.clear();
    state.refresh = false;
    if !confirmed
        || !ready
        || state
            .loading_pressed
            .is_some_and(|(prev, at)| prev == owner && frame.saturating_sub(at) < 18)
    {
        return;
    }
    state.loading_pressed = Some((owner, frame));
    // Replay the Windows loading-confirm input outside the hint carousel,
    // gated by the actual LayerLoadingWait owner and the native ready byte.
    env.window_mut().ios_controller.request_loading_tap = true;
    echo!("[DSiosMenu] loading owner={owner:#x} ready=true confirm");
}

fn special_ready(env: &Environment, owner: u32, page: u32) -> bool {
    match page {
        nav::HUD_PAUSE_PAGE => matches!(word(env, owner + 0x234), Some(2 | 3)),
        nav::HUD_LAYOUT_PAGE => {
            matches!(word(env, owner + 0x234), Some(4 | 5)) && word(env, owner + 0x1328) == Some(2)
        }
        nav::HUD_POPUP_PAGE => {
            word(env, owner) == Some(0x00a8_9128) && word(env, owner + 0x84).unwrap_or(0) != 0
        }
        _ => false,
    }
}

fn string_event(
    env: &mut Environment,
    handler: u32,
    owner: u32,
    at: u32,
    label: &str,
) -> Option<u32> {
    if !label
        .bytes()
        .enumerate()
        .all(|(i, c)| word(env, at + i as u32 * 4) == Some(c.into()))
    {
        return None;
    }
    let end = at + label.len() as u32 * 4;
    let event = env.mem.alloc(24);
    for (i, value) in [0, 0, at, end, end, 0].into_iter().enumerate() {
        env.mem.write(
            MutPtr::<u32>::from_bits(event.to_bits() + 4 * i as u32),
            value,
        );
    }
    let result: u32 = GuestFunction::from_addr_and_thumb_flag(handler, false)
        .call_from_host(env, (owner, event.to_bits()));
    env.mem.free(event);
    Some(result)
}

fn apply_pause(env: &mut Environment, world: Option<(u32, u32)>) {
    let Some((hud, world)) = world else { return };
    if word(env, hud + 4) != Some(world)
        || !opcode_matches(
            env,
            HUD_ACTION,
            &[0xe92d_40f0, 0xe28d_700c, 0xe92d_0d00, 0xe24d_df42],
        )
    {
        return;
    }
    let Some(state @ 0..=3) = word(env, hud + 0x234) else {
        return;
    };
    if state == 0 {
        let can_enter_rig = 0x0018_b9ec;
        if word(env, can_enter_rig) != Some(0xe92d_4090) {
            return;
        }
        let allowed: u32 = GuestFunction::from_addr_and_thumb_flag(can_enter_rig, false)
            .call_from_host(env, (hud,));
        if allowed == 0
            || string_event(env, HUD_ACTION, hud, 0x008e_e380, "BTN_RIG").is_none()
            || word(env, hud + 0x234) != Some(1)
        {
            return;
        }
    }
    if string_event(env, HUD_ACTION, hud, 0x008e_e3a0, "BTN_PLAY_PAUSE").is_some() {
        echo!(
            "[DSiosMenu] Start native pause HUD={state}->{:?}",
            word(env, hud + 0x234)
        );
    }
}

struct Chapters {
    window: u32,
    start: u32,
    page: ChapterPage,
    origin: (f32, f32),
}
impl Chapters {
    fn read(env: &Environment, buttons: &[Button]) -> Option<Self> {
        let window = buttons
            .iter()
            .find(|b| b.id == CHAPTER_WINDOW_NAME && b.vtable == CHAPTER_WINDOW)?
            .widget;
        let panel = ptr(env, window + 0x70)?;
        if word(env, panel) != Some(0x00a8_46a8) {
            return None;
        }
        let start = ptr(env, panel + 0x60)?;
        let bytes = ptr(env, panel + 0x64)?.checked_sub(start)?;
        if bytes % 8 != 0 {
            return None;
        }
        let stride = word(env, window + 0xa4)?;
        let page = ChapterPage::from_native(
            word(env, window + 0xa8)?,
            stride,
            word(env, window + 0xac)?,
            bytes / 8,
        )?;
        let plan = env
            .framework_state
            .opengles
            .ds_chapter_page
            .filter(|layout| layout.stride() == stride);
        let origin = plan.map_or_else(
            || {
                let (a, b) = env.window().size_unrotated_unscaled();
                let w = a.max(b);
                ((w as f32 - 480.) / 2. + 85., 84.)
            },
            |p| ((p.left - 1) as f32, p.top as f32),
        );
        Some(Self {
            window,
            start,
            page,
            origin,
        })
    }

    fn item(&self, env: &Environment, index: usize) -> Option<u32> {
        if index >= self.page.count {
            return None;
        }
        let item = ptr(env, self.start + index as u32 * 8)?;
        (word(env, item) == Some(CHAPTER_ITEM)
            && word(env, CHAPTER_ITEM + 0x2c) == Some(CHAPTER_ACTION))
        .then_some(item)
    }

    fn rect(&self, env: &Environment, index: usize, item: u32) -> Option<[f32; 4]> {
        let w = f32::from_bits(word(env, item + 0x4c)?);
        let h = f32::from_bits(word(env, item + 0x50)?);
        if !(1. ..=480.).contains(&w) || !(1. ..=320.).contains(&h) {
            return None;
        }
        let slot = index.checked_sub(self.page.first())? as f32;
        Some([self.origin.0 + 154. * slot, self.origin.1, w, h])
    }
}

fn turn_chapter(env: &mut Environment, cards: &Chapters, direction: Action) -> bool {
    let (addr, load, check) = match direction {
        Action::Left => (0x001d_cd44, 0xe590_20a8, 0xba00_002e),
        Action::Right => (0x001d_ce2c, 0xe1c0_2ad8, 0xe152_0001),
        _ => return false,
    };
    if word(env, addr) != Some(0xe92d_40f0)
        || word(env, addr + 0x14) != Some(load)
        || word(env, addr + 0x1c) != Some(check)
    {
        return false;
    }
    let _: () =
        GuestFunction::from_addr_and_thumb_flag(addr, false).call_from_host(env, (cards.window,));
    word(env, cards.window + 0xa8).is_some_and(|page| page as usize != cards.page.index)
}

fn chapter_id(env: &Environment, field: u32) -> Option<&[u8]> {
    let start = word(env, field)?;
    let size = word(env, field + 4)?.checked_sub(start)?;
    if !(4..=256).contains(&size) || size % 4 != 0 {
        return None;
    }
    env.mem
        .get_bytes_fallible(ConstVoidPtr::from_bits(start), size)
}

fn confirm_chapter(env: &mut Environment, scene: Scene, item: u32, index: usize) {
    const HANDLER: u32 = 0x001b_f25c;
    const PREFIX: [u32; 6] = [
        0xe92d_40f0,
        0xe28d_700c,
        0xe92d_0d00,
        0xe24d_d088,
        0xe24d_db03,
        0xe3cd_d007,
    ];
    const PAGE12_OK: [u32; 15] = [
        0xe30c_6150,
        0xe3a0_2018,
        0xe340_6072,
        0xe1a0_0004,
        0xe08f_6006,
        0xe1a0_1006,
        0xeb1b_e289,
        0xe350_0000,
        0x1a00_0116,
        0xe59d_401c,
        0xe3a0_5000,
        0xe594_6190,
        0xe594_4194,
        0xe154_0006,
        0x0a00_14ec,
    ];
    if !ready(env, scene)
        || word(env, item) != Some(CHAPTER_ITEM)
        || env
            .mem
            .get_bytes_fallible(ConstVoidPtr::from_bits(item + 0x24), 1)
            != Some(&[1][..])
        || word(env, CHAPTER_ITEM + 0x2c) != Some(CHAPTER_ACTION)
        || !opcode_matches(env, HANDLER, &PREFIX)
        || !opcode_matches(env, 0x001c_46ec, &PAGE12_OK)
    {
        return;
    }
    let _: () =
        GuestFunction::from_addr_and_thumb_flag(CHAPTER_ACTION, false).call_from_host(env, (item,));
    if ready(env, scene)
        && chapter_id(env, item + 0xb8)
            .is_some_and(|id| Some(id) == chapter_id(env, scene.0 + 0x190))
        && string_event(env, HANDLER, scene.0, 0x008f_0854, "BTN_OK").is_some()
    {
        echo!(
            "[DSiosMenu] page=12 confirm card={index} next={:?}",
            word(env, scene.0 + 0x50)
        );
    }
}

fn present_chapters(env: &mut Environment, scene: Scene) {
    let pending = env.window().ios_controller.menu.chapter_turn;
    let nav = &mut env.window_mut().ios_controller.menu;
    nav.refresh = pending.is_some();
    let command = nav.commands.pop_front();
    if pending.is_some() {
        nav.commands.clear();
    }
    if !ready(env, scene) {
        clear_outline(env);
        env.window_mut().ios_controller.menu.commands.clear();
        return;
    }
    let buttons = named(env, scene.0 + 0xb8);
    if command == Some(Action::Back) {
        if let Some(back) = buttons.iter().find(|b| b.id == "BTN_BACK") {
            send(env, scene, back);
        }
        return;
    }
    let Some(cards) = Chapters::read(env, &buttons) else {
        clear_outline(env);
        return;
    };
    let frame = crate::window::DS_FRAME_COUNTER.load(Relaxed);
    let prior = env
        .window()
        .ios_controller
        .menu
        .chapter_focus
        .filter(|(window, _)| *window == cards.window)
        .map(|(_, index)| index);
    let settled = pending.and_then(|turn| turn.settled(cards.window, cards.page, frame));
    if let Some(turn) = pending {
        if settled.is_none() && !turn.expired(cards.window, frame) {
            return;
        }
        let nav = &mut env.window_mut().ios_controller.menu;
        nav.chapter_turn = None;
        nav.refresh = false;
    }
    let Some(mut focus) = settled
        .or(prior.filter(|&index| cards.page.contains(index) && cards.item(env, index).is_some()))
        .or_else(|| {
            (cards.page.first()..cards.page.first() + cards.page.columns).find(|&index| {
                cards
                    .item(env, index)
                    .is_some_and(|item| word(env, item + 0x60) == Some(4))
            })
        })
        .or_else(|| {
            (cards.page.first()..cards.page.first() + cards.page.columns)
                .find(|&index| cards.item(env, index).is_some())
        })
    else {
        clear_outline(env);
        return;
    };
    if let Some(direction) = command.filter(|_| pending.is_none()) {
        if let Some(next) = cards
            .page
            .adjacent(focus, direction)
            .filter(|&i| cards.item(env, i).is_some())
        {
            if !cards.page.contains(next) {
                if turn_chapter(env, &cards, direction) {
                    let nav = &mut env.window_mut().ios_controller.menu;
                    nav.chapter_turn = Some(ChapterTurn {
                        window: cards.window,
                        target: next,
                        started: frame,
                    });
                    nav.refresh = true;
                    nav.commands.clear();
                    clear_outline(env);
                    echo!("[DSiosMenu] page=12 turn {direction:?} target_card={next}");
                }
                return;
            }
            focus = next;
        }
    }
    let Some(item) = cards.item(env, focus) else {
        return;
    };
    env.window_mut().ios_controller.menu.chapter_focus = Some((cards.window, focus));
    if prior != Some(focus) && opcode_matches(env, SET_SELECTED, &[0xe92d_4080]) {
        let set_selected = GuestFunction::from_addr_and_thumb_flag(SET_SELECTED, false);
        if let Some(previous) = prior
            .filter(|&index| index != focus)
            .and_then(|index| cards.item(env, index))
        {
            let _: () = set_selected.call_from_host(env, (previous, false));
        }
        let _: () = set_selected.call_from_host(env, (item, true));
    }
    if let Some(rect) = cards.rect(env, focus, item) {
        outline(env, rect);
    } else {
        clear_outline(env);
    }
    echo!(
        "[DSiosMenu] page=12 card={focus} visible_page={} columns={}",
        cards.page.index,
        cards.page.columns
    );
    if command == Some(Action::Confirm) && pending.is_none() {
        env.window_mut().ios_controller.menu.commands.clear();
        confirm_chapter(env, scene, item, focus);
    }
}
