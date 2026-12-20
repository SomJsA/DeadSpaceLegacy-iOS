# This Source Code Form is subject to the Mozilla Public License, v. 2.0.
"""Find bounded PC-relative guest jump tables for the offline CFG pass."""
from __future__ import annotations

from dataclasses import dataclass

from capstone import arm


MAX_CASES = 4096
GUEST_ADDRESS_SPACE = 1 << 32
UNCONDITIONAL = (arm.ARM_CC_INVALID, arm.ARM_CC_AL)
ARM_OFFSET_PREDECESSORS = 8
THUMB_GUARD_SEARCH = 11  # CMP, BHI/BHS and up to nine setup instructions.
THUMB_SETUP_MOVES = {"mov", "movs", "movw", "movt"}


@dataclass(frozen=True)
class JumpTable:
    # Guest PCs have their low ISA bit cleared. Order follows the table index.
    targets: tuple[int, ...] = ()
    case_entries: tuple[int, ...] = ()
    data_ranges: tuple[tuple[int, int], ...] = ()
    unresolved: str | None = None
    index_register: int | None = None
    default_target: int | None = None
    guarded_fallthrough: int | None = None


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


def table_predecessor_count(insn, thumb):
    if thumb:
        return THUMB_GUARD_SEARCH if insn.id in (arm.ARM_INS_TBB, arm.ARM_INS_TBH) else 0
    operands = insn.operands
    if (insn.id != arm.ARM_INS_ADD or len(operands) != 3
            or any(operand.type != arm.ARM_OP_REG for operand in operands)
            or operands[0].reg != arm.ARM_REG_PC):
        return 0
    return 1 if operands[1].reg == arm.ARM_REG_PC else ARM_OFFSET_PREDECESSORS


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


def _plain_register(operand):
    return operand.type == arm.ARM_OP_REG and operand.shift.type == arm.ARM_SFT_INVALID


def _arm_independent_address(low, high, rebase, table_registers):
    # A flagless MOVW/MOVT materializes a separate constant that ADD rebases
    # with its own PC. These instructions stay executable and are not folded
    # into the switch; only their lack of overlap with the index is relevant.
    lo, hi, add = low.operands, high.operands, rebase.operands
    if (len(lo) != 2 or len(hi) != 2 or len(add) != 3
            or not _plain_register(lo[0]) or not _plain_register(hi[0])
            or any(not _plain_register(op) for op in add)
            or any(op.type != arm.ARM_OP_IMM or not 0 <= op.imm < 65536 for op in (lo[1], hi[1]))):
        return False
    register = lo[0].reg
    return (arm.ARM_REG_R0 <= register <= arm.ARM_REG_R12 and register not in table_registers
            and hi[0].reg == add[0].reg == register
            and {add[1].reg, add[2].reg} == {arm.ARM_REG_PC, register})


def _arm_independent_copy(insn, table_registers):
    operands = insn.operands
    return (insn.id == arm.ARM_INS_MOV and len(operands) == 2
            and all(_plain_register(op) and arm.ARM_REG_R0 <= op.reg <= arm.ARM_REG_R12
                    for op in operands)
            and operands[0].reg not in table_registers)


def _arm_flag_preserving_store(insn):
    operands = insn.operands
    return (insn.id in (arm.ARM_INS_STR, arm.ARM_INS_STRB)
            and insn.cc in UNCONDITIONAL and not insn.writeback and not insn.update_flags
            and len(operands) == 2 and _plain_register(operands[0])
            and arm.ARM_REG_R0 <= operands[0].reg <= arm.ARM_REG_R12
            and operands[1].type == arm.ARM_OP_MEM
            and arm.ARM_REG_R0 <= operands[1].mem.base <= arm.ARM_REG_R12
            and operands[1].mem.index == arm.ARM_REG_INVALID)


