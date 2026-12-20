/* This Source Code Form is subject to the Mozilla Public License, v. 2.0. */
//! Strict build-time translation for a hash-pinned ARMv7 game image.

use super::{Cpu, CpuError, CpuState};
#[cfg(all(target_os = "ios", feature = "ios-perf-3x"))]
use crate::aot_guest_hotspots::{Hotspots, GUEST_THREAD};
use crate::mem::{ConstVoidPtr, Mem, Ptr};
use std::collections::BTreeMap;
use std::ffi::c_void;
use std::ops::Bound::{Excluded, Unbounded};
use std::time::{Duration, Instant};

const ABI_VERSION: u32 = 1;
const BLOCK_ABI_VERSION: u32 = 2;
const CONTINUE: u32 = 0;
const SVC: u32 = 1;
const MEMORY_FAULT: u32 = 2;
const UNSUPPORTED: u32 = 3;
const MISSING_PC: u32 = 4;
const ARM_NOP: u32 = 0xe1a0_0000;
const ARM_BKPT: u32 = 0xe120_0070;

#[derive(Clone, Copy)]
pub struct AotContext {
    pub regs: [u32; 16],
    pub extregs: [u32; 64],
    pub cpsr: u32,
    pub fpscr: u32,
}

impl AotContext {
    pub const fn new() -> Self {
        Self {
            regs: [0; 16],
            extregs: [0; 64],
            cpsr: Cpu::CPSR_USER_MODE,
            fpscr: 0,
        }
    }
}

// Keep this layout in sync with aot_abi.h.
#[repr(C)]
struct Frame {
    regs: [u32; 16],
    extregs: [u32; 64],
    cpsr: u32,
    fpscr: u32,
    memory: *mut c_void,
    read: unsafe extern "C" fn(*mut c_void, u32, *mut u8, u32) -> u32,
    write: unsafe extern "C" fn(*mut c_void, u32, *const u8, u32) -> u32,
    ticks_left: u64,
    svc_number: u32,
    fault_encoding: u32,
    stop_before_pc: u32,
}

type Dispatch = unsafe extern "C" fn(*mut Frame, u32) -> u32;

#[repr(C)]
struct Image {
    name: *const std::ffi::c_char,
    image_base: u32,
    sha256: [u8; 32],
}

#[cfg(not(test))]
extern "C" {
    fn ds_aot_abi_version() -> u32;
    fn ds_aot_guest_sha256() -> *const u8;
    fn ds_aot_guest_image_base() -> u32;
    fn ds_aot_dependency_images(count: *mut u32) -> *const Image;
    fn ds_aot_dispatch(frame: *mut Frame, pc_and_mode: u32) -> u32;
}

#[derive(Clone, Copy)]
pub(crate) enum HostThunk {
    /// An ARM SVC whose exact address and immediate were registered by dyld.
    Service(u32),
    Return,
    ThumbNop,
    BranchTo(u32),
    Trap,
    // Original dyld stubs, verified when the loader restored the stub.
    LoadIpLiteral(u32),
    AddPcToIp,
    LoadPcFromIp,
    LoadPcFrom(u32),
    Corrupt(Option<u32>),
    /// Strict-AOT equivalent entry for the verified original
    /// `m3g::Camera::SetPerspective`. Registered only by `ds_camera_projection`
    /// after the full ten-instruction fingerprint matches; no guest byte or
    /// translated artifact is modified.
    CameraSetPerspective,
}

fn linked_abi_version() -> u32 {
    #[cfg(not(test))]
    return unsafe { ds_aot_abi_version() };
    #[cfg(test)]
    ABI_VERSION
}

pub(super) fn validate_image(loaded_sha: &[u8; 32], loaded_base: u32) -> Result<(), String> {
    #[cfg(not(test))]
    let (compiled_sha, linked_base) = unsafe { (ds_aot_guest_sha256(), ds_aot_guest_image_base()) };
    #[cfg(test)]
    static TEST_SHA: [u8; 32] = [0x33; 32];
    #[cfg(test)]
    let (compiled_sha, linked_base) = (TEST_SHA.as_ptr(), 0x1000);

    let version = linked_abi_version();
    if !matches!(version, ABI_VERSION | BLOCK_ABI_VERSION) || compiled_sha.is_null() {
        return Err(format!(
            "Strict AOT artifact has incompatible ABI {version}"
        ));
    }
    // SAFETY: the build's C ABI exports immutable storage for exactly 32 bytes.
    let compiled_sha = unsafe { &*compiled_sha.cast::<[u8; 32]>() };
    if compiled_sha != loaded_sha || linked_base != loaded_base {
        return Err(format!(
            "Strict AOT image mismatch: loaded={loaded_sha:02x?}@{loaded_base:#010x}, \
             compiled={compiled_sha:02x?}@{linked_base:#010x}"
        ));
    }
    Ok(())
}

pub(super) fn validate_dependency_images(
    loaded: impl IntoIterator<Item = (String, u32, [u8; 32])>,
) -> Result<(), String> {
    #[cfg(not(test))]
    let mut count = 0;
    #[cfg(not(test))]
    let images = unsafe { ds_aot_dependency_images(&mut count) };
    #[cfg(test)]
    let (images, count) = (std::ptr::null::<Image>(), 0);
    if count == 0 {
        return Ok(());
    }
    if count > 64 || images.is_null() {
        return Err("Strict AOT dependency image table is invalid".to_owned());
    }
    // SAFETY: the statically linked C artifact owns the complete immutable
    // table and each of its NUL-terminated image names.
    let images = unsafe { std::slice::from_raw_parts(images, count as usize) };
    let runtime: Vec<_> = loaded.into_iter().collect();
    let mut seen = std::collections::HashSet::new();
    for entry in images {
        if entry.name.is_null() {
            return Err("Strict AOT dependency image name is null".to_owned());
        }
        let name = unsafe { std::ffi::CStr::from_ptr(entry.name) }
            .to_str()
            .map_err(|_| "Strict AOT dependency image name is not UTF-8".to_owned())?;
        if name.is_empty() || name.contains(['/', '\\']) || !seen.insert(name) {
            return Err(format!(
                "Strict AOT dependency image name is invalid: {name:?}"
            ));
        }
        let mut candidates = runtime.iter().filter(|(actual, _, _)| actual == name);
        let Some((_, base, sha)) = candidates.next() else {
            return Err(format!("Strict AOT dependency is not loaded: {name}"));
        };
        if candidates.next().is_some() || *base != entry.image_base || *sha != entry.sha256 {
            return Err(format!(
                "Strict AOT dependency mismatch: {name}@{base:#010x}"
            ));
        }
    }
    Ok(())
}

#[derive(Default)]
struct AotCounters {
    native_dispatches: u64,
    native_ticks: u64,
    linker_ticks: u64,
    patch_ticks: u64,
    reads: AccessCounts,
    writes: AccessCounts,
}

#[derive(Default)]
struct AccessCounts {
    // Width order for the diagnostic row: 1, 2, 4, 8, 16, other.
    width: [u64; 6],
    failures: u64,
}

impl AccessCounts {
    fn record(&mut self, size: u32, success: u32) {
        let bucket = match size {
            1 => 0,
            2 => 1,
            4 => 2,
            8 => 3,
            16 => 4,
            _ => 5,
        };
        self.width[bucket] += 1;
        self.failures += u64::from(success == 0);
    }
}

#[derive(Default)]
struct AotProfile {
    window_start: Option<(Instant, u64)>,
    count_memory: bool,
    counters: AotCounters,
    native_pages: Option<NativePageProfile>,
}

impl AotProfile {
    fn present(&mut self, frame: u64, now: Instant) {
        let Some((start, start_frame)) = self.window_start else {
            self.window_start = Some((now, frame));
            self.counters = AotCounters::default();
            if let Some(profile) = &mut self.native_pages {
                profile.pages.clear();
            }
            return;
        };
        let elapsed = now.saturating_duration_since(start);
        if elapsed < Duration::from_secs(2) {
            return;
        }

        self.window_start = Some((now, frame));
        if self.count_memory {
            let counts = std::mem::take(&mut self.counters);
            log!(
                "[DSAOT-profile] first_frame_exclusive={start_frame} last_frame={frame} window_ms={:.3} native_dispatches={} native_ticks={} linker_ticks={} patch_ticks={} read_1_2_4_8_16_other={:?} write_1_2_4_8_16_other={:?} read_failures={} write_failures={}",
                elapsed.as_secs_f64() * 1000.0,
                counts.native_dispatches,
                counts.native_ticks,
                counts.linker_ticks,
                counts.patch_ticks,
                counts.reads.width,
                counts.writes.width,
                counts.reads.failures,
                counts.writes.failures,
            );
        }
        if let Some(profile) = &mut self.native_pages {
            profile.present(start_frame, frame);
        }
    }
}

#[derive(Default)]
struct NativePageSample {
    calls: u64,
    ticks: u64,
    wall_ns: u128,
    peak_key: u32,
    peak_ns: u128,
}

