#!/usr/bin/env python3
# This Source Code Form is subject to the Mozilla Public License, v. 2.0.
"""Execute native fixture blocks; also check ARM64 iOS Mach-O code generation."""
import argparse
import ctypes
import hashlib
import json
from pathlib import Path
import subprocess
import sys
import tempfile

from translate import compile_manifest


ASSEMBLY = """
.syntax unified
.text
.arm
    mov     r0, #1
    adds    r0, r0, #-1
    movne   r0, #12
    ldr     r1, [r3], #4
    str     r1, [r3]
    cmp     r1, #0x22
    addeq   r1, r1, r3, lsl #1
    bx      r4
.org 64
    svc     #31
    udf     #0
.org 128
.thumb
    movs    r2, #2
    adds    r2, #3
    cmp     r2, #5
    it      eq
    moveq   r2, #8
    bx      r5
.org 146
    ldr     r1, [r3]
    bx      r5
.org 256
    cmp     r2, #7
    it      eq
    moveq   r2, #42
    bx      r5
.org 320
    ldrex   r1, [r3]
    strex   r0, r2, [r3]
    strex   r4, r2, [r3]
    ldrex   r1, [r3]
    clrex
    strex   r6, r2, [r3]
    bx      r5
.org 384
.arm
    ldrex   r1, [r3]
    bx      lr
.org 448
.thumb
    movs    r0, r2
    nop
    strd    r0, r0, [r3]
    bx      r5
.org 1020
.arm
    mov r0, #17
    mov r1, #23
    bx  r5
.org 1280
.thumb
    tst.w r0, #0xff
    it ne
    popne {r4, r5, r6, r7, pc}
    movw r0, #0xacc2
    bx r5
.org 3072
.thumb
    movs r2, #55
    bx r5
.org 3136
.arm
1:
    ldr ip, [r1], #4
    .inst 0xe0c0c0b2  @ STRH ip, [r0], #2 from the original UTF-32 copy loop.
    cmp r1, r5
    bne 1b
    bx lr
    .inst 0xe040c0b2  @ STRH ip, [r0], #-2.
    strh ip, [r0], r6
    strh ip, [r0, #2]!
    ldrb r2, [r4], r6
    ldrb r2, [r4], r2
    ldr r2, [r4, r2]!
"""

READ = ctypes.CFUNCTYPE(ctypes.c_uint32, ctypes.c_void_p, ctypes.c_uint32,
                       ctypes.POINTER(ctypes.c_uint8), ctypes.c_uint32)
WRITE = ctypes.CFUNCTYPE(ctypes.c_uint32, ctypes.c_void_p, ctypes.c_uint32,
                        ctypes.POINTER(ctypes.c_uint8), ctypes.c_uint32)


MONITOR = """
#include <stdint.h>

void ds_aot_exclusive_set(void *state, uint32_t address, uint32_t size) {
    uint32_t *words = state;
    words[0] = address;
    words[1] = size;
}

void ds_aot_exclusive_clear(void *state) {
    uint32_t *words = state;
    words[1] = 0;
}

uint32_t ds_aot_exclusive_test_clear(void *state, uint32_t address, uint32_t size) {
    uint32_t *words = state;
    uint32_t success = words[0] == address && words[1] == size;
    ds_aot_exclusive_clear(state);
    return success;
}

uint32_t ds_aot_exclusive_validate_arm(void *state, uint32_t address, uint32_t size) {
    if (address >= 16 && (address & (size - 1)) == 0)
        return 1;
    ds_aot_exclusive_clear(state);
    return 0;
}
"""


class Frame(ctypes.Structure):
    _fields_ = [
        ("regs", ctypes.c_uint32 * 16), ("extregs", ctypes.c_uint32 * 64),
        ("cpsr", ctypes.c_uint32), ("fpscr", ctypes.c_uint32),
        ("memory", ctypes.c_void_p), ("read", READ), ("write", WRITE),
        ("ticks_left", ctypes.c_uint64), ("svc_number", ctypes.c_uint32),
        ("fault_encoding", ctypes.c_uint32),
        ("stop_before_pc", ctypes.c_uint32),
    ]


