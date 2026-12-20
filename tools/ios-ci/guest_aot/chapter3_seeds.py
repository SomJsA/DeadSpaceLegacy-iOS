#!/usr/bin/env python3
# This Source Code Form is subject to the Mozilla Public License, v. 2.0.
"""Supply extra --seed arguments for the original 1.3.34 Chapter 3 A32 table.

Append these to the existing whole-game roots. Pass --index after generation
to check all case blocks and the exclusion of the eight table data words.
"""
import argparse
import gzip
import hashlib
from pathlib import Path
import struct

GUEST = "4732db2574300a5407b783c72e0caa6002e961441379cbb86ef5780fa06d36f0"
BASE = 0x16D40C
FIRST = BASE + 8 * 4
END = 0x16D5F4
# CMP r1,#7; STR; BHI; LDR; MOV; LSL; LDR; ADD; LDR; ADD pc,r0,r1
GUARD = bytes.fromhex("070051e3982180e58000008a2c2090e50040a0e10101a0e1bc2092e504108fe2010090e701f080e0")


def roots(image):
    if hashlib.sha256(image).hexdigest() != GUEST:
        raise ValueError("Expected the pinned ARMv7 executable, not the outer IPA")
    offset = BASE - 0x1000
    if image[offset - len(GUARD):offset] != GUARD:
        raise ValueError("Unrecognized Chapter 3 dispatch")
    targets = tuple(BASE + n for n in struct.unpack_from("<8I", image, offset))
    if targets[0] != FIRST or any(t % 4 or not FIRST <= t < END for t in targets):
        raise ValueError("Invalid ARM case target")
    return targets


def verify_index(path):
    seen = set()
    with gzip.open(path, "rt", encoding="utf-8") as rows:
        for row in rows:
            if not row.startswith("Dead Space\t0x0016d"):
                continue
            _, pc, _, isa, size, _, status, _ = row.split("\t")
            addr = int(pc, 16)
            if BASE <= addr < END:
                if addr < FIRST or (isa, size, status) != ("arm", "4", "lowered"):
                    raise ValueError(f"Unexpected translation at {pc}")
                seen.add(addr)
    if seen != set(range(FIRST, END, 4)):
        raise ValueError("Incomplete Chapter 3 case blocks")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("guest", type=Path)
    parser.add_argument("--index", type=Path)
    args = parser.parse_args()
    seeds = roots(args.guest.read_bytes())
    if args.index:
        verify_index(args.index)
    print(" ".join(f"--seed {pc:#x}" for pc in seeds))
