/* This Source Code Form is subject to the Mozilla Public License, v. 2.0. */
//! Strict build-time translation for a hash-pinned ARMv7 game image.

use super::{Cpu, CpuError, CpuState};
use crate::mem::{ConstVoidPtr, Mem, Ptr};
use std::collections::BTreeMap;
use std::ffi::c_void;
use std::ops::Bound::{Excluded, Unbounded};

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

pub(super) struct AotCpu {
    pub context: AotContext,
    abi_version: u32,
    /// Host compatibility hooks write only a few verified ARM instructions.
    /// Static dispatch never consults unregistered guest instructions.
    arm_patches: BTreeMap<u32, u32>,
    reported_translation: bool,
}

impl AotCpu {
    pub fn new() -> Self {
        Self {
            context: AotContext::new(),
            abi_version: linked_abi_version(),
            arm_patches: BTreeMap::new(),
            reported_translation: false,
        }
    }

    pub fn note_host_arm_patch(&mut self, address: u32, instruction: u32) {
        match instruction {
            ARM_NOP | ARM_BKPT => {
                self.arm_patches.insert(address, instruction);
            }
            // A compatibility hook restoring the original instruction
            // again uses its statically compiled implementation.
            _ => {
                self.arm_patches.remove(&address);
            }
        }
    }

    pub fn run(
        &mut self,
        mem: &mut Mem,
        ticks: Option<&mut u64>,
        host_thunk: impl Fn(&Mem, u32) -> Option<HostThunk>,
        next_host_boundary: impl Fn(u32) -> Option<u32>,
    ) -> CpuState {
        #[cfg(not(test))]
        let dispatch = ds_aot_dispatch;
        #[cfg(test)]
        let dispatch = test_dispatch;

        self.run_with(mem, ticks, host_thunk, next_host_boundary, dispatch)
    }

    fn run_with(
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
            read: read_memory,
            write: write_memory,
            ticks_left: budget,
            svc_number: 0,
            fault_encoding: 0,
            stop_before_pc: u32::MAX,
        };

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
            if let Some(thunk) = host_thunk(mem, key) {
                match run_host_thunk(&mut frame, mem, pc, thumb, thunk) {
                    CpuState::Normal => continue,
                    exit => break exit,
                }
            }
            if !thumb {
                if let Some(&instruction) = self.arm_patches.get(&pc) {
                    if read_word(mem, pc) != Some(instruction) {
                        break fault(pc, false, read_word(mem, pc), "host ARM patch differs");
                    }
                    frame.regs[Cpu::PC] = pc.wrapping_add(4);
                    frame.ticks_left -= 1;
                    if instruction == ARM_BKPT {
                        break CpuState::Error(CpuError::Breakpoint);
                    }
                    continue;
                }
            }
            let before = frame.ticks_left;
            frame.svc_number = 0;
            frame.fault_encoding = 0;
            if self.abi_version == BLOCK_ABI_VERSION {
                // The next address is exclusive. Conservatively consider
                // both ARM and Thumb boundaries when computing this limit.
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
            }
            // A fresh pointer borrow covers only the synchronous native call.
            // The callbacks finish before the Rust dispatch loop reuses Mem.
            frame.memory = std::ptr::from_mut(mem).cast();
            let status = unsafe { dispatch(&mut frame, key) };
            frame.memory = std::ptr::null_mut();
            if frame.ticks_left > before {
                frame.ticks_left = before;
                break fault(pc, thumb, None, "native dispatch increased its tick budget");
            }
            match status {
                CONTINUE if frame.ticks_left < before => {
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
    mem: &Mem,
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

// The generator supplies local native buffers, never pointers into guest memory.
unsafe extern "C" fn read_memory(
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
    let mem = unsafe { &*memory.cast::<Mem>() };
    let Some(bytes) = mem.get_bytes_fallible(ConstVoidPtr::from_bits(address), size) else {
        return 0;
    };
    if bytes.len() != size as usize {
        return 0;
    }
    unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), dst, bytes.len()) };
    1
}

unsafe extern "C" fn write_memory(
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
    let mem = unsafe { &mut *memory.cast::<Mem>() };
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
    unsafe { std::ptr::copy_nonoverlapping(src, dst.as_mut_ptr(), dst.len()) };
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
        _ => MISSING_PC,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let mut cpu = AotCpu::new();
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
        let mut cpu = AotCpu::new();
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
        let mut cpu = AotCpu::new();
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
        let mut cpu = AotCpu::new();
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
        let mut cpu = AotCpu::new();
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
        let mut cpu = AotCpu::new();
        cpu.abi_version = BLOCK_ABI_VERSION;
        let mut mem = Mem::new();
        cpu.context.regs[Cpu::PC] = 0x1000;
        cpu.note_host_arm_patch(0x1004, ARM_NOP);
        mem.bytes_at_mut(Ptr::from_bits(0x1004), 4)
            .copy_from_slice(&ARM_NOP.to_le_bytes());
        let mut budget = 3;
        assert_eq!(
            cpu.run_with(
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
    fn block_dispatch_yields_before_dyld_and_respects_single_step() {
        let mut cpu = AotCpu::new();
        cpu.abi_version = BLOCK_ABI_VERSION;
        let mut mem = Mem::new();
        cpu.context.regs[Cpu::PC] = 0x1000;
        let thunk = |_: &Mem, key| (key == 0x1004).then_some(HostThunk::Service(17));
        let boundary = |pc| (pc < 0x1004).then_some(0x1004);
        assert_eq!(
            cpu.run_with(&mut mem, None, thunk, boundary, block_fixture),
            CpuState::Normal
        );
        assert_eq!(cpu.context.regs[0], 1);
        assert_eq!(cpu.context.regs[Cpu::PC], 0x1004);
        cpu.context.regs[Cpu::PC] = 0x1000;
        let mut budget = 6;
        assert_eq!(
            cpu.run_with(&mut mem, Some(&mut budget), thunk, boundary, block_fixture),
            CpuState::Svc(17)
        );
        assert_eq!(cpu.context.regs[0], 2);
        assert_eq!(cpu.context.regs[Cpu::PC], 0x1008);
        assert_eq!(budget, 4);
    }

    #[test]
    fn block_fault_retains_failure_pc_and_partial_ticks() {
        let mut cpu = AotCpu::new();
        cpu.abi_version = BLOCK_ABI_VERSION;
        let mut mem = Mem::new();
        cpu.context.regs[Cpu::PC] = 0x1000;
        cpu.context.regs[1] = 1;
        let mut budget = 4;
        assert!(matches!(
            cpu.run_with(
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
        let mut cpu = AotCpu::new();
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
            cpu.run_with(&mut mem, Some(&mut budget), thunk, |_| None, block_fixture),
            CpuState::Normal
        );
        assert_eq!(seen_pc.get(), 2);
        assert_eq!(cpu.context.regs[0], 112);
        assert_eq!(cpu.context.regs[Cpu::PC], 0x1004);
        assert_eq!(budget, 0);
    }

    #[test]
    fn stalled_dispatch_does_not_spin() {
        let mut cpu = AotCpu::new();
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
