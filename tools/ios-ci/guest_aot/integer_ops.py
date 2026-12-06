# This Source Code Form is subject to the Mozilla Public License, v. 2.0.
"""Lower integer ARMv7/Thumb operations to native C statements.

No registers or instruction bitfields are decoded at run time. Only values
read from the guest state at the current instruction can vary.
"""
from capstone import arm as a

ARITH = {"add", "adc", "sub", "sbc", "rsb", "rsc", "cmp", "cmn"}
LOGIC = {"and", "eor", "orr", "orn", "bic", "tst", "teq"}
SHIFT = {"lsl": "AOT_LSL", "lsr": "AOT_LSR", "asr": "AOT_ASR",
         "ror": "AOT_ROR", "rrx": "AOT_RRX"}
REGS = {getattr(a, f"ARM_REG_R{k}"): k for k in range(13)}
REGS.update({a.ARM_REG_SP: 13, a.ARM_REG_LR: 14, a.ARM_REG_PC: 15})
SHIFTS = {
    getattr(a, f"ARM_SFT_{name.upper()}" + ("_REG" if reg else "")):
    (kind, reg) for name, kind in SHIFT.items() for reg in (False, True)
}
MEM = {
    "ldr": (True, 4, False), "ldrb": (True, 1, False),
    "ldrh": (True, 2, False), "ldrsb": (True, 1, True),
    "ldrsh": (True, 2, True), "str": (False, 4, False),
    "strb": (False, 1, False), "strh": (False, 2, False),
}

class Unsupported(ValueError):
    """A decoded operand form lacks a verified lowering."""


def hex32(value):
    return f"UINT32_C(0x{value & 0xffffffff:08x})"


def reg(n, insn, thumb, aligned=False):
    if n not in REGS:
        raise Unsupported("unsupported register")
    n = REGS[n]
    if n != 15:
        return f"s->regs[{n}]"
    pc = insn.address + (4 if thumb else 8)
    return hex32(pc & ~3 if aligned else pc)


def target_register(op):
    if op.type != a.ARM_OP_REG or op.reg not in REGS:
        raise Unsupported("unsupported destination register")
    return REGS[op.reg]


def value(op, insn, thumb, aligned_pc=False):
    if op.type == a.ARM_OP_REG:
        return reg(op.reg, insn, thumb, aligned_pc)
    if op.type == a.ARM_OP_IMM:
        return hex32(op.imm)
    raise Unsupported("unsupported scalar operand")


def carry(insn, op, thumb):
    if op.type != a.ARM_OP_IMM:
        return "aot_c(s)"
    if not thumb:
        encoding = int.from_bytes(insn.bytes, "little")
        if encoding & 0x02000000 and encoding & 0xf00:
            return str((op.imm >> 31) & 1)
        return "aot_c(s)"
    if insn.size == 4:
        high = int.from_bytes(insn.bytes[:2], "little")
        low = int.from_bytes(insn.bytes[2:], "little")
        imm12 = ((high & 0x400) << 1) | ((low & 0x7000) >> 4) | (low & 0xff)
        if imm12 & 0xc00:
            return str((op.imm >> 31) & 1)
    return "aot_c(s)"


def shifted_operand(op, insn, thumb):
    expr = value(op, insn, thumb)
    if op.shift.type == a.ARM_SFT_INVALID:
        return f"(AotShift){{{expr}, {carry(insn, op, thumb)}}}"
    kind, by_reg = SHIFTS[op.shift.type]
    if by_reg:
        amount = f"({reg(op.shift.value, insn, thumb)} & UINT32_C(255))"
    else:
        amount = str(op.shift.value)
    return f"aot_shift({expr}, {kind}, {amount}, aot_c(s))"


def result(destination, expr, thumb, insn, load=False):
    if destination == 15:
        if load or not thumb:
            return f"aot_exchange(s, {expr});"
        return f"s->regs[15] = ({expr}) & ~UINT32_C(1);"
    return f"s->regs[{destination}] = {expr};"


def sets_flags(insn, thumb):
    if insn.size == 4 and insn.id in {a.ARM_INS_ADC, a.ARM_INS_SBC, a.ARM_INS_RSC}:
        # Capstone marks carry-consuming operations as updating flags even
        # with S clear. A32 puts S at word bit 20 and Thumb-2 at bit 4 of
        # the first halfword. Both input encodings here are little-endian.
        s_bit_byte = 0 if thumb else 2
        return "1" if insn.bytes[s_bit_byte] & 0x10 else None
    if not insn.update_flags:
        return None
    # Narrow Thumb arithmetic normally sets flags only outside IT. Compare
    # and test instructions are the explicit exceptions.
    if thumb and insn.size == 2 and insn.insn_name() not in {"cmp", "cmn", "tst"}:
        return "!in_it"
    return "1"


