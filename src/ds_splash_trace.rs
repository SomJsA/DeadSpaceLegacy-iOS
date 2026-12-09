//! Opt-in, read-only observer for the original R7 splash/layer state machine.
//!
//! Patched instructions are replayed one-for-one. No guest state,
//! delta, timer, state, gate, layer roster or draw command is rewritten.
use crate::{
    cpu::Cpu,
    mem::{ConstPtr, ConstVoidPtr},
    Environment,
};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

const ARM_BKPT: u32 = 0xe120_0070;

/// Splash::Update: after `+0x2C += delta` and its store, before state load.
const SPLASH_UPDATE_SITE: u32 = 0x0026_30bc;
const SPLASH_UPDATE_LOAD: u32 = 0xe590_2028;

/// LayerSplash::Update: immediately after the active child's Update returned.
const LAYER_UPDATE_SITE: u32 = 0x0026_31c8;
const LAYER_UPDATE_LOAD: u32 = 0xe594_1034;

/// LayerSplash::OnDraw: immediately before the active child's Draw call.
const LAYER_DRAW_SITE: u32 = 0x0026_3f90;
// PreMenuFromStartupSplash overrides OnDraw and constructs HeadphoneSplash.
const STARTUP_DRAW_SITE: u32 = 0x0026_4760;
const LAYER_DRAW_MOV: u32 = 0xe1a0_1004;

const SPLASH_ENTRY: u32 = 0x0026_30b0;
const SPLASH_ADD: u32 = 0x0026_30b4;
const SPLASH_STORE: u32 = 0x0026_30b8;
const SPLASH_STATE_CMP: u32 = 0x0026_30c0;
const LAYER_ENTRY: u32 = 0x0026_3194;
const LAYER_CHILD_LOAD: u32 = 0x0026_31cc;
const LAYER_DRAW_ENTRY: u32 = 0x0026_3f2c;
const LAYER_DRAW_CHILD_LOAD: u32 = 0x0026_3f8c;
const LAYER_DRAW_VTABLE_LOAD: u32 = 0x0026_3f94;
const STARTUP_DRAW_ENTRY: u32 = 0x0026_46fc;
const STARTUP_DRAW_CHILD_LOAD: u32 = 0x0026_475c;
const STARTUP_DRAW_VTABLE_LOAD: u32 = 0x0026_4764;
const STARTUP_DRAW_VTABLE_SLOT: u32 = 0x00a8_7038;
const STARTUP_HEADPHONE_CTOR_CALL: u32 = 0x0026_48a4;
const HEADPHONE_CTOR: u32 = 0x0026_53b0;

/// Object vtable installed by HeadphoneSplash::C2; +0xC is Splash::Update.
const HEADPHONE_VTABLE: u32 = 0x00a8_6e68;
const HEADPHONE_UPDATE_SLOT: u32 = 0x00a8_6e74;
const HEADPHONE_UPDATE_FN: u32 = 0x0026_30b0;
const HEADPHONE_VTABLE_DTOR: u32 = 0x0026_3dac;

const SPLASH_STATE_OFFSET: u32 = 0x28;
const SPLASH_TIMER_OFFSET: u32 = 0x2c;
const SPLASH_HOLD_OFFSET: u32 = 0x34;
const SPLASH_GATE38_OFFSET: u32 = 0x38;
const SPLASH_GATE39_OFFSET: u32 = 0x39;

