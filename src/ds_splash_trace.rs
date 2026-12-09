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
// PreMenuFromStartupSplash overrides OnDraw; actual PreGame classes have
// their own override sites below.
const STARTUP_DRAW_SITE: u32 = 0x0026_4760;
const PREGAME_STARTUP_DRAW_SITE: u32 = 0x0026_43b8;
const PREGAME_MENU_DRAW_SITE: u32 = 0x0026_400c;
const LAYER_DRAW_MOV: u32 = 0xe1a0_1004;

/// LayerLoadingGameWorld::OnDraw: after CacheTaskUpdateRender returns.
const LOADER_DRAW_SITE: u32 = 0x000d_4784;
const LOADER_DRAW_LOAD: u32 = 0xe595_0034;
/// LayerLoadingGameWorld::OnEvent: IsCacheTaskFinished returned true.
const CACHE_READY_SITE: u32 = 0x000d_4598;
const CACHE_READY_LOAD: u32 = 0xe594_0034;
/// LayerLoadingGameWorld::OnEvent: load-task flag +0x5D check.
const LOADER_TASK_SITE: u32 = 0x000d_4718;
const LOADER_TASK_LOAD: u32 = 0xe5d0_005d;
/// LayerLoadingGameWorld::OnEvent: just before the waiter callback.
const LOADER_CALLBACK_SITE: u32 = 0x000d_473c;
const LOADER_CALLBACK_LOAD: u32 = 0xe590_4000;
/// LoadTaskCache::Update entry: task is in r0.
const CACHE_UPDATE_SITE: u32 = 0x000e_e9a0;
const CACHE_UPDATE_MOV: u32 = 0xe1a0_5000;
/// LoadTaskCache::Update: reached only when progress > 0.9.
const CACHE_COMPLETE_SITE: u32 = 0x000e_e9d4;
const CACHE_COMPLETE_MOV: u32 = 0xe3a0_15fe;
/// LoadTaskCache::Run after storing its task on the stack.
const CACHE_WORKER_SITE: u32 = 0x000e_bf1c;
const CACHE_WORKER_ADD: u32 = 0xe28d_50b0;

/// Low-frequency top-level phase-return anchors in LoadTaskCache::Run. These
/// are the instructions immediately after the first call of each known Resource
/// phase, not per-vertex/per-frame hooks.
const PHASE_IMAGE2D_SITE: u32 = 0x000e_c0c0;
const PHASE_IMAGE2D_LOAD: u32 = 0xe59d_10d0;
const PHASE_SOUND_FSB_SITE: u32 = 0x000e_cebc;
const PHASE_SOUND_FSB_LOAD: u32 = 0xe59d_1270;
const PHASE_SUBTITLE_SITE: u32 = 0x000e_d3d4;
const PHASE_SUBTITLE_LOAD: u32 = 0xe59d_1330;
const PHASE_CACHE_NODE_SITE: u32 = 0x000e_d5c0;
const PHASE_CACHE_NODE_LOAD: u32 = 0xe59d_1370;
const PHASE_CACHE_IMAGE_SITE: u32 = 0x000e_e05c;
const PHASE_CACHE_IMAGE_LOAD: u32 = 0xe59d_1510;
const PHASE_PARTICLE_SITE: u32 = 0x000e_e5f8;
const PHASE_PARTICLE_LOAD: u32 = 0xe59d_1610;
const PHASE_SET_PROGRESS_SITE: u32 = 0x000e_e900;
const PHASE_SET_PROGRESS_LDRB: u32 = 0xe5da_0050;
/// Return after the last of the twelve CachePreloadNode model loads.
const PHASE_CACHE_NODE_LAST_SITE: u32 = 0x000e_deec;
const PHASE_CACHE_NODE_LAST_LOAD: u32 = 0xe59d_14d0;

