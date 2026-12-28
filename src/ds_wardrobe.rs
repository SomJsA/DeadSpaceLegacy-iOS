/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! Never write the character's purchased RIG level. The visual mesh selector
//! is a single load inside Player::ApplyRigLevel before the two quality paths.
//! Only the two armor thresholds in Player::OnDamageReceived may see a lower
//! tier. Upgrade, achievement, HP, inventory and save paths always see ownership.
use crate::abi::{CallFromHost, GuestFunction};
use crate::cpu::Cpu;
use crate::ds_chapter_overlay::{patch, word};
use crate::Environment;
use std::cell::Cell;

const PROFILE_READ: u32 = 0x0017_9e9c;
const PROFILE_SET: u32 = 0x0017_9ee0;
const EXIT_ANIMATION: u32 = 0x0009_3c88;
const ANIMATE: u32 = 0x0009_3740;
const LEVEL_UP: u32 = 0x0004_9184;
const HEAL: u32 = 0x0004_91bc;
const REBUILD: u32 = 0x0004_2b28;
const SELECT_MESH: u32 = 0x0004_3000;
const CHECK_ACHIEVEMENT: u32 = 0x0004_3e64;
const DEFENSE_HIGH: u32 = 0x0005_298c;
const DEFENSE_LOW: u32 = 0x0005_29ac;
const SIGNATURE: &[(u32, u32)] = &[
    (PROFILE_READ, 0xe1a0_0005),
    (PROFILE_READ + 4, 0xe247_d018),
    (PROFILE_SET - 4, 0xe58d_1034),
    (PROFILE_SET, 0xe1a0_400d),
    (PROFILE_SET + 4, 0xe590_1018),
    (EXIT_ANIMATION - 4, 0xebfe_5075),
    (ANIMATE, 0xe92d_40f0),
    (ANIMATE + 0x14, 0xe580_11d0),
    (0x93acc, 0xebfe_dd70),
    (0x93c88, 0xebfe_dcfc),
    (LEVEL_UP, 0xe595_0550),
    (LEVEL_UP + 4, 0xe280_0001),
    (LEVEL_UP + 8, 0xe585_0550),
    (LEVEL_UP + 12, 0xe1a0_0005),
    (LEVEL_UP + 16, 0xebff_e663),
    (HEAL, 0xe300_0554),
    (0x491f0, 0xebff_e154),
    (0x491f4, 0xea00_0084),
    (REBUILD, 0xe92d_40f0),
    (REBUILD + 4, 0xe28d_700c),
    (SELECT_MESH - 8, 0xe59d_106c),
    (SELECT_MESH - 4, 0xe350_0000),
    (SELECT_MESH, 0xe591_1550),
    (SELECT_MESH + 4, 0xe58d_1010),
    (SELECT_MESH + 8, 0x1a00_042c),
    (CHECK_ACHIEVEMENT, 0xe590_0550),
    (CHECK_ACHIEVEMENT + 4, 0xe350_0003),
    (CHECK_ACHIEVEMENT + 8, 0x1a00_002d),
    (0x52874, 0xe1a0_4000),      // mov r4, r0 (Player*)
    (DEFENSE_HIGH, 0xe594_5550), // ldr r5, [r4, #0x550]
    (DEFENSE_HIGH + 4, 0xeb00_aeac),
    (DEFENSE_HIGH + 8, 0xe590_00d8),
    (DEFENSE_HIGH + 12, 0xe155_0000),
    (DEFENSE_HIGH + 16, 0x3a00_0002),
    (DEFENSE_LOW, 0xe594_5550),
    (DEFENSE_LOW + 4, 0xeb00_aea4),
    (DEFENSE_LOW + 8, 0xe590_00d0),
    (DEFENSE_LOW + 12, 0xe155_0000),
    (DEFENSE_LOW + 16, 0x3a00_0002),
];
const BKPT: u32 = 0xe120_0070;

