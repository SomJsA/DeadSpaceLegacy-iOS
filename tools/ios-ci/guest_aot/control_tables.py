# This Source Code Form is subject to the Mozilla Public License, v. 2.0.
"""Find bounded PC-relative guest jump tables for the offline CFG pass."""
from __future__ import annotations

from dataclasses import dataclass

from capstone import arm


MAX_CASES = 4096
GUEST_ADDRESS_SPACE = 1 << 32
UNCONDITIONAL = (arm.ARM_CC_INVALID, arm.ARM_CC_AL)


@dataclass(frozen=True)
class JumpTable:
    # Guest PCs have their low ISA bit cleared. Order follows the table index.
    targets: tuple[int, ...] = ()
    case_entries: tuple[int, ...] = ()
    data_ranges: tuple[tuple[int, int], ...] = ()
    unresolved: str | None = None
    index_register: int | None = None
    default_target: int | None = None


def _gap(reason):
    return JumpTable(unresolved=reason)


def _adjacent(first, second):
    return first.address + first.size == second.address


def _compare_bound(insn, index_register):
    operands = insn.operands
    if insn.id != arm.ARM_INS_CMP or insn.cc not in UNCONDITIONAL or len(operands) != 2:
        return None
    index, limit = operands
    if index.type != arm.ARM_OP_REG or index.reg != index_register:
        return None
    if limit.type != arm.ARM_OP_IMM or limit.imm < 0:
        return None
    return limit.imm


def _valid_target(address, width, is_executable):
    return (
        0 <= address <= GUEST_ADDRESS_SPACE - width
        and address % width == 0
        and is_executable(address, width)
    )


def _table_bytes(address, size, read_bytes):
    if not 0 <= address <= GUEST_ADDRESS_SPACE - size:
        return None
    data = read_bytes(address, size)
    return data if data is not None and len(data) == size else None


def _arm_targets(insn, predecessors, read_bytes, is_executable):
    operands = insn.operands
    if (
        insn.id != arm.ARM_INS_ADD
        or len(operands) != 3
        or any(operand.type != arm.ARM_OP_REG for operand in operands)
        or operands[0].reg != arm.ARM_REG_PC
        or operands[1].reg != arm.ARM_REG_PC
    ):
        return None

    index = operands[2]
    if (
        insn.size != 4
        or insn.address % 4
        or insn.update_flags
        or index.reg == arm.ARM_REG_PC
        or index.shift.type != arm.ARM_SFT_LSL
        or index.shift.value != 2
        or insn.cc not in (arm.ARM_CC_LS, arm.ARM_CC_LO)
    ):
        return _gap("arm_add_pc_shape_or_unsigned_condition")
    if (
        not predecessors
        or predecessors[-1].size != 4
        or not _adjacent(predecessors[-1], insn)
    ):
        return _gap("arm_add_pc_missing_adjacent_cmp")
    bound = _compare_bound(predecessors[-1], index.reg)
    if bound is None:
        return _gap("arm_add_pc_cmp_does_not_bound_index")
    count = bound + (insn.cc == arm.ARM_CC_LS)
    if not 1 <= count <= MAX_CASES:
        return _gap("arm_add_pc_case_count_outside_limit")

    default_entry = insn.address + 4
    table_start = insn.address + 8
    if not _valid_target(default_entry, 4, is_executable):
        return _gap("arm_add_pc_default_outside_code")
    slots = _table_bytes(table_start, count * 4, read_bytes)
    if slots is None:
        return _gap("arm_add_pc_truncated_table")
    targets = []
    entries = tuple(range(table_start, table_start + len(slots), 4))
    for offset, entry in enumerate(entries):
        word = int.from_bytes(slots[offset * 4 : offset * 4 + 4], "little")
        # Every known slot is an executable A32 B AL instruction. Its PC in
        # the displacement is that slot's own address + 8, not the ADD's PC.
        if word & 0xFF000000 != 0xEA000000:
            return _gap("arm_add_pc_slot_is_not_unconditional_branch")
        signed_imm24 = ((word & 0xFFFFFF) ^ 0x800000) - 0x800000
        target = entry + 8 + signed_imm24 * 4
        if (
            not _valid_target(entry, 4, is_executable)
            or not _valid_target(target, 4, is_executable)
        ):
            return _gap("arm_add_pc_slot_or_target_outside_code")
        targets.append(target)
    return JumpTable(tuple(targets), entries, index_register=index.reg, default_target=default_entry)