def run(*cmd):
    subprocess.run([str(part) for part in cmd], check=True)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--clang", type=Path, required=True)
    parser.add_argument("--objcopy", type=Path, required=True)
    parser.add_argument("--abi-dir", type=Path, required=True)
    parser.add_argument("--linear", action="store_true")
    parser.add_argument("--exclusive", action="store_true")
    parser.add_argument("--page-shift", type=int, choices=(10, 12), default=12)
    parser.add_argument("--pointer-dispatch", action="store_true")
    args = parser.parse_args()

    root = Path(__file__).resolve().parent
    with tempfile.TemporaryDirectory() as tmp:
        work = Path(tmp)
        assembly = work / "fixture.s"
        arm_object = work / "fixture.o"
        arm_text = work / "fixture.bin"
        assembly.write_text(ASSEMBLY, encoding="utf-8")
        run(args.clang, "--target=armv7-none-eabi", "-c", assembly, "-o", arm_object)
        run(args.objcopy, "-O", "binary", "--only-section=.text", arm_object, arm_text)
        source = arm_text.read_bytes()
        manifest = work / "input.json"
        manifest.write_text(json.dumps({
            "executable": {"path": arm_text.name, "size": len(source),
                           "sha256": hashlib.sha256(source).hexdigest()},
            "image": {"entry": {"address": 0x1000, "isa": "arm"},
                      "load_address": 0x1000,
                      "executable_sections": [{"name": "__text", "vm_address": 0x1000,
                                               "file_offset": 0, "size": len(source)}],
                      "function_starts": [0x1000, 0x1040, 0x1081, 0x1093, 0x1101, 0x1141,
                                          0x1180, 0x11C1, 0x13FC, 0x1501, 0x1C01, 0x1C40,
                                          0x1C54],
                      "isa_hints": [{"address": 0x1000, "modes": ["arm"]},
                                    {"address": 0x1040, "modes": ["arm"]},
                                    {"address": 0x1080, "modes": ["thumb"]},
                                    {"address": 0x1092, "modes": ["thumb"]},
                                    {"address": 0x1100, "modes": ["thumb"]},
                                    {"address": 0x1140, "modes": ["thumb"]},
                                    {"address": 0x1180, "modes": ["arm"]},
                                    {"address": 0x11C0, "modes": ["thumb"]},
                                    {"address": 0x13FC, "modes": ["arm"]},
                                    {"address": 0x1500, "modes": ["thumb"]},
                                    {"address": 0x1C00, "modes": ["thumb"]},
                                    {"address": 0x1C40, "modes": ["arm"]},
                                    {"address": 0x1C54, "modes": ["arm"]}]}
        }))
        generated = work / "generated"
        report = compile_manifest(
            manifest, generated, whole=True, fixture=True, linear=args.linear,
            exclusive=args.exclusive, page_shift=args.page_shift, pointer_dispatch=args.pointer_dispatch,
        )
        assert report.get("pointer_dispatch", False) == args.pointer_dispatch
        common = [args.clang, "-O2", "-ffreestanding", "-ffp-contract=off", "-Werror", "-Wall",
                  "-I", root, "-I", args.abi_dir]
        paths = [generated / name for name in report["generated_sources"]]
        for path in paths:
            apple = work / (path.stem + ".apple.o")
            run(*common, "--target=arm64-apple-ios15.0", "-c", path, "-o", apple)
            # MH_MAGIC_64 and CPU_TYPE_ARM64, little endian.
            assert apple.read_bytes()[:8] == b"\xcf\xfa\xed\xfe\x0c\x00\x00\x01"
        if sys.platform == "win32":
            library = work / "fixture.dll"
            linker = ["-shared", "-nostdlib", "-fuse-ld=lld",
                      "-Wl,/noentry,/export:ds_aot_dispatch,/export:ds_aot_guest_image_base,"
                      "/export:ds_aot_abi_version"]
        elif sys.platform == "darwin":
            library = work / "fixture.dylib"
            linker = ["-dynamiclib", "-nostdlib"]
        else:
            library = work / "fixture.so"
            linker = ["-shared", "-fPIC", "-nostdlib"]
        if args.exclusive:
            monitor = work / "monitor.c"
            monitor.write_text(MONITOR, encoding="utf-8")
            paths.append(monitor)
        run(*common, *linker, *paths, "-o", library)
        handle = ctypes.CDLL(str(library))
        try:
            dispatch = handle.ds_aot_dispatch
            dispatch.argtypes = [ctypes.POINTER(Frame), ctypes.c_uint32]
            dispatch.restype = ctypes.c_uint32
            assert handle.ds_aot_abi_version() == (2 if args.linear else 1)
            assert handle.ds_aot_guest_image_base() == 0x1000

            memory = bytearray(128)
            memory[32] = 0x22

            @READ
            def read(_, address, dest, size):
                if address + size > len(memory):
                    return 0
                for idx in range(size):
                    dest[idx] = memory[address + idx]
                return 1

            @WRITE
            def write(_, address, src, size):
                if address + size > len(memory):
                    return 0
                for idx in range(size):
                    memory[address + idx] = src[idx]
                return 1

            frame = Frame()
            frame.read = read
            frame.write = write
            frame.regs[3] = 32
            frame.regs[4] = 0x1081
            frame.regs[5] = 0x1040
            frame.regs[15] = 0x1000
            frame.ticks_left = 37

            def step():
                return dispatch(ctypes.byref(frame), frame.regs[15] | ((frame.cpsr >> 5) & 1))

            if args.linear:
                frame.stop_before_pc = 0xFFFFFFFF
                frame.ticks_left = 2
                assert step() == 0
                assert frame.regs[15] == 0x1008 and frame.ticks_left == 0
                assert frame.regs[1] == 0 and frame.regs[3] == 32
                frame.regs[15] = 0x1000
                frame.ticks_left = 37
                frame.cpsr = 0
                frame.stop_before_pc = 0x100C
                assert step() == 0
                assert frame.regs[15] == 0x100C and frame.ticks_left == 34
                # The stopped-before load must not have already changed r1/r3.
                assert frame.regs[1] == 0 and frame.regs[3] == 32
                frame.stop_before_pc = 0xFFFFFFFF
                assert step() == 0
                assert frame.regs[15] == 0x1080 and frame.ticks_left == 29
                assert step() == 0
            else:
                for idx in range(14):
                    assert step() == 0, f"unexpected result at step {idx}, PC 0x{frame.regs[15]:x}"
            assert frame.regs[15] == 0x1040
            assert frame.regs[0] == 0
            assert frame.regs[1] == 0x22 + 36 * 2
            assert frame.regs[2] == 8
            assert frame.regs[3] == 36 and memory[36] == 0x22
            assert frame.cpsr >> 28 == 6
            assert frame.ticks_left == 23 and not (frame.cpsr & 32)
            assert step() == 1 and frame.svc_number == 31 and frame.regs[15] == 0x1044
            assert step() == 3 and frame.fault_encoding != 0 and frame.regs[15] == 0x1044
            frame.regs[15] = 0x1092
            frame.cpsr |= 32
            frame.regs[3] = len(memory)
            assert step() == 2 and frame.regs[15] == 0x1092
            frame.regs[15] = 0x1100
            frame.cpsr = 32
            frame.regs[2] = 3
            frame.ticks_left = 9
            for _ in range(1 if args.linear else 4):
                assert step() == 0
            assert frame.regs[15] == 0x1040 and frame.regs[2] == 3
            assert frame.ticks_left == 5 and not (frame.cpsr & 32)
            if args.exclusive:
                reservation = (ctypes.c_uint32 * 2)()
                frame.memory = ctypes.cast(reservation, ctypes.c_void_p)
                frame.regs[15] = 0x1140
                frame.cpsr = 32
                frame.regs[2] = 0xA1B2C3D4
                frame.regs[3] = 32
                frame.ticks_left = 10
                for _ in range(1 if args.linear else 7):
                    assert step() == 0
                assert frame.regs[15] == 0x1040 and frame.ticks_left == 3
                assert frame.regs[0] == 0 and frame.regs[4] == 1 and frame.regs[6] == 1
                assert frame.regs[1] == 0xA1B2C3D4 and memory[32:36] == bytes.fromhex("d4c3b2a1")
                assert reservation[1] == 0
                # A Thumb load fault leaves a prior reservation intact.
                reservation[0], reservation[1] = 32, 4
                frame.regs[3] = 128
                frame.cpsr = 32
                frame.regs[15] = 0x1140
                assert step() == 2 and frame.regs[15] == 0x1140
                assert list(reservation) == [32, 4]
                # ARM rejects a misaligned or low protected address and clears.
                frame.regs[3] = 31
                frame.cpsr = 0
                frame.regs[15] = 0x1180
                assert step() == 2 and frame.regs[15] == 0x1180
                assert reservation[1] == 0
            frame.regs[15] = 0x11C0
            frame.cpsr = 32
            frame.regs[2] = 0xAB12CD34
            frame.regs[3] = 64
            frame.ticks_left = 8
            for _ in range(1 if args.linear else 4):
                assert step() == 0
            assert frame.regs[15] == 0x1040 and frame.ticks_left == 4
            assert frame.regs[0] == 0xAB12CD34 and frame.cpsr == 0x80000000
            assert memory[64:72] == bytes.fromhex("34cd12ab34cd12ab")
            if args.linear:
                frame.regs[15] = 0x13FC
                frame.cpsr = 0
                frame.regs[1] = 0
                frame.ticks_left = 8
                assert step() == 0
                if args.page_shift == 10:
                    assert frame.regs[15] == 0x1400 and frame.ticks_left == 7
                    assert frame.regs[1] == 0
                    assert step() == 0
                assert frame.regs[15] == 0x1040 and frame.ticks_left == 5
                assert frame.regs[0] == 17 and frame.regs[1] == 23
            frame.regs[15] = 0x1C00
            frame.cpsr = 32
            frame.ticks_left = 2
            for _ in range(1 if args.linear else 2):
                assert step() == 0
            assert frame.regs[2] == 55 and frame.regs[15] == 0x1040 and frame.ticks_left == 0
            source_chars = "var/t"
            original = source_chars.encode("utf-32-le")
            expected = source_chars.encode("utf-16-le")
            memory[0:len(original)] = original
            memory[24:48] = b"\xff" * 24
            frame.regs[0], frame.regs[1], frame.regs[5] = 24, 0, len(original)
            frame.regs[14], frame.regs[15], frame.cpsr = 0x1040, 0x1C40, 0
            frame.ticks_left = 4 * len(source_chars) + 1
            while frame.ticks_left:
                assert step() == 0
            assert frame.regs[15] == 0x1040 and frame.regs[0] == 24 + len(expected)
            assert memory[24:24 + len(expected)] == expected
            assert memory[24 + len(expected):48] == b"\xff" * (24 - len(expected))

            frame.regs[0], frame.regs[6], frame.regs[12] = 44, 3, 0xABCD
            frame.regs[15], frame.ticks_left = 0x1C54, 3
            while frame.ticks_left:
                assert step() == 0
            assert frame.regs[0] == 47  # 44 - 2 + 3 + 2
            assert memory[42:46] == b"\xcd\xab\xcd\xab"
            assert memory[47:49] == b"\xcd\xab"
            memory[64] = 0x77
            memory[68:72] = (0x12345678).to_bytes(4, "little")
            for pc, index, base_after, loaded in (
                (0x1C60, 0, 68, 0x77), (0x1C64, 3, 67, 0x77), (0x1C68, 4, 68, 0x12345678),
            ):
                frame.regs[2], frame.regs[4], frame.regs[6] = index, 64, 4
                frame.regs[15], frame.ticks_left = pc, 1
                assert step() == 0
                assert (frame.regs[2], frame.regs[4]) == (loaded, base_after)
            for taken in (False, True):
                frame.regs[15] = 0x1500
                frame.cpsr = 32
                frame.regs[0] = int(taken)
                frame.regs[5] = 0x1040
                frame.regs[13] = 96
                memory[96:116] = b"\0" * 16 + (0x1040).to_bytes(4, "little")
                frame.ticks_left = 3
                for _ in range(1 if args.linear else 3):
                    assert step() == 0
                assert frame.ticks_left == 0
                if taken:
                    assert frame.regs[15] == 0x1040 and frame.regs[13] == 116
                else:
                    assert frame.regs[15] == 0x1508 and frame.regs[13] == 96
                    frame.ticks_left = 2
                    for _ in range(1 if args.linear else 2):
                        assert step() == 0
                    assert frame.regs[0] == 0xACC2 and frame.regs[15] == 0x1040
            if args.page_shift == 10:
                frame.regs[15] = 0x1800  # Uncompiled page within a pointer region.
                frame.ticks_left = 2
                snapshot = bytes(frame)
                assert step() == 4 and bytes(frame) == snapshot
            frame.regs[15] = 0x800000
            frame.ticks_left = 2
            snapshot = bytes(frame)
            assert step() == 4 and bytes(frame) == snapshot
            frame.ticks_left = 0
            snapshot = bytes(frame)
            assert step() == 0 and bytes(frame) == snapshot

        finally:
            # Free the DLL before Windows removes the temporary directory.
            if sys.platform == "win32":
                import _ctypes
                _ctypes.FreeLibrary(handle._handle)
    print("ARM/Thumb state, interworking, IT, memory, SVC, missing PC, budgets and native iOS objects verified.")
    if args.linear:
        print("ABI v2 visits the Rust stop-before boundary without executing that instruction.")
    if args.exclusive:
        print("Exclusive success, consumption, cancellation and ISA-specific fault behavior verified.")


if __name__ == "__main__":
    main()