/// LoadTaskGameWorld::Run and its original HUD/renderer gate.
const WORLD_RUN_ENTRY_SITE: u32 = 0x000d_3064;
const WORLD_RUN_ENTRY_MOV: u32 = 0xe1a0_4000;
const WORLD_DYNTEXT_BRANCH_SITE: u32 = 0x000d_30b8;
const WORLD_DYNTEXT_BRANCH_BEQ: u32 = 0x0a00_004a;
const WORLD_RWR1_RETURN_SITE: u32 = 0x000d_311c;
const WORLD_RWR1_RETURN_LOAD: u32 = 0xe59d_0058;
const WORLD_RWR2_RETURN_SITE: u32 = 0x000d_31ac;
const WORLD_RWR2_RETURN_LOAD: u32 = 0xe59d_0068;
const WORLD_LOADLEVEL_RETURN_SITE: u32 = 0x000d_3250;
const WORLD_LOADLEVEL_RETURN_LDRB: u32 = 0xe5d4_005c;
const WORLD_INIT_HUD_SITE: u32 = 0x000d_3484;
const WORLD_INIT_HUD_MOV: u32 = 0xe3a0_0001;
const WORLD_UPDATE_RENDER_ENTRY_SITE: u32 = 0x000d_3b64;
const WORLD_UPDATE_RENDER_ENTRY_MOV: u32 = 0xe1a0_5000;
const WORLD_UPDATE_RENDER_SITE: u32 = 0x000d_3ba0;
const WORLD_UPDATE_RENDER_MOV: u32 = 0xe3a0_0001;
const WORLD_TASK_VTABLE: u32 = 0x00a7_c4e8;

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
        PREGAME_STARTUP_DRAW_SITE,
        LAYER_DRAW_MOV,
        "pregame-startup-draw-mov",
    ),
    (
        PREGAME_MENU_DRAW_SITE,
        LAYER_DRAW_MOV,
        "pregame-menu-draw-mov",
    ),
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
    (LOADER_DRAW_SITE, LOADER_DRAW_LOAD, "loader-draw-load"),
    (CACHE_READY_SITE, CACHE_READY_LOAD, "cache-ready-load"),
    (LOADER_TASK_SITE, LOADER_TASK_LOAD, "loader-task-load"),
    (
        LOADER_CALLBACK_SITE,
        LOADER_CALLBACK_LOAD,
        "loader-callback-load",
    ),
    (CACHE_UPDATE_SITE, CACHE_UPDATE_MOV, "cache-update-mov"),
    (
        CACHE_COMPLETE_SITE,
        CACHE_COMPLETE_MOV,
        "cache-complete-mov",
    ),
    (CACHE_WORKER_SITE, CACHE_WORKER_ADD, "cache-worker-add"),
    (PHASE_IMAGE2D_SITE, PHASE_IMAGE2D_LOAD, "phase-image2d-load"),
    (
        PHASE_SOUND_FSB_SITE,
        PHASE_SOUND_FSB_LOAD,
        "phase-sound-fsb-load",
    ),
    (
        PHASE_SUBTITLE_SITE,
        PHASE_SUBTITLE_LOAD,
        "phase-subtitle-load",
    ),
    (
        PHASE_CACHE_NODE_SITE,
        PHASE_CACHE_NODE_LOAD,
        "phase-cache-node-load",
    ),
    (
        PHASE_CACHE_IMAGE_SITE,
        PHASE_CACHE_IMAGE_LOAD,
        "phase-cache-image-load",
    ),
    (
        PHASE_PARTICLE_SITE,
        PHASE_PARTICLE_LOAD,
        "phase-particle-load",
    ),
    (
        PHASE_CACHE_NODE_LAST_SITE,
        PHASE_CACHE_NODE_LAST_LOAD,
        "phase-cache-node-last-load",
    ),
    (
        PHASE_SET_PROGRESS_SITE,
        PHASE_SET_PROGRESS_LDRB,
        "phase-set-progress-ldrb",
    ),
    (
        WORLD_RUN_ENTRY_SITE,
        WORLD_RUN_ENTRY_MOV,
        "world-run-entry-mov",
    ),
    (
        WORLD_DYNTEXT_BRANCH_SITE,
        WORLD_DYNTEXT_BRANCH_BEQ,
        "world-dyntext-branch-beq",
    ),
    (
        WORLD_RWR1_RETURN_SITE,
        WORLD_RWR1_RETURN_LOAD,
        "world-rwr1-return-load",
    ),
    (
        WORLD_RWR2_RETURN_SITE,
        WORLD_RWR2_RETURN_LOAD,
        "world-rwr2-return-load",
    ),
    (
        WORLD_LOADLEVEL_RETURN_SITE,
        WORLD_LOADLEVEL_RETURN_LDRB,
        "world-loadlevel-return-ldrb",
    ),
    (
        WORLD_INIT_HUD_SITE,
        WORLD_INIT_HUD_MOV,
        "world-init-hud-mov",
    ),
    (
        WORLD_UPDATE_RENDER_ENTRY_SITE,
        WORLD_UPDATE_RENDER_ENTRY_MOV,
        "world-update-render-entry-mov",
    ),
    (
        WORLD_UPDATE_RENDER_SITE,
        WORLD_UPDATE_RENDER_MOV,
        "world-update-render-mov",
    ),
    (HEADPHONE_CTOR, 0xe92d_40f0, "headphone-ctor"),
];