/// Verified ARM words in the original 1.3.34 binary. These are checked before
/// any site is patched; a mismatch leaves the process completely untouched.
const FINGERPRINTS: &[(u32, u32, &str)] = &[
    (SPLASH_ENTRY, 0xe590_202c, "splash-entry"),
    (SPLASH_ADD, 0xe082_1001, "splash-add"),
    (SPLASH_STORE, 0xe580_102c, "splash-store"),
    (SPLASH_UPDATE_SITE, SPLASH_UPDATE_LOAD, "splash-state-load"),
    (SPLASH_STATE_CMP, 0xe352_0003, "splash-state-cmp"),
    (LAYER_ENTRY, 0xe92d_40b0, "layer-entry"),
    (LAYER_UPDATE_SITE, LAYER_UPDATE_LOAD, "layer-index-load"),
    (LAYER_CHILD_LOAD, 0xe790_2181, "layer-child-load"),
    (LAYER_DRAW_ENTRY, 0xe92d_40b0, "layer-draw-entry"),
    (LAYER_DRAW_CHILD_LOAD, 0xe790_0182, "layer-draw-child-load"),
    (LAYER_DRAW_SITE, LAYER_DRAW_MOV, "layer-draw-mov"),
    (
        LAYER_DRAW_VTABLE_LOAD,
        0xe590_2000,
        "layer-draw-vtable-load",
    ),
    (STARTUP_DRAW_ENTRY, 0xe92d_40b0, "startup-draw-entry"),
    (
        STARTUP_DRAW_CHILD_LOAD,
        0xe790_0182,
        "startup-draw-child-load",
    ),
    (STARTUP_DRAW_SITE, LAYER_DRAW_MOV, "startup-draw-mov"),
    (
        STARTUP_DRAW_VTABLE_LOAD,
        0xe590_2000,
        "startup-draw-vtable-load",
    ),
    (
        STARTUP_DRAW_VTABLE_SLOT,
        STARTUP_DRAW_ENTRY,
        "startup-draw-vtable-slot",
    ),
    (
        STARTUP_HEADPHONE_CTOR_CALL,
        0xeb00_02c1,
        "startup-headphone-constructor-call",
    ),
    (HEADPHONE_CTOR, 0xe92d_40f0, "headphone-ctor"),
];

const PATCH_SITES: &[u32] = &[
    SPLASH_UPDATE_SITE,
    LAYER_UPDATE_SITE,
    LAYER_DRAW_SITE,
    STARTUP_DRAW_SITE,
];

#[derive(Default)]
struct Sampler {
    seen: u64,
    last_key: Option<u64>,
    last_at: Option<Instant>,
}

impl Sampler {
    /// First two observations are kept, then state/vtable/index changes and a
    /// one-second sample interval limit trace volume. This is host logging
    /// policy only; the guest never observes it.
    fn allow(&mut self, key: u64, now: Instant) -> bool {
        self.seen += 1;
        let changed = self.last_key != Some(key);
        let fresh = self.seen <= 2;
        let due = self.last_at.map_or(true, |last| {
            now.saturating_duration_since(last) >= Duration::from_millis(1_000)
        });
        if fresh || changed || due {
            self.last_key = Some(key);
            self.last_at = Some(now);
            true
        } else {
            false
        }
    }
}

#[derive(Default)]
pub(crate) struct State {
    armed: bool,
    other_vtable: Option<u32>,
    update: Sampler,
    layer: Sampler,
    draw: Sampler,
    update_hits: u64,
    layer_hits: u64,
    draw_hits: u64,
}

fn word(env: &Environment, address: u32) -> Option<u32> {
    let bytes = env
        .mem
        .get_bytes_fallible(ConstVoidPtr::from_bits(address), 4)?;
    Some(u32::from_le_bytes(bytes.try_into().ok()?))
}

fn byte(env: &Environment, address: u32) -> Option<u8> {
    let bytes = env
        .mem
        .get_bytes_fallible(ConstVoidPtr::from_bits(address), 1)?;
    bytes.first().copied()
}

/// Attached-read helper. Missing attached fields are recorded in `missing`;
/// required load values must use `Mem::read` and must never come from here.
fn optional_word(env: &Environment, address: u32, missing: &mut u8, bit: u8) -> u32 {
    match word(env, address) {
        Some(value) => value,
        None => {
            *missing |= bit;
            0
        }
    }
}

fn optional_byte(env: &Environment, address: u32, missing: &mut u8, bit: u8) -> u8 {
    match byte(env, address) {
        Some(value) => value,
        None => {
            *missing |= bit;
            0xff
        }
    }
}

fn frame() -> u64 {
    crate::window::DS_FRAME_COUNTER.load(Ordering::Relaxed)
}

fn state_name(state: u32) -> &'static str {
    match state {
        0 => "fade-in",
        1 => "hold",
        3 => "fade-out",
        4 => "done",
        _ => "other",
    }
}

