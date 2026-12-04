# This Source Code Form is subject to the Mozilla Public License, v. 2.0.
"""Synthetic encodings covering the jump table recovery contracts."""

import struct
import unittest

import capstone
from capstone import arm

from control_tables import recover_jump_table


def words(*values):
    return struct.pack(f"<{len(values)}I", *values)


def halfwords(*values):
    return struct.pack(f"<{len(values)}H", *values)


def arm_branch(pc, target):
    return 0xEA000000 | ((target - (pc + 8)) // 4 & 0xFFFFFF)


def thumb_guard(pc, target, condition=8):
    return 0xD000 | condition << 8 | ((target - (pc + 4)) // 2 & 0xFF)


def decode(data, start, thumb=False):
    mode = capstone.CS_MODE_THUMB if thumb else capstone.CS_MODE_ARM
    decoder = capstone.Cs(capstone.CS_ARCH_ARM, mode)
    decoder.detail = True
    return tuple(decoder.disasm(data, start))


def arm_fixture(index_bound=3, condition=9, compare_reg=3):
    start = 0x1000
    index = 3
    default = 0x1050
    entries = (0x1030, 0x1040, 0x1054, 0x1008)
    add = 0x008FF100 | condition << 28 | index
    code = words(
        0xE3500000 | compare_reg << 16 | index_bound,
        add,
        arm_branch(start + 8, default),
        *(arm_branch(start + 12 + i * 4, target) for i, target in enumerate(entries)),
    )
    return start, code.ljust(0x80, bytes((0,))), entries


def thumb_fixture(halfword=False, condition=8, default=0x102A, offsets=(4, 7, 4)):
    start = 0x1002 if halfword else 0x1000
    index = 1
    compare_bound = len(offsets) - (condition == 8)
    cmp_instruction = 0x2800 | index << 8 | compare_bound
    code = halfwords(
        cmp_instruction,
        thumb_guard(start + 2, default, condition),
        0xE8DF,
        0xF000 | (0x10 if halfword else 0) | index,
    )
    table = halfwords(*offsets) if halfword else bytes(offsets)
    return start, (code + table).ljust(0x80, bytes((0,)))


def recover(raw, start, instructions, predecessors=None, code_range=None):
    def read(address, width):
        low = address - start
        if not 0 <= low < len(raw):
            return None
        return raw[low : low + width]

    def inside(address, width):
        if code_range is not None:
            return code_range(address, width)
        return start <= address and address + width <= start + len(raw)

    return recover_jump_table(
        instructions[-1],
        instructions[:-1] if predecessors is None else predecessors,
        read_bytes=read,
        is_executable=inside,
    )


class JumpTableRecoveryTests(unittest.TestCase):
    def test_arm_words_are_code_and_keep_distinct_slot_targets(self):
        start, raw, expected = arm_fixture()
        result = recover(raw, start, decode(raw[:8], start))
        self.assertEqual(result.targets, expected)
        self.assertEqual(result.case_entries, (0x100C, 0x1010, 0x1014, 0x1018))
        self.assertEqual(result.default_target, 0x1008)
        self.assertEqual(result.index_register, arm.ARM_REG_R3)
        self.assertEqual(result.data_ranges, ())
        self.assertIsNone(result.unresolved)

    def test_arm_exclusive_lo_guard(self):
        start, raw, expected = arm_fixture(condition=3)
        result = recover(raw, start, decode(raw[:8], start))
        self.assertEqual(result.targets, expected[:3])

    def test_arm_rejects_mismatched_cmp_and_indirect_slot(self):
        start, raw, _ = arm_fixture(compare_reg=2)
        result = recover(raw, start, decode(raw[:8], start))
        self.assertEqual(result.unresolved, "arm_add_pc_cmp_does_not_bound_index")
        start, raw, _ = arm_fixture()
        raw = raw[:12] + words(0xE12FFF13) + raw[16:]
        result = recover(raw, start, decode(raw[:8], start))
        self.assertEqual(result.unresolved, "arm_add_pc_slot_is_not_unconditional_branch")
        self.assertEqual(result.targets, ())

    def test_arm_rejects_unbounded_or_outside_target(self):
        start, raw, _ = arm_fixture(index_bound=255)
        raw = words(0xE3530801) + raw[4:]  # CMP r3, #65536
        result = recover(raw, start, decode(raw[:8], start))
        self.assertEqual(result.unresolved, "arm_add_pc_case_count_outside_limit")
        start, raw, _ = arm_fixture()
        raw = raw[:12] + words(arm_branch(0x100C, 0x2000)) + raw[16:]
        result = recover(raw, start, decode(raw[:8], start))
        self.assertEqual(result.unresolved, "arm_add_pc_slot_or_target_outside_code")

    def test_thumb_byte_table_preserves_duplicate_cases_and_raw_length(self):
        start, raw = thumb_fixture()
        result = recover(raw, start, decode(raw[:8], start, thumb=True))
        self.assertEqual(result.targets, (0x1010, 0x1016, 0x1010))
        self.assertEqual(result.case_entries, result.targets)
        self.assertEqual(result.default_target, 0x102A)
        self.assertEqual(result.data_ranges, ((0x1008, 0x100B),))
        self.assertIsNone(result.unresolved)

    def test_thumb_halfword_base_does_not_word_align_pc(self):
        start, raw = thumb_fixture(halfword=True, condition=2)
        result = recover(raw, start, decode(raw[:8], start, thumb=True))
        self.assertEqual(result.targets, (0x1012, 0x1018, 0x1012))
        self.assertEqual(result.data_ranges, ((0x100A, 0x1010),))
        self.assertEqual(result.index_register, arm.ARM_REG_R1)

    def test_thumb_missing_or_nonadjacent_guard_claims_no_data(self):
        start, raw = thumb_fixture()
        instructions = decode(raw[:8], start, thumb=True)
        missing = recover(raw, start, instructions, predecessors=instructions[1:2])
        self.assertEqual(missing.unresolved, "thumb_table_missing_cmp_guard")
        distant = decode(raw[:2], start - 2, thumb=True)[0]
        noncontiguous = recover(raw, start, instructions, predecessors=(distant, instructions[1]))
        self.assertEqual(noncontiguous.unresolved, "thumb_table_cmp_guard_not_contiguous")
        self.assertEqual(missing.data_ranges + noncontiguous.data_ranges, ())

    def test_thumb_rejects_taken_guard_to_dispatch_and_case_to_inline_data(self):
        start, raw = thumb_fixture(default=0x1004)
        result = recover(raw, start, decode(raw[:8], start, thumb=True))
        self.assertEqual(result.unresolved, "thumb_table_default_reenters_dispatch_or_leaves_code")
        start, raw = thumb_fixture(offsets=(0, 7, 4))
        result = recover(raw, start, decode(raw[:8], start, thumb=True))
        self.assertEqual(result.unresolved, "thumb_table_target_inside_data_or_outside_code")
        self.assertEqual(result.data_ranges, ())

    def test_non_table_is_distinct_from_unresolved_table(self):
        raw = words(0xE2800001)
        self.assertIsNone(recover(raw, 0x1000, decode(raw, 0x1000)))
        raw = words(0xE28FF000)  # ADD pc, pc, #0 is a fixed branch, not a table.
        self.assertIsNone(recover(raw, 0x1000, decode(raw, 0x1000)))


if __name__ == "__main__":
    unittest.main()
