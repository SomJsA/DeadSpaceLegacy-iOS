#!/usr/bin/env python3
# This Source Code Form is subject to the Mozilla Public License, v. 2.0.
"""Check decoded DSP instructions on the host and in ARM64 iOS objects."""

import argparse
import ctypes
from pathlib import Path
import random
import subprocess
import sys
import tempfile

import capstone

from dsp_ops import lower


# Destination aliases a product input, an accumulator, or a rotated source
# in several fixtures. Each fixture runs independently on the same inputs.
CASES = (
    ("smulbb", (1, 0, 1), 0),
    ("smulbt", (2, 0, 1), 0),
    ("smultb", (0, 1, 0), 0),
    ("smultt", (2, 2, 2), 0),
    ("smlabb", (0, 0, 1, 2), 0),
    ("smlabt", (1, 0, 1, 2), 0),
    ("smlatb", (2, 0, 1, 2), 0),
    ("smlatt", (2, 2, 2, 2), 0),
    ("smmul", (0, 0, 1), 0),
    ("smmulr", (1, 0, 1), 0),
    ("smmla", (2, 0, 1, 2), 0),
    ("smmlar", (0, 0, 1, 2), 0),
    ("smmls", (2, 0, 1, 2), 0),
    ("smmlsr", (2, 0, 1, 2), 0),
    ("uxtab", (0, 0, 1), 8),
    ("uxtah", (1, 0, 1), 16),
    ("uxtab16", (0, 0, 1), 24),
    ("uxtb16", (1, 1), 8),
    ("sxtab", (0, 0, 1), 24),
    ("sxtah", (1, 0, 1), 8),
    ("sxtab16", (2, 2, 1), 16),
    ("sxtb16", (1, 1), 24),
    ("uxtb", (0, 1), 0),
    ("uxth", (0, 1), 0),
    ("sxtb", (0, 1), 0),
    ("sxth", (0, 1), 0),
)
MASK32 = 0xFFFFFFFF


class Frame(ctypes.Structure):
    _fields_ = [
        ("regs", ctypes.c_uint32 * 16),
        ("cpsr", ctypes.c_uint32),
        ("fpscr", ctypes.c_uint32),
    ]


def run(*args):
    subprocess.run([str(arg) for arg in args], check=True)


def fixture(thumb):
    instructions = []
    for mnemonic, registers, rotation in CASES:
        operands = ", ".join(f"r{number}" for number in registers)
        if rotation:
            operands += f", ror #{rotation}"
        instructions.append(f"    {mnemonic} {operands}")
    mode = ".thumb" if thumb else ".arm"
    return "\n".join((".syntax unified", ".arch armv7-a", ".text", mode, *instructions, ""))


def signed(value, width):
    return value - (1 << width) if value & (1 << (width - 1)) else value


def halfword_product(mnemonic, registers, values):
    left, right, *accumulator = registers[1:]
    left_value = (values[left] >> (16 if mnemonic[-2] == "t" else 0)) & 0xFFFF
    right_value = (values[right] >> (16 if mnemonic[-1] == "t" else 0)) & 0xFFFF
    accum = signed(values[accumulator[0]], 32) if accumulator else 0
    return signed(left_value, 16) * signed(right_value, 16) + accum


