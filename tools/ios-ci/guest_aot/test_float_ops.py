# This Source Code Form is subject to the Mozilla Public License, v. 2.0.
"""Execute emitted floating-point and SIMD instructions on a native fixture."""

import argparse
import ctypes
from pathlib import Path
import struct
import sys
import tempfile

from capstone import Cs, CS_ARCH_ARM, CS_MODE_ARM

from float_ops import C_HELPERS, lower
from test_translate import Frame, WRITE, run


ASSEMBLY = """
.syntax unified
.fpu neon
.text
.arm
    vmov.f32 q0, #1.0
    vmov.f32 q1, #2.0
    vmul.f32 q0, q1, d0[0]
    vmla.f32 q0, q1, d0[0]
    vcmp.f32 s0, #0.0
    vmrs APSR_nzcv, fpscr
    vdup.8 q2, d0[3]
    vmov.i32 q3, #0x10000
    vst1.32 {d0, d1}, [r3]!
"""


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--clang", required=True, type=Path)
    parser.add_argument("--objcopy", required=True, type=Path)
    parser.add_argument("--abi-dir", required=True, type=Path)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as folder:
        work = Path(folder)
        source = work / "fixture.s"
        arm_object = work / "fixture.o"
        arm_text = work / "fixture.bin"
        source.write_text(ASSEMBLY, encoding="ascii")
        run(args.clang, "--target=armv7-none-eabi", "-c", source, "-o", arm_object)
        run(args.objcopy, "-O", "binary", "--only-section=.text", arm_object, arm_text)
        decoder = Cs(CS_ARCH_ARM, CS_MODE_ARM)
        decoder.detail = True
        code = ['#include "native.h"', C_HELPERS, "uint32_t fp_fixture(DSAotFrame *s) {",
                "DSAotFrame *b = s;"]
        for instruction in decoder.disasm(arm_text.read_bytes(), 0x1000):
            native = lower(instruction, False)
            assert native is not None, (instruction.mnemonic, instruction.op_str)
            code.extend(native)
        code.append("return DS_AOT_CONTINUE; }")
        c_source = work / "fixture.c"
        c_source.write_text("\n".join(code), encoding="ascii")

        includes = [args.clang, "-I", Path(__file__).resolve().parent, "-I", args.abi_dir,
                    "-ffreestanding", "-O2", "-Werror", "-ffp-contract=off", "-fno-fast-math"]
        run(*includes, "--target=arm64-apple-ios15.0", "-c", c_source, "-o", work / "ios.o")
        assert (work / "ios.o").read_bytes()[:8] == b"\xcf\xfa\xed\xfe\x0c\x00\x00\x01"
        if sys.platform == "win32":
            library = work / "fixture.dll"
            linker = ["-shared", "-nostdlib", "-fuse-ld=lld", "-Wl,/noentry,/export:fp_fixture"]
        elif sys.platform == "darwin":
            library = work / "fixture.dylib"
            linker = ["-dynamiclib"]
        else:
            library = work / "fixture.so"
            linker = ["-shared", "-fPIC"]
        run(*includes, *linker, c_source, "-o", library)

        mem = bytearray(64)

        @WRITE
        def write(_, address, src, size):
            if address + size > len(mem):
                return 0
            mem[address:address + size] = ctypes.string_at(src, size)
            return 1

        handle = ctypes.CDLL(str(library))
        try:
            fixture = handle.fp_fixture
            fixture.argtypes = [ctypes.POINTER(Frame)]
            fixture.restype = ctypes.c_uint32
            frame = Frame()
            frame.regs[3] = 8
            frame.fpscr = 0x810000
            frame.write = write
            assert fixture(ctypes.byref(frame)) == 0
            assert list(frame.extregs[:4]) == [0x40C00000] * 4   # four lanes of 6.0
            assert list(frame.extregs[8:12]) == [0x40404040] * 4
            assert list(frame.extregs[12:16]) == [0x00010000] * 4
            assert frame.fpscr == 0x20810000 and frame.cpsr == 0x20000000
            assert frame.regs[3] == 24 and mem[8:24] == struct.pack("<4f", *([6.0] * 4))
        finally:
            if sys.platform == "win32":
                import _ctypes
                _ctypes.FreeLibrary(handle._handle)
    print("Native alias-safe NEON broadcast, unfused multiply-accumulate, VFP flags and store verified.")


if __name__ == "__main__":
    main()