def emit_arithmetic(insn, thumb, mnemonic):
    ops = insn.operands
    compare = mnemonic in {"cmp", "cmn", "tst", "teq"}
    expected = 2 if compare else 3
    if len(ops) not in {2, expected}:
        raise Unsupported("unsupported ALU operand count")
    dest = None if compare else target_register(ops[0])
    left = value(ops[-2], insn, thumb)
    # Thumb ADR has its own mnemonic. For explicit ADD/SUB PC in Thumb, a
    # platform assembler may use its aligned address form.
    if thumb and ops[-2].type == a.ARM_OP_REG and ops[-2].reg == a.ARM_REG_PC:
        left = reg(a.ARM_REG_PC, insn, True, True)
    flags = sets_flags(insn, thumb)
    if dest == 15 and flags is not None:
        raise Unsupported("exception-return ALU instruction")
    lines = [f"uint32_t lhs = {left};",
             f"AotShift rhs = {shifted_operand(ops[-1], insn, thumb)};"]
    if mnemonic in ARITH:
        lhs, rhs, c = {
            "add": ("lhs", "rhs.value", "0"), "cmn": ("lhs", "rhs.value", "0"),
            "adc": ("lhs", "rhs.value", "aot_c(s)"),
            "cmp": ("lhs", "~rhs.value", "1"), "sub": ("lhs", "~rhs.value", "1"),
            "sbc": ("lhs", "~rhs.value", "aot_c(s)"),
            "rsb": ("rhs.value", "~lhs", "1"), "rsc": ("rhs.value", "~lhs", "aot_c(s)"),
        }[mnemonic]
        lines.append(f"uint32_t out = aot_add(s, {lhs}, {rhs}, {c}, {flags or 0});")
    else:
        expr = {
            "and": "lhs & rhs.value", "tst": "lhs & rhs.value",
            "eor": "lhs ^ rhs.value", "teq": "lhs ^ rhs.value",
            "orr": "lhs | rhs.value", "orn": "lhs | ~rhs.value",
            "bic": "lhs & ~rhs.value",
        }[mnemonic]
        lines.append(f"uint32_t out = {expr};")
        if flags:
            lines.append(f"if ({flags}) aot_nzc(s, out, rhs.carry);")
    if dest is not None:
        lines.append(result(dest, "out", thumb, insn))
    else:
        lines.append("(void)out;")
    return lines


def emit_move(insn, thumb, mnemonic):
    ops = insn.operands
    if len(ops) != 2:
        raise Unsupported("unsupported move operand count")
    dest = target_register(ops[0])
    flags = sets_flags(insn, thumb)
    if dest == 15 and flags:
        raise Unsupported("exception-return MOVS instruction")
    if mnemonic == "movt":
        expr = f"(s->regs[{dest}] & UINT32_C(0xffff)) | ({value(ops[1], insn, thumb)} << 16)"
        return [result(dest, expr, thumb, insn)]
    lines = [f"AotShift rhs = {shifted_operand(ops[1], insn, thumb)};"]
    expr = "~rhs.value" if mnemonic == "mvn" else "rhs.value"
    if flags:
        lines.append(f"if ({flags}) aot_nzc(s, {expr}, rhs.carry);")
    lines.append(result(dest, expr, thumb, insn))
    return lines


def emit_shift(insn, thumb, mnemonic):
    ops = insn.operands
    n = target_register(ops[0])
    if n == 15:
        raise Unsupported("PC shift")
    flags = sets_flags(insn, thumb)
    if ops[-1].shift.type != a.ARM_SFT_INVALID:
        expr = shifted_operand(ops[-1], insn, thumb)
    elif mnemonic == "rrx" and len(ops) == 2:
        expr = f"aot_shift({value(ops[-1], insn, thumb)}, {SHIFT[mnemonic]}, 1, aot_c(s))"
    elif len(ops) in {2, 3}:
        shift_n = value(ops[-1], insn, thumb)
        if ops[-1].type == a.ARM_OP_REG:
            shift_n = f"({shift_n} & UINT32_C(255))"
        expr = f"aot_shift({value(ops[-2], insn, thumb)}, {SHIFT[mnemonic]}, {shift_n}, aot_c(s))"
    else:
        raise Unsupported("unsupported shift operands")
    return [f"AotShift rhs = {expr};",
            *([f"if ({flags}) aot_nzc(s, rhs.value, rhs.carry);"] if flags else []),
            result(n, "rhs.value", thumb, insn)]