def _arm_table_vector_add(insn):
    # A32 NEON vector addition updates no core register or CPSR flag. It still
    # executes normally in the translated block.
    return (insn.id == arm.ARM_INS_VADD and insn.mnemonic == "vadd.f32" and insn.cc in UNCONDITIONAL
            and not insn.update_flags and len(insn.operands) == 3
            and all(_plain_register(op) and arm.ARM_REG_D0 <= op.reg <= arm.ARM_REG_D31
                    for op in insn.operands))


def _arm_table_mvn(insn):
    return insn.id == arm.ARM_INS_MVN and bytes(insn.bytes) == b"\x00\x00\xe0\xe3"


def _arm_texture_schedule(prior):
    """Recognize the interleaved A32 frame spills on the basic rendering path.

    Keep the spills in the emitted code. The instructions between CMP and
    BLS must preserve r1 and flags. After ADR/LSL the extra load can only
    write r2, independent of r0 (offset) and r3 (base). The default branch
    skips the table. Its destination is checked along with every case below.
    """
    cmp, spill, immediate, save, guard, reload, copy, skip, adr, shift, read, load, store = prior
    # Exact AL word forms, with variable frame offsets and MOVW constant.
    def word(op):
        return int.from_bytes(op.bytes, "little")

    return (
        _compare_bound(cmp, arm.ARM_REG_R1) is not None
        and word(spill) & 0xfffff000 == 0xe58d0000       # STR r0, [sp, #imm]
        and word(immediate) & 0xfff0f000 == 0xe3000000  # MOVW r0, #imm16
        and word(save) & 0xfffff000 == 0xe5070000       # STR r0, [r7, #-imm]
        and guard.id == arm.ARM_INS_B and len(guard.operands) == 1
        and guard.operands[0].type == arm.ARM_OP_IMM and guard.operands[0].imm == adr.address
        and word(reload) & 0xfffff000 == 0xe5171000     # LDR r1, [r7, #-imm]
        and word(copy) & 0xfffff000 == 0xe5071000       # STR r1, [r7, #-imm]
        and skip.id == arm.ARM_INS_B and skip.cc in UNCONDITIONAL
        and len(skip.operands) == 1 and skip.operands[0].type == arm.ARM_OP_IMM
        and word(adr) == 0xe28f3010                     # ADD r3, pc, #16
        and word(shift) == 0xe1a00101                   # LSL r0, r1, #2
        and word(read) & 0xfffff000 == 0xe5172000       # LDR r2, [r7, #-imm]
        and word(load) == 0xe7900003                    # LDR r0, [r0, r3]
        and word(store) & 0xfffff000 == 0xe5072000      # STR r2, [r7, #-imm]
    )


def _arm_curve_schedule(prior):
    # In the A32 curve dispatcher, VMOV/VDIV between CMP and BHI and
    # VSUB before LDR preserve the ARM flags and the table registers.
    # Only ignore these exact instructions while matching the table.
    # They remain in the emitted code and execute in the original order.
    return (len(prior) == 8 and prior[3].id == arm.ARM_INS_B
            and prior[3].cc == arm.ARM_CC_HI
            and bytes(prior[1].bytes) == bytes.fromhex("00 8a b7 ee")
            and bytes(prior[2].bytes) == bytes.fromhex("00 0a 81 ee")
            and bytes(prior[6].bytes) == bytes.fromhex("00 1d 28 f2"))