/// Replay an original register load without touching APSR. `regs` is the same
/// 16-word array exposed by both interpreter and Dynarmic wrappers.
fn replay_load(regs: &mut [u32; 16], site: u32, target: usize, value: u32) {
    regs[target] = value;
    regs[Cpu::PC] = site + 4;
}

pub(crate) fn prime(env: &mut Environment) {
    if std::env::var("TOUCHHLE_DS_SPLASH_TRACE").as_deref() != Ok("1") {
        return;
    }
    if env.bundle.bundle_identifier() != "com.ea.deadspace.bv" {
        echo!("[DSsplash] not the original R7 bundle; observer not armed");
        return;
    }
    if !FINGERPRINTS
        .iter()
        .all(|&(site, expected, _)| word(env, site) == Some(expected))
        || word(env, HEADPHONE_VTABLE) != Some(HEADPHONE_VTABLE_DTOR)
        || word(env, HEADPHONE_UPDATE_SLOT) != Some(HEADPHONE_UPDATE_FN)
    {
        echo!("[DSsplash] unknown original instructions; observer not armed");
        return;
    }
    for &site in PATCH_SITES {
        env.mem
            .write(crate::mem::MutPtr::<u32>::from_bits(site), ARM_BKPT);
        env.cpu.note_host_arm_patch(site, ARM_BKPT);
        env.cpu.invalidate_cache_range(site, 4);
    }
    env.framework_state.opengles.ds_splash_trace.armed = true;
    echo!("[DSsplash] original Splash/LayerSplash observer armed pid={} sites={}; state/timing/draw unchanged; diagnostic overhead present", std::process::id(), PATCH_SITES.len());
}

pub(crate) fn handle_breakpoint(env: &mut Environment) -> bool {
    if !env.framework_state.opengles.ds_splash_trace.armed {
        return false;
    }
    match env.cpu.regs()[Cpu::PC] {
        SPLASH_UPDATE_SITE => {
            handle_splash_update(env);
            true
        }
        LAYER_UPDATE_SITE => {
            handle_layer_update(env);
            true
        }
        site @ (LAYER_DRAW_SITE | STARTUP_DRAW_SITE) => {
            handle_layer_draw(env, site);
            true
        }
        _ => false,
    }
}

fn handle_splash_update(env: &mut Environment) {
    let regs = *env.cpu.regs();
    let object = regs[0];
    // At 0x2630BC, r1 is already the accumulated value produced by the
    // preceding `add r1,r2,r1` and stored by `str r1,[r0,#0x2C]`. It is not the
    // original per-frame delta.
    let accumulated_timer = regs[1] as i32;
    let state_address = object.wrapping_add(SPLASH_STATE_OFFSET);
    // Required replay value: exact typed read, never a fallible/zero default.
    let state = env.mem.read(ConstPtr::<u32>::from_bits(state_address));
    let mut missing = 0u8;
    let vtable = optional_word(env, object, &mut missing, 0x01);
    let timer = optional_word(
        env,
        object.wrapping_add(SPLASH_TIMER_OFFSET),
        &mut missing,
        0x02,
    );
    let hold = optional_word(
        env,
        object.wrapping_add(SPLASH_HOLD_OFFSET),
        &mut missing,
        0x04,
    );
    let gate38 = optional_byte(
        env,
        object.wrapping_add(SPLASH_GATE38_OFFSET),
        &mut missing,
        0x08,
    );
    let gate39 = optional_byte(
        env,
        object.wrapping_add(SPLASH_GATE39_OFFSET),
        &mut missing,
        0x10,
    );

    // Replay LDR r2,[r0,#0x28] exactly; LDR does not touch APSR flags.
    replay_load(env.cpu.regs_mut(), SPLASH_UPDATE_SITE, 2, state);

    let now = Instant::now();
    let frame = frame();
    let trace = &mut env.framework_state.opengles.ds_splash_trace;
    if vtable != HEADPHONE_VTABLE {
        if trace.other_vtable != Some(vtable) {
            trace.other_vtable = Some(vtable);
            echo!(
                "[DSsplash] kind=splash-other frame={} object={:#x} vtable={:#x} state={} timer={} missing={:#04x} action=observe-replay-ldr",
                frame,
                object,
                vtable,
                state,
                timer,
                missing
            );
        }
        return;
    }
    trace.update_hits += 1;
    let key = ((state as u64) << 8) | ((gate38 as u64) << 1) | gate39 as u64;
    if !trace.update.allow(key, now) {
        return;
    }
    echo!(
        "[DSsplash] kind=splash-update frame={} object={:#x} vtable={:#x} accumulated_timer={} timer_field={} state={}({}) hold={} gate38={} gate39={} missing={:#04x} hits={} action=observe-replay-ldr",
        frame,
        object,
        vtable,
        accumulated_timer,
        timer,
        state,
        state_name(state),
        hold,
        gate38,
        gate39,
        missing,
        trace.update_hits
    );
}