def emit_extract(insn, thumb, mnemonic):
    ops = insn.operands
    width = 8 if mnemonic.endswith("b") else 16
    signed = mnemonic.startswith("s")
    if len(ops) != 2:
        raise Unsupported("unsupported extension operands")
    term = shifted_operand(ops[1], insn, thumb)
    convert = f"(uint32_t)(int32_t)(int{width}_t)(uint{width}_t)" if signed else f"(uint{width}_t)"
    return [f"AotShift rhs = {term};",
            result(target_register(ops[0]), convert + "rhs.value", thumb, insn)]


def emit_multiply(insn, thumb, mnemonic):
    ops = insn.operands
    dst = target_register(ops[0])
    if dst == 15 or len(ops) not in {2, 3, 4}:
        raise Unsupported("unsupported multiply")
    flags = sets_flags(insn, thumb)
    if mnemonic in {"mla", "mls"} and len(ops) == 4:
        op = "+" if mnemonic == "mla" else "-"
        expr = f"{value(ops[3], insn, thumb)} {op} ({value(ops[1], insn, thumb)} * {value(ops[2], insn, thumb)})"
    elif mnemonic == "mul" and len(ops) in {2, 3}:
        expr = f"{value(ops[-2], insn, thumb)} * {value(ops[-1], insn, thumb)}"
    else:
        raise Unsupported("unsupported multiply")
    return [f"uint32_t out = {expr};",
            *([f"if ({flags}) aot_nzc(s, out, aot_c(s));"] if flags else []),
            result(dst, "out", thumb, insn)]


def emit_branch(insn, thumb, mnemonic):
    ops = insn.operands
    if mnemonic in {"cbz", "cbnz"}:
        cmp = "==" if mnemonic == "cbz" else "!="
        return [f"if ({value(ops[0], insn, thumb)} {cmp} 0) s->regs[15] = {value(ops[1], insn, thumb)};"]
    dst = value(ops[0], insn, thumb)
    if len(ops) != 1:
        raise Unsupported("unsupported branch operands")
    lines = [f"uint32_t dst = {dst};"]
    if mnemonic in {"bl", "blx"}:
        lines.append(f"s->regs[14] = {hex32(insn.address + insn.size | int(thumb))};")
    if mnemonic in {"bx", "blx"}:
        if ops[0].type == a.ARM_OP_IMM:
            lines.append("aot_exchange(s, dst & ~UINT32_C(3));" if thumb else "aot_exchange(s, dst | UINT32_C(1));")
        else:
            lines.append("aot_exchange(s, dst);")
    else:
        lines.append("s->regs[15] = dst;")
    return lines


def memory_address(insn, thumb, address_index, post_index=False):
    ops = insn.operands
    operand = ops[address_index]
    if operand.type != a.ARM_OP_MEM:
        raise Unsupported("missing address operand")
    base_n = REGS.get(operand.mem.base)
    base = reg(operand.mem.base, insn, thumb, aligned=thumb)
    offset = hex32(operand.mem.disp)
    if operand.mem.index:
        index = reg(operand.mem.index, insn, thumb)
        if operand.shift.type != a.ARM_SFT_INVALID:
            kind, by_reg = SHIFTS[operand.shift.type]
            if by_reg:
                raise Unsupported("register-shifted memory index")
            index = f"aot_shift({index}, {kind}, {operand.shift.value}, aot_c(s)).value"
        offset += (" - " if operand.subtracted or operand.mem.scale < 0 else " + ") + index
    if post_index:
        if len(ops) != address_index + 2 or operand.mem.disp or operand.mem.index:
            raise Unsupported("invalid post-index address")
        post_op = ops[address_index + 1]
        post = shifted_operand(post_op, insn, thumb)
        offset = f"{'-' if post_op.subtracted else ''}({post}).value"
    return base_n, base, offset