def _arm_offset_targets(insn, predecessors, read_bytes, is_executable, *, taken_guard=False):
    # The address and scale can be scheduled in either order. An observed
    # ADD, LSL, MOV schedule also permits an immediate move to a scratch register.
    # Capstone can report the MOV id for the encoding spelled MOVW.
    physical_predecessors = predecessors
    curve = not taken_guard and _arm_curve_schedule(predecessors)
    scheduled = taken_guard and len(predecessors) == 13
    if scheduled:
        if not _arm_texture_schedule(predecessors):
            return _gap("arm_offset_spilled_guard_shape")
        compare, _, _, _, guard, _, _, default_branch, address, scale, _, load, _ = predecessors
        predecessors = (compare, guard, address, scale, load)
    elif taken_guard:
        if len(predecessors) != 7:
            return _gap("arm_offset_taken_guard_shape")
        compare, guard, literal, default_branch, address, scale, load = predecessors
        if (guard.id != arm.ARM_INS_B or len(guard.operands) != 1
                or guard.operands[0].type != arm.ARM_OP_IMM
                or guard.operands[0].imm != address.address
                or literal.id != arm.ARM_INS_VLDR or literal.cc not in UNCONDITIONAL
                or len(literal.operands) != 2 or literal.operands[1].type != arm.ARM_OP_MEM
                or literal.operands[1].mem.base != arm.ARM_REG_PC
                or default_branch.id != arm.ARM_INS_B or default_branch.cc not in UNCONDITIONAL
                or len(default_branch.operands) != 1 or default_branch.operands[0].type != arm.ARM_OP_IMM
                or (address.id, scale.id, load.id) != (arm.ARM_INS_ADD, arm.ARM_INS_LSL, arm.ARM_INS_LDR)):
            return _gap("arm_offset_taken_guard_shape")
        predecessors = (compare, guard, address, scale, load)
    elif curve:
        compare, _, _, guard, address, scale, _, load = predecessors
        predecessors = (compare, guard, address, scale, load)
    else:
        predecessors = tuple(op for op in predecessors if not _arm_table_vector_add(op))
    interleaved = (len(predecessors) >= ARM_OFFSET_PREDECESSORS
                   and predecessors[-6].mnemonic == "movw"
                   and tuple(op.id for op in predecessors[-5:-1]) == (
                       arm.ARM_INS_LSL, arm.ARM_INS_MOVT, arm.ARM_INS_ADD, arm.ARM_INS_ADD))
    double_copy = tuple(op.id for op in predecessors[-5:]) == (
        arm.ARM_INS_MOV, arm.ARM_INS_LSL, arm.ARM_INS_ADD, arm.ARM_INS_MOV, arm.ARM_INS_LDR,
    )
    move = len(predecessors) >= 3 and any(
        op.id == arm.ARM_INS_MOV or _arm_table_mvn(op) for op in predecessors[-3:-1]
    )
    if interleaved:
        needed = ARM_OFFSET_PREDECESSORS
    elif double_copy:
        needed = 7
    else:
        needed = 6 if move else 5
    # Up to two contiguous stores may be scheduled between CMP and BHI.
    # Their original code remains in the path and must preserve flags/registers.
    stores_before_guard = 0
    for _ in range(2):
        if len(predecessors) <= needed or not _arm_flag_preserving_store(predecessors[-needed]):
            break
        stores_before_guard += 1
        needed += 1
    # One shipped conditional-return table writes -1 to r0 between CMP
    # and POPHI. The exact MVN encoding preserves the CMP flags.
    return_scratch = (not taken_guard and needed == 5 and not stores_before_guard
                      and len(predecessors) > needed and _arm_table_mvn(predecessors[-needed])
                      and bytes(predecessors[1-needed].bytes) == b"\x80\x80\xbd\x88")
    if return_scratch:
        needed += 1
    if len(predecessors) < needed:
        return _gap("arm_offset_missing_contiguous_guard")
    chain = [*predecessors[-needed:], insn]
    physical_chain = [op for op in physical_predecessors if op.address >= chain[0].address] + [insn]
    allowed_gap = 3 if curve else (8 if scheduled else 2)
    if (len(physical_chain) - len(chain) > allowed_gap
            or any(item.size != 4 or item.address % 4 for item in physical_chain)
            or not all(_adjacent(a, b) for a, b in zip(physical_chain, physical_chain[1:]))):
        return _gap("arm_offset_missing_contiguous_guard")
    compare, *after_compare = chain
    guard, *setup, load, jump = after_compare[stores_before_guard + int(return_scratch):]
    scale_first = interleaved or double_copy or setup[0].id == arm.ARM_INS_LSL
    address_then_scale_then_move = len(setup) == 3 and setup[1].id == arm.ARM_INS_LSL
    independent_copies = ()
    if interleaved:
        low, scale, high, address, rebase = setup
        scratch_move = []
    elif double_copy:
        # The first copy may still read the old value of the scaled register.
        # The second follows an address load that may replace the index.
        before_scale, scale, address, after_address = setup
        independent_copies = (before_scale, after_address)
        scratch_move = []
    elif scale_first:
        scale, address, *scratch_move = setup
    elif address_then_scale_then_move:
        address, scale, *scratch_move = setup
    else:
        address, *scratch_move, scale = setup
    conditions = (arm.ARM_CC_LS, arm.ARM_CC_LO) if taken_guard else (arm.ARM_CC_HI, arm.ARM_CC_HS)
    # The shipped A32 sequence returns immediately on HI. Accept only the
    # exact stack POP encoding, immediately after CMP and before ADR / LSL.
    # The remaining path therefore has neither the POP's memory access nor
    # its writeback, and the same unsigned upper bound as BHI.
    conditional_return = (not taken_guard and not stores_before_guard
                          and len(physical_chain) == len(chain) and len(setup) == 2
                          and not scale_first and bytes(guard.bytes) == b"\x80\x80\xbd\x88")
    if not conditional_return and (
            guard.id != arm.ARM_INS_B or guard.cc not in conditions
            or len(guard.operands) != 1 or guard.operands[0].type != arm.ARM_OP_IMM):
        return _gap("arm_offset_missing_unsigned_guard")
    if any(item.cc not in UNCONDITIONAL or item.update_flags for item in (*setup, load, jump)):
        return _gap("arm_offset_conditional_or_flag_setting_operand")

    adr = address.operands
    shift = scale.operands
    memory = load.operands
    if (address.id != arm.ARM_INS_ADD or len(adr) != 3
            or not _plain_register(adr[0]) or not _plain_register(adr[1])
            or adr[1].reg != arm.ARM_REG_PC or adr[2].type != arm.ARM_OP_IMM
            or scale.id != arm.ARM_INS_LSL or len(shift) != 2
            or not _plain_register(shift[0]) or shift[1].type != arm.ARM_OP_REG
            or (shift[1].shift.type, shift[1].shift.value) != (arm.ARM_SFT_LSL, 2)
            or load.id != arm.ARM_INS_LDR or len(memory) != 2 or load.writeback
            or not _plain_register(memory[0]) or memory[1].type != arm.ARM_OP_MEM
            or memory[1].shift.type != arm.ARM_SFT_INVALID or memory[1].subtracted
            or memory[1].mem.disp or not all(_plain_register(op) for op in jump.operands)):
        return _gap("arm_offset_table_operand_shape")

    base = adr[0].reg
    scaled = shift[0].reg
    index = shift[1].reg
    offset = memory[0].reg
    if (base in (scaled, offset) or (base == index and not scale_first)
            or {base, scaled, index, offset}.intersection({arm.ARM_REG_PC, arm.ARM_REG_SP})
            or {memory[1].mem.base, memory[1].mem.index} != {base, scaled}
            or {op.reg for op in jump.operands[1:]} != {base, offset}):
        return _gap("arm_offset_register_flow")
    if return_scratch and index == arm.ARM_REG_R0:
        return _gap("arm_offset_move_changes_table_state")
    table_registers = {base, scaled, index, offset}
    if interleaved and not _arm_independent_address(low, high, rebase, table_registers):
        return _gap("arm_offset_interleaved_address_changes_table_state")
    if any(not _arm_independent_copy(copy, table_registers) for copy in independent_copies):
        return _gap("arm_offset_copy_changes_table_state")
    scratch_mvn = False
    if scratch_move:
        (mover,) = scratch_move
        operands = mover.operands
        live = {base, index, arm.ARM_REG_PC, arm.ARM_REG_SP}
        if mover.address > scale.address:
            live.add(scaled)
        # Admit the original MVN r0,#0 only after ADR and LSL in the
        # uninterrupted fallthrough of BHI. The translated MVN still executes.
        scratch_mvn = (_arm_table_mvn(mover) and address_then_scale_then_move
                       and not taken_guard and guard.cc == arm.ARM_CC_HI
                       and not stores_before_guard and len(physical_chain) == len(chain))
        if ((mover.id != arm.ARM_INS_MOV and not scratch_mvn) or len(operands) != 2
                or not _plain_register(operands[0]) or operands[0].reg in live):
            return _gap("arm_offset_move_changes_table_state")
        source = operands[1]
        if not ((_plain_register(source) and source.reg != arm.ARM_REG_PC)
                or (address_then_scale_then_move and source.type == arm.ARM_OP_IMM)):
            return _gap("arm_offset_move_changes_table_state")

    bound = _compare_bound(compare, index)
    if bound is None:
        return _gap("arm_offset_cmp_does_not_bound_index")
    count = bound + (guard.cc in (arm.ARM_CC_HI, arm.ARM_CC_LS))
    if not 1 <= count <= MAX_CASES:
        return _gap("arm_offset_case_count_outside_limit")
    table_start = address.address + 8 + adr[2].imm
    if table_start != jump.address + 4:
        return _gap("arm_offset_table_is_not_inline")
    table_end = table_start + count * 4
    data = _table_bytes(table_start, count * 4, read_bytes)
    if data is None:
        return _gap("arm_offset_truncated_table")

    def valid_case(target):
        return (not compare.address < target < table_end and _valid_target(target, 4, is_executable))

    default = None
    if not conditional_return:
        default = (default_branch if taken_guard else guard).operands[0].imm & 0xffffffff
        if not valid_case(default):
            return _gap("arm_offset_guard_reenters_sequence_or_leaves_code")
    targets = tuple(table_start + int.from_bytes(data[i : i + 4], "little", signed=True)
                    for i in range(0, len(data), 4))
    if any(not valid_case(target) for target in targets):
        return _gap("arm_offset_target_inside_table_or_outside_code")
    protected_from = guard.address if conditional_return or scratch_mvn else None
    if curve:
        # An alternate entry at either FP instruction would skip the CMP.
        protected_from = physical_chain[1].address
    if return_scratch:
        # Entering the MVN directly would bypass the CMP even though it
        # leaves its flags untouched.
        protected_from = after_compare[0].address
    return JumpTable(targets, targets, ((table_start, table_end),),
                     index_register=index, default_target=default, guarded_fallthrough=protected_from)