struct NativePageProfile {
    random: u32,
    pages: BTreeMap<u32, NativePageSample>,
}

impl NativePageProfile {
    const SAMPLE_MASK: u32 = 63;
    const TOP_PAGES: usize = 12;

    fn new() -> Self {
        Self {
            random: 0x9586_f924,
            pages: BTreeMap::new(),
        }
    }

    fn should_sample(&mut self) -> bool {
        // Vary the interval so regular guest loops do not align with the sampler.
        self.random ^= self.random << 13;
        self.random ^= self.random >> 17;
        self.random ^= self.random << 5;
        self.random & Self::SAMPLE_MASK == 0
    }

    fn record(&mut self, key: u32, ticks: u64, elapsed: Duration) {
        let sample = self.pages.entry(key & !0x3ff).or_default();
        let wall_ns = elapsed.as_nanos();
        sample.calls += 1;
        sample.ticks += ticks;
        sample.wall_ns += wall_ns;
        if wall_ns > sample.peak_ns {
            sample.peak_key = key;
            sample.peak_ns = wall_ns;
        }
    }

    fn present(&mut self, start_frame: u64, frame: u64) {
        let mut pages: Vec<_> = std::mem::take(&mut self.pages).into_iter().collect();
        pages.sort_unstable_by_key(|(page, sample)| (std::cmp::Reverse(sample.wall_ns), *page));
        let (calls, ticks, wall_ns) =
            pages
                .iter()
                .fold((0, 0, 0), |(calls, ticks, wall), (_, sample)| {
                    (
                        calls + sample.calls,
                        ticks + sample.ticks,
                        wall + sample.wall_ns,
                    )
                });
        log!(
            "[DSAOT-pages] first_frame_exclusive={start_frame} last_frame={frame} sample_mean_period={} page_bytes=1024 sampled_dispatches={calls} sampled_ticks={ticks} sampled_native_wall_ns={wall_ns} pages={} reported_pages={}",
            Self::SAMPLE_MASK + 1,
            pages.len(),
            pages.len().min(Self::TOP_PAGES),
        );
        for (page, sample) in pages.into_iter().take(Self::TOP_PAGES) {
            log!(
                "[DSAOT-page] last_frame={frame} page={page:#010x} sampled_dispatches={} sampled_ticks={} sampled_native_wall_ns={} peak_entry_key={:#010x} peak_native_wall_ns={}",
                sample.calls,
                sample.ticks,
                sample.wall_ns,
                sample.peak_key,
                sample.peak_ns,
            );
        }
    }
}

pub(super) struct AotCpu {
    pub context: AotContext,
    abi_version: u32,
    /// Host compatibility hooks write only a few verified ARM instructions.
    /// Static dispatch never consults unregistered guest instructions.
    arm_patches: BTreeMap<u32, u32>,
    reported_translation: bool,
    /// Local single-CPU reservation, never part of a swapped guest context.
    reservation: Option<(u32, u32)>,
    profile: Option<Box<AotProfile>>,
    #[cfg(all(target_os = "ios", feature = "ios-perf-3x"))]
    hotspots: Option<Hotspots>,
    direct_reads: bool,
    cache_boundaries: bool,
    short_copies: bool,
}

// Read once per CPU. Keep the old dispatcher and memcpy independently
// selectable for paired runs, without checking the environment per block.
fn strict_fast_path(name: &str) -> bool {
    match std::env::var(name).as_deref() {
        Ok("1") => true,
        Err(std::env::VarError::NotPresent) => cfg!(all(target_os = "ios", feature = "ios-perf-3x")),
        _ => false,
    }
}

impl AotCpu {
    pub fn new(direct_memory_access: bool) -> Self {
        let sample_pages = std::env::var("TOUCHHLE_DS_AOT_PAGE_PROFILE").as_deref() == Ok("1");
        let count_memory = std::env::var("TOUCHHLE_DS_AOT_PROFILE").as_deref() == Ok("1");
        let requested = std::env::var("TOUCHHLE_DS_AOT_DIRECT_READ").as_deref() == Ok("1");
        let direct_reads = requested && direct_memory_access;
        if requested {
            log!(
                "[DSAOT-direct-read] eligible={} direct_memory_access={} memory_profile={} page_profile={}",
                direct_reads && !count_memory,
                direct_memory_access,
                count_memory,
                sample_pages
            );
        }
        let cache_boundaries = strict_fast_path("TOUCHHLE_DS_AOT_BOUNDARY_CACHE");
        let short_copies = strict_fast_path("TOUCHHLE_DS_AOT_SHORT_COPY");
        #[cfg(all(target_os = "ios", feature = "ios-perf-3x"))]
        log!(
            "[DSAOT] cache_boundaries={} short_copies={}",
            cache_boundaries,
            short_copies && !count_memory,
        );
        Self {
            context: AotContext::new(),
            abi_version: linked_abi_version(),
            arm_patches: BTreeMap::new(),
            reported_translation: false,
            reservation: None,
            #[cfg(all(target_os = "ios", feature = "ios-perf-3x"))]
            hotspots: Hotspots::new(),
            direct_reads,
            profile: (count_memory || sample_pages).then(|| {
                Box::new(AotProfile {
                    count_memory,
                    native_pages: sample_pages.then(NativePageProfile::new),
                    ..AotProfile::default()
                })
            }),
            cache_boundaries,
            short_copies,
        }
    }

    pub fn present_profile(&mut self, frame: u64) {
        #[cfg(all(target_os = "ios", feature = "ios-perf-3x"))]
        if let Some(hotspots) = &mut self.hotspots {
            if !hotspots.present(frame, Instant::now()) {
                self.hotspots = None;
            }
        }
        if let Some(profile) = &mut self.profile {
            profile.present(frame, Instant::now());
        }
    }

    #[cfg(all(target_os = "ios", feature = "ios-perf-3x"))]
    pub fn flush_hotspots_at_strict_stop(&mut self) {
        if let Some(hotspots) = &mut self.hotspots {
            hotspots.flush(Instant::now());
        }
    }

    pub fn clear_exclusive_monitor(&mut self) {
        self.reservation = None;
    }

    pub fn note_host_arm_patch(&mut self, address: u32, instruction: u32) {
        let simple_patch = matches!(instruction, ARM_NOP | ARM_BKPT);
        #[cfg(any(target_os = "ios", test))]
        let simple_patch =
            simple_patch || crate::ds_subtitle_policy::aot_skip_target(address, instruction).is_some();
        if simple_patch {
            self.arm_patches.insert(address, instruction);
        } else {
            // Restoring the original instruction resumes its compiled code.
            self.arm_patches.remove(&address);
        }
    }

    pub fn run(
        &mut self,
        mem: &mut Mem,
        ticks: Option<&mut u64>,
        host_thunk: impl Fn(&Mem, u32) -> Option<HostThunk>,
        next_host_boundary: impl Fn(u32) -> Option<u32>,
    ) -> CpuState {
        self.run_for_guest_thread(mem, ticks, host_thunk, next_host_boundary, None)
    }

    pub fn run_for_guest_thread(
        &mut self,
        mem: &mut Mem,
        ticks: Option<&mut u64>,
        host_thunk: impl Fn(&Mem, u32) -> Option<HostThunk>,
        next_host_boundary: impl Fn(u32) -> Option<u32>,
        _guest_thread: Option<usize>,
    ) -> CpuState {
        #[cfg(not(test))]
        let dispatch = ds_aot_dispatch;
        #[cfg(test)]
        let dispatch = test_dispatch;

        #[cfg(all(target_os = "ios", feature = "ios-perf-3x"))]
        if _guest_thread == Some(GUEST_THREAD) && self.hotspots.is_some() {
            return self.run_profiled::<true>(mem, ticks, host_thunk, next_host_boundary, dispatch);
        }
        self.run_profiled::<false>(mem, ticks, host_thunk, next_host_boundary, dispatch)
    }

    fn run_profiled<const HOTSPOTS: bool>(
        &mut self,
        mem: &mut Mem,
        ticks: Option<&mut u64>,
        host_thunk: impl Fn(&Mem, u32) -> Option<HostThunk>,
        next_host_boundary: impl Fn(u32) -> Option<u32>,
        dispatch: Dispatch,
    ) -> CpuState {
        match self
            .profile
            .as_ref()
            .map(|profile| (profile.count_memory, profile.native_pages.is_some()))
        {
            Some((true, true)) => {
                self.run_with::<true, true, HOTSPOTS>(mem, ticks, host_thunk, next_host_boundary, dispatch)
            }
            Some((true, false)) => {
                self.run_with::<true, false, HOTSPOTS>(mem, ticks, host_thunk, next_host_boundary, dispatch)
            }
            Some((false, true)) => {
                self.run_with::<false, true, HOTSPOTS>(mem, ticks, host_thunk, next_host_boundary, dispatch)
            }
            _ => {
                self.run_with::<false, false, HOTSPOTS>(mem, ticks, host_thunk, next_host_boundary, dispatch)
            }
        }
    }