def reference(mnemonic, registers, rotation, values):
    if mnemonic in {"smulbb", "smulbt", "smultb", "smultt", "smlabb", "smlabt", "smlatb", "smlatt"}:
        return halfword_product(mnemonic, registers, values) & MASK32
    if mnemonic.startswith(("smmul", "smmla", "smmls")):
        left, right, *accumulator = registers[1:]
        product = signed(values[left], 32) * signed(values[right], 32)
        acc = signed(values[accumulator[0]], 32) << 32 if accumulator else 0
        result = acc - product if mnemonic.startswith("smmls") else acc + product
        if mnemonic.endswith("r"):
            result += 1 << 31
        return (result >> 32) & MASK32

    source = values[registers[-1]]
    rotated = ((source >> rotation) | (source << (32 - rotation))) & MASK32
    addends = values[registers[1]] if len(registers) == 3 else 0
    result = 0
    lanes = (0, 16) if mnemonic.endswith("16") else (0,)
    width = 16 if mnemonic.endswith("h") else 8
    lane_mask = 0xFFFF if len(lanes) == 2 else MASK32
    for shift in lanes:
        field = (rotated >> shift) & ((1 << width) - 1)
        if mnemonic.startswith("s"):
            field = signed(field, width)
        additive_lane = (addends >> shift) & lane_mask
        result |= ((field + additive_lane) & lane_mask) << shift
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--clang", required=True, type=Path)
    parser.add_argument("--objcopy", required=True, type=Path)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as temporary:
        root = Path(temporary)
        generated = '''#include <stdint.h>

typedef struct Frame {
    uint32_t regs[16];
    uint32_t cpsr;
    uint32_t fpscr;
} Frame;

#if defined(_WIN32)
#define DSP_EXPORT __declspec(dllexport)
#else
#define DSP_EXPORT
#endif
'''
        for thumb in (False, True):
            mode = "thumb" if thumb else "arm"
            source = root / f"{mode}.s"
            arm_object = root / f"{mode}.o"
            arm_bytes = root / f"{mode}.bin"
            source.write_text(fixture(thumb), encoding="ascii")
            run(args.clang, "--target=armv7-none-eabi", "-c", source, "-o", arm_object)
            run(args.objcopy, "-O", "binary", "--only-section=.text", arm_object, arm_bytes)
            cs_mode = capstone.CS_MODE_THUMB if thumb else capstone.CS_MODE_ARM
            decoder = capstone.Cs(capstone.CS_ARCH_ARM, cs_mode)
            decoder.detail = True
            instructions = list(decoder.disasm(arm_bytes.read_bytes(), 0x1000))
            assert len(instructions) == len(CASES)
            for ordinal, (case, insn) in enumerate(zip(CASES, instructions)):
                assert insn.insn_name() == case[0], (case, insn.mnemonic)
                statements = lower(insn, thumb)
                assert statements, (insn.mnemonic, insn.op_str)
                generated += f"\nDSP_EXPORT void dsp_{mode}_{ordinal}(Frame *s) {{\n"
                generated += "".join(f"    {statement}\n" for statement in statements)
                generated += "}\n"

        c_source = root / "generated.c"
        c_source.write_text(generated, encoding="ascii")
        common = (args.clang, "-O2", "-Werror", "-Wall", "-ffreestanding")
        iphone_object = root / "dsp.iphoneos.o"
        run(*common, "--target=arm64-apple-ios15.0", "-c", c_source, "-o", iphone_object)
        magic = bytes.fromhex("cffaedfe0c000001")
        assert iphone_object.read_bytes()[:8] == magic
        if sys.platform == "win32":
            library = root / "dsp.dll"
            linker = ("-shared", "-nostdlib", "-fuse-ld=lld", "-Wl,/noentry")
        elif sys.platform == "darwin":
            library = root / "dsp.dylib"
            linker = ("-dynamiclib", "-nostdlib")
        else:
            library = root / "dsp.so"
            linker = ("-shared", "-fPIC", "-nostdlib")
        run(*common, *linker, c_source, "-o", library)
        host = ctypes.CDLL(str(library))
        try:
            rng = random.Random(0x1334)
            vectors = [
                [0, 0, 0],
                [0, 0xFFFFFFFF, 0x80000000],
                [0x80000000, 0x80000000, 0xFFFFFFFF],
                [0x7FFFFFFF, 0x80000000, 0x7FFFFFFF],
                [0xFFFFFFFF, 0x80000000, 0],
                [0xFFFF, 0x1122FFFF, 0x7FFFFFFF],
                [0xFFFFFFFE, 0xFF807FFF, 0x0015FFFF],
            ]
            vectors += [[rng.getrandbits(32) for _ in range(3)] for _ in range(128)]
            checked = 0
            for mode in ("arm", "thumb"):
                for ordinal, (mnemonic, registers, rotation) in enumerate(CASES):
                    execute = getattr(host, f"dsp_{mode}_{ordinal}")
                    execute.argtypes = [ctypes.POINTER(Frame)]
                    execute.restype = None
                    for vector in vectors:
                        initial = vector + [0xA1B2C3D4 + j for j in range(13)]
                        frame = Frame((ctypes.c_uint32 * 16)(*initial), 0x90000010, 0x2080001F)
                        execute(ctypes.byref(frame))
                        expected = initial.copy()
                        expected[registers[0]] = reference(mnemonic, registers, rotation, initial)
                        assert list(frame.regs) == expected, (mode, mnemonic, vector)
                        flags = 0x90000010
                        if mnemonic.startswith("smla") and not -(1 << 31) <= halfword_product(mnemonic, registers, initial) < (1 << 31):
                            flags |= 1 << 27
                        assert frame.cpsr == flags and frame.fpscr == 0x2080001F
                        checked += 1
            print(f"Verified {checked} ARM/Thumb DSP states and ARM64 iPhoneOS Mach-O compilation")
        finally:
            if sys.platform == "win32":
                free_library = ctypes.WinDLL("kernel32", use_last_error=True).FreeLibrary
                free_library.argtypes = [ctypes.c_void_p]
                free_library.restype = ctypes.c_int
                if not free_library(host._handle):
                    raise ctypes.WinError(ctypes.get_last_error())


if __name__ == "__main__":
    main()