def _thumb_independent_setup(insn, index):
    operands = insn.operands
    if (insn.cc not in UNCONDITIONAL or len(operands) != 2
            or not _plain_register(operands[0])):
        return False
    destination = operands[0].reg
    if not arm.ARM_REG_R0 <= destination <= arm.ARM_REG_R12 or destination == index:
        return False
    source = operands[1]
    mnemonic = insn.mnemonic.partition(".")[0]
    # Capstone uses the MOV id for some encodings spelled MOVW. MOVS can
    # update flags here because the bounds branch already used the CMP.
    if mnemonic in THUMB_SETUP_MOVES:
        return source.type == arm.ARM_OP_IMM or (
            _plain_register(source) and arm.ARM_REG_R0 <= source.reg <= arm.ARM_REG_R12
        )
    return (mnemonic == "add" and insn.size == 2 and not insn.update_flags
            and _plain_register(source) and source.reg == arm.ARM_REG_PC)


def _thumb_branch_guard_chain(predecessors, index):
    for position in range(len(predecessors) - 1, 0, -1):
        insn = predecessors[position]
        if insn.id == arm.ARM_INS_B:
            return predecessors[position - 1:]
        if not _thumb_independent_setup(insn, index):
            break
    return predecessors[-2:]


def _thumb_half_index_bound(shift, compare, index):
    if (shift.id != arm.ARM_INS_LSR or shift.size != 2
            or shift.cc not in UNCONDITIONAL or not _adjacent(shift, compare)):
        return None
    encoding = int.from_bytes(shift.bytes, "little")
    if encoding & 0xFFC0 != 0x0840:  # LSRS Rtemp, Rindex, #1 (T1).
        return None
    source = arm.ARM_REG_R0 + ((encoding >> 3) & 7)
    temporary = arm.ARM_REG_R0 + (encoding & 7)
    if source != index or temporary == index:
        return None
    return _compare_bound(compare, temporary)