    fn run_with<const COUNT: bool, const PAGES: bool, const HOTSPOTS: bool>(
        &mut self,
        mem: &mut Mem,
        ticks: Option<&mut u64>,
        host_thunk: impl Fn(&Mem, u32) -> Option<HostThunk>,
        next_host_boundary: impl Fn(u32) -> Option<u32>,
        dispatch: Dispatch,
    ) -> CpuState {
        let budget = ticks.as_ref().map_or(1, |value| **value);
        let mut frame = Frame {
            regs: self.context.regs,
            extregs: self.context.extregs,
            cpsr: self.context.cpsr,
            fpscr: self.context.fpscr,
            memory: std::ptr::null_mut(),
            read: if COUNT {
                read_memory_counted
            } else if self.short_copies {
                read_memory::<true>
            } else {
                read_memory::<false>
            },
            write: if COUNT {
                write_memory_counted
            } else if self.short_copies {
                write_memory::<true>
            } else {
                write_memory::<false>
            },
            ticks_left: budget,
            svc_number: 0,
            fault_encoding: 0,
            stop_before_pc: u32::MAX,
        };

        let cache_boundaries = self.cache_boundaries && self.abi_version == BLOCK_ABI_VERSION;
        let mut checked_guest_span: Option<(u32, u32)> = None;
        let result = loop {
            if frame.ticks_left == 0 {
                break CpuState::Normal;
            }
            let pc = frame.regs[Cpu::PC];
            let thumb = frame.cpsr & Cpu::CPSR_THUMB != 0;
            let alignment_mask = if thumb { 1 } else { 3 };
            if pc & alignment_mask != 0 {
                break fault(pc, thumb, None, "misaligned entry address");
            }
            let key = pc | u32::from(thumb);
            if let Some((_, stop)) = checked_guest_span.filter(|&(start_key, stop)| {
                pc < stop && (pc > (start_key & !1) || key == start_key)
            }) {
                frame.stop_before_pc = stop;
            } else {
                if let Some(thunk) = host_thunk(mem, key) {
                    let before = frame.ticks_left;
                    let state = run_host_thunk(&mut frame, mem, pc, thumb, thunk);
                    if COUNT {
                        self.profile.as_mut().unwrap().counters.linker_ticks +=
                            before - frame.ticks_left;
                    }
                    match state {
                        CpuState::Normal => continue,
                        exit => break exit,
                    }
                }
                if !thumb {
                    if let Some(&instruction) = self.arm_patches.get(&pc) {
                        if read_word(mem, pc) != Some(instruction) {
                            break fault(pc, false, read_word(mem, pc), "host ARM patch differs");
                        }
                        let next = pc.wrapping_add(4);
                        #[cfg(any(target_os = "ios", test))]
                        let next = crate::ds_subtitle_policy::aot_skip_target(pc, instruction)
                            .unwrap_or(next);
                        frame.regs[Cpu::PC] = next;
                        frame.ticks_left -= 1;
                        if COUNT {
                            self.profile.as_mut().unwrap().counters.patch_ticks += 1;
                        }
                        if instruction == ARM_BKPT {
                            break CpuState::Error(CpuError::Breakpoint);
                        }
                        continue;
                    }
                }
                if self.abi_version == BLOCK_ABI_VERSION {
                    // Only this exact key was checked at the lower address.
                    // Both ISA modes are known clear strictly inside the span.
                    // Dyld and patch registrations cannot change during this
                    // invocation, which ends before guest HLE runs.
                    let patch = self
                        .arm_patches
                        .range((Excluded(pc), Unbounded))
                        .next()
                        .map(|(&address, _)| address);
                    frame.stop_before_pc = patch
                        .into_iter()
                        .chain(next_host_boundary(pc))
                        .min()
                        .unwrap_or(u32::MAX);
                    if cache_boundaries {
                        checked_guest_span = Some((key, frame.stop_before_pc));
                    }
                }
            }
            let before = frame.ticks_left;
            frame.svc_number = 0;
            frame.fault_encoding = 0;
            // A fresh pointer borrow covers only the synchronous native call.
            // The callbacks finish before the Rust dispatch loop reuses Mem.
            let bridge = MemoryBridge {
                mem,
                reservation: &mut self.reservation,
                direct_reads: self.direct_reads && !COUNT,
            };
            let page_sample = PAGES
                && self
                    .profile
                    .as_mut()
                    .unwrap()
                    .native_pages
                    .as_mut()
                    .unwrap()
                    .should_sample();
            #[cfg(all(target_os = "ios", feature = "ios-perf-3x"))]
            let hotspot_sample = HOTSPOTS && self.hotspots.as_mut().unwrap().should_sample();
            #[cfg(not(all(target_os = "ios", feature = "ios-perf-3x")))]
            let hotspot_sample = false;
            #[cfg(all(target_os = "ios", feature = "ios-perf-3x"))]
            let return_key = if hotspot_sample { frame.regs[Cpu::LR] } else { 0 };
            let start = (page_sample || hotspot_sample).then(Instant::now);
            let status = if COUNT {
                let mut memory = CountedMemoryBridge {
                    base: bridge,
                    counters: &mut self.profile.as_mut().unwrap().counters,
                };
                frame.memory = std::ptr::from_mut(&mut memory).cast();
                let status = unsafe { dispatch(&mut frame, key) };
                frame.memory = std::ptr::null_mut();
                memory.counters.native_dispatches += 1;
                memory.counters.native_ticks += before.saturating_sub(frame.ticks_left);
                status
            } else {
                let mut memory = bridge;
                frame.memory = std::ptr::from_mut(&mut memory).cast();
                let status = unsafe { dispatch(&mut frame, key) };
                frame.memory = std::ptr::null_mut();
                status
            };
            if let Some(start) = start {
                let elapsed = start.elapsed();
                let ticks = before.saturating_sub(frame.ticks_left);
                if page_sample {
                    let pages = self.profile.as_mut().unwrap().native_pages.as_mut().unwrap();
                    pages.record(key, ticks, elapsed);
                }
                #[cfg(all(target_os = "ios", feature = "ios-perf-3x"))]
                if hotspot_sample && ticks != 0 {
                    self.hotspots.as_mut().unwrap().record(key, return_key, ticks, elapsed);
                }
            }
            if frame.ticks_left > before {
                frame.ticks_left = before;
                break fault(pc, thumb, None, "native dispatch increased its tick budget");
            }
            match status {
                CONTINUE if frame.ticks_left < before => {
                    #[cfg(all(target_os = "ios", feature = "ios-perf-3x"))]
                    if key == 0x0016_d42c {
                        log_once!("[DSAOT] dispatched Chapter 3 ARM case 0x0016d42c");
                    }
                    if !self.reported_translation {
                        self.reported_translation = true;
                        log!("[DSAOT] first statically translated instructions completed: pc={pc:#010x} thumb={thumb}");
                    }
                }
                CONTINUE => break fault(pc, thumb, None, "native dispatch made no progress"),
                SVC => {
                    // Runtime HLE SVCs must originate in an explicitly
                    // registered thunk, never an arbitrary instruction site.
                    frame.regs[Cpu::PC] = pc;
                    break fault(
                        pc,
                        thumb,
                        None,
                        "guest service is not a registered HLE thunk",
                    );
                }
                MEMORY_FAULT | UNSUPPORTED => {
                    let (pc, thumb) = (frame.regs[Cpu::PC], frame.cpsr & Cpu::CPSR_THUMB != 0);
                    let reason = if status == MEMORY_FAULT {
                        "guest memory access failed"
                    } else {
                        "instruction was not translated"
                    };
                    break fault(pc, thumb, Some(frame.fault_encoding), reason);
                }
                MISSING_PC => {
                    break fault(
                        pc,
                        thumb,
                        instruction_word(mem, pc, thumb),
                        "no translated entry",
                    );
                }
                _ => break fault(pc, thumb, None, "unexpected native dispatch result"),
            }
        };
        self.context = AotContext {
            regs: frame.regs,
            extregs: frame.extregs,
            cpsr: frame.cpsr,
            fpscr: frame.fpscr,
        };
        if let Some(ticks) = ticks {
            *ticks = frame.ticks_left;
        }
        result
    }
}

fn fault(pc: u32, thumb: bool, encoding: Option<u32>, reason: &'static str) -> CpuState {
    CpuState::Error(CpuError::AotStrictFault {
        pc,
        thumb,
        encoding,
        reason,
    })
}

pub(crate) fn read_word(mem: &Mem, address: u32) -> Option<u32> {
    let bytes = mem.get_bytes_fallible(ConstVoidPtr::from_bits(address), 4)?;
    Some(u32::from_le_bytes(bytes.try_into().ok()?))
}

pub(crate) fn read_halfword(mem: &Mem, address: u32) -> Option<u16> {
    let bytes = mem.get_bytes_fallible(ConstVoidPtr::from_bits(address), 2)?;
    Some(u16::from_le_bytes(bytes.try_into().ok()?))
}