fn handle_layer_update(env: &mut Environment) {
    let regs = *env.cpu.regs();
    let layer = regs[4];
    let index_address = layer.wrapping_add(0x34);
    // Required replay value: exact typed read, never a fallible/zero default.
    let index = env.mem.read(ConstPtr::<u32>::from_bits(index_address));
    let mut missing = 0u8;
    let begin = optional_word(env, layer.wrapping_add(0x20), &mut missing, 0x01);
    let end = optional_word(env, layer.wrapping_add(0x24), &mut missing, 0x02);
    let valid_range = end >= begin && (end - begin) % 8 == 0;
    let count = if valid_range { (end - begin) / 8 } else { 0 };
    let (child, child_vtable, child_state) = if valid_range && begin != 0 && index < count {
        let child = optional_word(
            env,
            begin.wrapping_add(index.wrapping_mul(8)),
            &mut missing,
            0x04,
        );
        let vtable = optional_word(env, child, &mut missing, 0x08);
        let state = optional_word(env, child.wrapping_add(0x28), &mut missing, 0x10);
        (child, vtable, state)
    } else {
        (0, 0, 0)
    };

    // Replay LDR r1,[r4,#0x34] exactly; LDR does not touch APSR flags.
    replay_load(env.cpu.regs_mut(), LAYER_UPDATE_SITE, 1, index);

    let now = Instant::now();
    let frame = frame();
    let trace = &mut env.framework_state.opengles.ds_splash_trace;
    trace.layer_hits += 1;
    let key = ((index as u64) << 40) ^ ((child_vtable as u64) << 8) ^ child_state as u64;
    if !trace.layer.allow(key, now) {
        return;
    }
    echo!(
        "[DSsplash] kind=layer-update frame={} layer={:#x} index={} count={} child={:#x} child_vtable={:#x} child_state={} missing={:#04x} hits={} action=observe-replay-ldr",
        frame,
        layer,
        index,
        count,
        child,
        child_vtable,
        child_state,
        missing,
        trace.layer_hits
    );
}