def _thumb_return_guard_condition(it, pop):
    if it.id != arm.ARM_INS_IT or it.size != 2 or pop.id != arm.ARM_INS_POP or pop.size != 2:
        return None
    # A single-slot IT has mask 8. The out-of-range path must return
    # before it can reach the table; another IT mask does not prove this.
    condition = {0xBF88: arm.ARM_CC_HI, 0xBF28: arm.ARM_CC_HS}.get(int.from_bytes(it.bytes, "little"))
    # Capstone exposes the predicate when decoding the pair as one stream
    # and the unconditional POP encoding when decoding one instruction.
    if (condition is None or pop.cc not in (*UNCONDITIONAL, condition)
            or int.from_bytes(pop.bytes, "little") & 0xFF00 != 0xBD00):
        return None
    return condition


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
    returning = _thumb_return_guard_condition(*predecessors[-2:]) if len(predecessors) == 3 else None
    if returning is not None:
        chain = [*predecessors, insn]
    else:
        chain = [*_thumb_branch_guard_chain(predecessors, operand.mem.index), insn]
    compare, guard = chain[:2]
    if not all(_adjacent(first, second) for first, second in zip(chain, chain[1:])):
        return _gap("thumb_table_cmp_guard_not_contiguous")
    default_target = None
    if returning is not None:
        condition = returning
    elif (
        guard.id != arm.ARM_INS_B
        or guard.cc not in (arm.ARM_CC_HI, arm.ARM_CC_HS)
        or len(guard.operands) != 1
        or guard.operands[0].type != arm.ARM_OP_IMM
    ):
        return _gap("thumb_table_missing_unsigned_guard")
    else:
        condition = guard.cc
        default_target = guard.operands[0].imm & 0xFFFFFFFF
    bound = _compare_bound(compare, operand.mem.index)
    indices_per_value = 1
    if bound is None and halfword and returning is None and len(chain) == 3 and len(predecessors) >= 3:
        bound = _thumb_half_index_bound(predecessors[-3], compare, operand.mem.index)
        # Each permitted result of LSRS #1 accounts for two original indices.
        indices_per_value = 2
    if bound is None:
        return _gap("thumb_table_cmp_does_not_bound_index")
    count = (bound + (condition == arm.ARM_CC_HI)) * indices_per_value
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
    if default_target is not None and (
        not _valid_target(default_target, 2, is_executable)
        or guard.address + guard.size <= default_target < table_end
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


def recover_jump_table(insn, predecessors, *, read_bytes, is_executable, taken_arm_guard=False):
    """Recover a table from a proven contiguous control-flow path.

    Callers pass Capstone detail mode instructions in execution order. The
    predecessor list must come from the actual CFG path leading to this
    instruction; address adjacency alone cannot exclude a second entry path.
    No data range or case targets are claimed when a check fails. The memory
    reader must see raw guest bytes, including any manifest-marked data.
    """
    if insn.id in (arm.ARM_INS_TBB, arm.ARM_INS_TBH):
        return _thumb_targets(insn, predecessors, read_bytes, is_executable)
    count = table_predecessor_count(insn, thumb=False)
    if count == 1:
        return _arm_targets(insn, predecessors, read_bytes, is_executable)
    if count == ARM_OFFSET_PREDECESSORS:
        return _arm_offset_targets(insn, predecessors, read_bytes, is_executable,
                                   taken_guard=taken_arm_guard)
    return None
