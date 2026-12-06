# This Source Code Form is subject to the Mozilla Public License, v. 2.0.
"""Build-time lowering of selected ARM VFP and Advanced SIMD instructions."""

import math
import struct

from capstone import arm


C_HELPERS = """
static inline float ds_fp32(uint32_t raw) {
    float value;
    __builtin_memcpy(&value, &raw, sizeof(value));
    return value;
}

static inline uint32_t ds_fp32_bits(float value) {
    uint32_t raw;
    __builtin_memcpy(&raw, &value, sizeof(raw));
    return raw;
}

static inline double ds_fp64(uint32_t lo, uint32_t hi) {
    uint64_t raw = ((uint64_t)hi << 32) | lo;
    double value;
    __builtin_memcpy(&value, &raw, sizeof(value));
    return value;
}

static inline uint64_t ds_fp64_bits(double value) {
    uint64_t raw;
    __builtin_memcpy(&raw, &value, sizeof(raw));
    return raw;
}

static inline uint32_t ds_fp_to_i32(double value) {
    if (__builtin_isnan(value)) return 0;
    if (value >= 2147483647.0) return UINT32_C(0x7fffffff);
    if (value <= -2147483648.0) return UINT32_C(0x80000000);
    return (uint32_t)(int32_t)value;
}

static inline uint32_t ds_fp_to_u32(double value) {
    if (__builtin_isnan(value) || value <= 0.0) return 0;
    if (value >= 4294967295.0) return UINT32_C(0xffffffff);
    return (uint32_t)value;
}
"""

BINARY = {
    arm.ARM_INS_VADD: "{a} + {b}",
    arm.ARM_INS_VSUB: "{a} - {b}",
    arm.ARM_INS_VMUL: "{a} * {b}",
    arm.ARM_INS_VNMUL: "-({a} * {b})",
    arm.ARM_INS_VDIV: "{a} / {b}",
    arm.ARM_INS_VMIN: "__builtin_fminf({a}, {b})",
    arm.ARM_INS_VMAX: "__builtin_fmaxf({a}, {b})",
    arm.ARM_INS_VMLA: "{d} + ({a} * {b})",
    arm.ARM_INS_VMLS: "{d} - ({a} * {b})",
    arm.ARM_INS_VNMLS: "-{d} + ({a} * {b})",
    arm.ARM_INS_VNMLA: "-{d} - ({a} * {b})",
}

LOGICAL = {
    arm.ARM_INS_VAND: "({a} & {b})",
    arm.ARM_INS_VORR: "({a} | {b})",
    arm.ARM_INS_VEOR: "({a} ^ {b})",
    arm.ARM_INS_VBIC: "({a} & ~{b})",
    arm.ARM_INS_VORN: "({a} | ~{b})",
    arm.ARM_INS_VBSL: "(({d} & {a}) | (~{d} & {b}))",
    arm.ARM_INS_VBIT: "(({d} & ~{b}) | ({a} & {b}))",
    arm.ARM_INS_VBIF: "(({d} & {b}) | ({a} & ~{b}))",
}

GENERAL = {"sb": 9, "sl": 10, "fp": 11, "ip": 12, "sp": 13, "lr": 14, "pc": 15}


def cpu_reg(name):
    index = GENERAL.get(name)
    if index is None and name and name[0] == "r" and name[1:].isdigit():
        index = int(name[1:])
    return index if index is not None and 0 <= index < 16 else None


def word_registers(insn, operand, lanes=False, ignore_lane=False):
    if operand.type != arm.ARM_OP_REG:
        return ()
    name = insn.reg_name(operand.reg)
    if not name or name[0] not in "sdq" or not name[1:].isdigit():
        return ()
    width = {"s": 1, "d": 2, "q": 4}[name[0]]
    base = int(name[1:]) * width
    if base + width > 64 or (name[0] == "s" and base >= 32):
        return ()
    lane = operand.vector_index if operand.vector_index >= 0 else operand.neon_lane
    if lane >= 0 and not ignore_lane:
        return (base + lane,) if lanes and lane < width else ()
    return tuple(range(base, base + width))