fn handle_layer_draw(env: &mut Environment, site: u32) {
    let regs = *env.cpu.regs();
    let graphics = regs[4];
    let layer = regs[5];
    let child = regs[0];
    let mut missing = 0u8;
    let index = optional_word(env, layer.wrapping_add(0x34), &mut missing, 0x01);
    let child_vtable = optional_word(env, child, &mut missing, 0x02);
    let child_state = optional_word(env, child.wrapping_add(0x28), &mut missing, 0x04);

    // Replay MOV r1,r4 exactly; MOV without an S suffix does not touch flags.
    replay_load(env.cpu.regs_mut(), site, 1, graphics);

    let now = Instant::now();
    let frame = frame();
    let trace = &mut env.framework_state.opengles.ds_splash_trace;
    trace.draw_hits += 1;
    let key =
        ((index as u64) << 40) ^ ((child_vtable as u64) << 8) ^ child_state as u64 ^ site as u64;
    if !trace.draw.allow(key, now) {
        return;
    }
    echo!(
        "[DSsplash] kind=layer-draw frame={} site={:#x} layer={:#x} index={} child={:#x} child_vtable={:#x} child_state={} missing={:#04x} hits={} action=observe-replay-mov",
        frame,
        site,
        layer,
        index,
        child,
        child_vtable,
        child_state,
        missing,
        trace.draw_hits
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_patch_and_read_only_replay_words_are_verified() {
        assert_eq!(SPLASH_UPDATE_SITE, 0x0026_30bc);
        assert_eq!(SPLASH_UPDATE_LOAD, 0xe590_2028);
        assert_eq!(LAYER_UPDATE_SITE, 0x0026_31c8);
        assert_eq!(LAYER_UPDATE_LOAD, 0xe594_1034);
        assert_eq!(LAYER_DRAW_SITE, 0x0026_3f90);
        assert_eq!(LAYER_DRAW_MOV, 0xe1a0_1004);
        assert_eq!(HEADPHONE_VTABLE, 0x00a8_6e68);
        assert_eq!(HEADPHONE_UPDATE_SLOT, 0x00a8_6e74);
        assert_eq!(HEADPHONE_UPDATE_FN, 0x0026_30b0);
        assert_eq!(HEADPHONE_VTABLE_DTOR, 0x0026_3dac);
        assert_eq!(STARTUP_DRAW_SITE, 0x0026_4760);
        assert_eq!(FINGERPRINTS.len(), 19);
        assert!(FINGERPRINTS
            .iter()
            .any(|&(site, word, _)| { site == SPLASH_UPDATE_SITE && word == SPLASH_UPDATE_LOAD }));
        assert!(PATCH_SITES.contains(&SPLASH_UPDATE_SITE));
        assert!(PATCH_SITES.contains(&LAYER_UPDATE_SITE));
        assert!(PATCH_SITES.contains(&LAYER_DRAW_SITE));
        assert!(PATCH_SITES.contains(&STARTUP_DRAW_SITE));
    }

    #[test]
    fn sampler_keeps_first_two_then_throttles_and_reports_changes() {
        let start = Instant::now();
        let mut sampler = Sampler::default();
        assert!(sampler.allow(7, start));
        assert!(sampler.allow(7, start + Duration::from_millis(100)));
        assert!(!sampler.allow(7, start + Duration::from_millis(200)));
        assert!(sampler.allow(8, start + Duration::from_millis(300)));
        assert!(!sampler.allow(8, start + Duration::from_millis(400)));
        assert!(sampler.allow(8, start + Duration::from_millis(1_400)));
    }

    #[test]
    fn replay_moves_only_the_loaded_register_and_pc() {
        let mut regs = [0xa5a5_a5a5; 16];
        regs[0] = 0x1122_3344;
        replay_load(&mut regs, SPLASH_UPDATE_SITE, 2, 1);
        assert_eq!(regs[2], 1);
        assert_eq!(regs[Cpu::PC], SPLASH_UPDATE_SITE + 4);
        for index in [1, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14] {
            assert_eq!(regs[index], 0xa5a5_a5a5);
        }
        assert_eq!(regs[0], 0x1122_3344);

        replay_load(&mut regs, LAYER_UPDATE_SITE, 1, 7);
        assert_eq!(regs[1], 7);
        assert_eq!(regs[Cpu::PC], LAYER_UPDATE_SITE + 4);

        for site in [LAYER_DRAW_SITE, STARTUP_DRAW_SITE] {
            let mut regs = [0xa5a5_a5a5; 16];
            regs[4] = 0xdead_beef;
            let mut expected = regs;
            expected[1] = regs[4];
            expected[Cpu::PC] = site + 4;
            let source = regs[4];
            replay_load(&mut regs, site, 1, source);
            assert_eq!(regs, expected);
        }
    }

    #[test]
    fn verified_field_offsets_are_stable() {
        assert_eq!(SPLASH_STATE_OFFSET, 0x28);
        assert_eq!(SPLASH_TIMER_OFFSET, 0x2c);
        assert_eq!(SPLASH_HOLD_OFFSET, 0x34);
        assert_eq!(SPLASH_GATE38_OFFSET, 0x38);
        assert_eq!(SPLASH_GATE39_OFFSET, 0x39);
        assert_eq!(state_name(0), "fade-in");
        assert_eq!(state_name(1), "hold");
        assert_eq!(state_name(3), "fade-out");
        assert_eq!(state_name(4), "done");
        assert_eq!(state_name(2), "other");
    }
}