def _thumb_targets(insn, predecessors, read_bytes, is_executable):
    halfword = insn.id == arm.ARM_INS_TBH
    if (
        insn.size != 4
        or insn.address % 2
        or insn.cc not in UNCONDITIONAL
        or len(insn.operands) != 1
    ):
        return _gap("thumb_table_shape_or_condition")
    operand = insn.operands[0]
    if (
        operand.type != arm.ARM_OP_MEM
        or operand.mem.base != arm.ARM_REG_PC
        or operand.mem.index in (arm.ARM_REG_INVALID, arm.ARM_REG_PC, arm.ARM_REG_SP)
        or operand.mem.disp
        or (halfword and (operand.shift.type, operand.shift.value) != (arm.ARM_SFT_LSL, 1))
        or (not halfword and operand.shift.type != arm.ARM_SFT_INVALID)
    ):
        return _gap("thumb_table_not_pc_relative")
    if len(predecessors) < 2:
        return _gap("thumb_table_missing_cmp_guard")
    compare, guard = predecessors[-2:]
    if not _adjacent(compare, guard) or not _adjacent(guard, insn):
        return _gap("thumb_table_cmp_guard_not_contiguous")
    if (
        guard.id != arm.ARM_INS_B
        or guard.cc not in (arm.ARM_CC_HI, arm.ARM_CC_HS)
        or len(guard.operands) != 1
        or guard.operands[0].type != arm.ARM_OP_IMM
    ):
        return _gap("thumb_table_missing_unsigned_guard")
    bound = _compare_bound(compare, operand.mem.index)
    if bound is None:
        return _gap("thumb_table_cmp_does_not_bound_index")
    count = bound + (guard.cc == arm.ARM_CC_HI)
    if not 1 <= count <= MAX_CASES:
        return _gap("thumb_table_case_count_outside_limit")

    width = 2 if halfword else 1
    # ARM DDI 0406C, A8.8 TBB/TBH. An R15 base is the byte just after
    # this 32-bit Thumb instruction, including at 2 mod 4 addresses.
    table_start = insn.address + 4
    table_end = table_start + count * width
    data = _table_bytes(table_start, count * width, read_bytes)
    if data is None:
        return _gap("thumb_table_truncated")
    default_target = guard.operands[0].imm & 0xFFFFFFFF
    if (
        not _valid_target(default_target, 2, is_executable)
        or insn.address <= default_target < table_end
    ):
        return _gap("thumb_table_default_reenters_dispatch_or_leaves_code")
    targets = tuple(
        table_start + 2 * int.from_bytes(data[i : i + width], "little")
        for i in range(0, len(data), width)
    )
    if any(
        table_start <= target < table_end or not _valid_target(target, 2, is_executable)
        for target in targets
    ):
        return _gap("thumb_table_target_inside_data_or_outside_code")
    return JumpTable(
        targets,
        targets,
        ((table_start, table_end),),
        index_register=operand.mem.index,
        default_target=default_target,
    )


def recover_jump_table(insn, predecessors, *, read_bytes, is_executable):
    """Recover a table from a proven contiguous control-flow path.

    Callers pass Capstone detail mode instructions in execution order. The
    predecessor list must come from the actual CFG path leading to this
    instruction; address adjacency alone cannot exclude a second entry path.
    No data range or case targets are claimed when a check fails. The memory
    reader must see raw guest bytes, including any manifest-marked data.
    """
    if insn.id in (arm.ARM_INS_TBB, arm.ARM_INS_TBH):
        return _thumb_targets(insn, predecessors, read_bytes, is_executable)
    return _arm_targets(insn, predecessors, read_bytes, is_executable)