def raw(register):
    return f"s->extregs[{register}]"


def fp(register, width):
    if width == 1:
        return f"ds_fp32({raw(register)})"
    return f"ds_fp64({raw(register)}, {raw(register + 1)})"


def output_words(registers, expressions, width=1):
    # Snapshot all results before writes. The destination can overlap a
    # source vector, including a broadcast source lane used more than once.
    out = ["{"]
    for index, value in enumerate(expressions):
        out.append(f"const uint{32 * width}_t fp_out_{index} = {value};")
    for index, register in enumerate(registers):
        low = f"fp_out_{index // width}"
        if width == 2 and index % 2:
            low = f"({low} >> 32)"
        out.append(f"{raw(register)} = (uint32_t){low};")
    out.append("}")
    return out


def float_arithmetic(insn, operation, width):
    dst, left, right = [word_registers(insn, op, lanes=width == 1) for op in insn.operands]
    if not dst or len(left) != len(dst) or len(right) not in (width, len(dst)):
        return None
    if width == 2 and (len(dst) != 2 or len(right) != 2):
        return None
    count = len(dst) // width
    casts = f"ds_fp{32 * width}_bits"
    expressions = []
    for i in range(count):
        offset = i * width
        value = operation.format(
            d=fp(dst[offset], width),
            a=fp(left[offset], width),
            b=fp(right[offset % len(right)], width),
        )
        expressions.append(f"{casts}({value})")
    return output_words(dst, expressions, width)


def bit_arithmetic(insn, operation):
    dst, left, right = [word_registers(insn, op) for op in insn.operands]
    if not dst or len(dst) != len(left) or len(dst) != len(right):
        return None
    return output_words(dst, [
        operation.format(d=raw(d), a=raw(a), b=raw(b))
        for d, a, b in zip(dst, left, right)
    ])


