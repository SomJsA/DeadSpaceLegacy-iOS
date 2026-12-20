# This Source Code Form is subject to the Mozilla Public License, v. 2.0.
"""Synthetic encodings covering the jump table recovery contracts."""

import struct
import unittest

import capstone
from capstone import arm

from control_tables import recover_jump_table
from translate import Compiler, PINNED_IMAGE_SHA256, with_vertex_array_cases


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


def arm_taken_guard_fixture(condition=9):
    start, table, default = 0x1000, 0x1020, 0x1060
    targets = (0x102C, 0x1038, 0x1044)
    bound = len(targets) - (condition == 9)
    guard = (arm_branch(start + 4, start + 16) & 0x0FFFFFFF) | (condition << 28)
    code = words(
        0xE3510000 | bound, guard,       # CMP r1; BLS/BLO to setup.
        0xED9F0A10, arm_branch(start + 12, default),  # Default: VLDR; B.
        0xE28F2008, 0xE1A01101, 0xE7911002, 0xE081F002,  # ADR/LSL/LDR/ADD PC.
        *(target - table for target in targets),
    )
    raw = bytearray(code.ljust(0x80, b"\0"))
    for addr in (*targets, default):
        raw[addr - start:addr - start + 4] = words(0xE12FFF1E)  # BX LR.
    image = {"executable_sections": [
        {"name": "__text", "vm_address": start, "file_offset": 0, "size": len(raw)},
    ], "isa_hints": [], "function_starts": []}
    return image, raw, start, table, targets, default


def arm_spilled_guard_fixture():
    start, table, default = 0x1000, 0x1038, 0x1070
    targets = (0x1044, default, 0x1050)
    code = words(
        0xE3510002, 0xE58D0010, 0xE300003F, 0xE507000C,  # CMP, STR, MOVW, STR
        0x9A000002, 0xE517100C, 0xE5071008, arm_branch(start + 28, default),
        0xE28F3010, 0xE1A00101, 0xE517200C, 0xE7900003, 0xE5072008, 0xE080F003,
        *(target - table for target in targets),
    )
    raw = bytearray(code.ljust(0x80, b"\0"))
    for target in targets:
        raw[target - start:target - start + 4] = words(0xE12FFF1E)
    image = {"executable_sections": [
        {"name": "__text", "vm_address": start, "file_offset": 0, "size": len(raw)},
    ], "isa_hints": [], "function_starts": []}
    return image, raw, start, table, targets


def arm_conditional_return_fixture():
    start, table = 0x1000, 0x1018
    offsets = (0xAC, 0x64, 0x70, 0x94, 0xA0, 0x4C, 0x58, 0x7C, 0x88, 0xB0, 0x34, 0x34, 0x40)
    targets = tuple(table + offset for offset in offsets)
    code = words(
        0xE351000C, 0x88BD8080,  # CMP r1, #12; POPHI {r7, pc}.
        0xE28F2008, 0xE1A01101, 0xE7911002, 0xE081F002,  # ADR/LSL/LDR/ADD PC.
        *offsets,
    )
    raw = bytearray(code.ljust(0x100, b"\0"))
    for target in targets:
        raw[target - start:target - start + 4] = words(0xE8BD8080)
    image = {"executable_sections": [
        {"name": "__text", "vm_address": start, "file_offset": 0, "size": len(raw)},
    ], "isa_hints": [], "function_starts": []}
    return image, raw, start, table, targets


def arm_conditional_return_mvn_fixture():
    start, table = 0x1000, 0x101c
    offsets = (0x10, 0x28, 0x1c, 0x34)
    targets = tuple(table + offset for offset in offsets)
    code = words(
        0xE3510003, 0xE3E00000, 0x88BD8080,  # CMP r1, #3; MVN r0, #0; POPHI {r7, pc}.
        0xE28F2008, 0xE1A00101, 0xE7900002, 0xE080F002,  # ADR/LSL/LDR/ADD PC.
        *offsets,
    )
    raw = bytearray(code.ljust(0x80, b"\0"))
    for target in targets:
        raw[target - start:target - start + 4] = words(0xE8BD8080)
    image = {"executable_sections": [
        {"name": "__text", "vm_address": start, "file_offset": 0, "size": len(raw)},
    ], "isa_hints": [], "function_starts": []}
    return image, raw, start, table, targets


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


def thumb_address_setup_fixture(halfword=False):
    start, default = 0x1000, 0x1030
    code = halfwords(0x2902, thumb_guard(start + 2, default),  # CMP r1; BHI
                     0xF24B, 0x3260, 0xF2C0, 0x024F, 0x447A,  # MOVW/MOVT r2; ADD r2, pc
                     0xE8DF, 0xF011 if halfword else 0xF001)
    table = start + len(code)
    offsets = (3, 5, 7)
    data = halfwords(*offsets) if halfword else bytes(offsets)
    targets = tuple(table + offset * 2 for offset in offsets)
    raw = bytearray((code + data).ljust(0x40, b"\0"))
    for target in (*targets, default):
        raw[target - start : target - start + 2] = halfwords(0x4770)
    return start, bytes(raw), table, len(data), targets


def thumb_long_setup_fixture():
    start, default = 0x1000, 0x1060
    setup = bytes.fromhex("4cf2e208 0026 c0f25008 44f2504b c0f2510b f844 fb44 4ff0000a 0024")
    code = halfwords(0x2802, thumb_guard(start + 2, default)) + setup + halfwords(0xE8DF, 0xF010)
    table = start + len(code)
    offsets = (3, 5, 7)
    data = halfwords(*offsets)
    targets = tuple(table + 2 * offset for offset in offsets)
    raw = bytearray((code + data).ljust(0x70, b"\0"))
    for target in (*targets, default):
        raw[target - start : target - start + 2] = halfwords(0x4770)
    return start, bytes(raw), table, len(data), targets


def thumb_it_return_fixture(halfword=False, inclusive=True):
    start = 0x1000
    compare = 0x2902 if inclusive else 0x2903  # CMP r1, #2 or #3
    condition = 0xBF88 if inclusive else 0xBF28
    code = halfwords(compare, condition, 0xBD90, 0xE8DF, 0xF011 if halfword else 0xF001)
    table = start + len(code)
    offsets = (3, 5, 7)
    data = halfwords(*offsets) if halfword else bytes(offsets)
    targets = tuple(table + 2 * offset for offset in offsets)
    raw = bytearray((code + data).ljust(0x40, b"\0"))
    for target in targets:
        raw[target - start : target - start + 2] = halfwords(0x4770)
    return start, bytes(raw), table, len(data), targets


def thumb_shift_bound_fixture(*, halfword=True, inclusive=True, compare=None, predicated=False):
    start, default = 0x1000, 0x1040
    compare = compare if compare is not None else (0x2901 if inclusive else 0x2902,)
    condition = 8 if inclusive else 2
    code = halfwords(0xBF08) if predicated else b""
    code += halfwords(0x0841, *compare)  # LSRS r1, r0, #1; CMP r1, #bound.
    code += halfwords(thumb_guard(start + len(code), default, condition), 0xE8DF,
                      0xF010 if halfword else 0xF000)
    table = start + len(code)
    offsets = (4, 6, 8, 10)
    data = halfwords(*offsets) if halfword else bytes(offsets)
    targets = tuple(table + 2 * offset for offset in offsets)
    raw = bytearray((code + data).ljust(0x60, b"\0"))
    for target in (*targets, default):
        raw[target - start : target - start + 2] = halfwords(0x4770)
    return start, bytes(raw), table, len(data), targets


def arm_offset_fixture(move=True, inclusive=True, offsets=(0x34, 0x50, 0x64, 0x78, 0x14)):
    start, default = 0x1000, 0x1070
    guard = (arm_branch(start + 4, default) & 0x0fffffff) | (8 if inclusive else 2) << 28
    compare = 0xE3520000 | (len(offsets) - int(inclusive))  # CMP r2, #bound
    adr = 0xE28F1000 | (0xC if move else 0x8)  # ADD r1, pc, #disp
    code = words(compare, guard, adr, *(0xE1A05000,) if move else (),  # MOV r5, r0
                 0xE1A00102, 0xE7900001, 0xE080F001)  # LSL; LDR; ADD pc, r0, r1
    table = start + len(code)
    targets = tuple(table + offset for offset in offsets)
    result = bytearray((code + words(*(offset & 0xffffffff for offset in offsets))).ljust(0xA0, b"\0"))
    for target in {default, *targets}:
        if table + 4 * len(offsets) <= target <= start + len(result) - 4:
            result[target - start : target - start + 4] = words(0xE12FFF1E)  # BX lr
    return start, bytes(result), table, targets, default