fn instruction_word(mem: &Mem, address: u32, thumb: bool) -> Option<u32> {
    if !thumb {
        return read_word(mem, address);
    }
    let first = read_halfword(mem, address)?;
    if (first >> 11) >= 0b11101 {
        let next = address.checked_add(2)?;
        let second = read_halfword(mem, next)?;
        Some((u32::from(first) << 16) | u32::from(second))
    } else {
        Some(u32::from(first))
    }
}

fn run_host_thunk(
    frame: &mut Frame,
    mem: &mut Mem,
    pc: u32,
    thumb: bool,
    thunk: HostThunk,
) -> CpuState {
    match thunk {
        HostThunk::Service(service) => {
            frame.ticks_left -= 1;
            frame.regs[Cpu::PC] = pc.wrapping_add(4);
            return CpuState::Svc(service);
        }
        HostThunk::Return => {
            frame.ticks_left -= 1;
            let target = frame.regs[Cpu::LR];
            branch(frame, target);
        }
        HostThunk::ThumbNop => {
            frame.regs[Cpu::PC] = pc.wrapping_add(2);
            frame.ticks_left -= 1;
        }
        HostThunk::BranchTo(target) => {
            branch(frame, target);
            frame.ticks_left -= 1;
        }
        HostThunk::Trap => {
            return fault(
                pc,
                thumb,
                instruction_word(mem, pc, thumb),
                "host linker trap",
            );
        }
        HostThunk::LoadIpLiteral(pointer) => {
            let Some(value) = read_word(mem, pointer) else {
                return fault(pc, false, None, "linker literal is unreadable");
            };
            frame.regs[12] = value;
            frame.regs[Cpu::PC] = pc.wrapping_add(4);
            frame.ticks_left -= 1;
        }
        HostThunk::AddPcToIp => {
            frame.regs[12] = frame.regs[12].wrapping_add(pc.wrapping_add(8));
            frame.regs[Cpu::PC] = pc.wrapping_add(4);
            frame.ticks_left -= 1;
        }
        HostThunk::LoadPcFromIp | HostThunk::LoadPcFrom(_) => {
            let pointer = match thunk {
                HostThunk::LoadPcFrom(pointer) => pointer,
                _ => frame.regs[12],
            };
            let Some(target) = read_word(mem, pointer) else {
                return fault(pc, false, None, "linked symbol pointer is unreadable");
            };
            branch(frame, target);
            frame.ticks_left -= 1;
        }
        HostThunk::CameraSetPerspective => {
            frame.ticks_left -= 1;
            if !crate::ds_camera_projection::aot_set_perspective(&mut frame.regs, mem) {
                return fault(
                    pc,
                    thumb,
                    instruction_word(mem, pc, thumb),
                    "camera equivalent entry failed",
                );
            }
            let target = frame.regs[Cpu::LR];
            branch(frame, target);
        }
        HostThunk::Corrupt(encoding) => {
            return fault(pc, thumb, encoding, "registered linker thunk differs");
        }
    }
    CpuState::Normal
}

fn branch(frame: &mut Frame, target: u32) {
    let thumb = target & 1 != 0;
    frame.cpsr = (frame.cpsr & !Cpu::CPSR_THUMB) | (u32::from(thumb) * Cpu::CPSR_THUMB);
    frame.regs[Cpu::PC] = if thumb { target & !1 } else { target & !3 };
}

// The pointer is opaque to generated code and valid only while its block runs.
struct MemoryBridge<'a> {
    mem: &'a mut Mem,
    reservation: &'a mut Option<(u32, u32)>,
    direct_reads: bool,
}

// The exclusive monitor functions still see the base MemoryBridge at
// offset zero. Only counted callbacks downcast to the larger bridge.
#[repr(C)]
struct CountedMemoryBridge<'a> {
    base: MemoryBridge<'a>,
    counters: &'a mut AotCounters,
}

