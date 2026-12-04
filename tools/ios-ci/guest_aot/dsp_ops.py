# This Source Code Form is subject to the Mozilla Public License, v. 2.0.
"""Lower scalar ARMv7 DSP operations to native C statements."""

from capstone import arm

from integer_ops import Unsupported, hex32, target_register


HALFWORD_MULTIPLY = {
    "smulbb", "smulbt", "smultb", "smultt", "smlabb", "smlabt", "smlatb", "smlatt",
}
MULTIPLY_HIGH = {"smmul", "smmulr", "smmla", "smmlar", "smmls", "smmlsr"}
EXTEND = {
    "sxtb", "sxtab", "sxtb16", "sxtab16", "sxth", "sxtah",
    "uxtb", "uxtab", "uxtb16", "uxtab16", "uxth", "uxtah",
}


def _registers(operands, count, thumb):
    if len(operands) != count:
        raise Unsupported("unexpected DSP operand count")
    registers = tuple(target_register(operand) for operand in operands)
    if 15 in registers or (thumb and 13 in registers):
        raise Unsupported("reserved DSP register")
    return registers


def _multiply_high(insn, mnemonic, thumb):
    operands = insn.operands
    accumulator = not mnemonic.startswith("smmul")
    dest, left, right, *rest = _registers(operands, 4 if accumulator else 3, thumb)
    if any(operand.shift.type != arm.ARM_SFT_INVALID for operand in operands):
        raise Unsupported("unexpected multiply shift")
    # Convert signed 32-bit operands in int64_t before multiplying. Mapping the
    # unsigned encoding through a bias avoids relying on signed narrowing casts.
    lines = [
        f"int64_t dsp_left = (int64_t)(s->regs[{left}] ^ UINT32_C(0x80000000)) - INT64_C(0x80000000);",
        f"int64_t dsp_right = (int64_t)(s->regs[{right}] ^ UINT32_C(0x80000000)) - INT64_C(0x80000000);",
        "uint64_t dsp_result = (uint64_t)(dsp_left * dsp_right);",
    ]
    if accumulator:
        acc = f"((uint64_t)s->regs[{rest[0]}] << 32)"
        if mnemonic.startswith("smmls"):
            lines.append(f"dsp_result = {acc} - dsp_result;")
        else:
            lines.append(f"dsp_result += {acc};")
    if mnemonic.endswith("r"):
        lines.append("dsp_result += UINT64_C(0x80000000);")
    lines.append(f"s->regs[{dest}] = (uint32_t)(dsp_result >> 32);")
    return lines


def _multiply_halfword(insn, mnemonic, thumb):
    operands = insn.operands
    accumulate = mnemonic.startswith("smla")
    dest, left, right, *accumulator = _registers(operands, 4 if accumulate else 3, thumb)
    if any(operand.shift.type != arm.ARM_SFT_INVALID for operand in operands):
        raise Unsupported("unexpected halfword multiply shift")
    left_shift = 16 if mnemonic[-2] == "t" else 0
    right_shift = 16 if mnemonic[-1] == "t" else 0
    lines = [
        f"int32_t dsp_left = (int32_t)(((s->regs[{left}] >> {left_shift}) & UINT32_C(0xffff)) ^ UINT32_C(0x8000)) - INT32_C(0x8000);",
        f"int32_t dsp_right = (int32_t)(((s->regs[{right}] >> {right_shift}) & UINT32_C(0xffff)) ^ UINT32_C(0x8000)) - INT32_C(0x8000);",
    ]
    if accumulate:
        reg = accumulator[0]
        lines += [
            f"int64_t dsp_acc = (int64_t)(s->regs[{reg}] ^ UINT32_C(0x80000000)) - INT64_C(0x80000000);",
            "int64_t dsp_value = dsp_acc + (dsp_left * dsp_right);",
            "if (dsp_value > INT32_MAX || dsp_value < INT32_MIN) s->cpsr |= UINT32_C(1) << 27;",
            f"s->regs[{dest}] = (uint32_t)dsp_value;",
        ]
    else:
        lines += [f"s->regs[{dest}] = (uint32_t)(dsp_left * dsp_right);"]
    return lines


def _extend_bits(expression, width, signed):
    field = f"({expression} & {hex32((1 << width) - 1)})"
    if not signed:
        return field
    sign = hex32(1 << (width - 1))
    return f"(({field} ^ {sign}) - {sign})"


def _extend(insn, mnemonic, thumb):
    operands = insn.operands
    add = mnemonic[3] == "a"
    signed = mnemonic[0] == "s"
    parallel = mnemonic.endswith("16")
    dest, *rest, source = _registers(operands, 3 if add else 2, thumb)
    if any(operand.shift.type != arm.ARM_SFT_INVALID for operand in operands[:-1]):
        raise Unsupported("unexpected DSP accumulator or destination shift")
    rotation = operands[-1].shift
    lines = [f"uint32_t dsp_source = s->regs[{source}];"]
    if rotation.type != arm.ARM_SFT_INVALID:
        if rotation.type != arm.ARM_SFT_ROR or rotation.value not in (8, 16, 24):
            raise Unsupported("unexpected extend rotation")
        n = rotation.value
        lines.append(f"dsp_source = (dsp_source >> {n}) | (dsp_source << {32 - n});")

    if parallel:
        lines += [
            f"uint32_t dsp_low = {_extend_bits('dsp_source', 8, signed)};",
            f"uint32_t dsp_high = {_extend_bits('(dsp_source >> 16)', 8, signed)};",
        ]
        if add:
            lines += [
                f"dsp_low += s->regs[{rest[0]}];",
                f"dsp_high += s->regs[{rest[0]}] >> 16;",
            ]
        # Each lane wraps at 16 bits. In particular low-lane carry cannot
        # propagate to the high halfword.
        result = "(dsp_low & UINT32_C(0xffff)) | ((dsp_high & UINT32_C(0xffff)) << 16)"
    else:
        width = 16 if mnemonic.endswith("h") else 8
        result = _extend_bits("dsp_source", width, signed)
        if add:
            result += f" + s->regs[{rest[0]}]"
    lines.append(f"s->regs[{dest}] = {result};")
    return lines


def lower(insn, thumb):
    """Return native statements or None for an unsupported form.

    The caller enforces the decoded (and, for Thumb, IT) condition and advances
    PC. These instruction families leave flags and guest memory unchanged.
    """
    mnemonic = insn.insn_name()
    try:
        if mnemonic in HALFWORD_MULTIPLY:
            return _multiply_halfword(insn, mnemonic, thumb)
        if mnemonic in MULTIPLY_HIGH:
            return _multiply_high(insn, mnemonic, thumb)
        if mnemonic in EXTEND:
            return _extend(insn, mnemonic, thumb)
    except Unsupported:
        return None
    return None
