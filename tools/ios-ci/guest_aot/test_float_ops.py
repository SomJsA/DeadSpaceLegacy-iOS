# This Source Code Form is subject to the Mozilla Public License, v. 2.0.
"""Execute emitted floating-point and SIMD instructions on a native fixture."""

import argparse
import ctypes
from pathlib import Path
import struct
import sys
import tempfile

from capstone import Cs, CS_ARCH_ARM, CS_MODE_ARM, CS_MODE_THUMB

from float_ops import C_HELPERS, lower
from test_translate import Frame, READ, WRITE, run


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

ALIGNED_THUMB_ASSEMBLY = """
.syntax unified
.fpu neon
.text
.thumb
    vst1.64 {d8, d9, d10, d11}, [r4:128]!
    vst1.64 {d12, d13, d14, d15}, [r4:128]
    vld1.64 {d16, d17, d18, d19}, [r5:128]!
    vldr s31, [r6, #4]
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
        code = ['#include "native.h"', C_HELPERS, "uint32_t fp_fixture(DSAotFrame *s) {",
                "DSAotFrame *b = s;"]
        for assembly, thumb in ((ASSEMBLY, False), (ALIGNED_THUMB_ASSEMBLY, True)):
            source.write_text(assembly, encoding="ascii")
            run(args.clang, "--target=armv7-none-eabi", "-c", source, "-o", arm_object)
            run(args.objcopy, "-O", "binary", "--only-section=.text", arm_object, arm_text)
            decoder = Cs(CS_ARCH_ARM, CS_MODE_THUMB if thumb else CS_MODE_ARM)
            decoder.detail = True
            machine_code = arm_text.read_bytes()
            if thumb:
                # The two stores in the captured startup prologue.
                assert machine_code[:8] == bytes.fromhex("04f9ed8204f9efc2")
            for instruction in decoder.disasm(machine_code, 0x1000):
                native = lower(instruction, thumb)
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

        mem = bytearray(512)
        mem[192:256] = bytes((0xA5,)) * 64
        loaded = [0x12340000 + i for i in range(8)]
        mem[256:288] = struct.pack("<8I", *loaded)
        mem[292:296] = struct.pack("<I", 0x87654321)

        @READ
        def read(_, address, dst, size):
            if address + size > len(mem):
                return 0
            ctypes.memmove(dst, bytes(mem[address:address + size]), size)
            return 1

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
            frame.regs[4] = 64
            frame.regs[5] = 256
            frame.regs[6] = 288
            stored = [0x11220000 + i for i in range(16)]
            frame.extregs[16:32] = stored
            frame.fpscr = 0x810000
            frame.read = read
            frame.write = write
            assert fixture(ctypes.byref(frame)) == 0
            assert list(frame.extregs[:4]) == [0x40C00000] * 4   # four lanes of 6.0
            assert list(frame.extregs[8:12]) == [0x40404040] * 4
            assert list(frame.extregs[12:16]) == [0x00010000] * 4
            assert frame.fpscr == 0x20810000 and frame.cpsr == 0x20000000
            assert frame.regs[3] == 24 and mem[8:24] == struct.pack("<4f", *([6.0] * 4))
            assert frame.regs[4] == 96 and mem[64:128] == struct.pack("<16I", *stored)
            assert mem[192:256] == bytes((0xA5,)) * 64
            assert frame.regs[5] == 288 and list(frame.extregs[32:40]) == loaded
            assert frame.extregs[31] == 0x87654321
        finally:
            if sys.platform == "win32":
                import _ctypes
                _ctypes.FreeLibrary(handle._handle)
    print("Native NEON broadcast, unfused arithmetic, aligned loads/stores and VFP displacement verified.")


if __name__ == "__main__":
    main()
