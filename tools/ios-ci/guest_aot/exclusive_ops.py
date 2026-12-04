# This Source Code Form is subject to the Mozilla Public License, v. 2.0.
"""Lower ARMv7 local-exclusive operations against the guest thread monitor."""
from integer_ops import Unsupported, memory_address, target_register


C_DECLARATIONS = """
extern void ds_aot_exclusive_set(void *, uint32_t, uint32_t);
extern uint32_t ds_aot_exclusive_test_clear(void *, uint32_t, uint32_t);
extern void ds_aot_exclusive_clear(void *);
extern uint32_t ds_aot_exclusive_validate_arm(void *, uint32_t, uint32_t);
"""


def lower(insn, thumb):
    mnemonic = insn.insn_name()
    if mnemonic == "clrex":
        return ["ds_aot_exclusive_clear(b->memory);"]
    if mnemonic not in {"ldrex", "ldrexb", "ldrexh", "ldrexd", "strex", "strexb", "strexh", "strexd"}:
        return None

    width = {"b": 1, "h": 2, "d": 8}.get(mnemonic[-1], 4)
    load = mnemonic.startswith("l")
    count = 1 + (width == 8) + (not load)
    ops = insn.operands
    try:
        if len(ops) != count + 1 or insn.writeback:
            raise Unsupported("unexpected exclusive operand shape")
        registers = [target_register(op) for op in ops[:count]]
        base_register, base, offset = memory_address(insn, thumb, count)
        if 15 in registers or base_register in (15, None):
            raise Unsupported("PC is reserved in exclusive transfer")
        status, *data = (None, *registers) if load else registers
        if not load and status in (*data, base_register):
            raise Unsupported("status register aliases address or data")
        if width == 8 and not thumb and (data[0] % 2 or data[1] != data[0] + 1):
            raise Unsupported("invalid ARM exclusive register pair")
    except (Unsupported, IndexError, KeyError):
        return None

    lines = [f"uint32_t addr = {base} + {offset};"]
    if not thumb:
        lines.append(f"if (!ds_aot_exclusive_validate_arm(b->memory, addr, {width})) return DS_AOT_MEMORY_FAULT;")
    elif width != 4:
        lines.append(f"if (addr & {width - 1}) return DS_AOT_MEMORY_FAULT;")

    if load:
        lines += emit_load(data, width, thumb)
        lines.append(f"ds_aot_exclusive_set(b->memory, addr, {width});")
    else:
        lines.append(f"if (ds_aot_exclusive_test_clear(b->memory, addr, {width})) {{")
        lines.extend("    " + statement for statement in emit_store(data, width, thumb))
        lines += [f"    s->regs[{status}] = 0;",
                  "} else {", f"    s->regs[{status}] = 1;", "}"]
    return lines


def emit_load(data, width, thumb):
    failure = "return DS_AOT_MEMORY_FAULT;"
    if not thumb:
        failure = "ds_aot_exclusive_clear(b->memory); " + failure
    if width == 8 and not thumb:
        lines = ["uint8_t bytes[8];",
                 f"if (!b->read(b->memory, addr, bytes, 8)) {{ {failure} }}"]
        for index, number in enumerate(data):
            word = " | ".join(f"((uint32_t)bytes[{index * 4 + j}] << {j * 8})" for j in range(4))
            lines.append(f"s->regs[{number}] = {word};")
        return lines

    lines = ["uint32_t first;",
             f"if (!aot_read(b, addr, {min(width, 4)}, &first)) {{ {failure} }}"]
    if width == 8:
        lines += ["uint32_t second;",
                  f"if (!aot_read(b, addr + 4, 4, &second)) {{ {failure} }}"]
    lines.append(f"s->regs[{data[0]}] = first;")
    if width == 8:
        lines.append(f"s->regs[{data[1]}] = second;")
    return lines


def emit_store(data, width, thumb):
    if width == 8 and not thumb:
        values = ", ".join(f"(uint8_t)(s->regs[{number}] >> {j * 8})"
                           for number in data for j in range(4))
        return [f"const uint8_t bytes[8] = {{{values}}};",
                "if (!b->write(b->memory, addr, bytes, 8)) return DS_AOT_MEMORY_FAULT;"]

    lines = [f"if (!aot_write(b, addr, {min(width, 4)}, s->regs[{data[0]}])) return DS_AOT_MEMORY_FAULT;"]
    if width == 8:
        lines += [f"if (!aot_write(b, addr + 4, 4, s->regs[{data[1]}])) return DS_AOT_MEMORY_FAULT;"]
    return lines