def arm_scaled_first_fixture(move=True, scale_first=True):
    start, default = 0x1000, 0x1070
    guard = (arm_branch(start + 4, default) & 0x0FFFFFFF) | 0x80000000
    scale = 0xE1A04102  # LSL r4, r2, #2.
    scratch = (0xE1A05000,) if move else ()
    # Reuse r2 as the PC-relative base. Adjust its immediate to retain
    # the same inline table position when checking the invalid order.
    address = 0xE28F2000 | (4 + 4 * len(scratch) + (0 if scale_first else 4))
    setup = (scale, address, *scratch) if scale_first else (address, *scratch, scale)
    code = words(0xE3520002, guard, *setup, 0xE7944002, 0xE084F002)
    table = start + len(code)
    offsets = (0x0C, 0x20, 0x2C)
    targets = tuple(table + offset for offset in offsets)
    raw = bytearray((code + words(*offsets)).ljust(0x80, b"\0"))
    for target in (*targets, default):
        raw[target - start : target - start + 4] = words(0xE12FFF1E)
    return start, bytes(raw), table, targets, default


def arm_late_move_fixture(move=0xE3A02001, scaled=0, index=0):
    start, default = 0x1000, 0x1070
    offsets = (0x0C, 0x20, 0x2C)
    guard = (arm_branch(start + 4, default) & 0x0FFFFFFF) | 0x80000000
    # CMP index; BHI; ADD r1, pc, #12; LSL scaled, index, #2; scratch write.
    code = words(0xE3500002 | index << 16, guard, 0xE28F100C, 0xE1A00100 | scaled << 12 | index, move,
                 0xE7900001 | scaled << 16, 0xE080F001)  # LDR r0, [scaled, r1]; ADD pc, r0, r1.
    table = start + len(code)
    targets = tuple(table + offset for offset in offsets)
    raw = bytearray((code + words(*offsets)).ljust(0x80, b"\0"))
    for target in (*targets, default):
        raw[target - start : target - start + 4] = words(0xE12FFF1E)
    return start, bytes(raw), table, targets, default


def arm_interleaved_address_fixture():
    start, default = 0x1000, 0x1070
    guard = (arm_branch(start + 4, default) & 0x0FFFFFFF) | 0x80000000
    code = words(
        0xE3500002, guard,
        0xE30D457C, 0xE1A00100, 0xE3404075,    # MOVW r4; LSL r0; MOVT r4.
        0xE28F1008, 0xE08F4004,               # Table base in r1; rebase scratch r4.
        0xE7900001, 0xE080F001,               # LDR r0, [r0, r1]; ADD pc, r0, r1.
    )
    offsets = (0x0C, 0x20, 0x2C)
    table = start + len(code)
    targets = tuple(table + offset for offset in offsets)
    raw = bytearray((code + words(*offsets)).ljust(0x80, b"\0"))
    for target in (*targets, default):
        raw[target - start : target - start + 4] = words(0xE12FFF1E)
    return start, bytes(raw), table, targets, default


def arm_double_copy_fixture():
    start, default = 0x1000, 0x1070
    guard = (arm_branch(start + 4, default) & 0x0FFFFFFF) | 0x80000000
    code = words(
        0xE3520002, guard,
        0xE1A06000, 0xE1A00102, 0xE28F2008, 0xE1A05001,  # Copy r0; scale r2; rebase r2; copy r1.
        0xE7900002, 0xE080F002,                         # LDR r0, [r0, r2]; ADD pc, r0, r2.
    )
    offsets = (0x0C, 0x20, 0x2C)
    table = start + len(code)
    targets = tuple(table + offset for offset in offsets)
    raw = bytearray((code + words(*offsets)).ljust(0x80, b"\0"))
    for target in (*targets, default):
        raw[target - start : target - start + 4] = words(0xE12FFF1E)
    return start, bytes(raw), table, targets, default


def arm_store_before_guard_fixture(store=0xE5802218, extra_stores=()):
    start, default = 0x1000, 0x1070
    guard_pc = start + 8 + 4 * len(extra_stores)
    guard = (arm_branch(guard_pc, default) & 0x0FFFFFFF) | 0x80000000
    # CMP r1,#2; scheduled stores; BHI; ADR r2; LSL r1; MOV r5,r0.
    code = words(0xE3510002, store, *extra_stores, guard, 0xE28F200C, 0xE1A01101, 0xE1A05000,
                 0xE7910002, 0xE080F002)  # LDR r0,[r1,r2]; ADD pc,r0,r2.
    offsets = (0x0C, 0x20, 0x2C)
    table = start + len(code)
    targets = tuple(table + offset for offset in offsets)
    raw = bytearray((code + words(*offsets)).ljust(0x80, b"\0"))
    for target in (*targets, default):
        raw[target - start : target - start + 4] = words(0xE12FFF1E)
    return start, bytes(raw), table, targets, default


def arm_neon_interleaved_fixture(before_guard=0xF2010D00, before_load=0xF2008D02):
    start, default = 0x1000, 0x1070
    guard = (arm_branch(start + 8, default) & 0x0FFFFFFF) | 0x80000000
    # The vector work does not change the core bounds or address registers.
    code = words(0xE3510002, before_guard, guard, 0xE28F200C, 0xE1A01101,
                 before_load, 0xE7911002, 0xE081F002)
    offsets = (0x0C, 0x20, 0x2C)
    table = start + len(code)
    targets = tuple(table + offset for offset in offsets)
    raw = bytearray((code + words(*offsets)).ljust(0x80, b"\0"))
    for target in (*targets, default):
        raw[target - start : target - start + 4] = words(0xE12FFF1E)
    return start, bytes(raw), table, targets, default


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


class CurveTableTests(unittest.TestCase):
    def fixture(self, edit=None, *, as_image=False):
        start = 0x4000
        ops = [0xE3500006, 0xEEB78A00, 0xEE810A00, 0x8A000028, 0xE28F100C,
               0xE1A00100, 0xF2281D00, 0xE7900001, 0xE080F001]
        offsets = [28, 52, 60, 72, 84, 100, 100]
        values = ops + offsets
        if edit:
            values[edit[0]] = edit[1]
        raw = words(*values) + words(*([0xE12FFF1E] * 40))
        if as_image:
            return start, raw
        return recover(raw, start, decode(raw[:36], start))

    def test_curve_dispatch_including_repeated_destination(self):
        tab = self.fixture()
        self.assertFalse(tab.unresolved)
        self.assertEqual(tab.case_entries, (0x4040, 0x4058, 0x4060, 0x406c,
                                           0x4078, 0x4088, 0x4088))
        self.assertEqual(tab.guarded_fallthrough, 0x4004)
        self.assertEqual(tab.data_ranges, ((0x4024, 0x4040),))
        self.assertEqual(tab.default_target, 0x40b4)

    def test_curve_cfg_rejects_entry_after_cmp(self):
        start, raw = self.fixture(as_image=True)
        section = {"name": "__text", "vm_address": start, "file_offset": 0, "size": len(raw)}
        image = {"executable_sections": [section], "isa_hints": [], "function_starts": []}
        targets = set(self.fixture().case_entries)
        for extra in ((), (start + 4,), (start + 8,), (start + 12,), (start + 24,)):
            with self.subTest(extra=extra):
                compiler = Compiler(image, raw)
                compiler.recover([start, *extra])
                decoded = {i.key for page in compiler.instructions.values() for i in page}
                if extra:
                    self.assertTrue(decoded.isdisjoint(targets))
                    self.assertEqual(compiler.table_bytes, [])
                else:
                    self.assertTrue(targets.issubset(decoded))
                    self.assertEqual(compiler.table_bytes, [(start + 36, start + 64)])

    def test_curve_requires_exact_flag_preserving_ops_and_bounded_targets(self):
        for bad in ((1, 0xE3A00008), (2, 0xEEF1FA10), (3, 0xCA000028),
                    (4, 0xE28F1008), (6, 0xE1A00001), (7, 0xE7900003),
                    (11, 4), (11, 0x1000), (11, 61)):
            with self.subTest(bad=bad):
                self.assertTrue(self.fixture(bad).unresolved)