const SITES: [u32; 9] = [
    PROFILE_READ,
    PROFILE_SET,
    EXIT_ANIMATION,
    LEVEL_UP,
    SELECT_MESH,
    CHECK_ACHIEVEMENT,
    HEAL,
    DEFENSE_HIGH,
    DEFENSE_LOW,
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Choice {
    slot: usize,
    player: u32,
    pub(crate) owned: u32,
    pub(crate) applied: u32,
    pub(crate) selected: u32,
    pub(crate) inherit: bool,
    applied_inherit: bool,
    pub(crate) session_only: bool,
}
impl Choice {
    fn new(slot: usize, player: u32, look: Look) -> Self {
        Self {
            slot,
            player,
            owned: look.owned,
            applied: look.visual,
            selected: look.visual,
            inherit: look.inherit,
            applied_inherit: look.inherit,
            session_only: UNSAVED.get()[slot],
        }
    }
    #[cfg(test)]
    pub(crate) fn example(owned: u32) -> Self {
        Self::new(
            0,
            0x1000,
            Look {
                owned,
                visual: owned,
                inherit: true,
            },
        )
    }
    pub(crate) fn slot_number(&self) -> u32 {
        self.slot as u32 + 1
    }
    pub(crate) fn reset(&mut self) {
        self.selected = self.applied;
        self.inherit = self.applied_inherit;
    }
    fn matches_applied(mut self, current: Option<Self>) -> bool {
        self.reset();
        Some(self) == current
    }
    pub(crate) fn defense(&self) -> u32 {
        if self.inherit {
            self.owned
        } else {
            self.selected
        }
    }
    pub(crate) fn step(&mut self, forward: bool) {
        let count = self.owned + 1;
        self.selected = (self.selected + if forward { 1 } else { count - 1 }) % count;
    }
    pub(crate) fn changed(&self) -> bool {
        self.selected != self.applied || self.inherit != self.applied_inherit || self.session_only
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Look {
    owned: u32,
    visual: u32,
    inherit: bool,
}
impl Look {
    fn read(value: &str) -> Option<Self> {
        let mut parts = value.split_ascii_whitespace();
        let version = parts.next()?;
        let owned = parts.next()?.parse::<u32>().ok()?.checked_sub(1)?;
        let visual = parts.next()?.parse::<u32>().ok()?.checked_sub(1)?;
        // Existing, appearance-only slots always keep their full protection.
        let inherit = match version {
            "DSRig1" => true,
            "DSRig2" => match parts.next()? {
                "0" => false,
                "1" => true,
                _ => return None,
            },
            _ => return None,
        };
        if parts.next().is_some() {
            return None;
        }
        mesh(owned, visual).map(|_| Self {
            owned,
            visual,
            inherit,
        })
    }
    fn encode(self) -> String {
        // Keep the original reader compatible whenever no new flag is needed.
        if self.inherit {
            format!("DSRig1 {} {}\n", self.owned + 1, self.visual + 1)
        } else {
            format!("DSRig2 {} {} 0\n", self.owned + 1, self.visual + 1)
        }
    }
    fn choose(self, owned: u32) -> Option<u32> {
        (self.owned == owned)
            .then_some(self.visual)
            .and_then(|v| mesh(owned, v))
    }
}

fn mesh(owned: u32, visual: u32) -> Option<u32> {
    (owned <= 3 && visual <= owned).then_some(visual)
}

fn file(slot: usize) -> std::path::PathBuf {
    crate::paths::user_data_base_path().join(format!("rig-appearance-v1-slot{}.txt", slot + 1))
}
fn load(slot: usize) -> Option<Look> {
    load_at(&file(slot))
}

fn load_at(path: &std::path::Path) -> Option<Look> {
    let meta = path.symlink_metadata().ok()?;
    if !meta.is_file() || meta.len() > 64 {
        return None;
    }
    Look::read(&std::fs::read_to_string(path).ok()?)
}
fn save_at(path: &std::path::Path, look: Look) -> std::io::Result<()> {
    use std::io::{Error, ErrorKind, Write};
    match path.symlink_metadata() {
        Ok(meta) if !meta.is_file() || meta.len() > 64 || load_at(path).is_none() => {
            return Err(Error::new(
                ErrorKind::InvalidData,
                "unrecognised RIG preference",
            ));
        }
        Err(e) if e.kind() != ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    let tmp = path.with_extension(format!("tmp-{}", std::process::id()));
    let mut out = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)?;
    let result = (|| {
        out.write_all(look.encode().as_bytes())?;
        out.flush()?;
        drop(out);
        std::fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(tmp);
    }
    result
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Enter,
    Exit,
    Rebuild,
    Fitted,
}
#[derive(Clone, Copy, Debug)]
struct Change {
    owner: u32,
    player: u32,
    slot: usize,
    appearance: Look,
    phase: Phase,
}
thread_local! {
    static READY:Cell<bool>=const {Cell::new(false)};
    static PROFILE:Cell<Option<usize>>=const {Cell::new(None)};
    static PREFS:Cell<[Option<Look>;3]>=const {Cell::new([None;3])};
    // Bind a worn tier to the exact player and slot that chose its mesh.
    static WORN:Cell<Option<(usize,u32,u32)>>=const {Cell::new(None)};
    static CHANGE:Cell<Option<Change>>=const {Cell::new(None)};
    static SAVE:Cell<Option<(usize,Look)>>=const {Cell::new(None)};
    static UNSAVED:Cell<[bool;3]>=const {Cell::new([false;3])};
    static TRACE_HITS:Cell<bool>=const {Cell::new(false)};
}
pub(crate) fn prime(env: &mut Environment) {
    READY.set(false);
    PROFILE.set(None);
    WORN.set(None);
    CHANGE.set(None);
    SAVE.set(None);
    PREFS.set([None; 3]);
    if std::env::var("TOUCHHLE_DS_RIG_SKINS").as_deref() == Ok("0")
        || env.bundle.bundle_identifier() != "com.ea.deadspace.bv"
        || env.bundle.bundle_version() != "1.3.34"
        || !SIGNATURE.iter().all(|&(pc, op)| word(env, pc) == Some(op))
    {
        return;
    }
    UNSAVED.set([false; 3]);
    TRACE_HITS.set(std::env::var("TOUCHHLE_DS_RIG_TRACE").as_deref() == Ok("1"));
    PREFS.set([load(0), load(1), load(2)]);
    for pc in SITES {
        patch(env, pc, BKPT);
    }
    READY.set(true);
    echo!("[DSwardrobe] native store animation available");
}
fn current(slot: usize, owned: u32) -> Look {
    PREFS.get()[slot]
        .filter(|p| p.choose(owned).is_some())
        .unwrap_or(Look {
            owned,
            visual: owned,
            inherit: true,
        })
}
fn protection(player: u32, owned: u32) -> u32 {
    let Some(slot) = PROFILE.get() else {
        return owned;
    };
    let look = current(slot, owned);
    if !look.inherit && WORN.get() == Some((slot, player, look.visual)) {
        look.visual
    } else {
        owned
    }
}
fn remember(slot: usize, player: u32, look: Look) {
    let mut prefs = PREFS.get();
    prefs[slot] = Some(look);
    PREFS.set(prefs);
    WORN.set(Some((slot, player, look.visual)));
    SAVE.set(Some((slot, look)));
}
fn change_profile(index: u32) {
    let slot = (index < 3).then_some(index as usize);
    if PROFILE.replace(slot) != slot {
        WORN.set(None);
        echo!("[DSwardrobe] archive index={index}");
    }
}
// Called only after the original store is usable again, including interrupted animations.
pub(crate) fn ready(env: &Environment, owner: u32, player: u32) {
    if CHANGE.get().is_some()
        && owner.checked_add(0x1d0).and_then(|p| word(env, p)) == Some(4)
        && matches!(
            player.checked_add(0x208).and_then(|p| word(env, p)),
            Some(19 | 20)
        )
    {
        CHANGE.set(None);
    }
    flush();
}
pub(crate) fn flush() {
    if let Some((slot, look)) = SAVE.take() {
        let result = save_at(&file(slot), look);
        let mut unsaved = UNSAVED.get();
        unsaved[slot] = result.is_err();
        UNSAVED.set(unsaved);
        match result {
            Ok(()) => echo!(
                "[DSwardrobe] saved archive={} owned={} visual={} inherit={}",
                slot + 1,
                look.owned + 1,
                look.visual + 1,
                look.inherit
            ),
            Err(error) => echo!("[DSwardrobe] session only: {}", error),
        }
    }
}
pub(crate) fn choice(env: &Environment, player: u32) -> Option<Choice> {
    if !READY.get() {
        return None;
    }
    let slot = PROFILE.get()?;
    let owned = word(env, player.checked_add(0x550)?)?;
    if owned > 3 {
        return None;
    }
    Some(Choice::new(slot, player, current(slot, owned)))
}

fn branch(env: &mut Environment, pc: u32) {
    env.cpu
        .branch(GuestFunction::from_addr_and_thumb_flag(pc, false));
}

pub(crate) fn handle_breakpoint(env: &mut Environment) -> bool {
    let pc = env.cpu.regs()[Cpu::PC];
    if !READY.get() || !SITES.contains(&pc) {
        return false;
    }
    if pc == PROFILE_READ {
        let slot = env.cpu.regs()[5]; // mov r0, r5 (result of Settings::GetProfileIndex)
        change_profile(slot);
        env.cpu.regs_mut()[0] = slot;
    } else if pc == PROFILE_SET {
        change_profile(env.cpu.regs()[1]);
        let sp = env.cpu.regs()[Cpu::SP];
        env.cpu.regs_mut()[4] = sp; // mov r4, sp
    } else if pc == EXIT_ANIMATION {
        // Pin the exit to the very same store and actor. Purchases use the original flow.
        let player = env.cpu.regs()[0];
        let owner = env.cpu.regs()[4];
        if let Some(mut change) = CHANGE
            .get()
            .filter(|c| c.phase == Phase::Enter && c.owner == owner && c.player == player)
        {
            change.phase = Phase::Exit;
            CHANGE.set(Some(change));
        }
        env.cpu.regs_mut()[Cpu::LR] = pc + 4;
        branch(env, 0x4b080);
        return true;
    } else {
        let reg = match pc {
            SELECT_MESH => 1,
            DEFENSE_HIGH | DEFENSE_LOW => 4,
            CHECK_ACHIEVEMENT => 0,
            _ => 5,
        };
        let player = env.cpu.regs()[reg];
        let Some(owned) = player.checked_add(0x550).and_then(|a| word(env, a)) else {
            return false;
        };
        let transition = CHANGE.get().filter(|c| c.player == player);
        match pc {
            DEFENSE_HIGH | DEFENSE_LOW => {
                // Emulate LDR only. BL, condition flags, thresholds and multipliers
                // are left to the game, including any active armor module.
                let tier = protection(player, owned);
                env.cpu.regs_mut()[5] = tier;
                if tier != owned && TRACE_HITS.get() {
                    echo!("[DSwardrobe] damage pc={pc:#x} actor={player:#x} owned={owned} armor={tier}");
                }
            }
            LEVEL_UP => {
                env.cpu.regs_mut()[0] = owned;
                if let Some(mut change) = transition.filter(|c| c.phase == Phase::Exit) {
                    // Cosmetic use of the native fitting animation skips the actual
                    // increment and store. A normal upgrade still executes both.
                    change.phase = Phase::Rebuild;
                    CHANGE.set(Some(change));
                    branch(env, LEVEL_UP + 12);
                    return true;
                }
            }
            SELECT_MESH => {
                let visual = if let Some(mut c) = transition.filter(|c| c.phase == Phase::Rebuild) {
                    let choice = c.appearance.choose(owned);
                    if choice.is_some() {
                        c.phase = Phase::Fitted;
                        CHANGE.set(Some(c));
                    }
                    choice.unwrap_or(owned)
                } else {
                    PROFILE.get().map_or(owned, |slot| {
                        let visual = current(slot, owned).visual;
                        WORN.set(Some((slot, player, visual)));
                        visual
                    })
                };
                echo!("[DSwardrobe] actor={player:#x} archive={:?} owned={owned} visual={visual} quality={}",PROFILE.get(),env.cpu.regs()[0]);
                env.cpu.regs_mut()[1] = visual;
            }
            CHECK_ACHIEVEMENT => {
                // Cosmetic fitting must not grant an achievement. This compare
                // has no effect on the purchased level that the game reads.
                env.cpu.regs_mut()[0] = if transition
                    .is_some_and(|c| matches!(c.phase, Phase::Rebuild | Phase::Fitted))
                {
                    0
                } else {
                    owned
                };
            }
            HEAL => {
                if let Some(c) =
                    transition.filter(|c| matches!(c.phase, Phase::Rebuild | Phase::Fitted))
                {
                    CHANGE.set(None);
                    if c.phase == Phase::Fitted
                        && c.appearance.choose(owned).is_some()
                        && PROFILE.get() == Some(c.slot)
                    {
                        remember(c.slot, player, c.appearance);
                        echo!(
                            "[DSwardrobe] fitted actor={player:#x} owned={owned} visual={}",
                            c.appearance.visual
                        );
                    }
                    // Skip SetHealth on a fitting, even on a mismatched mesh.
                    branch(env, 0x4940c);
                    return true;
                }
                env.cpu.regs_mut()[0] = 0x554; // original movw
            }
            _ => unreachable!(),
        }
    }
    branch(env, pc + 4);
    true
}
pub(crate) fn apply(env: &mut Environment, owner: u32, player: u32, draft: Choice) -> bool {
    let Some(slot) = PROFILE.get() else {
        return false;
    };
    if !draft.changed()
        || mesh(draft.owned, draft.selected).is_none()
        || !draft.matches_applied(choice(env, player))
        || CHANGE.get().is_some()
        || owner.checked_add(0x1d0).and_then(|p| word(env, p)) != Some(4)
        || !matches!(
            player.checked_add(0x208).and_then(|p| word(env, p)),
            Some(19 | 20)
        )
        || player < 0x1000
        || owner < 0x1000
        || !SITES.iter().all(|&pc| word(env, pc) == Some(BKPT))
    {
        return false;
    }
    let appearance = Look {
        owned: draft.owned,
        visual: draft.selected,
        inherit: draft.inherit,
    };
    // The armor flag alone changes no mesh. Commit it without playing a purchase
    // animation, touching StoreKit, or waiting for a second visit to the store.
    if draft.selected == draft.applied {
        remember(slot, player, appearance);
        flush();
        return true;
    }
    CHANGE.set(Some(Change {
        owner,
        player,
        slot,
        appearance,
        phase: Phase::Enter,
    }));
    echo!(
        "[DSwardrobe] fitting store={owner:#x} actor={player:#x} owned={} visual={}",
        draft.owned,
        draft.selected
    );
    let _: () = GuestFunction::from_addr_with_thumb_bit(ANIMATE).call_from_host(env, (owner, 7u32));
    let started = matches!(word(env, owner + 0x1d0), Some(7 | 8 | 9 | 10));
    if !started {
        CHANGE.set(None);
    }
    started
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_buyable_slots() {
        for owned in 0..=4 {
            for target in 0..=4 {
                assert_eq!(
                    mesh(owned, target),
                    (owned < 4 && target <= owned).then_some(target)
                );
            }
        }
        assert_eq!(mesh(u32::MAX, 1), None);
        assert_eq!(
            Look {
                owned: 2,
                visual: 1,
                inherit: true,
            }
            .choose(3),
            None
        );
    }
    #[test]
    fn parse_and_cycle() {
        for bad in [
            "",
            "DSRig1 0 0",
            "DSRig1 1 2",
            "DSRig1 5 5",
            "DSRig1 2 0",
            "DSRig2 2 1",
            "DSRig1 4 2 garbage",
        ] {
            assert!(Look::read(bad).is_none());
        }
        assert_eq!(Look::read("DSRig1 4 2\n").unwrap().choose(3), Some(1));
        let mut c = Choice::example(3);
        c.step(true);
        assert_eq!(c.selected, 0);
        c.step(false);
        assert!(!c.changed());
    }

    #[test]
    fn writes_are_atomic_per_slot_and_do_not_replace_unknown_data() {
        use std::fs;
        let root = std::env::temp_dir().join(format!(
            "rig-slots-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&root).unwrap();
        let a = root.join("rig-appearance-v1-slot1.txt");
        let b = root.join("rig-appearance-v1-slot2.txt");
        let c = root.join("rig-appearance-v1-slot3.txt");
        fs::write(&a, b"DSRig1 4 2\n").unwrap();
        fs::write(&c, b"future preference").unwrap();
        let best = load_at(&a).unwrap();
        let worn = Look {
            inherit: false,
            ..best
        };
        save_at(&b, best).unwrap();
        save_at(&a, worn).unwrap();
        assert_eq!(load_at(&a), Some(worn));
        assert_eq!(load_at(&b), Some(best));
        assert!(save_at(&c, worn).is_err());
        assert_eq!(fs::read(&c).unwrap(), b"future preference");
        assert_eq!(fs::read_dir(&root).unwrap().count(), 3);
        assert_eq!(Choice::new(2, 0x1000, best).slot_number(), 3);
        for path in [a, b, c] {
            fs::remove_file(path).unwrap();
        }
        fs::remove_dir(root).unwrap();
    }

    #[test]
    fn legacy_owned_and_worn_roundtrip() {
        assert!(Look::read("DSRig1 4 2").unwrap().inherit);
        for owned in 0..4 {
            for visual in 0..=owned {
                for inherit in [false, true] {
                    let look = Look {
                        owned,
                        visual,
                        inherit,
                    };
                    assert_eq!(Look::read(&look.encode()), Some(look));
                    let mut draft = Choice::new(2, 0x4000, look);
                    assert_eq!(draft.defense(), if inherit { owned } else { visual });
                    assert!(!draft.changed());
                    draft.inherit = !inherit;
                    assert!(draft.changed());
                    assert!(!draft.matches_applied(Some(Choice::new(1, 0x4000, look))));
                    assert!(!draft.matches_applied(Some(Choice::new(2, 0x5000, look))));
                    assert!(draft.matches_applied(Some(Choice::new(2, 0x4000, look))));
                    draft.reset();
                    assert_eq!(draft, Choice::new(2, 0x4000, look));
                }
            }
        }
        for bad in [
            "DSRig2 4 3 yes",
            "DSRig2 4 3 2",
            "DSRig2 4 3 0 0",
            "DSRig2 2 4 0",
            "DSRig2 0 1 1",
            "DSRig2 4 0 0",
            "DSRig1 4 2 0",
            "DSRig3 4 2 1",
        ] {
            assert!(Look::read(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn protection_follows_only_the_fitted_actor_and_slot() {
        let p = 0x32a00000;
        change_profile(0);
        remember(0, p, Look::read("DSRig2 4 1 0").unwrap());
        assert_eq!(protection(p, 3), 0);
        assert_eq!(protection(p + 16, 3), 3);
        assert_eq!(protection(p, 2), 2); // new or mismatched ownership
        change_profile(1);
        assert_eq!(protection(p, 3), 3);
        remember(1, p, Look::read("DSRig1 4 2").unwrap());
        assert_eq!(protection(p, 3), 3);
        change_profile(0);
        assert_eq!(protection(p, 3), 3); // no mesh for this actor after a slot change
        WORN.set(Some((0, p, 0)));
        assert_eq!(protection(p, 3), 0);
        change_profile(3);
        assert_eq!(protection(p, 3), 3);
        PREFS.set([None; 3]);
        SAVE.set(None);
    }
}