def integer_immediate(insn, suffix, thumb, dst):
    width = {"i8": 8, "i16": 16, "i32": 32, "i64": 64}.get(suffix)
    if width is None or len(dst) not in (2, 4):
        return None
    if width == 64:
        if len(insn.bytes) != 4:
            return None
        if thumb:
            first, second = struct.unpack("<HH", insn.bytes)
            opcode = first << 16 | second
        else:
            opcode = int.from_bytes(insn.bytes, "little")
        if opcode & 0xF20 != 0xE20:
            return None
        high_bit = (opcode >> (28 if thumb else 24)) & 1
        immediate = high_bit << 7 | ((opcode >> 16) & 7) << 4 | (opcode & 15)
        value = sum(0xFF << (8 * bit) for bit in range(8) if immediate & (1 << bit))
        words = [value & 0xFFFFFFFF, value >> 32] * (len(dst) // 2)
    else:
        value = insn.operands[1].imm & ((1 << width) - 1)
        repeated = sum(value << bit for bit in range(0, 32, width))
        words = [repeated] * len(dst)
    if insn.id == arm.ARM_INS_VMVN:
        words = [word ^ 0xFFFFFFFF for word in words]
    return output_words(dst, [f"UINT32_C(0x{word:x})" for word in words])


def duplicate_lane(insn, suffix):
    width = {"8": 8, "16": 16, "32": 32}.get(suffix)
    dst = word_registers(insn, insn.operands[0])
    op = insn.operands[1]
    if width is None or len(dst) not in (2, 4) or op.type != arm.ARM_OP_REG:
        return None
    source = word_registers(insn, op, ignore_lane=True)
    lane = op.vector_index if op.vector_index >= 0 else op.neon_lane
    if len(source) == 2 and 0 <= lane < 64 // width:
        word_offset, shift = divmod(lane * width, 32)
        value = f"({raw(source[word_offset])} >> {shift}u)"
    else:
        reg = cpu_reg(insn.reg_name(op.reg))
        if reg is None or reg == 15 or lane >= 0:
            return None
        value = f"s->regs[{reg}]"
    mask = (1 << width) - 1
    multiplier = sum(1 << i for i in range(0, 32, width))
    scalar = f"({value} & UINT32_C(0x{mask:x})) * UINT32_C(0x{multiplier:x})"
    return output_words(dst, [scalar] * len(dst))


def transfer(insn, suffix, thumb):
    ops = insn.operands
    if not 2 <= len(ops) <= 3:
        return None
    words = [word_registers(insn, op, lanes=suffix == "32") for op in ops]
    gprs = [cpu_reg(insn.reg_name(op.reg)) if op.type == arm.ARM_OP_REG else None for op in ops]
    if len(ops) == 3:
        if len(words[0]) == 2 and all(n is not None and n < 15 for n in gprs[1:]):
            return [f"{raw(w)} = s->regs[{r}];" for w, r in zip(words[0], gprs[1:])]
        if len(words[2]) == 2 and all(n is not None and n < 15 for n in gprs[:2]):
            return [f"s->regs[{r}] = {raw(w)};" for w, r in zip(words[2], gprs[:2])]
        return None
    dst, src = words
    if ops[1].type == arm.ARM_OP_IMM and len(ops) == 2:
        return integer_immediate(insn, suffix, thumb, dst)
    if dst and len(dst) == len(src):
        complement = "~" if insn.id == arm.ARM_INS_VMVN else ""
        return output_words(dst, [f"{complement}{raw(w)}" for w in src])
    if insn.id == arm.ARM_INS_VMVN:
        return None
    if len(dst) == 1 and gprs[1] is not None and gprs[1] < 15:
        return [f"{raw(dst[0])} = s->regs[{gprs[1]}];"]
    if len(src) == 1 and gprs[0] is not None and gprs[0] < 15:
        return [f"s->regs[{gprs[0]}] = {raw(src[0])};"]
    if ops[1].type == arm.ARM_OP_FP and dst and suffix in ("f32", "f64"):
        width = 2 if suffix == "f64" else 1
        if (width == 2 and len(dst) != 2) or not math.isfinite(ops[1].fp):
            return None
        fmt = "<d" if width == 2 else "<f"
        val = int.from_bytes(struct.pack(fmt, ops[1].fp), "little")
        word = f"UINT{32 * width}_C(0x{val:x})"
        return output_words(dst, [word] * (len(dst) // width), width)
    return None


def conversions(insn, kinds):
    dst, src = [word_registers(insn, op) for op in insn.operands]
    target, origin = kinds
    target_width = {"s32": 1, "u32": 1, "f32": 1, "f64": 2}.get(target)
    origin_width = {"s32": 1, "u32": 1, "f32": 1, "f64": 2}.get(origin)
    if target_width is None or origin_width is None or not dst or not src:
        return None
    if len(dst) * origin_width != len(src) * target_width:
        return None
    result = []
    for register in src[::origin_width]:
        value = fp(register, origin_width) if origin.startswith("f") else raw(register)
        if origin == "s32":
            value = f"(int32_t){value}"
        if target.startswith("f"):
            c_type = "double" if target_width == 2 else "float"
            result.append(f"ds_fp{32 * target_width}_bits(({c_type})({value}))")
        else:
            result.append(f"ds_fp_to_i32({value})" if target == "s32" else f"ds_fp_to_u32({value})")
    return output_words(dst, result, target_width)


def comparison(insn, width):
    left = word_registers(insn, insn.operands[0])
    right_op = insn.operands[1]
    right = word_registers(insn, right_op)
    if len(left) != width:
        return None
    if len(right) == width:
        comparison_value = fp(right[0], width)
    elif ((right_op.type == arm.ARM_OP_FP and right_op.fp == 0)
          or (right_op.type == arm.ARM_OP_IMM and right_op.imm == 0)):
        comparison_value = "0"
    else:
        return None
    c_type = "double" if width == 2 else "float"
    return [
        "{", f"const {c_type} fp_a = {fp(left[0], width)};",
        f"const {c_type} fp_b = {comparison_value};",
        "const uint32_t fp_nzcv = fp_a < fp_b ? UINT32_C(0x80000000) :",
        "    fp_a == fp_b ? UINT32_C(0x60000000) :",
        "    fp_a > fp_b ? UINT32_C(0x20000000) : UINT32_C(0x30000000);",
        "s->fpscr = (s->fpscr & UINT32_C(0x0fffffff)) | fp_nzcv;", "}",
    ]


def transfer_words(registers, address, load, update=None):
    lines = ["{", f"const uint32_t fp_address = {address};"]
    if load:
        for i in range(len(registers)):
            lines.extend([
                f"uint32_t fp_data_{i};",
                f"if (!aot_read(b, fp_address + {4 * i}u, 4u, &fp_data_{i})) return DS_AOT_MEMORY_FAULT;",
            ])
        lines.extend(f"s->extregs[{w}] = fp_data_{i};" for i, w in enumerate(registers))
    else:
        for i, w in enumerate(registers):
            lines.append(f"if (!aot_write(b, fp_address + {4 * i}u, 4u, s->extregs[{w}])) return DS_AOT_MEMORY_FAULT;")
    if update is not None:
        lines.append(update)
    return [*lines, "}"]


def memory_transfer(insn, thumb, suffix):
    ops = insn.operands
    kind = insn.id
    single = kind in (arm.ARM_INS_VLDR, arm.ARM_INS_VSTR)
    vector = kind in (arm.ARM_INS_VLD1, arm.ARM_INS_VST1)
    load = kind in (arm.ARM_INS_VLDR, arm.ARM_INS_VLD1)
    if single or vector:
        mem_at = next((i for i, operand in enumerate(ops) if operand.type == arm.ARM_OP_MEM), None)
        if mem_at is None or mem_at == 0 or len(ops) > mem_at + 2:
            return None
        mem = ops[mem_at].mem
        base = cpu_reg(insn.reg_name(mem.base))
        if base is None or mem.index:
            return None
        registers = [word_registers(insn, reg, lanes=suffix == "32") for reg in ops[:mem_at]]
        if any(not words for words in registers):
            return None
        has_lane = any(reg.vector_index >= 0 or reg.neon_lane >= 0 for reg in ops[:mem_at])
        if single and (mem_at != 1 or insn.writeback or len(ops) != 2):
            return None
        if vector and (base == 15 or ("[]" in insn.op_str) or (has_lane and (suffix != "32" or mem_at != 1))):
            return None
        flattened = [word for words in registers for word in words]
        # Capstone reports the VLD1/VST1 alignment hint in mem.disp. This
        # value is in bits and does not contribute to the effective address.
        displacement = 0 if vector else mem.disp
        if base == 15:
            pc = (insn.address + 4) & ~3 if thumb else insn.address + 8
            address = f"UINT32_C(0x{(pc + displacement) & 0xffffffff:x})"
        else:
            address = f"s->regs[{base}] + UINT32_C(0x{displacement & 0xffffffff:x})"
        update = None
        if len(ops) == mem_at + 2:
            tail = ops[-1]
            update_register = cpu_reg(insn.reg_name(tail.reg)) if tail.type == arm.ARM_OP_REG else None
            if not vector or update_register is None or update_register == 15:
                return None
            update = f"s->regs[{base}] += s->regs[{update_register}];"
        elif insn.writeback:
            update = f"s->regs[{base}] += {len(flattened) * 4}u;"
        return transfer_words(flattened, address, load, update)

    push = kind == arm.ARM_INS_VPUSH
    pop = kind == arm.ARM_INS_VPOP
    increment = kind in (arm.ARM_INS_VLDMIA, arm.ARM_INS_VSTMIA)
    decrement = kind in (arm.ARM_INS_VLDMDB, arm.ARM_INS_VSTMDB)
    if not (push or pop or increment or decrement) or not ops:
        return None
    base = 13 if push or pop else cpu_reg(insn.reg_name(ops[0].reg))
    if base is None or base == 15:
        return None
    registers = [word_registers(insn, reg) for reg in (ops if push or pop else ops[1:])]
    if not registers or any(not words for words in registers):
        return None
    flattened = [word for words in registers for word in words]
    size = len(flattened) * 4
    if push or decrement:
        address = f"s->regs[{base}] - {size}u"
        update = f"s->regs[{base}] = fp_address;" if push or insn.writeback else None
    else:
        address = f"s->regs[{base}]"
        update = f"s->regs[{base}] += {size}u;" if pop or insn.writeback else None
    load = pop or kind in (arm.ARM_INS_VLDMIA, arm.ARM_INS_VLDMDB)
    return transfer_words(flattened, address, load, update)



def lower(insn, thumb):
    """Return emitted C lines, or None when this encoding is unsupported."""
    kind = insn.id
    suffixes = insn.mnemonic.split(".")[1:]
    suffix = suffixes[0] if suffixes else ""
    width = {"f32": 1, "f64": 2}.get(suffix)
    count = len(insn.operands)
    if kind in BINARY and count == 3 and width:
        return float_arithmetic(insn, BINARY[kind], width)
    if kind in LOGICAL and count == 3 and not suffix:
        return bit_arithmetic(insn, LOGICAL[kind])
    if kind in (arm.ARM_INS_VLDR, arm.ARM_INS_VSTR, arm.ARM_INS_VLD1, arm.ARM_INS_VST1,
                arm.ARM_INS_VPUSH, arm.ARM_INS_VPOP, arm.ARM_INS_VLDMIA, arm.ARM_INS_VLDMDB,
                arm.ARM_INS_VSTMIA, arm.ARM_INS_VSTMDB):
        return memory_transfer(insn, thumb, suffix)
    if kind == arm.ARM_INS_VDUP and count == 2:
        return duplicate_lane(insn, suffix)
    if kind in (arm.ARM_INS_VMOV, arm.ARM_INS_VMVN, arm.ARM_INS_FCONSTS, arm.ARM_INS_FCONSTD,
                arm.ARM_INS_FMDHR, arm.ARM_INS_FMDLR):
        return transfer(insn, suffix, thumb)
    if kind in (arm.ARM_INS_VCVT, arm.ARM_INS_VCVTR) and count == len(suffixes) == 2:
        return conversions(insn, suffixes)
    if kind in (arm.ARM_INS_VCMP, arm.ARM_INS_VCMPE) and count == 2 and width:
        return comparison(insn, width)
    if kind in (arm.ARM_INS_VNEG, arm.ARM_INS_VABS, arm.ARM_INS_VSQRT) and count == 2 and width:
        dst, src = [word_registers(insn, op) for op in insn.operands]
        if not dst or len(dst) != len(src) or (width == 2 and len(dst) != 2):
            return None
        if kind == arm.ARM_INS_VSQRT:
            sqrt = "__builtin_sqrt" if width == 2 else "__builtin_sqrtf"
            return output_words(dst, [
                f"ds_fp{32 * width}_bits({sqrt}({fp(w, width)}))"
                for w in src[::width]
            ], width)
        mask = " ^ UINT32_C(0x80000000)" if kind == arm.ARM_INS_VNEG else " & UINT32_C(0x7fffffff)"
        return output_words(dst, [
            f"{raw(w)}{mask}" if i % width == width - 1 else raw(w)
            for i, w in enumerate(src)
        ])
    if kind in (arm.ARM_INS_VMRS, arm.ARM_INS_VMSR, arm.ARM_INS_FMSTAT) and count == 2:
        names = [insn.reg_name(op.reg) if op.type == arm.ARM_OP_REG else None for op in insn.operands]
        if kind in (arm.ARM_INS_VMRS, arm.ARM_INS_FMSTAT) and names[1] == "fpscr":
            reg = cpu_reg(names[0])
            if names[0] in ("apsr_nzcv", "pc"):
                return ["s->cpsr = (s->cpsr & UINT32_C(0x0fffffff)) | (s->fpscr & UINT32_C(0xf0000000));"]
            if reg is not None and reg < 15:
                return [f"s->regs[{reg}] = s->fpscr;"]
        if kind == arm.ARM_INS_VMSR and names[0] == "fpscr":
            reg = cpu_reg(names[1])
            if reg is not None and reg < 15:
                return [f"s->fpscr = s->regs[{reg}];"]
    return None