class VertexArrayTests(unittest.TestCase):
    def test_bounded_vertex_cases(self):
        guest = bytearray(0x53C214)
        struct.pack_into("<5I", guest, 0x53C200, 20, 40, 60, 356, 168)
        seeds = (0x16D42C, 0x53D214)
        cases = with_vertex_array_cases(seeds, guest, PINNED_IMAGE_SHA256, whole=True, fixture=False)
        self.assertEqual(cases, (*seeds, 0x53D228, 0x53D23C, 0x53D364, 0x53D2A8))
        self.assertEqual(with_vertex_array_cases(cases, guest, PINNED_IMAGE_SHA256,
                                                 whole=True, fixture=False), cases)
        guest[0x53C200] = 0  # Do not seed the offsets as instructions.
        with self.assertRaises(ValueError):
            with_vertex_array_cases(seeds, guest, PINNED_IMAGE_SHA256, whole=True, fixture=False)

    def test_no_vertex_roots_in_other_images_or_partial_runs(self):
        for digest, whole, fixture in (("different", True, False),
                                       (PINNED_IMAGE_SHA256, False, False),
                                       (PINNED_IMAGE_SHA256, True, True)):
            self.assertEqual(with_vertex_array_cases([0x1000], b"", digest,
                                                      whole=whole, fixture=fixture), (0x1000,))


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

    def test_arm_offset_table_with_scheduled_move_and_signed_offsets(self):
        for move, inclusive, offsets in (
            (True, True, (0x34, 0x50, 0x64, 0x78, 0x14)),
            (False, False, (-0x18, 0x28, 0x28)),
        ):
            with self.subTest(move=move):
                start, raw, table, targets, default = arm_offset_fixture(move, inclusive, offsets)
                result = recover(raw, start, decode(raw[:table - start], start))
                self.assertIsNone(result.unresolved)
                self.assertEqual(result.targets, targets)
                self.assertEqual(result.case_entries, targets)
                self.assertEqual(result.default_target, default)
                self.assertEqual(result.index_register, arm.ARM_REG_R2)
                self.assertEqual(result.data_ranges, ((table, table + 4 * len(offsets)),))

    def test_arm_offset_rejects_bad_register_flow_unsigned_guard_and_targets(self):
        start, raw, table, _, _ = arm_offset_fixture()
        cases = (
            (4, 0xCA000019, "arm_offset_missing_unsigned_guard"),  # BGT is signed.
            (12, 0xE1A02000, "arm_offset_move_changes_table_state"),  # MOV r2, r0.
            (16, 0xE1A00103, "arm_offset_cmp_does_not_bound_index"),  # Scale r3.
            (20, 0xE7100001, "arm_offset_table_operand_shape"),       # LDR with subtraction.
            (table - start, 0, "arm_offset_target_inside_table_or_outside_code"),
        )
        for position, replacement, reason in cases:
            with self.subTest(reason=reason):
                changed = raw[:position] + words(replacement) + raw[position + 4:]
                result = recover(changed, start, decode(changed[:table - start], start))
                self.assertEqual(result.unresolved, reason)
                self.assertEqual(result.data_ranges, ())

    def test_arm_offset_cfg_checks_for_independent_entry_and_marks_data(self):
        start, raw, table, targets, default = arm_offset_fixture()
        section = {"name": "__text", "vm_address": start, "file_offset": 0, "size": len(raw)}
        image = {"executable_sections": [section], "isa_hints": [], "function_starts": []}
        for alternate in ((), (start + 16,)):
            with self.subTest(alternate=alternate):
                compiler = Compiler(image, raw)
                report = compiler.recover([start, *alternate])
                decoded = {item.key for page in compiler.instructions.values() for item in page}
                self.assertIn(default, decoded)
                self.assertNotIn(table, decoded)
                if alternate:
                    self.assertTrue(decoded.isdisjoint(targets))
                    self.assertEqual(compiler.table_bytes, [])
                else:
                    self.assertTrue(set(targets).issubset(decoded))
                    self.assertEqual(compiler.table_bytes, [(table, table + len(targets) * 4)])
                    self.assertEqual(report["jump_tables"]["case_count"], len(targets))

    def test_late_move_arm_table_accepts_immediate_and_register_scratch_moves(self):
        for move in (0xE3A02001, 0xE1A02000):
            with self.subTest(move=hex(move)):
                start, raw, table, targets, default = arm_late_move_fixture(move)
                result = recover(raw, start, decode(raw[:table - start], start))
                self.assertIsNone(result.unresolved)
                self.assertEqual(result.targets, targets)
                self.assertEqual(result.case_entries, targets)
                self.assertEqual(result.default_target, default)
                self.assertEqual(result.index_register, arm.ARM_REG_R0)
                self.assertEqual(result.data_ranges, ((table, table + 4 * len(targets)),))

    def test_late_move_arm_table_rejects_clobbers_and_conditional_scratch_move(self):
        for move in (0xE3A00001, 0xE3A01001, 0xE3A04001, 0xE3A0D001, 0xE3A0F001,
                     0xE1A0200F, 0x13A02001, 0xE3B02001):
            with self.subTest(move=hex(move)):
                start, raw, table, _, _ = arm_late_move_fixture(move, scaled=4)
                result = recover(raw, start, decode(raw[:table - start], start))
                self.assertIsNotNone(result.unresolved)
                self.assertEqual(result.targets, ())
                self.assertEqual(result.data_ranges, ())

    def test_late_move_arm_table_rejects_direct_entry_at_scale_or_move(self):
        start, raw, table, targets, _ = arm_late_move_fixture()
        section = {"name": "__text", "vm_address": start, "file_offset": 0, "size": len(raw)}
        image = {"executable_sections": [section], "isa_hints": [], "function_starts": []}
        for bypass in (None, start + 12, start + 16):
            with self.subTest(bypass=bypass):
                seeds = [start]
                code = raw
                if bypass is not None:
                    branch = start + 0x74
                    code = raw[:branch - start] + words(arm_branch(branch, bypass)) + raw[branch - start + 4:]
                    seeds.append(branch)
                compiler = Compiler(image, code)
                compiler.recover(seeds)
                decoded = {item.pc for page in compiler.instructions.values() for item in page}
                if bypass is None:
                    self.assertTrue(set(targets).issubset(decoded))
                    self.assertEqual(compiler.table_bytes, [(table, table + 4 * len(targets))])
                else:
                    self.assertTrue(decoded.isdisjoint(targets))
                    self.assertEqual(compiler.table_bytes, [])

    def test_late_mvn_recovers_cases_and_preserves_the_original_instruction(self):
        start, raw, table, targets, default = arm_late_move_fixture(0xE3E00000, scaled=4, index=4)
        result = recover(raw, start, decode(raw[:table - start], start))
        self.assertIsNone(result.unresolved)
        self.assertEqual((result.targets, result.default_target), (targets, default))
        self.assertEqual(result.guarded_fallthrough, start + 4)
        image = {"executable_sections": [
            {"name": "__text", "vm_address": start, "file_offset": 0, "size": len(raw)},
        ], "isa_hints": [], "function_starts": []}
        compiler = Compiler(image, raw)
        compiler.recover([start])
        decoded = {op.key: op for page in compiler.instructions.values() for op in page}
        self.assertTrue(set(targets) <= decoded.keys())
        self.assertEqual(compiler.table_bytes, [(table, table + 12)])
        baseline = Compiler(image, raw)
        baseline.recover([start], observed=[start + 16])
        unproved = {op.key: op for page in baseline.instructions.values() for op in page}
        self.assertEqual(baseline.table_bytes, [])
        self.assertEqual(decoded[start + 16], unproved[start + 16])
        self.assertEqual(decoded[start + 16].encoding, 0xE3E00000)

    def test_late_mvn_rejects_unproven_encoding_and_live_register_clobber(self):
        for move, scaled, index in (
            (0xE3E00001, 4, 4),  # Different immediate.
            (0xE3E00100, 4, 4),  # Different encoding of the same constant.
            (0xE3E01000, 4, 4),  # Different destination.
            (0xE1E00004, 4, 4),  # Register source.
            (0x13E00000, 4, 4),  # Predicated.
            (0xE3F00000, 4, 4),  # Flag setting.
            (0xE3E00000, 0, 4),  # Clobbers the scaled index.
            (0xE3E00000, 4, 0),  # Clobbers the index register itself.
        ):
            with self.subTest(move=hex(move), scaled=scaled, index=index):
                start, raw, table, _, _ = arm_late_move_fixture(move, scaled, index)
                result = recover(raw, start, decode(raw[:table - start], start))
                self.assertIsNotNone(result.unresolved)
                self.assertEqual(result.targets, ())
        start, raw, table, _, _ = arm_late_move_fixture(0xE3E00000, scaled=4, index=4)
        base_clobber = (raw[:8] + words(0xE28F000C) + raw[12:20]
                        + words(0xE7944000, 0xE084F000) + raw[28:])
        wrong_order = raw[:12] + raw[16:20] + raw[12:16] + raw[20:]
        for changed in (base_clobber, wrong_order):
            result = recover(changed, start, decode(changed[:table - start], start))
            self.assertIsNotNone(result.unresolved)
            self.assertEqual(result.targets, ())

    def test_late_mvn_rejects_early_and_late_guard_bypasses(self):
        start, raw, _, targets, _ = arm_late_move_fixture(0xE3E00000, scaled=4, index=4)
        image = {"executable_sections": [
            {"name": "__text", "vm_address": start, "file_offset": 0, "size": len(raw)},
        ], "isa_hints": [], "function_starts": []}
        for offset in (4, 8, 12, 16, 20, 24):
            with self.subTest(offset=offset):
                bypass = start + offset
                compiler = Compiler(image, raw)
                compiler.recover([start, bypass])
                self.assertEqual(compiler.table_bytes, [])
                branch = start + 0x74
                directed = raw[:branch - start] + words(arm_branch(branch, bypass)) + raw[branch - start + 4:]
                compiler = Compiler(image, directed)
                compiler.recover([start, branch])
                self.assertEqual(compiler.table_bytes, [])
                case = targets[0] - start
                recursive = raw[:case] + words(arm_branch(targets[0], bypass)) + raw[case + 4:]
                compiler = Compiler(image, recursive)
                with self.assertRaisesRegex(ValueError, "late alternate entry invalidated A32 table guard"):
                    compiler.recover([start])

    def test_arm_interleaved_address_resolves_only_bounded_entries(self):
        start, raw, table, targets, default = arm_interleaved_address_fixture()
        result = recover(raw, start, decode(raw[:table - start], start))
        self.assertIsNone(result.unresolved)
        self.assertEqual(result.targets, targets)
        self.assertEqual(result.case_entries, targets)
        self.assertEqual(result.default_target, default)
        self.assertEqual(result.index_register, arm.ARM_REG_R0)
        self.assertEqual(result.data_ranges, ((table, table + 12),))

    def test_arm_interleaved_address_rejects_inexact_state_and_extent(self):
        start, raw, table, _, _ = arm_interleaved_address_fixture()
        cases = (
            (4, 0xCA000019),          # Signed BGT.
            (8, 0xE30D057C),          # Scratch clobbers index.
            (8, 0xE30D157C),          # Scratch aliases base.
            (12, 0xE1A01100),         # Scale overwrites base.
            (16, 0xE3405075),         # MOVT writes a different register.
            (16, 0x13404075),         # Conditional MOVT.
            (24, 0xE09F4004),         # ADDS changes flags.
            (24, 0xE08D4004),         # Rebase reads SP.
            (24, 0xE08F4000),         # Rebase reads live index.
            (24, 0xE08F4084),         # Rebase has a shifted operand.
            (28, 0xE7100001),         # LDR subtracts one table operand.
            (0, 0xE3500801),          # CMP r0, #65536.
            (table - start, 0),       # Target inside table data.
            (table - start, 0x80),    # Target outside code.
            (table - start, 0xffffffec), # Target inside guarded sequence.
        )
        for position, replacement in cases:
            with self.subTest(offset=position, opcode=hex(replacement)):
                changed = raw[:position] + words(replacement) + raw[position + 4:]
                result = recover(changed, start, decode(changed[:table - start], start))
                self.assertIsNotNone(result.unresolved)
                self.assertEqual(result.targets, ())
                self.assertEqual(result.data_ranges, ())
        truncated = raw[:table - start + 8]
        result = recover(truncated, start, decode(raw[:table - start], start))
        self.assertEqual(result.unresolved, "arm_offset_truncated_table")

    def test_arm_interleaved_address_cfg_rejects_bypasses_or_table_code(self):
        start, raw, table, targets, _ = arm_interleaved_address_fixture()
        section = {"name": "__text", "vm_address": start, "file_offset": 0, "size": len(raw)}
        image = {"executable_sections": [section], "isa_hints": [], "function_starts": []}
        compiler = Compiler(image, raw)
        compiler.recover([start])
        self.assertEqual(compiler.table_bytes, [(table, table + 12)])
        for offset in range(4, table - start, 4):
            with self.subTest(bypass=offset):
                branch = start + 0x74
                code = raw[:0x74] + words(arm_branch(branch, start + offset)) + raw[0x78:]
                compiler = Compiler(image, code)
                compiler.recover([start, branch])
                decoded = {inst.key for group in compiler.instructions.values() for inst in group}
                self.assertTrue(decoded.isdisjoint(targets))
                self.assertEqual(compiler.table_bytes, [])

        compiler = Compiler(image, raw)
        report = compiler.recover([start, table])
        self.assertEqual(compiler.table_bytes, [])
        self.assertIn("unresolved:inline_bytes_already_claimed_as_code", report["jump_tables"])

    def test_arm_double_copy_resolves_and_marks_only_table_data(self):
        start, raw, table, targets, default = arm_double_copy_fixture()
        result = recover(raw, start, decode(raw[:table - start], start))
        self.assertIsNone(result.unresolved)
        self.assertEqual(result.targets, targets)
        self.assertEqual(result.default_target, default)
        self.assertEqual(result.index_register, arm.ARM_REG_R2)
        self.assertEqual(result.data_ranges, ((table, table + 12),))
        section = {"name": "__text", "vm_address": start, "file_offset": 0, "size": len(raw)}
        image = {"executable_sections": [section], "isa_hints": [], "function_starts": []}
        compiler = Compiler(image, raw)
        compiler.recover([start])
        decoded = {inst.key for group in compiler.instructions.values() for inst in group}
        self.assertTrue({start + 8, start + 20, *targets}.issubset(decoded))
        self.assertTrue(set(range(table, table + 12, 4)).isdisjoint(decoded))
        self.assertEqual(compiler.table_bytes, [(table, table + 12)])
        for offset in range(4, table - start, 4):
            with self.subTest(bypass=offset):
                branch = start + 0x74
                code = raw[:0x74] + words(arm_branch(branch, start + offset)) + raw[0x78:]
                compiler = Compiler(image, code)
                compiler.recover([start, branch])
                self.assertEqual(compiler.table_bytes, [])

    def test_arm_double_copy_rejects_clobbers_flags_and_bad_extents(self):
        start, raw, table, _, _ = arm_double_copy_fixture()
        replacements = (
            (8, 0xE1A00000),         # Early copy writes the scaled register.
            (8, 0xE1A02000),         # Early copy clobbers the index before scaling.
            (8, 0xE1A06F80),         # Shifted source.
            (8, 0xE1A0600F),         # Special-register source.
            (8, 0xE1B06000),         # Flag-setting copy.
            (20, 0x11A05001),        # Predicated copy.
            (20, 0xE1A00001),        # Later copy clobbers the scaled register.
            (20, 0xE1A02001),        # Later copy clobbers the table base.
            (20, 0xE1A0D001),        # Special-register destination.
            (16, 0xE28F200C),        # Table base no longer points just past the jump.
            (table - start, 0),      # Target points inside the inline data.
        )
        for position, replacement in replacements:
            with self.subTest(offset=position, opcode=hex(replacement)):
                changed = raw[:position] + words(replacement) + raw[position + 4:]
                result = recover(changed, start, decode(changed[:table - start], start))
                self.assertIsNotNone(result.unresolved)
                self.assertEqual(result.targets, ())
                self.assertEqual(result.data_ranges, ())
        truncated = raw[:table - start + 8]
        result = recover(truncated, start, decode(raw[:table - start], start))
        self.assertEqual(result.unresolved, "arm_offset_truncated_table")

    def test_spilled_guard_recovers_cases_without_decoding_offsets(self):
        image, raw, start, table, targets = arm_spilled_guard_fixture()
        compiler = Compiler(image, raw)
        compiler.recover([start])
        self.assertEqual(compiler.table_bytes, [(table, table + 12)])
        pcs = {i.pc for page in compiler.instructions.values() for i in page}
        self.assertEqual(pcs, {*range(start, table, 4), *targets})

    def test_spilled_guard_refuses_changed_flow(self):
        for offset, opcode in (
                (4, 0xE5AD0010),   # Writeback.
                (8, 0xE300103F),   # MOVW changes the bounded index.
                (8, 0xE3500000),   # Flags overwritten before guard.
                (16, 0xDA000002),  # Signed BLE.
                (28, 0xE1A00000),  # Default falls through.
                (40, 0xE517300C),  # Reload overwrites the table base.
                (48, 0xE507F008),  # Unexpected store.
                (56, 0),           # First target inside the table.
                (60, 0x100)):      # Second target outside code.
            with self.subTest(offset=offset, opcode=hex(opcode)):
                image, raw, start, _, _ = arm_spilled_guard_fixture()
                raw[offset:offset + 4] = words(opcode)
                compiler = Compiler(image, raw)
                compiler.recover([start])
                self.assertEqual(compiler.table_bytes, [])

    def test_spilled_guard_refuses_mid_sequence_entry(self):
        image, raw, start, _, targets = arm_spilled_guard_fixture()
        for offset in (*range(4, 20, 4), *range(32, 56, 4)):
            bypass = start + offset
            with self.subTest(offset=offset):
                for observed in (False, True):
                    compiler = Compiler(image, raw)
                    compiler.recover([start] if observed else [start, bypass],
                                     observed=[bypass] if observed else [])
                    self.assertEqual(compiler.table_bytes, [])
                case = targets[0]
                modified = bytearray(raw)
                modified[case - start:case - start + 4] = words(arm_branch(case, bypass))
                with self.assertRaisesRegex(ValueError, "late alternate entry"):
                    Compiler(image, modified).recover([start])

    def test_arm_taken_guard_recovers_cases_and_keeps_independent_default(self):
        for condition in (9, 3):  # BLS/BLO
            with self.subTest(condition=condition):
                image, raw, start, table, targets, default = arm_taken_guard_fixture(condition)
                prior = decode(raw[:table - start], start)
                result = recover_jump_table(
                    prior[-1], prior[:-1], taken_arm_guard=True,
                    read_bytes=lambda addr, count: raw[addr - start:addr - start + count],
                    is_executable=lambda addr, size: 0 <= addr - start <= len(raw) - size,
                )
                self.assertIsNone(result.unresolved)
                self.assertEqual((result.targets, result.default_target), (targets, default))
                compiler = Compiler(image, raw)
                compiler.recover([start])
                translated = {item.pc for page in compiler.instructions.values() for item in page}
                self.assertTrue({*targets, start + 8, start + 12, default}.issubset(translated))
                self.assertTrue(set(range(table, table + 12, 4)).isdisjoint(translated))
                self.assertEqual(compiler.table_bytes, [(table, table + 12)])

    def test_arm_taken_guard_rejects_competing_branch_and_independent_roots(self):
        image, raw, start, _, targets, _ = arm_taken_guard_fixture()
        for bypass in (start + 4, start + 16, start + 20, start + 24, start + 28):
            with self.subTest(bypass=hex(bypass)):
                for observed in (False, True):
                    compiler = Compiler(image, raw)
                    compiler.recover([start] if observed else [start, bypass],
                                     observed=[bypass] if observed else [])
                    self.assertEqual(compiler.table_bytes, [])
                branch = start + 0x74
                raw[branch - start:branch - start + 4] = words(arm_branch(branch, bypass))
                compiler = Compiler(image, raw)
                compiler.recover([start, branch])
                translated = {item.pc for page in compiler.instructions.values() for item in page}
                self.assertTrue(set(targets).isdisjoint(translated))
                self.assertEqual(compiler.table_bytes, [])

    def test_arm_taken_guard_rejects_unbounded_default_and_wrong_register(self):
        for offset, opcode in (
                (0, 0xE3500002),  # CMP binds a different register.
                (8, 0xED900A00),  # Not a PC-relative VLDR.
                (12, 0xE1A00000),  # Out-of-range path falls through into the ADR.
                (12, arm_branch(0x100C, 0x1014)),  # Out-of-range path jumps past ADR.
        ):
            with self.subTest(offset=offset, opcode=hex(opcode)):
                image, raw, start, _, _, _ = arm_taken_guard_fixture()
                raw[offset:offset + 4] = words(opcode)
                compiler = Compiler(image, raw)
                compiler.recover([start])
                self.assertEqual(compiler.table_bytes, [])

    def test_arm_taken_guard_cannot_leave_unjustified_data_after_late_bypass(self):
        for bypass in (0x1010, 0x1014, 0x1020):
            with self.subTest(bypass=hex(bypass)):
                image, raw, start, _, targets, _ = arm_taken_guard_fixture()
                # This branch is invisible until its own guarded case is recovered.
                raw[targets[0] - start:targets[0] - start + 4] = words(arm_branch(targets[0], bypass))
                compiler = Compiler(image, raw)
                with self.assertRaisesRegex(ValueError, "late alternate entry invalidated"):
                    compiler.recover([start])

    def test_arm_conditional_return_bounds_targets_without_rewriting_the_guard(self):
        image, raw, start, table, targets = arm_conditional_return_fixture()
        result = recover(raw, start, decode(raw[:table - start], start))
        self.assertEqual(result.targets, targets)
        self.assertEqual(result.case_entries, targets)
        self.assertEqual(result.guarded_fallthrough, start + 4)
        self.assertIsNone(result.default_target)
        compiler = Compiler(image, raw)
        report = compiler.recover([start])
        instructions = {op.key: op for page in compiler.instructions.values() for op in page}
        self.assertTrue(set(targets) <= instructions.keys())
        self.assertTrue(set(range(table, table + 52, 4)).isdisjoint(instructions))
        self.assertEqual(compiler.table_bytes, [(table, table + 52)])
        self.assertEqual(report["jump_tables"]["case_count"], 13)
        self.assertEqual(instructions[start + 4].condition, 8)  # HI.
        baseline = Compiler(image, raw)
        baseline.recover([start], observed=[start + 4])
        before = {op.key: op for page in baseline.instructions.values() for op in page}
        self.assertEqual(instructions[start + 4], before[start + 4])
        self.assertEqual(instructions[table - 4], before[table - 4])
        self.assertEqual(baseline.table_bytes, [])

    def test_arm_conditional_return_rejects_other_pop_or_flag_and_index_shapes(self):
        for position, opcode in (
            (0, 0x1351000C),  # Predicated CMP.
            (0, 0xE350000C),  # CMP r0, #12.
            (4, 0x98BD8080),  # POPLS.
            (4, 0x88BD0080),  # POPHI without PC.
            (4, 0x88BD8000),  # POPHI with a different register list.
            (4, 0x889D8080),  # LDMHI sp without writeback.
            (4, 0x88B28080),  # LDMHI using r2 as base.
            (4, 0x81A0F00E),  # MOVHI pc, lr, outside the verified shape.
            (12, 0xE1B01101),  # LSLS changes flags in the table path.
            (24, 4),  # The first relative target points into table bytes.
        ):
            with self.subTest(position=position, opcode=hex(opcode)):
                _, raw, start, table, _ = arm_conditional_return_fixture()
                raw[position:position + 4] = words(opcode)
                result = recover(raw, start, decode(raw[:table - start], start))
                self.assertIsNotNone(result.unresolved)
                self.assertEqual(result.data_ranges, ())
                self.assertEqual(result.targets, ())

    def test_arm_conditional_return_rejects_early_and_late_guard_bypasses(self):
        for offset in (4, 8, 12, 16, 20):
            with self.subTest(offset=offset):
                image, raw, start, _, targets = arm_conditional_return_fixture()
                bypass = start + offset
                for seeds, observed, limit in (
                    ([start, bypass], [], None),
                    ([start], [bypass], None),
                    ([start], [], 0x1000),
                ):
                    compiler = Compiler(image, raw)
                    compiler.recover(seeds, observed=observed, limit=limit)
                    self.assertEqual(compiler.table_bytes, [])
                branch = start + 0xFC
                raw[branch - start:branch - start + 4] = words(arm_branch(branch, bypass))
                compiler = Compiler(image, raw)
                compiler.recover([start, branch])
                self.assertEqual(compiler.table_bytes, [])
                raw[targets[0] - start:targets[0] - start + 4] = words(arm_branch(targets[0], bypass))
                compiler = Compiler(image, raw)
                with self.assertRaisesRegex(ValueError, "late alternate entry invalidated A32 table guard"):
                    compiler.recover([start])

    def test_arm_conditional_return_accepts_exact_flag_neutral_mvn(self):
        image, raw, start, table, targets = arm_conditional_return_mvn_fixture()
        result = recover(raw, start, decode(raw[:table - start], start))
        self.assertEqual(result.targets, targets)
        self.assertEqual(result.case_entries, targets)
        self.assertEqual(result.guarded_fallthrough, start + 4)
        self.assertIsNone(result.default_target)
        compiler = Compiler(image, raw)
        compiler.recover([start])
        translated = {op.key: op for page in compiler.instructions.values() for op in page}
        baseline = Compiler(image, raw)
        baseline.recover([start], observed=[start + 4])
        old = {op.key: op for page in baseline.instructions.values() for op in page}
        self.assertTrue(set(targets) <= translated.keys())
        self.assertEqual(compiler.table_bytes, [(table, table + 16)])
        self.assertTrue(set(range(table, table + 16, 4)).isdisjoint(translated))
        for addr in range(start, table, 4):
            self.assertEqual(translated[addr], old[addr])

    def test_arm_conditional_return_mvn_rejects_other_encodings_and_clobbered_index(self):
        for replacements in (
            {4: 0xE3F00000},  # MVNS replaces the CMP flags.
            {4: 0x03E00000},  # Predicated MVN.
            {4: 0xE3E00100},  # Rotated immediate alias.
            {4: 0xE3E01000},  # Different scratch register.
            {8: 0x98BD8080},  # POPLS instead of POPHI.
            {0: 0xE3500003, 16: 0xE1A00100},  # MVN clobbers the indexed register.
            {28: 4},  # First branch lands in table data.
        ):
            with self.subTest(replacements=replacements):
                _, raw, start, table, _ = arm_conditional_return_mvn_fixture()
                for position, opcode in replacements.items():
                    raw[position:position + 4] = words(opcode)
                result = recover(raw, start, decode(raw[:table - start], start))
                self.assertIsNotNone(result.unresolved)
                self.assertEqual(result.data_ranges, ())
                self.assertEqual(result.targets, ())

    def test_arm_conditional_return_mvn_blocks_entries_that_skip_compare(self):
        for offset in range(4, 28, 4):
            with self.subTest(offset=offset):
                image, raw, start, _, targets = arm_conditional_return_mvn_fixture()
                bypass = start + offset
                for seeds, observed, limit in (
                    ([start, bypass], [], None),
                    ([start], [bypass], None),
                    ([start], [], 0x1000),
                ):
                    compiler = Compiler(image, raw)
                    compiler.recover(seeds, observed=observed, limit=limit)
                    self.assertEqual(compiler.table_bytes, [])
                branch = start + 0x7c
                raw[branch - start:branch - start + 4] = words(arm_branch(branch, bypass))
                compiler = Compiler(image, raw)
                compiler.recover([start, branch])
                self.assertEqual(compiler.table_bytes, [])
                raw[targets[0] - start:targets[0] - start + 4] = words(arm_branch(targets[0], bypass))
                compiler = Compiler(image, raw)
                with self.assertRaisesRegex(ValueError, "late alternate entry invalidated A32 table guard"):
                    compiler.recover([start])

    def test_store_between_arm_compare_and_guard_preserves_bound(self):
        start, raw, table, targets, default = arm_store_before_guard_fixture()
        result = recover(raw, start, decode(raw[:table - start], start))
        self.assertIsNone(result.unresolved)
        self.assertEqual(result.targets, targets)
        self.assertEqual(result.default_target, default)
        self.assertEqual(result.data_ranges, ((table, table + 12),))
        image = {"executable_sections": [{
            "name": "__text", "vm_address": start, "file_offset": 0, "size": len(raw),
        }], "isa_hints": [], "function_starts": []}
        compiler = Compiler(image, raw)
        compiler.recover([start])
        translated = {op.pc for page in compiler.instructions.values() for op in page}
        self.assertTrue({start + 4, *targets}.issubset(translated))
        self.assertTrue(set(range(table, table + 12, 4)).isdisjoint(translated))

    def test_store_between_arm_compare_and_guard_rejects_predication_and_writeback(self):
        for store in (0x15802218, 0xE5A12218, 0xE4802004, 0xE1B01002, 0xE7802003):
            with self.subTest(store=hex(store)):
                start, raw, table, _, _ = arm_store_before_guard_fixture(store)
                result = recover(raw, start, decode(raw[:table - start], start))
                self.assertIsNotNone(result.unresolved)
                self.assertEqual(result.data_ranges, ())

    def test_two_stores_between_arm_compare_and_guard_keep_original_side_effects(self):
        stores = (0xE58021D4, 0xE5C02164)  # Exact STR / STRB operands from the Chapter 6 path.
        start, raw, table, targets, default = arm_store_before_guard_fixture(stores[0], stores[1:])
        result = recover(raw, start, decode(raw[:table - start], start))
        self.assertEqual((result.targets, result.default_target), (targets, default))
        self.assertEqual(result.data_ranges, ((table, table + 12),))
        section = {"name": "__text", "vm_address": start, "file_offset": 0, "size": len(raw)}
        image = {"executable_sections": [section], "isa_hints": [], "function_starts": []}
        compiler = Compiler(image, raw)
        compiler.recover([start])
        translated = {op.pc: op for page in compiler.instructions.values() for op in page}
        self.assertTrue(set(targets).issubset(translated))
        for index, width in enumerate((4, 1)):
            statements = "\n".join(translated[start + 4 * (index + 1)].statements)
            self.assertIn(f"aot_write(b, addr, {width},", statements)
        self.assertEqual(compiler.table_bytes, [(table, table + 12)])

        # An explicit incoming branch bypasses CMP even if the bytes look right.
        for bypass in (start + 4, start + 8, start + 12):
            with self.subTest(bypass=hex(bypass)):
                branch = start + 0x74
                code = raw[:branch - start] + words(arm_branch(branch, bypass)) + raw[branch - start + 4:]
                compiler = Compiler(image, code)
                compiler.recover([start, branch])
                self.assertEqual(compiler.table_bytes, [])

    def test_unsafe_middle_instruction_never_supplies_two_store_bound(self):
        for first, second in (
                (0x158021D4, 0xE5C02164),  # Conditional first store.
                (0xE58021D4, 0x15C02164),  # Conditional second store.
                (0xE5A021D4, 0xE5C02164),  # Writeback on first store.
                (0xE58021D4, 0xE4C02164),  # Post-index/writeback on second store.
                (0xE2911001, 0xE5C02164),  # Updates the index and flags.
                (0xE58021D4, 0xE3500000),  # Replaces the comparison with another register.
        ):
            with self.subTest(first=hex(first), second=hex(second)):
                start, raw, table, _, _ = arm_store_before_guard_fixture(first, (second,))
                result = recover(raw, start, decode(raw[:table - start], start))
                self.assertIsNotNone(result.unresolved)
                self.assertEqual(result.data_ranges, ())

    def test_neon_adds_do_not_hide_the_arm_table_guard_or_scaled_index(self):
        start, raw, table, targets, default = arm_neon_interleaved_fixture()
        result = recover(raw, start, decode(raw[:table - start], start))
        self.assertIsNone(result.unresolved)
        self.assertEqual(result.targets, targets)
        self.assertEqual(result.default_target, default)
        self.assertEqual(result.data_ranges, ((table, table + 12),))
        image = {"executable_sections": [{
            "name": "__text", "vm_address": start, "file_offset": 0, "size": len(raw),
        }], "isa_hints": [], "function_starts": []}
        compiler = Compiler(image, raw)
        compiler.recover([start])
        translated = {op.pc for page in compiler.instructions.values() for op in page}
        self.assertTrue({start + 4, start + 20, *targets}.issubset(translated))
        self.assertTrue(set(range(table, table + 12, 4)).isdisjoint(translated))
        compiler = Compiler(image, raw)
        compiler.recover([start, start + 4])
        self.assertEqual(compiler.table_bytes, [])

    def test_neon_table_rejects_flag_and_register_changes_at_either_gap(self):
        for before_guard, before_load in ((0xE2911001, 0xF2008D02), (0xF2010D00, 0xE3A01000),
                                          (0xEE300A00, 0xF2008D02), (0xF2010D00, 0x0E300A00)):
            with self.subTest(before_guard=hex(before_guard), before_load=hex(before_load)):
                start, raw, table, _, _ = arm_neon_interleaved_fixture(before_guard, before_load)
                result = recover(raw, start, decode(raw[:table - start], start))
                self.assertIsNotNone(result.unresolved)
                self.assertEqual(result.data_ranges, ())

    def test_scaled_first_arm_table_reuses_the_old_index_register(self):
        for move in (False, True):
            with self.subTest(move=move):
                start, raw, table, targets, default = arm_scaled_first_fixture(move=move)
                result = recover(raw, start, decode(raw[:table - start], start))
                self.assertIsNone(result.unresolved)
                self.assertEqual(result.targets, targets)
                self.assertEqual(result.default_target, default)
                self.assertEqual(result.index_register, arm.ARM_REG_R2)
                self.assertEqual(result.data_ranges, ((table, table + 4 * len(targets)),))

    def test_scaled_first_arm_table_rejects_clobbers_and_premature_index_reuse(self):
        start, raw, table, _, _ = arm_scaled_first_fixture(scale_first=False)
        result = recover(raw, start, decode(raw[:table - start], start))
        self.assertEqual(result.unresolved, "arm_offset_register_flow")
        start, raw, table, _, _ = arm_scaled_first_fixture()
        for register in (2, 4, 13, 15):
            with self.subTest(register=register):
                changed = raw[:16] + words(0xE1A00000 | register << 12) + raw[20:]
                result = recover(changed, start, decode(changed[:table - start], start))
                self.assertEqual(result.unresolved, "arm_offset_move_changes_table_state")
                self.assertEqual(result.data_ranges, ())

    def test_scaled_first_arm_table_rejects_a_direct_entry_after_the_guard(self):
        start, raw, table, targets, _ = arm_scaled_first_fixture()
        section = {"name": "__text", "vm_address": start, "file_offset": 0, "size": len(raw)}
        image = {"executable_sections": [section], "isa_hints": [], "function_starts": []}
        for direct in (False, True):
            with self.subTest(direct=direct):
                seeds = [start]
                code = raw
                if direct:
                    branch = start + 0x74
                    code = raw[:branch - start] + words(arm_branch(branch, start + 8)) + raw[branch - start + 4:]
                    seeds.append(branch)
                compiler = Compiler(image, code)
                compiler.recover(seeds)
                decoded = {item.pc for page in compiler.instructions.values() for item in page}
                if direct:
                    self.assertTrue(decoded.isdisjoint(targets))
                    self.assertEqual(compiler.table_bytes, [])
                else:
                    self.assertTrue(set(targets).issubset(decoded))
                    self.assertEqual(compiler.table_bytes, [(table, table + 4 * len(targets))])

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

    def test_thumb_table_preserves_bounds_through_independent_address_setup(self):
        for halfword in (False, True):
            with self.subTest(halfword=halfword):
                start, raw, table, size, targets = thumb_address_setup_fixture(halfword)
                result = recover(raw, start, decode(raw[:table - start], start, thumb=True))
                self.assertIsNone(result.unresolved)
                self.assertEqual(result.targets, targets)
                self.assertEqual(result.data_ranges, ((table, table + size),))
                self.assertEqual(result.index_register, arm.ARM_REG_R1)

    def test_thumb_table_rejects_address_setup_that_writes_the_index(self):
        start, raw, table, _, _ = thumb_address_setup_fixture()
        # Keep a real MOVW/MOVT/ADD of r2, but also compare and dispatch on r2.
        changed = halfwords(0x2A02) + raw[2:table - start - 2] + halfwords(0xF002) + raw[table - start:]
        result = recover(changed, start, decode(changed[:table - start], start, thumb=True))
        self.assertIsNotNone(result.unresolved)
        self.assertEqual(result.data_ranges, ())

    def test_thumb_table_rejects_default_to_its_address_setup(self):
        start, raw, table, _, _ = thumb_address_setup_fixture()
        changed = raw[:2] + halfwords(thumb_guard(start + 2, start + 4)) + raw[4:]
        result = recover(changed, start, decode(changed[:table - start], start, thumb=True))
        self.assertEqual(result.unresolved, "thumb_table_default_reenters_dispatch_or_leaves_code")
        self.assertEqual(result.data_ranges, ())

    def test_thumb_address_setup_requires_single_verified_guarded_entry(self):
        start, raw, table, size, targets = thumb_address_setup_fixture()
        section = {"name": "__text", "vm_address": start, "file_offset": 0, "size": len(raw)}
        image = {"executable_sections": [section], "isa_hints": [], "function_starts": []}
        for alternate in ((), (start + 9,)):
            with self.subTest(alternate=alternate):
                compiler = Compiler(image, raw)
                compiler.recover([start | 1, *alternate])
                decoded = {item.pc for page in compiler.instructions.values() for item in page}
                if alternate:
                    self.assertTrue(decoded.isdisjoint(targets))
                    self.assertEqual(compiler.table_bytes, [])
                else:
                    self.assertTrue(set(targets).issubset(decoded))
                    self.assertEqual(compiler.table_bytes, [(table, table + size)])

    def test_thumb_table_recovers_through_long_flag_setting_setup(self):
        start, raw, table, size, targets = thumb_long_setup_fixture()
        instructions = decode(raw[:table - start], start, thumb=True)
        result = recover(raw, start, instructions)
        self.assertIsNone(result.unresolved)
        self.assertEqual(result.targets, targets)
        self.assertEqual(result.data_ranges, ((table, table + size),))
        self.assertEqual(result.index_register, arm.ARM_REG_R0)

    def test_thumb_long_setup_must_not_change_index_access_data_or_start_it(self):
        start, raw, table, _, _ = thumb_long_setup_fixture()
        for replacement in (0x2000, 0x9E00, 0xB401, 0xBF08):
            with self.subTest(replacement=hex(replacement)):
                changed = raw[:8] + halfwords(replacement) + raw[10:]
                result = recover(changed, start, decode(changed[:table - start], start, thumb=True))
                self.assertIsNotNone(result.unresolved)
                self.assertEqual(result.data_ranges, ())

    def test_thumb_long_setup_does_not_recover_with_an_independent_entry(self):
        start, raw, table, size, targets = thumb_long_setup_fixture()
        section = {"name": "__text", "vm_address": start, "file_offset": 0, "size": len(raw)}
        image = {"executable_sections": [section], "isa_hints": [], "function_starts": []}
        for alternate in ((), (start + 9,)):
            with self.subTest(alternate=alternate):
                compiler = Compiler(image, raw)
                compiler.recover([start | 1, *alternate])
                decoded = {item.pc for page in compiler.instructions.values() for item in page}
                if alternate:
                    self.assertTrue(decoded.isdisjoint(targets))
                    self.assertEqual(compiler.table_bytes, [])
                else:
                    self.assertTrue(set(targets).issubset(decoded))
                    self.assertEqual(compiler.table_bytes, [(table, table + size)])

    def test_thumb_it_return_guard_recovers_unsigned_bounded_cases(self):
        for halfword, inclusive in ((False, True), (True, False)):
            with self.subTest(halfword=halfword, inclusive=inclusive):
                start, raw, table, size, targets = thumb_it_return_fixture(halfword, inclusive)
                result = recover(raw, start, decode(raw[:table - start], start, thumb=True))
                self.assertIsNone(result.unresolved)
                self.assertIsNone(result.default_target)
                self.assertEqual(result.targets, targets)
                self.assertEqual(result.data_ranges, ((table, table + size),))

    def test_thumb_it_return_rejects_wrong_condition_index_and_pop(self):
        start, raw, table, _, _ = thumb_it_return_fixture()
        for where, opcode in ((0, 0x2802), (2, 0xBF18), (2, 0xBF84), (4, 0xBC90)):
            with self.subTest(opcode=hex(opcode)):
                changed = raw[:where] + halfwords(opcode) + raw[where + 2:]
                result = recover(changed, start, decode(changed[:table - start], start, thumb=True))
                self.assertIsNotNone(result.unresolved)
                self.assertEqual(result.data_ranges, ())

    def test_thumb_it_return_keeps_other_entries_to_it_pop_and_table_unproven(self):
        start, raw, table, size, targets = thumb_it_return_fixture()
        section = {"name": "__text", "vm_address": start, "file_offset": 0, "size": len(raw)}
        image = {"executable_sections": [section], "isa_hints": [], "function_starts": []}
        for alternative in (None, start + 2, start + 4, start + 6):
            with self.subTest(alternative=alternative):
                seeds = [start | 1]
                code = raw
                if alternative is not None:
                    # A separate reachable branch bypasses the CMP or IT.
                    caller = start + 0x38
                    branch = 0xE000 | ((alternative - (caller + 4)) // 2 & 0x7ff)
                    code = raw[:caller - start] + halfwords(branch) + raw[caller - start + 2:]
                    seeds.append(caller | 1)
                compiler = Compiler(image, code)
                compiler.recover(seeds)
                decoded = {item.pc for page in compiler.instructions.values() for item in page}
                if alternative is None:
                    self.assertTrue(set(targets).issubset(decoded))
                    self.assertEqual(compiler.table_bytes, [(table, table + size)])
                else:
                    self.assertTrue(decoded.isdisjoint(targets))
                    self.assertEqual(compiler.table_bytes, [])

    def test_thumb_half_index_bound_preserves_both_original_indices(self):
        for inclusive in (False, True):
            with self.subTest(inclusive=inclusive):
                start, raw, table, size, targets = thumb_shift_bound_fixture(inclusive=inclusive)
                result = recover(raw, start, decode(raw[:table - start], start, thumb=True))
                self.assertIsNone(result.unresolved)
                self.assertEqual(result.targets, targets)
                self.assertEqual(result.data_ranges, ((table, table + size),))
                self.assertEqual(result.index_register, arm.ARM_REG_R0)

    def test_thumb_half_index_bound_rejects_other_sources_and_widths(self):
        start, raw, table, _, _ = thumb_shift_bound_fixture()
        for shift in (0x0881, 0x0851, 0x0840):
            with self.subTest(shift=hex(shift)):
                changed = halfwords(shift) + raw[2:]
                result = recover(changed, start, decode(changed[:table - start], start, thumb=True))
                self.assertIsNotNone(result.unresolved)
                self.assertEqual(result.data_ranges, ())
        start, raw, table, _, _ = thumb_shift_bound_fixture(halfword=False)
        result = recover(raw, start, decode(raw[:table - start], start, thumb=True))
        self.assertIsNotNone(result.unresolved)
        self.assertEqual(result.data_ranges, ())

    def test_thumb_half_index_bound_rejects_zero_or_excessive_slots(self):
        for inclusive, compare in ((False, (0x2900,)), (True, (0xF5B1, 0x5F80))):
            with self.subTest(compare=compare):
                start, raw, table, _, _ = thumb_shift_bound_fixture(inclusive=inclusive, compare=compare)
                result = recover(raw, start, decode(raw[:table - start], start, thumb=True))
                self.assertEqual(result.unresolved, "thumb_table_case_count_outside_limit")
                self.assertEqual(result.data_ranges, ())

    def test_thumb_half_index_bound_rejects_alternate_entry_and_predicated_shift(self):
        for predicated, alternative in ((False, None), (False, 0x1002), (False, 0x1004),
                                         (False, 0x1006), (True, None)):
            with self.subTest(predicated=predicated, alternative=alternative):
                start, raw, table, size, targets = thumb_shift_bound_fixture(predicated=predicated)
                section = {"name": "__text", "vm_address": start, "file_offset": 0, "size": len(raw)}
                image = {"executable_sections": [section], "isa_hints": [], "function_starts": []}
                seeds = [start | 1]
                if alternative is not None:
                    seeds.append(alternative | 1)
                compiler = Compiler(image, raw)
                compiler.recover(seeds)
                decoded = {item.pc for page in compiler.instructions.values() for item in page}
                if predicated or alternative is not None:
                    self.assertTrue(decoded.isdisjoint(targets))
                    self.assertEqual(compiler.table_bytes, [])
                else:
                    self.assertTrue(set(targets).issubset(decoded))
                    self.assertEqual(compiler.table_bytes, [(table, table + size)])

    def test_non_table_is_distinct_from_unresolved_table(self):
        raw = words(0xE2800001)
        self.assertIsNone(recover(raw, 0x1000, decode(raw, 0x1000)))
        raw = words(0xE28FF000)  # ADD pc, pc, #0 is a fixed branch, not a table.
        self.assertIsNone(recover(raw, 0x1000, decode(raw, 0x1000)))


class StaticPcEdgeTests(unittest.TestCase):
    def test_aligned_arm_pc_arithmetic_recovers_taken_and_conditional_fallthrough(self):
        compiler = Compiler({"executable_sections": [], "isa_hints": [], "function_starts": []}, b"")
        cases = {
            0xE28FF000: (0x1008,),         # ADD pc, pc, #0
            0x124FF010: (0x0FF8, 0x1004), # SUBNE pc, pc, #16
            0xE29FF000: (),                # ADDS pc, pc, #0 (exception return)
            0xE28FF001: (),                # Target would change instruction state.
        }
        for encoding, expected in cases.items():
            with self.subTest(encoding=hex(encoding)):
                (instruction,) = decode(words(encoding), 0x1000)
                self.assertEqual(tuple(compiler.next_paths(instruction, False)), expected)

    def test_sjlj_continuation_is_an_independent_arm_entry(self):
        source = words(0xE28F4008, 0xE5804004, 0xE3A00000, 0xE28FF000,
                       0xE3A00001, 0xE3500000, 0xE12FFF1E)
        section = {"name": "__text", "vm_address": 0x1000, "file_offset": 0, "size": len(source)}
        image = {"executable_sections": [section], "isa_hints": [], "function_starts": []}
        cases = (
            ("exact", source, {}, True),
            ("wrong stored register", source[:4] + words(0xE5805004) + source[8:], {}, False),
            ("literal at saved continuation", source, {"data_in_code": [{"file_offset": 16, "size": 4}]}, False),
            ("Thumb continuation", source, {"isa_hints": [{"address": 0x1010, "modes": ["thumb"]}]}, False),
        )
        for name, binary, metadata, expected in cases:
            with self.subTest(name=name):
                compiler = Compiler({**image, **metadata}, binary)
                branch = compiler.decode(0x100C, False)
                self.assertEqual(tuple(compiler.next_paths(branch, False)), (0x1014,))
                compiler.recover([0x100C])
                decoded = {instruction.key for page in compiler.instructions.values() for instruction in page}
                self.assertIn(0x1014, decoded)
                self.assertEqual(0x1010 in decoded, expected)

    def test_thumb_it_only_reaches_after_a_verified_final_pc_write(self):
        for label, instructions, continuation, metadata in (
            ("one slot", (0xBF18, 0xBDF0, 0x2001, 0x4770), 0x1004, {}),
            ("two slots", (0xBF1C, 0xBF00, 0xBDF0, 0x2001, 0x4770), 0x1006, {}),
            ("no IT", (0xBF00, 0xBDF0, 0x2001, 0x4770), None, {}),
            ("early POP", (0xBF1C, 0xBDF0, 0x4770, 0x2001, 0x4770), None, {}),
            ("bad Thumb width", (0xBF18, 0xF000), None, {}),
            ("inline data", (0xBF18, 0xBDF0, 0x2001, 0x4770), None,
             {"data_in_code": [{"file_offset": 4, "size": 2}]}),
            ("different ISA", (0xBF18, 0xBDF0, 0x2001, 0x4770), None,
             {"isa_hints": [{"address": 0x1004, "modes": ["arm"]}]}),
        ):
            with self.subTest(label=label):
                binary = halfwords(*instructions)
                section = {"name": "__text", "vm_address": 0x1000, "file_offset": 0, "size": len(binary)}
                compiler = Compiler({"executable_sections": [section], "isa_hints": [], "function_starts": [],
                                     **metadata}, binary)
                compiler.recover([0x1001])
                decoded = {item.pc for page in compiler.instructions.values() for item in page}
                skipped = set(range(0x1004, 0x1000 + len(binary), 2))
                if continuation is None:
                    self.assertTrue(decoded.isdisjoint(skipped))
                else:
                    self.assertIn(continuation, decoded)


if __name__ == "__main__":
    unittest.main()