def emit_memory(insn, thumb, mnemonic):
    ops = insn.operands
    load, size, signed = MEM.get(mnemonic, (mnemonic == "ldrd", 8, False))
    dst = target_register(ops[0])
    secondary = target_register(ops[1]) if size == 8 else None
    address_index = 2 if size == 8 else 1
    # Capstone can omit the post_index and writeback flags on A32 forms
    # whose trailing operand still supplies the offset and implies writeback.
    post_index = insn.post_index or len(ops) == address_index + 2
    writeback = insn.writeback or post_index
    base_n, base, offset = memory_address(insn, thumb, address_index, post_index)
    if size == 8 and (dst == 15 or secondary == 15 or (load and dst == secondary)):
        raise Unsupported("unpredictable paired register transfer")
    if writeback and (base_n == 15 or load and base_n in {dst, secondary}):
        raise Unsupported("unpredictable base writeback")
    if dst == 15 and size != 4:
        raise Unsupported("invalid PC transfer")
    lines = [f"uint32_t base = {base};",
             f"uint32_t addr = base{' + ' + offset if not post_index else ''};"]
    if post_index:
        # A load may overwrite its offset register before updating the base.
        lines.append(f"uint32_t updated_base = base + {offset};")
    if load:
        lines.append("uint32_t word;")
        size_first = min(size, 4)
        lines.append(f"if (!aot_read(b, addr, {size_first}, &word)) return DS_AOT_MEMORY_FAULT;")
        if secondary is not None:
            lines += ["uint32_t second;",
                      "if (!aot_read(b, addr + 4, 4, &second)) return DS_AOT_MEMORY_FAULT;"]
        cast = f"(uint32_t)(int32_t)(int{size * 8}_t)" if signed else ""
        lines.append(result(dst, cast + "word", thumb, insn, load=True))
        if secondary is not None:
            lines.append(result(secondary, "second", thumb, insn, load=True))
    else:
        source = reg(ops[0].reg, insn, thumb)
        lines.append(f"if (!aot_write(b, addr, {min(size, 4)}, {source})) return DS_AOT_MEMORY_FAULT;")
        if secondary is not None:
            lines.append(f"if (!aot_write(b, addr + 4, 4, s->regs[{secondary}])) return DS_AOT_MEMORY_FAULT;")
    if writeback:
        lines.append(f"s->regs[{base_n}] = {'updated_base' if post_index else 'addr'};")
    return lines


def emit_table_branch(insn, thumb, mnemonic):
    if not thumb:
        raise Unsupported("table branch requires Thumb")
    size = 1 if mnemonic == "tbb" else 2
    base_register, base, offset = memory_address(insn, thumb, 0)
    if base_register == 15:
        base = hex32(insn.address + 4)
    return ["uint32_t index;",
            f"if (!aot_read(b, {base} + {offset}, {size}, &index)) return DS_AOT_MEMORY_FAULT;",
            f"s->regs[15] = {hex32(insn.address + 4)} + index * UINT32_C(2);"]


def emit_bitfield(insn, thumb, mnemonic):
    ops = insn.operands
    dst = target_register(ops[0])
    lsb, width = ops[-2].imm, ops[-1].imm
    if not 0 <= lsb < 32 or not 1 <= width <= 32 - lsb or dst == 15:
        raise Unsupported("invalid bitfield")
    mask = (1 << width) - 1
    if mnemonic == "bfc":
        expr = f"s->regs[{dst}] & {hex32(~(mask << lsb))}"
    else:
        src = value(ops[1], insn, thumb)
        if mnemonic == "bfi":
            expr = f"(s->regs[{dst}] & {hex32(~(mask << lsb))}) | (({src} & {hex32(mask)}) << {lsb})"
        elif mnemonic == "ubfx":
            expr = f"({src} >> {lsb}) & {hex32(mask)}"
        else:
            expr = f"(uint32_t)((int32_t)({src} << {32 - width - lsb}) >> {32 - width})"
    return [result(dst, expr, thumb, insn)]


def emit_permute(insn, thumb, mnemonic):
    ops = insn.operands
    dst = target_register(ops[0])
    src = value(ops[1], insn, thumb)
    expr = {
        "clz": "aot_clz32(value)",
        "rbit": "__builtin_bitreverse32(value)",
        "rev": "__builtin_bswap32(value)",
        "rev16": "((value & UINT32_C(0xff00ff)) << 8) | ((value & UINT32_C(0xff00ff00)) >> 8)",
        "revsh": "(uint32_t)(int32_t)(int16_t)__builtin_bswap16((uint16_t)value)",
    }[mnemonic]
    return [f"uint32_t value = {src};", result(dst, expr, thumb, insn)]


def emit_long_mul(insn, thumb, mnemonic):
    ops = insn.operands
    lo, hi = target_register(ops[0]), target_register(ops[1])
    if lo == 15 or hi == 15 or lo == hi:
        raise Unsupported("unpredictable multiply pair")
    a, b = value(ops[2], insn, thumb), value(ops[3], insn, thumb)
    product = f"(uint64_t)((int64_t)(int32_t){a} * (int32_t){b})" if mnemonic.startswith("s") else f"(uint64_t){a} * {b}"
    lines = [f"uint64_t product = {product};"]
    if mnemonic.endswith("al"):
        lines.append(f"product += ((uint64_t)s->regs[{hi}] << 32) | s->regs[{lo}];")
    if flags := sets_flags(insn, thumb):
        lines.append(f"if ({flags}) aot_nz64(s, product);")
    return lines + [f"s->regs[{lo}] = (uint32_t)product;", f"s->regs[{hi}] = (uint32_t)(product >> 32);"]