const PATCH_SITES: &[u32] = &[
    SPLASH_UPDATE_SITE,
    LAYER_UPDATE_SITE,
    LAYER_DRAW_SITE,
    STARTUP_DRAW_SITE,
    PREGAME_STARTUP_DRAW_SITE,
    PREGAME_MENU_DRAW_SITE,
    LOADER_DRAW_SITE,
    CACHE_READY_SITE,
    LOADER_TASK_SITE,
    LOADER_CALLBACK_SITE,
    CACHE_UPDATE_SITE,
    CACHE_COMPLETE_SITE,
    CACHE_WORKER_SITE,
    PHASE_IMAGE2D_SITE,
    PHASE_SOUND_FSB_SITE,
    PHASE_SUBTITLE_SITE,
    PHASE_CACHE_NODE_SITE,
    PHASE_CACHE_IMAGE_SITE,
    PHASE_PARTICLE_SITE,
    PHASE_CACHE_NODE_LAST_SITE,
    PHASE_SET_PROGRESS_SITE,
    WORLD_RUN_ENTRY_SITE,
    WORLD_DYNTEXT_BRANCH_SITE,
    WORLD_RWR1_RETURN_SITE,
    WORLD_RWR2_RETURN_SITE,
    WORLD_LOADLEVEL_RETURN_SITE,
    WORLD_INIT_HUD_SITE,
    WORLD_UPDATE_RENDER_ENTRY_SITE,
    WORLD_UPDATE_RENDER_SITE,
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
    loader: Sampler,
    cache: Sampler,
    worker: Sampler,
    update_hits: u64,
    layer_hits: u64,
    draw_hits: u64,
    loader_hits: u64,
    cache_hits: u64,
    worker_hits: u64,
    cache_ready_logged: bool,
    cache_complete_logged: bool,
    callback_logged: bool,
    cache_worker: Option<(u32, usize)>,
    phase_started: Option<Instant>,
    phase_seen: u16,
    world_task: Option<(u32, usize)>,
    world_vtable: Option<u32>,
    world_started: Option<Instant>,
    world_seen: u8,
    loader_task: Sampler,
    renderer: Sampler,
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

/// Required replay values use the host's typed memory accessor. A missing
/// required value must not become an optional zero and continue.
trait RequiredMem {
    fn required_u32(&self, address: u32) -> u32;
    fn required_u8(&self, address: u32) -> u8;
}

impl RequiredMem for crate::mem::Mem {
    fn required_u32(&self, address: u32) -> u32 {
        self.read(ConstPtr::<u32>::from_bits(address))
    }

    fn required_u8(&self, address: u32) -> u8 {
        self.read(ConstPtr::<u8>::from_bits(address))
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

struct WorkerView {
    tid: usize,
    active: bool,
    blocked: String,
    pc: u32,
    lr: u32,
    saved_context: bool,
}

/// Read the already-saved state of another worker. This never swaps
/// `current_thread`, calls `swap_context`, or otherwise changes scheduling.
fn worker_view(env: &Environment, tid: usize) -> Option<WorkerView> {
    let thread = env.threads.get(tid)?;
    let (pc, lr, saved_context) = if tid == env.current_thread {
        let regs = env.cpu.regs();
        (regs[Cpu::PC], regs[Cpu::LR], false)
    } else if let Some(context) = thread.guest_context.as_ref() {
        (context.regs[Cpu::PC], context.regs[Cpu::LR], true)
    } else {
        (0, 0, false)
    };
    Some(WorkerView {
        tid,
        active: thread.active,
        blocked: format!("{:?}", thread.blocked_by),
        pc,
        lr,
        saved_context,
    })
}

/// Replay an original register load without touching APSR. `regs` is the same
/// 16-word array exposed by both interpreter and Dynarmic wrappers.
fn replay_load(regs: &mut [u32; 16], site: u32, target: usize, value: u32) {
    regs[target] = value;
    regs[Cpu::PC] = site + 4;
}

fn phase_belongs_to_worker(
    run_this: u32,
    current_thread: usize,
    cache_worker: Option<(u32, usize)>,
) -> bool {
    cache_worker == Some((run_this, current_thread))
}

pub(crate) fn prime(env: &mut Environment) {
    if std::env::var("TOUCHHLE_DS_SPLASH_TRACE").as_deref() != Ok("1") {
        return;
    }
    if env.bundle.bundle_identifier() != "com.ea.deadspace.bv" {
        echo!("[DSsplash] not the original R7 bundle; observer not armed");
        return;
    }
    let vtable_fingerprints = [
        (HEADPHONE_VTABLE, HEADPHONE_VTABLE_DTOR, "headphone-vtable"),
        (
            HEADPHONE_UPDATE_SLOT,
            HEADPHONE_UPDATE_FN,
            "headphone-update-slot",
        ),
    ];
    for &(site, expected, name) in FINGERPRINTS.iter().chain(&vtable_fingerprints) {
        let actual = word(env, site);
        if actual != Some(expected) {
            echo!(
                "[DSsplash] original fingerprint mismatch {name} at {site:#010x}: expected {expected:#010x}, actual {actual:#x?}; observer not armed"
            );
            return;
        }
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
        site @ (LAYER_DRAW_SITE
        | STARTUP_DRAW_SITE
        | PREGAME_STARTUP_DRAW_SITE
        | PREGAME_MENU_DRAW_SITE) => {
            handle_layer_draw(env, site);
            true
        }
        LOADER_DRAW_SITE => {
            handle_loader_draw(env);
            true
        }
        CACHE_READY_SITE => {
            handle_cache_ready(env);
            true
        }
        LOADER_TASK_SITE => {
            handle_loader_task(env);
            true
        }
        LOADER_CALLBACK_SITE => {
            handle_loader_callback(env);
            true
        }
        site @ (PHASE_IMAGE2D_SITE
        | PHASE_SOUND_FSB_SITE
        | PHASE_SUBTITLE_SITE
        | PHASE_CACHE_NODE_SITE
        | PHASE_CACHE_IMAGE_SITE
        | PHASE_PARTICLE_SITE
        | PHASE_CACHE_NODE_LAST_SITE
        | PHASE_SET_PROGRESS_SITE) => {
            handle_loader_phase(env, site);
            true
        }
        site @ (WORLD_RUN_ENTRY_SITE
        | WORLD_DYNTEXT_BRANCH_SITE
        | WORLD_RWR1_RETURN_SITE
        | WORLD_RWR2_RETURN_SITE
        | WORLD_LOADLEVEL_RETURN_SITE
        | WORLD_INIT_HUD_SITE
        | WORLD_UPDATE_RENDER_ENTRY_SITE
        | WORLD_UPDATE_RENDER_SITE) => {
            handle_world_gate(env, site);
            true
        }
        CACHE_UPDATE_SITE => {
            handle_cache_update(env);
            true
        }
        CACHE_COMPLETE_SITE => {
            handle_cache_complete(env);
            true
        }
        CACHE_WORKER_SITE => {
            handle_cache_worker(env);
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
    let state = env.mem.required_u32(state_address);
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
    let index = env.mem.required_u32(index_address);
    let mut missing = 0u8;
    let layer_vtable = optional_word(env, layer, &mut missing, 0x20);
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
        "[DSsplash] kind=layer-update frame={} layer={:#x} layer_vtable={:#x} index={} count={} child={:#x} child_vtable={:#x} child_state={} missing={:#04x} hits={} action=observe-replay-ldr",
        frame,
        layer,
        layer_vtable,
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

fn handle_loader_draw(env: &mut Environment) {
    let regs = *env.cpu.regs();
    let loader = regs[5];
    let mut missing = 0u8;
    let state = optional_word(env, loader.wrapping_add(0x24), &mut missing, 0x01);
    let flag = optional_byte(env, loader.wrapping_add(0x2c), &mut missing, 0x02);
    // The original 0xD4784 LDR supplies r0; this is a required replay value.
    let task = env.mem.required_u32(loader.wrapping_add(0x34));
    let waiter = optional_word(env, loader.wrapping_add(0x1c), &mut missing, 0x08);
    let task_flag = if task != 0 {
        optional_byte(env, task.wrapping_add(0x5d), &mut missing, 0x10)
    } else {
        missing |= 0x10;
        0xff
    };

    // Replay LDR r0,[r5,#0x34] exactly; LDR does not touch APSR flags.
    replay_load(env.cpu.regs_mut(), LOADER_DRAW_SITE, 0, task);

    let now = Instant::now();
    let frame = frame();
    let trace = &mut env.framework_state.opengles.ds_splash_trace;
    trace.loader_hits += 1;
    let key =
        ((state as u64) << 40) ^ ((task as u64) << 8) ^ flag as u64 ^ ((task_flag as u64) << 16);
    if !trace.loader.allow(key, now) {
        return;
    }
    echo!(
        "[DSsplash] kind=loader-draw frame={} loader={:#x} state={} flag2c={} task={:#x} task_flag5d={} waiter={:#x} missing={:#04x} hits={} action=observe-replay-ldr",
        frame,
        loader,
        state,
        flag,
        task,
        task_flag,
        waiter,
        missing,
        trace.loader_hits
    );
}

fn handle_cache_ready(env: &mut Environment) {
    let regs = *env.cpu.regs();
    let loader = regs[4];
    let mut missing = 0u8;
    let state = optional_word(env, loader.wrapping_add(0x24), &mut missing, 0x01);
    // The original 0xD4598 LDR supplies r0; this is a required replay value.
    let task = env.mem.required_u32(loader.wrapping_add(0x34));
    let waiter = optional_word(env, loader.wrapping_add(0x1c), &mut missing, 0x04);

    // Replay LDR r0,[r4,#0x34] exactly; this site is reached only after
    // Application::IsCacheTaskFinished() returned true.
    replay_load(env.cpu.regs_mut(), CACHE_READY_SITE, 0, task);

    let frame = frame();
    let trace = &mut env.framework_state.opengles.ds_splash_trace;
    if trace.cache_ready_logged {
        return;
    }
    trace.cache_ready_logged = true;
    echo!(
        "[DSsplash] kind=cache-ready frame={} loader={:#x} state={} task={:#x} waiter={:#x} missing={:#04x} action=observe-replay-ldr",
        frame,
        loader,
        state,
        task,
        waiter,
        missing
    );
}

fn handle_loader_task(env: &mut Environment) {
    let regs = *env.cpu.regs();
    let loader = regs[4];
    let task = regs[0];
    let mut missing = 0u8;
    // The original 0xD4718 LDRB supplies r0; zero-extension is required.
    let flag = env.mem.required_u8(task.wrapping_add(0x5d));
    let state = optional_word(env, loader.wrapping_add(0x24), &mut missing, 0x02);

    // Replay LDRB r0,[r0,#0x5D] exactly; LDRB does not touch APSR flags.
    replay_load(env.cpu.regs_mut(), LOADER_TASK_SITE, 0, flag as u32);

    let now = Instant::now();
    let world = {
        let trace = &mut env.framework_state.opengles.ds_splash_trace;
        let key = ((flag as u64) << 40) ^ ((task as u64) << 8) ^ state as u64;
        if !trace.loader_task.allow(key, now) {
            return;
        }
        trace
            .world_task
            .filter(|(world_task, _)| *world_task == task)
    };
    let worker = world.and_then(|(_, tid)| worker_view(env, tid));
    let worker_desc = match worker {
        Some(w) => format!(
            "tid={} active={} saved={} pc={:#010x} lr={:#010x} block={}",
            w.tid, w.active, w.saved_context, w.pc, w.lr, w.blocked
        ),
        None => "unset".to_string(),
    };
    let vtable = optional_word(env, task, &mut missing, 0x01);
    echo!(
        "[DSsplash] kind=loader-task frame={} loader={:#x} task={:#x} task_vtable={:#x} task_flag5d={} state={} world={} missing={:#04x} action=observe-replay-ldrb",
        frame(),
        loader,
        task,
        vtable,
        flag,
        state,
        worker_desc,
        missing
    );
}

fn handle_loader_callback(env: &mut Environment) {
    let regs = *env.cpu.regs();
    let loader = regs[4];
    // At 0xD473C, r0 is the ILoadingWaiter object (loaded from loader+0x1C),
    // not a shared_ptr. The required original LDR r4,[r0] yields its vtable.
    let waiter = regs[0];
    let waiter_vtable = env.mem.required_u32(waiter);
    let mut missing = 0u8;
    // 0xD4740 loads the callback target from the vtable; this is attached
    // corroboration only, and must never replace the required replay above.
    let callback_target = optional_word(env, waiter_vtable, &mut missing, 0x01);

    // Replay LDR r4,[r0] exactly; LDR does not touch APSR flags.
    replay_load(env.cpu.regs_mut(), LOADER_CALLBACK_SITE, 4, waiter_vtable);

    let frame = frame();
    let trace = &mut env.framework_state.opengles.ds_splash_trace;
    if trace.callback_logged {
        return;
    }
    trace.callback_logged = true;
    echo!(
        "[DSsplash] kind=loader-callback frame={} loader={:#x} waiter={:#x} waiter_vtable={:#x} callback_target={:#x} missing={:#04x} action=observe-replay-ldr",
        frame,
        loader,
        waiter,
        waiter_vtable,
        callback_target,
        missing
    );
}

fn handle_cache_update(env: &mut Environment) {
    let regs = *env.cpu.regs();
    let task = regs[0];
    let mut missing = 0u8;
    let finished = optional_byte(env, task.wrapping_add(0x28), &mut missing, 0x01);
    let progress = f32::from_bits(optional_word(
        env,
        task.wrapping_add(0x1c),
        &mut missing,
        0x02,
    ));

    // Replay MOV r5,r0 exactly; MOV without an S suffix does not touch flags.
    replay_load(env.cpu.regs_mut(), CACHE_UPDATE_SITE, 5, task);

    let now = Instant::now();
    let frame = frame();
    let (hits, worker) = {
        let trace = &mut env.framework_state.opengles.ds_splash_trace;
        trace.cache_hits += 1;
        let key = ((finished as u64) << 40) ^ (task as u64 >> 8);
        if !trace.cache.allow(key, now) {
            return;
        }
        (trace.cache_hits, trace.cache_worker)
    };
    let worker = worker
        .filter(|(worker_task, _)| *worker_task == task)
        .and_then(|(_, tid)| worker_view(env, tid));
    let worker_desc = match worker {
        Some(w) => format!(
            "tid={} active={} saved={} pc={:#010x} lr={:#010x} block={}",
            w.tid, w.active, w.saved_context, w.pc, w.lr, w.blocked
        ),
        None => "unset".to_string(),
    };
    echo!(
        "[DSsplash] kind=cache-update frame={} task={:#x} finished28={} progress={:.6} missing={:#04x} worker={} hits={} action=observe-replay-mov",
        frame,
        task,
        finished,
        progress,
        missing,
        worker_desc,
        hits
    );
}

fn handle_cache_complete(env: &mut Environment) {
    let regs = *env.cpu.regs();
    let task = regs[5];
    let mut missing = 0u8;
    let finished = optional_byte(env, task.wrapping_add(0x28), &mut missing, 0x01);
    let progress = f32::from_bits(optional_word(
        env,
        task.wrapping_add(0x1c),
        &mut missing,
        0x02,
    ));

    // Replay MOV r1,#0x3f800000 exactly; MOV without an S suffix does not
    // touch flags.
    replay_load(env.cpu.regs_mut(), CACHE_COMPLETE_SITE, 1, 0x3f80_0000);

    let frame = frame();
    let trace = &mut env.framework_state.opengles.ds_splash_trace;
    if trace.cache_complete_logged {
        return;
    }
    trace.cache_complete_logged = true;
    echo!(
        "[DSsplash] kind=cache-complete frame={} task={:#x} finished28={} progress={:.6} missing={:#04x} action=observe-replay-mov",
        frame,
        task,
        finished,
        progress,
        missing
    );
}

fn handle_cache_worker(env: &mut Environment) {
    let regs = *env.cpu.regs();
    let stack = regs[13];
    let mut missing = 0u8;
    let task = optional_word(env, stack.wrapping_add(0x18), &mut missing, 0x01);
    let finished = if task != 0 {
        optional_byte(env, task.wrapping_add(0x28), &mut missing, 0x02)
    } else {
        missing |= 0x02;
        0xff
    };

    // Replay ADD r5,sp,#0xB0 exactly; ADD without an S suffix does not touch
    // flags. This is the original worker entry after its stack frame setup.
    replay_load(
        env.cpu.regs_mut(),
        CACHE_WORKER_SITE,
        5,
        stack.wrapping_add(0xb0),
    );

    let frame = frame();
    let thread = env.current_thread;
    let now = Instant::now();
    let trace = &mut env.framework_state.opengles.ds_splash_trace;
    if trace.worker_hits != 0 {
        return;
    }
    trace.worker_hits += 1;
    trace.cache_worker = Some((task, thread));
    trace.phase_started = Some(now);
    echo!(
        "[DSsplash] kind=cache-worker frame={} thread={} task={:#x} finished28={} missing={:#04x} action=observe-replay-add",
        frame,
        thread,
        task,
        finished,
        missing
    );
}

fn handle_world_gate(env: &mut Environment, site: u32) {
    let regs = *env.cpu.regs();
    let current_thread = env.current_thread;
    let now = Instant::now();
    let mut missing = 0u8;

    match site {
        WORLD_RUN_ENTRY_SITE => {
            let task = regs[0];
            // Replay MOV r4,r0 exactly; MOV without S does not touch flags.
            replay_load(env.cpu.regs_mut(), site, 4, task);
            let vtable = optional_word(env, task, &mut missing, 0x01);
            let (first, started) = {
                let trace = &mut env.framework_state.opengles.ds_splash_trace;
                let first = trace.world_seen & 0x01 == 0;
                if first {
                    trace.world_seen |= 0x01;
                    trace.world_task = Some((task, current_thread));
                    trace.world_vtable = Some(vtable);
                    trace.world_started = Some(now);
                }
                (first, trace.world_started)
            };
            if !first {
                return;
            }
            echo!(
                "[DSsplash] kind=world-run-entry frame={} site={:#x} task={:#x} thread={} vtable={:#x} expected_vtable={:#x} vtable_ok={} elapsed_ms={} missing={:#04x} action=observe-replay-mov",
                frame(),
                site,
                task,
                current_thread,
                vtable,
                WORLD_TASK_VTABLE,
                vtable == WORLD_TASK_VTABLE,
                started.map_or(0, |start| now.saturating_duration_since(start).as_millis()),
                missing
            );
            return;
        }
        _ => {}
    }

    if site == WORLD_DYNTEXT_BRANCH_SITE {
        // Replay the original conditional branch exactly. The flags are the
        // CMP result already in APSR; only PC is selected, never rewritten.
        let task = regs[4];
        let valid = regs[0] != 0;
        let z = env.cpu.cpsr() & (1 << 30) != 0;
        let target = if z { 0xd31e8 } else { 0xd30bc };
        env.cpu.regs_mut()[Cpu::PC] = target;
        let (world_task, world_tid, started) = {
            let trace = &env.framework_state.opengles.ds_splash_trace;
            let Some((world_task, world_tid)) = trace.world_task else {
                return;
            };
            (world_task, world_tid, trace.world_started)
        };
        if task != world_task || current_thread != world_tid {
            return;
        }
        let vtable = optional_word(env, task, &mut missing, 0x01);
        if vtable != WORLD_TASK_VTABLE {
            return;
        }
        let first = {
            let trace = &mut env.framework_state.opengles.ds_splash_trace;
            let first = trace.world_seen & 0x40 == 0;
            trace.world_seen |= 0x40;
            first
        };
        if !first {
            return;
        }
        echo!(
            "[DSsplash] kind=world-phase frame={} site={:#x} phase=dynamictext-valid-branch task={:#x} thread={} world_tid={} vtable={:#x} valid={} branch_taken={} elapsed_ms={} action=observe-replay-branch",
            frame(),
            site,
            task,
            current_thread,
            world_tid,
            vtable,
            valid,
            z,
            started.map_or(0, |start| now.saturating_duration_since(start).as_millis())
        );
        return;
    }

    if site == WORLD_UPDATE_RENDER_ENTRY_SITE {
        let task = regs[0];
        // Replay MOV r5,r0 exactly; this is the renderer entry, not completion.
        replay_load(env.cpu.regs_mut(), site, 5, task);
        let (world_task, world_tid, started) = {
            let trace = &env.framework_state.opengles.ds_splash_trace;
            let Some((world_task, world_tid)) = trace.world_task else {
                return;
            };
            (world_task, world_tid, trace.world_started)
        };
        if task != world_task {
            return;
        }
        let vtable = optional_word(env, task, &mut missing, 0x01);
        if vtable != WORLD_TASK_VTABLE {
            return;
        }
        let flag5c = optional_byte(env, task.wrapping_add(0x5c), &mut missing, 0x02);
        let flag5d = optional_byte(env, task.wrapping_add(0x5d), &mut missing, 0x04);
        let progress = f32::from_bits(optional_word(
            env,
            task.wrapping_add(0x1c),
            &mut missing,
            0x08,
        ));
        let key = ((progress.to_bits() as u64) << 16)
            ^ ((flag5c as u64) << 8)
            ^ flag5d as u64;
        let allowed = {
            let trace = &mut env.framework_state.opengles.ds_splash_trace;
            trace.renderer.allow(key, now)
        };
        if !allowed {
            return;
        }
        echo!(
            "[DSsplash] kind=world-renderer-entry frame={} site={:#x} phase=update-render-entry task={:#x} thread={} world_tid={} same_thread={} vtable={:#x} flag5c={} flag5d={} progress={:.6} elapsed_ms={} missing={:#04x} action=observe-replay-mov",
            frame(),
            site,
            task,
            current_thread,
            world_tid,
            current_thread == world_tid,
            vtable,
            flag5c,
            flag5d,
            progress,
            started.map_or(0, |start| now.saturating_duration_since(start).as_millis()),
            missing
        );
        return;
    }

    let (task, target, value, label, bit, worker_only) = match site {
        WORLD_RWR1_RETURN_SITE => (
            regs[4],
            0,
            env.mem.required_u32(regs[Cpu::SP].wrapping_add(0x58)),
            "runwithrenderer1-return",
            0x02,
            true,
        ),
        WORLD_RWR2_RETURN_SITE => (
            regs[4],
            0,
            env.mem.required_u32(regs[Cpu::SP].wrapping_add(0x68)),
            "runwithrenderer2-return",
            0x04,
            true,
        ),
        WORLD_LOADLEVEL_RETURN_SITE => {
            let task = regs[4];
            (
                task,
                0,
                env.mem.required_u8(task.wrapping_add(0x5c)) as u32,
                "loadlevel-return",
                0x08,
                true,
            )
        }
        WORLD_INIT_HUD_SITE => (
            regs[5],
            0,
            1,
            "hud-init-returned-prestore",
            0x10,
            false,
        ),
        WORLD_UPDATE_RENDER_SITE => (
            regs[5],
            0,
            1,
            "renderer-completion-prestore",
            0x20,
            false,
        ),
        _ => return,
    };

    // Replay the original post-call LDR/LDRB or MOV exactly.
    replay_load(env.cpu.regs_mut(), site, target, value);

    let (world_task, world_tid, started) = {
        let trace = &env.framework_state.opengles.ds_splash_trace;
        let Some((world_task, world_tid)) = trace.world_task else {
            return;
        };
        (world_task, world_tid, trace.world_started)
    };
    if task != world_task {
        return;
    }
    let vtable = optional_word(env, task, &mut missing, 0x01);
    if vtable != WORLD_TASK_VTABLE {
        return;
    }
    if worker_only && current_thread != world_tid {
        return;
    }
    let flag5c = optional_byte(env, task.wrapping_add(0x5c), &mut missing, 0x02);
    let flag5d = optional_byte(env, task.wrapping_add(0x5d), &mut missing, 0x04);
    let progress = f32::from_bits(optional_word(
        env,
        task.wrapping_add(0x1c),
        &mut missing,
        0x08,
    ));
    let first = {
        let trace = &mut env.framework_state.opengles.ds_splash_trace;
        let first = trace.world_seen & bit == 0;
        trace.world_seen |= bit;
        first
    };
    if !first {
        return;
    }
    echo!(
        "[DSsplash] kind=world-phase frame={} site={:#x} phase={} task={:#x} thread={} world_tid={} same_thread={} vtable={:#x} vtable_ok={} flag5c={} flag5d={} progress={:.6} elapsed_ms={} missing={:#04x} action=observe-replay",
        frame(),
        site,
        label,
        world_task,
        current_thread,
        world_tid,
        current_thread == world_tid,
        vtable,
        vtable == WORLD_TASK_VTABLE,
        flag5c,
        flag5d,
        progress,
        started.map_or(0, |start| now.saturating_duration_since(start).as_millis()),
        missing
    );
}

fn handle_loader_phase(env: &mut Environment, site: u32) {
    let regs = *env.cpu.regs();
    let sp = regs[Cpu::SP];
    let (target, value, label, bit) = match site {
        PHASE_IMAGE2D_SITE => (
            1,
            env.mem.required_u32(sp.wrapping_add(0xd0)),
            "image2d-first-return",
            1u16 << 0,
        ),
        PHASE_SOUND_FSB_SITE => (
            1,
            env.mem.required_u32(sp.wrapping_add(0x270)),
            "sound-fsb-first-return",
            1u16 << 1,
        ),
        PHASE_SUBTITLE_SITE => (
            1,
            env.mem.required_u32(sp.wrapping_add(0x330)),
            "subtitle-first-return",
            1u16 << 2,
        ),
        PHASE_CACHE_NODE_SITE => (
            1,
            env.mem.required_u32(sp.wrapping_add(0x370)),
            "cache-node-first-return:slasher.m3g",
            1u16 << 3,
        ),
        PHASE_CACHE_IMAGE_SITE => (
            1,
            env.mem.required_u32(sp.wrapping_add(0x510)),
            "cache-image-first-return",
            1u16 << 4,
        ),
        PHASE_PARTICLE_SITE => (
            1,
            env.mem.required_u32(sp.wrapping_add(0x610)),
            "particle-first-return",
            1u16 << 5,
        ),
        PHASE_SET_PROGRESS_SITE => (
            0,
            env.mem.required_u8(regs[10].wrapping_add(0x50)) as u32,
            "set-progress-0.95",
            1u16 << 6,
        ),
        PHASE_CACHE_NODE_LAST_SITE => (
            1,
            env.mem.required_u32(sp.wrapping_add(0x4d0)),
            "cache-node-last-return:fx_linegun_mine_detonate.m3g",
            1u16 << 7,
        ),
        _ => return,
    };

    // Replay the original post-call LDR/LDRB exactly. The required typed
    // reads above happen first; LDR/LDRB never touch APSR flags.
    replay_load(env.cpu.regs_mut(), site, target, value);

    // This Run frame keeps `this` at [sp+0x18] from 0xEBF10 onward. A phase
    // only belongs to the sampled worker when the current Run `this`, recorded
    // task and current thread all agree; missing data must not mark a phase.
    let mut task_missing = 0u8;
    let run_this = optional_word(env, sp.wrapping_add(0x18), &mut task_missing, 0x01);
    if task_missing != 0 {
        return;
    }
    let now = Instant::now();
    let (task, started, first) = {
        let trace = &mut env.framework_state.opengles.ds_splash_trace;
        if !phase_belongs_to_worker(run_this, env.current_thread, trace.cache_worker) {
            return;
        }
        let first = trace.phase_seen & bit == 0;
        trace.phase_seen |= bit;
        (Some(run_this), trace.phase_started, first)
    };
    if !first {
        return;
    }
    let elapsed_ms = started.map_or(0, |start| now.saturating_duration_since(start).as_millis());
    let mut missing = 0u8;
    let progress = f32::from_bits(optional_word(
        env,
        run_this.wrapping_add(0x1c),
        &mut missing,
        0x01,
    ));
    echo!(
        "[DSsplash] kind=loader-phase frame={} site={:#x} phase={} task={:#x} thread={} elapsed_ms={} progress={:.6} missing={:#04x} action=observe-replay-ldr",
        frame(),
        site,
        label,
        task.unwrap_or(0),
        env.current_thread,
        elapsed_ms,
        progress,
        missing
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
        assert_eq!(LOADER_DRAW_SITE, 0x000d_4784);
        assert_eq!(LOADER_DRAW_LOAD, 0xe595_0034);
        assert_eq!(CACHE_READY_SITE, 0x000d_4598);
        assert_eq!(CACHE_READY_LOAD, 0xe594_0034);
        assert_eq!(LOADER_TASK_SITE, 0x000d_4718);
        assert_eq!(LOADER_TASK_LOAD, 0xe5d0_005d);
        assert_eq!(LOADER_CALLBACK_SITE, 0x000d_473c);
        assert_eq!(LOADER_CALLBACK_LOAD, 0xe590_4000);
        assert_eq!(CACHE_UPDATE_SITE, 0x000e_e9a0);
        assert_eq!(CACHE_UPDATE_MOV, 0xe1a0_5000);
        assert_eq!(CACHE_COMPLETE_SITE, 0x000e_e9d4);
        assert_eq!(CACHE_COMPLETE_MOV, 0xe3a0_15fe);
        assert_eq!(CACHE_WORKER_SITE, 0x000e_bf1c);
        assert_eq!(CACHE_WORKER_ADD, 0xe28d_50b0);
        assert_eq!(HEADPHONE_VTABLE, 0x00a8_6e68);
        assert_eq!(HEADPHONE_UPDATE_SLOT, 0x00a8_6e74);
        assert_eq!(HEADPHONE_UPDATE_FN, 0x0026_30b0);
        assert_eq!(HEADPHONE_VTABLE_DTOR, 0x0026_3dac);
        assert_eq!(STARTUP_DRAW_SITE, 0x0026_4760);
        assert_eq!(PREGAME_STARTUP_DRAW_SITE, 0x0026_43b8);
        assert_eq!(PREGAME_MENU_DRAW_SITE, 0x0026_400c);
        assert_eq!(PHASE_IMAGE2D_SITE, 0x000e_c0c0);
        assert_eq!(PHASE_SOUND_FSB_SITE, 0x000e_cebc);
        assert_eq!(PHASE_SUBTITLE_SITE, 0x000e_d3d4);
        assert_eq!(PHASE_CACHE_NODE_SITE, 0x000e_d5c0);
        assert_eq!(PHASE_CACHE_IMAGE_SITE, 0x000e_e05c);
        assert_eq!(PHASE_PARTICLE_SITE, 0x000e_e5f8);
        assert_eq!(PHASE_CACHE_NODE_LAST_SITE, 0x000e_deec);
        assert_eq!(PHASE_SET_PROGRESS_SITE, 0x000e_e900);
        assert_eq!(WORLD_RUN_ENTRY_SITE, 0x000d_3064);
        assert_eq!(WORLD_DYNTEXT_BRANCH_SITE, 0x000d_30b8);
        assert_eq!(WORLD_RWR1_RETURN_SITE, 0x000d_311c);
        assert_eq!(WORLD_RWR2_RETURN_SITE, 0x000d_31ac);
        assert_eq!(WORLD_LOADLEVEL_RETURN_SITE, 0x000d_3250);
        assert_eq!(WORLD_INIT_HUD_SITE, 0x000d_3484);
        assert_eq!(WORLD_UPDATE_RENDER_ENTRY_SITE, 0x000d_3b64);
        assert_eq!(WORLD_UPDATE_RENDER_SITE, 0x000d_3ba0);
        assert_eq!(FINGERPRINTS.len(), 44);
        assert_eq!(WORLD_TASK_VTABLE, 0x00a7_c4e8);
        assert!(FINGERPRINTS
            .iter()
            .any(|&(site, word, _)| { site == SPLASH_UPDATE_SITE && word == SPLASH_UPDATE_LOAD }));
        assert!(PATCH_SITES.contains(&SPLASH_UPDATE_SITE));
        assert!(PATCH_SITES.contains(&LAYER_UPDATE_SITE));
        assert!(PATCH_SITES.contains(&LAYER_DRAW_SITE));
        assert!(PATCH_SITES.contains(&STARTUP_DRAW_SITE));
        assert!(PATCH_SITES.contains(&PREGAME_STARTUP_DRAW_SITE));
        assert!(PATCH_SITES.contains(&PREGAME_MENU_DRAW_SITE));
        for site in [
            LOADER_DRAW_SITE,
            CACHE_READY_SITE,
            LOADER_TASK_SITE,
            LOADER_CALLBACK_SITE,
            CACHE_UPDATE_SITE,
            CACHE_COMPLETE_SITE,
            CACHE_WORKER_SITE,
            PHASE_IMAGE2D_SITE,
            PHASE_SOUND_FSB_SITE,
            PHASE_SUBTITLE_SITE,
            PHASE_CACHE_NODE_SITE,
            PHASE_CACHE_IMAGE_SITE,
            PHASE_PARTICLE_SITE,
            PHASE_CACHE_NODE_LAST_SITE,
            PHASE_SET_PROGRESS_SITE,
            WORLD_RUN_ENTRY_SITE,
            WORLD_DYNTEXT_BRANCH_SITE,
            WORLD_RWR1_RETURN_SITE,
            WORLD_RWR2_RETURN_SITE,
            WORLD_LOADLEVEL_RETURN_SITE,
            WORLD_INIT_HUD_SITE,
            WORLD_UPDATE_RENDER_ENTRY_SITE,
            WORLD_UPDATE_RENDER_SITE,
        ] {
            assert!(PATCH_SITES.contains(&site));
        }
    }

    #[test]
    fn required_reads_are_typed_zero_extending_and_replayed_as_required() {
        struct MockRequired {
            word: u32,
            byte: u8,
        }
        impl RequiredMem for MockRequired {
            fn required_u32(&self, _address: u32) -> u32 {
                self.word
            }
            fn required_u8(&self, _address: u32) -> u8 {
                self.byte
            }
        }

        let mock = MockRequired {
            word: 0x89ab_cdef,
            byte: 0x5d,
        };
        let value = mock.required_u32(0x1234_5678);
        let byte = mock.required_u8(0x1234_5678) as u32;
        let mut regs = [0x1111_1111; 16];
        replay_load(&mut regs, LOADER_DRAW_SITE, 0, value);
        replay_load(&mut regs, LOADER_TASK_SITE, 0, byte);
        assert_eq!(regs[0], byte);
        assert_eq!(value, 0x89ab_cdef);
        assert_eq!(regs[Cpu::PC], LOADER_TASK_SITE + 4);
        assert_eq!(mock.required_u8(0x1234_5678), 0x5d);
    }

    #[test]
    fn phase_attribution_requires_both_same_task_and_thread() {
        assert!(phase_belongs_to_worker(0x1234, 7, Some((0x1234, 7))));
        assert!(!phase_belongs_to_worker(0x1234, 7, Some((0x1235, 7))));
        assert!(!phase_belongs_to_worker(0x1234, 7, Some((0x1234, 8))));
        assert!(!phase_belongs_to_worker(0x1234, 7, None));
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