/// Lend the contiguous guest arena to one generated native page.
///
/// The page may read within the returned lower bound and the 4 GiB arena.
/// It must discard the view when the synchronous dispatch ends. A native
/// path that executes a write or exclusive operation must stop using the
/// view and return to Rust before issuing any subsequent direct read.
///
/// # Safety
///
/// Non-null inputs must point to the invoking dispatch's live memory bridge
/// and a writable native `u32`, respectively. The caller must keep both
/// pointers within this synchronous dispatch and obey the view rules above.
#[no_mangle]
pub unsafe extern "C" fn ds_aot_direct_read_view(
    memory: *mut c_void,
    first_readable: *mut u32,
) -> *const u8 {
    let Some(bridge) = (unsafe { memory.cast::<MemoryBridge<'_>>().as_ref() }) else {
        return std::ptr::null();
    };
    if !bridge.direct_reads || first_readable.is_null() {
        return std::ptr::null();
    }
    // This is a copy of the allocator's original pointer. Taking a shared
    // reference to Mem's metadata does not borrow its pointed-to allocation.
    unsafe { first_readable.write(bridge.mem.null_segment_size()) };
    bridge.mem.aot_read_base()
}

unsafe extern "C" fn read_memory_counted(
    memory: *mut c_void,
    address: u32,
    dst: *mut u8,
    size: u32,
) -> u32 {
    let Some(memory) = (unsafe { memory.cast::<CountedMemoryBridge<'_>>().as_mut() }) else {
        return u32::from(size == 0);
    };
    let result = unsafe {
        read_memory::<false>(
            std::ptr::from_mut(&mut memory.base).cast(),
            address,
            dst,
            size,
        )
    };
    memory.counters.reads.record(size, result);
    result
}

unsafe extern "C" fn write_memory_counted(
    memory: *mut c_void,
    address: u32,
    src: *const u8,
    size: u32,
) -> u32 {
    let Some(memory) = (unsafe { memory.cast::<CountedMemoryBridge<'_>>().as_mut() }) else {
        return u32::from(size == 0);
    };
    let result = unsafe {
        write_memory::<false>(
            std::ptr::from_mut(&mut memory.base).cast(),
            address,
            src,
            size,
        )
    };
    memory.counters.writes.record(size, result);
    result
}

fn valid_exclusive_width(size: u32) -> bool {
    matches!(size, 1 | 2 | 4 | 8)
}

#[no_mangle]
pub unsafe extern "C" fn ds_aot_exclusive_set(memory: *mut c_void, address: u32, size: u32) {
    if let Some(bridge) = unsafe { memory.cast::<MemoryBridge<'_>>().as_mut() } {
        *bridge.reservation = valid_exclusive_width(size).then_some((address, size));
    }
}

#[no_mangle]
pub unsafe extern "C" fn ds_aot_exclusive_test_clear(
    memory: *mut c_void,
    address: u32,
    size: u32,
) -> u32 {
    let Some(bridge) = (unsafe { memory.cast::<MemoryBridge<'_>>().as_mut() }) else {
        return 0;
    };
    u32::from(bridge.reservation.take() == Some((address, size)))
}

#[no_mangle]
pub unsafe extern "C" fn ds_aot_exclusive_clear(memory: *mut c_void) {
    if let Some(bridge) = unsafe { memory.cast::<MemoryBridge<'_>>().as_mut() } {
        *bridge.reservation = None;
    }
}

#[no_mangle]
pub unsafe extern "C" fn ds_aot_exclusive_validate_arm(
    memory: *mut c_void,
    address: u32,
    size: u32,
) -> u32 {
    let Some(bridge) = (unsafe { memory.cast::<MemoryBridge<'_>>().as_mut() }) else {
        return 0;
    };
    if !valid_exclusive_width(size)
        || address < bridge.mem.null_segment_size()
        || address & (size - 1) != 0
    {
        *bridge.reservation = None;
        return 0;
    }
    1
}

// The generator supplies local native buffers, never pointers into guest memory.
// AOT loads/stores usually cross the C callback ABI one word at a time.
// Use byte pointers even for constant sizes: neither end has to be aligned.
// Both callbacks first validate the entire transfer, including the null stub.
#[inline(always)]
unsafe fn copy_transfer<const SHORT: bool>(src: *const u8, dst: *mut u8, len: usize) {
    use std::ptr::copy_nonoverlapping as copy;
    unsafe {
        if SHORT {
            match len {
                4 => return copy(src, dst, 4),
                1 => return copy(src, dst, 1),
                2 => return copy(src, dst, 2),
                8 => return copy(src, dst, 8),
                16 => return copy(src, dst, 16),
                _ => {}
            }
        }
        copy(src, dst, len);
    }
}

unsafe extern "C" fn read_memory<const SHORT: bool>(
    memory: *mut c_void,
    address: u32,
    dst: *mut u8,
    size: u32,
) -> u32 {
    if size == 0 {
        return 1;
    }
    if memory.is_null() || dst.is_null() {
        return 0;
    }
    let bridge = unsafe { &*memory.cast::<MemoryBridge<'_>>() };
    let mem = &*bridge.mem;
    let Some(bytes) = mem.get_bytes_fallible(ConstVoidPtr::from_bits(address), size) else {
        return 0;
    };
    if bytes.len() != size as usize {
        return 0;
    }
    unsafe { copy_transfer::<SHORT>(bytes.as_ptr(), dst, bytes.len()) };
    1
}

unsafe extern "C" fn write_memory<const SHORT: bool>(
    memory: *mut c_void,
    address: u32,
    src: *const u8,
    size: u32,
) -> u32 {
    if size == 0 {
        return 1;
    }
    if memory.is_null() || src.is_null() {
        return 0;
    }
    let bridge = unsafe { &mut *memory.cast::<MemoryBridge<'_>>() };
    let mem = &mut *bridge.mem;
    let dst = if address < mem.null_segment_size() {
        // Preserve the established HLE data-write sink while rejecting
        // requests that would cross the backing page.
        if size > crate::mem::PAGE_SIZE - (address % crate::mem::PAGE_SIZE) {
            return 0;
        }
        mem.bytes_at_mut(Ptr::from_bits(address), size)
    } else {
        let Some(bytes) = mem.get_bytes_fallible_mut(Ptr::from_bits(address), size) else {
            return 0;
        };
        bytes
    };
    if dst.len() != size as usize {
        return 0;
    }
    unsafe { copy_transfer::<SHORT>(src, dst.as_mut_ptr(), dst.len()) };
    1
}

#[cfg(test)]
unsafe extern "C" fn test_dispatch(frame: *mut Frame, key: u32) -> u32 {
    let frame = unsafe { &mut *frame };
    match key {
        0x1000 => {
            frame.regs[Cpu::PC] = 0x1004;
            frame.ticks_left -= 1;
            CONTINUE
        }
        0x1005 => {
            frame.regs[Cpu::PC] = 0x1006;
            frame.ticks_left -= 1;
            CONTINUE
        }
        0x1008 => {
            frame.svc_number = 2;
            frame.ticks_left -= 1;
            SVC
        }
        0x100c => CONTINUE,
        0x6000 => {
            let mut bytes = [0_u8; 4];
            let address = frame.regs[1];
            if unsafe { (frame.read)(frame.memory, address, bytes.as_mut_ptr(), 4) } == 0 {
                return MEMORY_FAULT;
            }
            frame.regs[0] = u32::from_le_bytes(bytes);
            unsafe { ds_aot_exclusive_set(frame.memory, address, 4) };
            frame.regs[Cpu::PC] = 0x6004;
            frame.ticks_left -= 1;
            CONTINUE
        }
        0x6004 => {
            let address = frame.regs[1];
            let matches = unsafe { ds_aot_exclusive_test_clear(frame.memory, address, 4) };
            if matches != 0 {
                let bytes = frame.regs[2].to_le_bytes();
                if unsafe { (frame.write)(frame.memory, address, bytes.as_ptr(), 4) } == 0 {
                    return MEMORY_FAULT;
                }
            }
            frame.regs[0] = 1 - matches;
            frame.regs[Cpu::PC] = 0x6008;
            frame.ticks_left -= 1;
            CONTINUE
        }
        _ => MISSING_PC,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn direct_view_has_the_arena_bounds_and_a_counted_fallback() {
        let mut mem = Mem::new();
        mem.set_null_segment_size(0x1000);
        mem.bytes_at_mut(Ptr::from_bits(0x1001), 2)
            .copy_from_slice(&[0x31, 0x72]);
        mem.bytes_at_mut(Ptr::from_bits(u32::MAX), 1)[0] = 0xc3;
        let mut reservation = None;
        let mut memory = MemoryBridge {
            mem: &mut mem,
            reservation: &mut reservation,
            direct_reads: true,
        };
        let mut first = 0;
        let pointer = std::ptr::from_mut(&mut memory).cast();
        unsafe {
            let base = ds_aot_direct_read_view(pointer, &mut first);
            assert_eq!(first, 0x1000);
            assert_eq!(base.add(0x1001).cast::<[u8; 2]>().read(), [0x31, 0x72]);
            assert_eq!(*base.add(u32::MAX as usize), 0xc3);
            let mut bytes = [0xff; 4];
            assert_eq!(read_memory::<false>(pointer, 3, bytes.as_mut_ptr(), 4), 1);
            assert_eq!(bytes, [0; 4]);
            assert_eq!(read_memory::<false>(pointer, 0x0fff, bytes.as_mut_ptr(), 4), 0);
            assert_eq!(read_memory::<false>(pointer, u32::MAX, bytes.as_mut_ptr(), 2), 0);
        }
        memory.direct_reads = false;
        let mut counters = AotCounters::default();
        let mut counted = CountedMemoryBridge {
            base: memory,
            counters: &mut counters,
        };
        let pointer = std::ptr::from_mut(&mut counted).cast();
        unsafe {
            assert!(ds_aot_direct_read_view(pointer, &mut first).is_null());
            let mut bytes = [0; 2];
            assert_eq!(read_memory_counted(pointer, 0x1001, bytes.as_mut_ptr(), 2), 1);
            assert_eq!(bytes, [0x31, 0x72]);
        }
        assert_eq!(counters.reads.width[1], 1);
    }

    #[test]
    fn direct_reads_allow_page_sampling_without_bypassing_counted_memory() {
        unsafe extern "C" fn probe(frame: *mut Frame, key: u32) -> u32 {
            let frame = unsafe { &mut *frame };
            let mut floor = 0;
            let base = unsafe { ds_aot_direct_read_view(frame.memory, &mut floor) };
            frame.regs[0] = u32::from(!base.is_null());
            if base.is_null() {
                let mut byte = 0;
                assert_eq!(unsafe { (frame.read)(frame.memory, 0x2000, &mut byte, 1) }, 1);
            }
            frame.regs[Cpu::PC] = key + 4;
            frame.ticks_left -= 1;
            CONTINUE
        }

        fn run<const COUNT: bool, const PAGES: bool>(direct_reads: bool) {
            let mut cpu = AotCpu::new(false);
            cpu.direct_reads = direct_reads;
            cpu.profile = Some(Box::new(AotProfile {
                count_memory: COUNT,
                native_pages: PAGES.then(NativePageProfile::new),
                ..AotProfile::default()
            }));
            cpu.context.regs[Cpu::PC] = 0x1000;
            let mut mem = Mem::new();
            assert_eq!(
                cpu.run_with::<COUNT, PAGES, false>(&mut mem, None, |_, _| None, |_| None, probe),
                CpuState::Normal
            );
            assert_eq!(cpu.context.regs[0], u32::from(direct_reads && !COUNT));
            assert_eq!(
                cpu.profile.unwrap().counters.reads.width[0],
                u64::from(COUNT)
            );
        }

        run::<false, true>(true);
        run::<true, true>(true);
        run::<false, true>(false);
    }

    #[test]
    fn exclusive_pair_matches_by_address_and_size_and_is_consumed() {
        let mut memory = Mem::new();
        let mut reserve = None;
        let mut bridge = MemoryBridge {
            mem: &mut memory,
            reservation: &mut reserve,
            direct_reads: false,
        };
        let pointer = std::ptr::from_mut(&mut bridge).cast();
        unsafe {
            for width in [1, 2, 4, 8] {
                ds_aot_exclusive_set(pointer, 0x4000, width);
                assert_eq!(ds_aot_exclusive_test_clear(pointer, 0x4000, width), 1);
                assert_eq!(ds_aot_exclusive_test_clear(pointer, 0x4000, width), 0);
            }
            ds_aot_exclusive_set(pointer, 0x4000, 4);
            assert_eq!(ds_aot_exclusive_test_clear(pointer, 0x4000, 2), 0);
            assert_eq!(ds_aot_exclusive_test_clear(pointer, 0x4000, 4), 0);
            ds_aot_exclusive_set(pointer, 0x4000, 4);
            assert_eq!(ds_aot_exclusive_test_clear(pointer, 0x4004, 4), 0);
            assert_eq!(ds_aot_exclusive_test_clear(pointer, 0x4000, 4), 0);
            ds_aot_exclusive_set(pointer, 0x4000, 4);
            ds_aot_exclusive_clear(pointer);
            assert_eq!(ds_aot_exclusive_test_clear(pointer, 0x4000, 4), 0);
        }
    }

    #[test]
    fn a32_rejected_exclusive_address_clears_reservation() {
        let mut memory = Mem::new();
        memory.set_null_segment_size(0x1000);
        let mut reserve = None;
        let mut bridge = MemoryBridge {
            mem: &mut memory,
            reservation: &mut reserve,
            direct_reads: false,
        };
        let pointer = std::ptr::from_mut(&mut bridge).cast();
        unsafe {
            ds_aot_exclusive_set(pointer, 0x4000, 4);
            assert_eq!(ds_aot_exclusive_validate_arm(pointer, 0x4000, 4), 1);
            assert_eq!(ds_aot_exclusive_test_clear(pointer, 0x4000, 4), 1);
            for rejected in [0x10, 0x4001] {
                ds_aot_exclusive_set(pointer, 0x4000, 4);
                assert_eq!(ds_aot_exclusive_validate_arm(pointer, rejected, 4), 0);
                assert_eq!(ds_aot_exclusive_test_clear(pointer, 0x4000, 4), 0);
            }
        }
    }

    #[test]
    fn bridge_keeps_null_sink_and_partial_range_checks() {
        let mut memory = Mem::new();
        memory.set_null_segment_size(0x1000);
        let mut reserve = None;
        let mut bridge = MemoryBridge {
            mem: &mut memory,
            reservation: &mut reserve,
            direct_reads: false,
        };
        let pointer = std::ptr::from_mut(&mut bridge).cast();
        let payload = [0xc0, 0xde, 0x12, 0x34];
        let mut out = [0xff_u8; 4];
        unsafe {
            assert_eq!(write_memory::<false>(pointer, 3, payload.as_ptr(), 4), 1);
            assert_eq!(read_memory::<false>(pointer, 3, out.as_mut_ptr(), 4), 1);
            assert_eq!(
                out, [0; 4],
                "NULL-region writes must not alter the read stub"
            );
            ds_aot_exclusive_set(pointer, 0x0fff, 4);
            assert_eq!(ds_aot_exclusive_test_clear(pointer, 0x0fff, 4), 1);
            assert_eq!(write_memory::<false>(pointer, 0x0fff, payload.as_ptr(), 4), 0);
            assert_eq!(ds_aot_exclusive_test_clear(pointer, 0x0fff, 4), 0);
            out.fill(0xa5);
            assert_eq!(read_memory::<false>(pointer, 0x0fff, out.as_mut_ptr(), 4), 0);
            assert_eq!(out, [0xa5; 4]);
        }
    }

    #[test]
    fn translated_exclusive_pair_does_not_survive_context_switch() {
        let mut cpu = Cpu::new(None);
        let mut memory = Mem::new();
        memory
            .bytes_at_mut(Ptr::from_bits(0x3000), 4)
            .copy_from_slice(&0x1234_5678_u32.to_le_bytes());
        cpu.regs_mut()[Cpu::PC] = 0x6000;
        cpu.regs_mut()[1] = 0x3000;
        cpu.regs_mut()[2] = 0xaabb_ccdd;
        assert_eq!(cpu.run_or_step(&mut memory, None), CpuState::Normal);
        assert_eq!(cpu.regs()[0], 0x1234_5678);
        assert_eq!(cpu.run_or_step(&mut memory, None), CpuState::Normal);
        assert_eq!(cpu.regs()[0], 0);
        assert_eq!(read_word(&memory, 0x3000), Some(0xaabb_ccdd));
        cpu.regs_mut()[Cpu::PC] = 0x6000;
        cpu.regs_mut()[2] = 0x0102_0304;
        assert_eq!(cpu.run_or_step(&mut memory, None), CpuState::Normal);
        let mut second = super::super::CpuContext::new();
        cpu.swap_context(&mut second);
        cpu.swap_context(&mut second);
        assert_eq!(cpu.run_or_step(&mut memory, None), CpuState::Normal);
        assert_eq!(cpu.regs()[0], 1);
        assert_eq!(read_word(&memory, 0x3000), Some(0xaabb_ccdd));
    }

    #[test]
    fn page_profile_samples_and_buckets_without_changing_guest_dispatch() {
        let mut pages = NativePageProfile::new();
        let hits = (0..65_536).filter(|_| pages.should_sample()).count();
        assert!((900..1150).contains(&hits));

        pages.record(0x6001, 7, Duration::from_nanos(45));
        pages.record(0x63fc, 9, Duration::from_nanos(65));
        pages.record(0x6400, 1, Duration::from_nanos(120));
        let page = &pages.pages[&0x6000];
        assert_eq!((page.calls, page.ticks, page.wall_ns), (2, 16, 110));
        assert_eq!((page.peak_key, page.peak_ns), (0x63fc, 65));
        assert_eq!(pages.pages.len(), 2);

        // Arrange for the very first translated call to be sampled.
        let random = (1..2048)
            .find(|&seed| {
                pages.random = seed;
                pages.should_sample()
            })
            .unwrap();
        pages.random = random;
        let mut cpu = AotCpu::new(false);
        cpu.profile = Some(Box::new(AotProfile {
            native_pages: Some(pages),
            ..AotProfile::default()
        }));
        let mut memory = Mem::new();
        cpu.context.regs[Cpu::PC] = 0x1000;
        assert_eq!(
            cpu.run(&mut memory, None, |_, _| None, |_| None),
            CpuState::Normal
        );
        assert_eq!(cpu.context.regs[Cpu::PC], 0x1004);
        let profile = cpu.profile.as_ref().unwrap();
        assert_eq!(profile.counters.native_ticks, 0);
        let sample = &profile.native_pages.as_ref().unwrap().pages[&0x1000];
        assert_eq!((sample.calls, sample.ticks), (1, 1));
    }

    #[test]
    fn counted_bridge_retains_exclusives_and_counts_failure_without_retiring() {
        let mut cpu = AotCpu::new(false);
        cpu.profile = Some(Box::new(AotProfile {
            count_memory: true,
            ..AotProfile::default()
        }));
        let mut memory = Mem::new();
        cpu.context.regs[Cpu::PC] = 0x6000;
        cpu.context.regs[1] = 0x3000;
        cpu.context.regs[2] = 0x1122_3344;
        let mut budget = 2;
        assert_eq!(
            cpu.run(&mut memory, Some(&mut budget), |_, _| None, |_| None),
            CpuState::Normal
        );
        assert_eq!(read_word(&memory, 0x3000), Some(0x1122_3344));
        assert_eq!(budget, 0);

        cpu.context.regs[Cpu::PC] = 0x6000;
        cpu.context.regs[1] = u32::MAX;
        assert!(matches!(
            cpu.run(&mut memory, None, |_, _| None, |_| None),
            CpuState::Error(CpuError::AotStrictFault { .. })
        ));
        let counts = &cpu.profile.as_ref().unwrap().counters;
        assert_eq!(counts.native_dispatches, 3);
        assert_eq!(counts.native_ticks, 2);
        assert_eq!(counts.reads.width, [0, 0, 2, 0, 0, 0]);
        assert_eq!(counts.reads.failures, 1);
        assert_eq!(counts.writes.width, [0, 0, 1, 0, 0, 0]);
        assert_eq!(counts.writes.failures, 0);
    }

    #[test]
    fn counted_linker_and_patch_ticks_are_separate_at_present_window() {
        let mut cpu = AotCpu::new(false);
        cpu.profile = Some(Box::new(AotProfile {
            count_memory: true,
            ..AotProfile::default()
        }));
        let mut memory = Mem::new();
        let start = Instant::now();
        cpu.profile.as_mut().unwrap().present(10, start);
        cpu.context.regs[Cpu::PC] = 0x4000;
        cpu.note_host_arm_patch(0x4000, ARM_NOP);
        memory
            .bytes_at_mut(Ptr::from_bits(0x4000), 4)
            .copy_from_slice(&ARM_NOP.to_le_bytes());
        let mut budget = 3;
        assert_eq!(
            cpu.run(
                &mut memory,
                Some(&mut budget),
                |_, pc| (pc == 0x4004).then_some(HostThunk::Service(2)),
                |_| None,
            ),
            CpuState::Svc(2)
        );
        let profile = cpu.profile.as_mut().unwrap();
        assert_eq!(budget, 1);
        assert_eq!(profile.counters.native_ticks, 0);
        assert_eq!(profile.counters.patch_ticks, 1);
        assert_eq!(profile.counters.linker_ticks, 1);
        profile.present(11, start + Duration::from_secs(1));
        assert_eq!(profile.counters.patch_ticks, 1);
        profile.present(12, start + Duration::from_secs(2));
        assert_eq!(profile.counters.patch_ticks, 0);
        assert_eq!(profile.counters.linker_ticks, 0);
        assert_eq!(profile.window_start.unwrap().1, 12);
    }

    #[test]
    fn frame_layout_matches_native_header() {
        assert_eq!(std::mem::offset_of!(Frame, regs), 0);
        assert_eq!(std::mem::offset_of!(Frame, extregs), 64);
        assert_eq!(std::mem::offset_of!(Frame, cpsr), 320);
        assert_eq!(std::mem::offset_of!(Frame, fpscr), 324);
        assert_eq!(std::mem::offset_of!(Frame, memory), 328);
        if std::mem::size_of::<usize>() == 8 {
            assert_eq!(std::mem::offset_of!(Frame, read), 336);
            assert_eq!(std::mem::offset_of!(Frame, write), 344);
            assert_eq!(std::mem::offset_of!(Frame, ticks_left), 352);
            assert_eq!(std::mem::offset_of!(Frame, svc_number), 360);
            assert_eq!(std::mem::offset_of!(Frame, fault_encoding), 364);
            assert_eq!(std::mem::offset_of!(Frame, stop_before_pc), 368);
            assert_eq!(std::mem::size_of::<Frame>(), 376);
        }
    }

    #[test]
    fn loader_trampoline_accounts_for_each_arm_instruction_and_interworks() {
        let mut cpu = AotCpu::new(false);
        let mut mem = Mem::new();
        let mut put = |address, value: u32| {
            mem.bytes_at_mut(Ptr::from_bits(address), 4)
                .copy_from_slice(&value.to_le_bytes());
        };
        // LDR ip,[pc,#4]; ADD ip,pc,ip; LDR pc,[ip]; literal 0xf4.
        put(0x200c, 0xf4);
        put(0x2100, 0x1005);
        let thunk = |_: &Mem, pc| match pc {
            0x2000 => Some(HostThunk::LoadIpLiteral(0x200c)),
            0x2004 => Some(HostThunk::AddPcToIp),
            0x2008 => Some(HostThunk::LoadPcFromIp),
            _ => None,
        };
        cpu.context.regs[Cpu::PC] = 0x2000;
        let mut first = 2;
        assert_eq!(
            cpu.run(&mut mem, Some(&mut first), thunk, |_| None),
            CpuState::Normal
        );
        assert_eq!(first, 0);
        assert_eq!(cpu.context.regs[12], 0x2100);
        assert_eq!(cpu.context.regs[Cpu::PC], 0x2008);
        assert_eq!(cpu.run(&mut mem, None, thunk, |_| None), CpuState::Normal);
        assert_eq!(cpu.context.regs[Cpu::PC], 0x1004);
        assert_eq!(cpu.context.cpsr & Cpu::CPSR_THUMB, Cpu::CPSR_THUMB);
        assert_eq!(cpu.run(&mut mem, None, thunk, |_| None), CpuState::Normal);
        assert_eq!(cpu.context.regs[Cpu::PC], 0x1006);
    }

    #[test]
    fn known_thumb_trampoline_does_not_run_in_arm_mode() {
        let mut cpu = AotCpu::new(false);
        let mut mem = Mem::new();
        let thunk = |_: &Mem, key| (key == 0x2001).then_some(HostThunk::BranchTo(0x1005));
        cpu.context.regs[Cpu::PC] = 0x2000;
        assert!(matches!(
            cpu.run(&mut mem, None, thunk, |_| None),
            CpuState::Error(CpuError::AotStrictFault { thumb: false, .. })
        ));
        cpu.context.cpsr |= Cpu::CPSR_THUMB;
        assert_eq!(cpu.run(&mut mem, None, thunk, |_| None), CpuState::Normal);
        assert_eq!(cpu.context.regs[Cpu::PC], 0x1004);
        assert_eq!(cpu.context.cpsr & Cpu::CPSR_THUMB, Cpu::CPSR_THUMB);
    }

    #[test]
    fn registered_patch_is_checked_and_stops_when_changed() {
        let mut cpu = AotCpu::new(false);
        let mut mem = Mem::new();
        cpu.context.regs[Cpu::PC] = 0x2000;
        cpu.note_host_arm_patch(0x2000, ARM_BKPT);
        assert!(matches!(
            cpu.run(&mut mem, None, |_, _| None, |_| None),
            CpuState::Error(CpuError::AotStrictFault {
                pc: 0x2000,
                reason: "host ARM patch differs",
                ..
            })
        ));
        mem.bytes_at_mut(Ptr::from_bits(0x2000), 4)
            .copy_from_slice(&ARM_BKPT.to_le_bytes());
        assert_eq!(
            cpu.run(&mut mem, None, |_, _| None, |_| None),
            CpuState::Error(CpuError::Breakpoint)
        );
        assert_eq!(cpu.context.regs[Cpu::PC], 0x2004);
    }

    #[test]
    fn validates_image_identity() {
        assert!(validate_image(&[0x33; 32], 0x1000).is_ok());
        assert!(validate_image(&[0x33; 32], 0x2000).is_err());
        assert!(validate_image(&[0x32; 32], 0x1000).is_err());
    }

    #[test]
    fn translated_pc_and_mode_are_distinct_and_missing_pc_stops() {
        let mut cpu = AotCpu::new(false);
        let mut mem = Mem::new();
        cpu.context.regs[Cpu::PC] = 0x1000;
        assert_eq!(
            cpu.run(&mut mem, None, |_, _| None, |_| None),
            CpuState::Normal
        );
        assert_eq!(cpu.context.regs[Cpu::PC], 0x1004);
        assert!(matches!(
            cpu.run(&mut mem, None, |_, _| None, |_| None),
            CpuState::Error(CpuError::AotStrictFault {
                pc: 0x1004,
                thumb: false,
                ..
            })
        ));
        cpu.context.cpsr |= Cpu::CPSR_THUMB;
        assert_eq!(
            cpu.run(&mut mem, None, |_, _| None, |_| None),
            CpuState::Normal
        );
        assert_eq!(cpu.context.regs[Cpu::PC], 0x1006);
    }

    #[test]
    fn host_svc_requires_explicit_registration() {
        let mut cpu = AotCpu::new(false);
        let mut mem = Mem::new();
        cpu.context.regs[Cpu::PC] = 0x1008;
        assert!(matches!(
            cpu.run(&mut mem, None, |_, _| None, |_| None),
            CpuState::Error(CpuError::AotStrictFault { pc: 0x1008, .. })
        ));
        assert_eq!(
            cpu.run(
                &mut mem,
                None,
                |_, pc| (pc == 0x1008).then_some(HostThunk::Service(2)),
                |_| None
            ),
            CpuState::Svc(2)
        );
        assert_eq!(cpu.context.regs[Cpu::PC], 0x100c);
    }

    // Three straight-line operations, then a back edge. This fixture uses
    // the same ABI 2 checks as the offline translator's native page functions.
    unsafe extern "C" fn block_fixture(frame: *mut Frame, key: u32) -> u32 {
        let frame = unsafe { &mut *frame };
        if !matches!(key, 0x1000 | 0x1004 | 0x1008 | 0x100c) {
            return MISSING_PC;
        }
        loop {
            let pc = frame.regs[Cpu::PC];
            match pc {
                0x1000 => frame.regs[0] = frame.regs[0].wrapping_add(1),
                0x1004 if frame.regs[1] == 1 => {
                    frame.fault_encoding = 0xe7ff_defe;
                    return UNSUPPORTED;
                }
                0x1004 => frame.regs[0] = frame.regs[0].wrapping_add(100),
                0x1008 => frame.regs[0] = frame.regs[0].wrapping_add(10),
                0x100c => {
                    frame.regs[Cpu::PC] = 0x1000;
                    frame.ticks_left -= 1;
                    return CONTINUE;
                }
                _ => return MISSING_PC,
            }
            frame.regs[Cpu::PC] = pc + 4;
            frame.ticks_left -= 1;
            if frame.ticks_left == 0 || frame.regs[Cpu::PC] >= frame.stop_before_pc {
                return CONTINUE;
            }
        }
    }

    #[test]
    fn block_dispatch_yields_at_registered_arm_patch() {
        let mut cpu = AotCpu::new(false);
        cpu.abi_version = BLOCK_ABI_VERSION;
        cpu.cache_boundaries = true;
        let mut mem = Mem::new();
        cpu.context.regs[Cpu::PC] = 0x1000;
        cpu.note_host_arm_patch(0x1004, ARM_NOP);
        mem.bytes_at_mut(Ptr::from_bits(0x1004), 4)
            .copy_from_slice(&ARM_NOP.to_le_bytes());
        let mut budget = 3;
        assert_eq!(
            cpu.run_with::<false, false, false>(
                &mut mem,
                Some(&mut budget),
                |_, _| None,
                |_| None,
                block_fixture
            ),
            CpuState::Normal
        );
        assert_eq!(cpu.context.regs[0], 11);
        assert_eq!(cpu.context.regs[Cpu::PC], 0x100c);
        assert_eq!(budget, 0);
    }

    #[test]
    fn subtitle_draw_gates_branch_and_then_restore_compiled_execution() {
        for (site, original, skip) in crate::ds_subtitle_policy::SITES {
            let mut cpu = AotCpu::new(false);
            let mut mem = Mem::new();
            cpu.context.regs[Cpu::PC] = site;
            cpu.context.cpsr &= !(1 << 30); // Original BEQ would not branch with Z clear.
            cpu.note_host_arm_patch(site + 4, skip);
            assert!(!cpu.arm_patches.contains_key(&(site + 4)));
            cpu.note_host_arm_patch(site, skip);
            mem.bytes_at_mut(Ptr::from_bits(site), 4).copy_from_slice(&skip.to_le_bytes());
            let mut budget = 1;
            assert_eq!(cpu.run(&mut mem, Some(&mut budget), |_, _| None, |_| None), CpuState::Normal);
            assert_eq!(
                Some(cpu.context.regs[Cpu::PC]),
                crate::ds_subtitle_policy::aot_skip_target(site, skip)
            );
            assert_eq!(budget, 0);

            cpu.note_host_arm_patch(site, original);
            assert!(!cpu.arm_patches.contains_key(&site));
        }
    }

    #[test]
    fn block_dispatch_yields_before_dyld_and_respects_single_step() {
        let mut cpu = AotCpu::new(false);
        cpu.abi_version = BLOCK_ABI_VERSION;
        cpu.cache_boundaries = true;
        let mut mem = Mem::new();
        cpu.context.regs[Cpu::PC] = 0x1000;
        let thunk = |_: &Mem, key| (key == 0x1004).then_some(HostThunk::Service(17));
        let boundary = |pc| (pc < 0x1004).then_some(0x1004);
        assert_eq!(
            cpu.run_with::<false, false, false>(&mut mem, None, thunk, boundary, block_fixture),
            CpuState::Normal
        );
        assert_eq!(cpu.context.regs[0], 1);
        assert_eq!(cpu.context.regs[Cpu::PC], 0x1004);
        cpu.context.regs[Cpu::PC] = 0x1000;
        let mut budget = 6;
        assert_eq!(
            cpu.run_with::<false, false, false>(&mut mem, Some(&mut budget), thunk, boundary, block_fixture),
            CpuState::Svc(17)
        );
        assert_eq!(cpu.context.regs[0], 2);
        assert_eq!(cpu.context.regs[Cpu::PC], 0x1008);
        assert_eq!(budget, 4);
    }

    #[test]
    fn block_fault_retains_failure_pc_and_partial_ticks() {
        let mut cpu = AotCpu::new(false);
        cpu.abi_version = BLOCK_ABI_VERSION;
        let mut mem = Mem::new();
        cpu.context.regs[Cpu::PC] = 0x1000;
        cpu.context.regs[1] = 1;
        let mut budget = 4;
        assert!(matches!(
            cpu.run_with::<false, false, false>(
                &mut mem,
                Some(&mut budget),
                |_, _| None,
                |_| None,
                block_fixture
            ),
            CpuState::Error(CpuError::AotStrictFault {
                pc: 0x1004,
                encoding: Some(0xe7ff_defe),
                ..
            })
        ));
        assert_eq!(cpu.context.regs[0], 1);
        assert_eq!(cpu.context.regs[Cpu::PC], 0x1004);
        assert_eq!(budget, 3);
    }

    #[test]
    fn block_return_to_earlier_pc_reenters_validated_dispatch() {
        use std::cell::Cell;
        let mut cpu = AotCpu::new(false);
        cpu.cache_boundaries = false;
        cpu.abi_version = BLOCK_ABI_VERSION;
        let mut mem = Mem::new();
        cpu.context.regs[Cpu::PC] = 0x1000;
        let seen_pc = Cell::new(0);
        let thunk = |_: &Mem, key| {
            if key == 0x1000 {
                seen_pc.set(seen_pc.get() + 1);
            }
            None
        };
        let mut budget = 5;
        assert_eq!(
            cpu.run_with::<false, false, false>(&mut mem, Some(&mut budget), thunk, |_| None, block_fixture),
            CpuState::Normal
        );
        assert_eq!(seen_pc.get(), 2);
        assert_eq!(cpu.context.regs[0], 112);
        assert_eq!(cpu.context.regs[Cpu::PC], 0x1004);
        assert_eq!(budget, 0);
    }

    #[test]
    fn checked_native_span_reuses_only_the_gap_until_the_next_invocation() {
        use std::cell::Cell;
        let mut cpu = AotCpu::new(false);
        cpu.abi_version = BLOCK_ABI_VERSION;
        cpu.cache_boundaries = true;
        cpu.context.regs[Cpu::PC] = 0x1000;
        let seen_pc = Cell::new(0);
        let mut mem = Mem::new();
        let mut budget = 5;
        assert_eq!(
            cpu.run_with::<false, false, false>(
                &mut mem,
                Some(&mut budget),
                |_, _| {
                    seen_pc.set(seen_pc.get() + 1);
                    None
                },
                |_| Some(0x2000),
                block_fixture
            ),
            CpuState::Normal
        );
        assert_eq!((seen_pc.get(), cpu.context.regs[0], budget), (1, 112, 0));
        cpu.context.regs[Cpu::PC] = 0x1000;
        // A new registration can appear between invocations, even at the
        // same translated entry. Its byte validation must run on return.
        assert!(matches!(
            cpu.run_with::<false, false, false>(
                &mut mem,
                None,
                |_, key| (key == 0x1000).then_some(HostThunk::Corrupt(Some(0))),
                |_| Some(0x2000),
                block_fixture
            ),
            CpuState::Error(CpuError::AotStrictFault {
                pc: 0x1000,
                reason: "registered linker thunk differs",
                ..
            })
        ));
    }

    #[test]
    fn checked_native_span_does_not_cover_other_mode_at_lower_entry() {
        unsafe extern "C" fn exchange_mode(frame: *mut Frame, _: u32) -> u32 {
            let frame = unsafe { &mut *frame };
            frame.cpsr |= Cpu::CPSR_THUMB;
            frame.ticks_left -= 1;
            CONTINUE
        }

        let mut cpu = AotCpu::new(false);
        cpu.abi_version = BLOCK_ABI_VERSION;
        cpu.cache_boundaries = true;
        cpu.context.regs[Cpu::PC] = 0x1000;
        let mut mem = Mem::new();
        let mut ticks = 3;
        assert_eq!(
            cpu.run_with::<false, false, false>(
                &mut mem,
                Some(&mut ticks),
                |_, key| (key == 0x1001).then_some(HostThunk::Service(17)),
                |_| Some(0x2000),
                exchange_mode
            ),
            CpuState::Svc(17)
        );
        assert_eq!((cpu.context.regs[Cpu::PC], ticks), (0x1004, 1));
    }

    #[test]
    fn short_transfers_match_generic_for_unaligned_and_guarded_memory() {
        let mut mem = Mem::new();
        mem.set_null_segment_size(0x1000);
        let mut reserve = Some((0x2000, 4));
        let mut bridge = MemoryBridge {
            mem: &mut mem,
            reservation: &mut reserve,
            direct_reads: false,
        };
        let pointer = std::ptr::from_mut(&mut bridge).cast();
        let payload = std::array::from_fn::<_, 68, _>(|i| (i * 17) as u8);
        for size in [0, 1, 2, 3, 4, 5, 8, 12, 16, 31, 32, 64] {
            for addr in [3, 0xfff, 0x1001, 0x1ffe, u32::MAX - 3, u32::MAX] {
                let valid = size == 0
                    || if addr < 0x1000 {
                        size <= 0x1000 - addr
                    } else {
                        addr.checked_add(size - 1).is_some()
                    };
                let mut reference = [0xa5; 68];
                let mut short = reference;
                unsafe {
                    let source = payload.as_ptr().add(1);
                    let zero = [0; 68];
                    assert_eq!(
                        write_memory::<false>(pointer, addr, source, size),
                        valid as u32
                    );
                    assert_eq!(
                        read_memory::<false>(pointer, addr, reference.as_mut_ptr().add(1), size),
                        valid as u32
                    );
                    assert_eq!(
                        write_memory::<false>(pointer, addr, zero.as_ptr(), size),
                        valid as u32
                    );
                    assert_eq!(
                        write_memory::<true>(pointer, addr, source, size),
                        valid as u32
                    );
                    assert_eq!(
                        read_memory::<true>(pointer, addr, short.as_mut_ptr().add(1), size),
                        valid as u32
                    );
                }
                assert_eq!(short, reference, "addr={addr:#x} size={size}");
                assert_eq!(short[0], 0xa5);
                assert_eq!(
                    &short[size as usize + 1..],
                    &[0xa5; 68][size as usize + 1..]
                );
            }
        }
        assert_eq!(reserve, Some((0x2000, 4)));
    }

    #[test]
    fn cached_range_stops_before_a_corrupt_thunk() {
        let mut cpu = AotCpu::new(false);
        cpu.abi_version = BLOCK_ABI_VERSION;
        cpu.cache_boundaries = true;
        let mut mem = Mem::new();
        cpu.context.regs[Cpu::PC] = 0x1000;
        let mut ticks = 6;
        let result = cpu.run_with::<false, false, false>(
            &mut mem,
            Some(&mut ticks),
            |_, key| (key == 0x1008).then_some(HostThunk::Corrupt(Some(0xdeadbeef))),
            |pc| (pc < 0x1008).then_some(0x1008),
            block_fixture,
        );
        assert!(matches!(
            result,
            CpuState::Error(CpuError::AotStrictFault {
                pc: 0x1008,
                encoding: Some(0xdeadbeef),
                reason: "registered linker thunk differs",
                ..
            })
        ));
        assert_eq!(ticks, 4);
    }

    #[test]
    fn stalled_dispatch_does_not_spin() {
        let mut cpu = AotCpu::new(false);
        let mut mem = Mem::new();
        cpu.context.regs[Cpu::PC] = 0x100c;
        assert!(matches!(
            cpu.run(&mut mem, None, |_, _| None, |_| None),
            CpuState::Error(CpuError::AotStrictFault {
                reason: "native dispatch made no progress",
                ..
            })
        ));
    }
}