def emit_multiple(insn, thumb, mnemonic):
    ops = insn.operands
    if mnemonic in {"push", "pop"}:
        base, parts = 13, ops
        mn = "stmdb" if mnemonic == "push" else "ldm"
        writeback = True
    else:
        base, parts = target_register(ops[0]), ops[1:]
        mn = mnemonic
        writeback = insn.writeback
    load = mn.startswith("ldm")
    regs = [target_register(op) for op in parts]
    if not regs or regs != sorted(set(regs)) or base == 15:
        raise Unsupported("unsupported register list")
    if base in regs and writeback:
        raise Unsupported("unpredictable multiple writeback")
    access_offset = {
        "ldm": 0, "stm": 0, "ldmib": 4, "stmib": 4,
        "ldmda": 4 - 4 * len(regs), "stmda": 4 - 4 * len(regs),
        "ldmdb": -4 * len(regs), "stmdb": -4 * len(regs),
    }[mn]
    lines = [f"uint32_t base = s->regs[{base}];"]
    for index, number in enumerate(regs):
        address = f"base + {hex32(access_offset + index * 4)}"
        if load:
            lines += [f"uint32_t word_{index};",
                      f"if (!aot_read(b, {address}, 4, &word_{index})) return DS_AOT_MEMORY_FAULT;",
                      result(number, f"word_{index}", thumb, insn, load=True)]
        else:
            if number == 15:
                raise Unsupported("PC store-multiple")
            lines.append(f"if (!aot_write(b, {address}, 4, s->regs[{number}])) return DS_AOT_MEMORY_FAULT;")
    if writeback:
        delta = len(regs) * (-4 if mn.endswith(("da", "db")) else 4)
        lines.append(f"s->regs[{base}] = base + {hex32(delta)};")
    return lines


def lower(insn, thumb):
    """Return native statements, or None when semantics aren't implemented."""
    mnemonic = insn.insn_name()
    try:
        if mnemonic in ARITH | LOGIC:
            return emit_arithmetic(insn, thumb, mnemonic)
        if mnemonic in {"mov", "movs", "movt", "mvn"}:
            return emit_move(insn, thumb, mnemonic)
        if mnemonic in SHIFT:
            return emit_shift(insn, thumb, mnemonic)
        if mnemonic in {"uxtb", "uxth", "sxtb", "sxth"}:
            return emit_extract(insn, thumb, mnemonic)
        if mnemonic in {"mul", "mla", "mls"}:
            return emit_multiply(insn, thumb, mnemonic)
        if mnemonic in {"b", "bl", "blx", "bx", "cbz", "cbnz"}:
            return emit_branch(insn, thumb, mnemonic)
        if mnemonic in MEM or mnemonic in {"ldrd", "strd"}:
            return emit_memory(insn, thumb, mnemonic)
        if mnemonic in {"tbb", "tbh"}:
            return emit_table_branch(insn, thumb, mnemonic)
        if mnemonic in {"bfc", "bfi", "ubfx", "sbfx"}:
            return emit_bitfield(insn, thumb, mnemonic)
        if mnemonic in {"clz", "rbit", "rev", "rev16", "revsh"}:
            return emit_permute(insn, thumb, mnemonic)
        if mnemonic in {"umull", "smull", "umlal", "smlal"}:
            return emit_long_mul(insn, thumb, mnemonic)
        if mnemonic in {"ldm", "ldmia", "ldmdb", "ldmda", "ldmib", "stm",
                        "stmia", "stmdb", "stmda", "stmib", "push", "pop"}:
            return emit_multiple(insn, thumb, mnemonic.removesuffix("ia") if mnemonic.endswith("ia") else mnemonic)
        if mnemonic == "adr":
            addr = (insn.address + (4 if thumb else 8)) & ~3
            return [result(target_register(insn.operands[0]), hex32(addr + insn.operands[1].imm), thumb, insn)]
        if mnemonic in {"pld", "pli", "dmb", "dsb", "isb"} or insn.mnemonic in {
            "nop", "yield", "wfe", "wfi", "sev",
        }:
            return []
    except (Unsupported, KeyError, IndexError):
        return None
    return None
