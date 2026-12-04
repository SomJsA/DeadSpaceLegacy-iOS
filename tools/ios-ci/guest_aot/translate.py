#!/usr/bin/env python3
# This Source Code Form is subject to the Mozilla Public License, v. 2.0.
"""Compile reachable ARMv7/Thumb instructions to C for the static iOS ABI."""
import argparse
from bisect import bisect_right
from collections import Counter, defaultdict, deque
from dataclasses import dataclass
import hashlib
import json
from pathlib import Path
import sys

import capstone
from capstone import arm as a

import integer_ops
try:
    import float_ops
except ModuleNotFoundError as error:
    if error.name != "float_ops":
        raise
    float_ops = None

PAGE_SHIFT = 12
PAGES_PER_SOURCE = 16
BRANCHES = {"b", "bl", "blx", "bx", "cbz", "cbnz", "tbb", "tbh"}
PINNED_IMAGE_SHA256 = "4732db2574300a5407b783c72e0caa6002e961441379cbb86ef5780fa06d36f0"


@dataclass(frozen=True)
class Section:
    name: str
    address: int
    offset: int
    size: int


@dataclass(frozen=True)
class Instruction:
    key: int
    encoding: int
    size: int
    mnemonic: str
    condition: int
    linear: bool
    statements: tuple[str, ...] | None

    @property
    def pc(self):
        return self.key & ~1


def load_input(manifest: Path, fixture=False, dependency=None):
    source = json.loads(manifest.read_text(encoding="utf-8"))
    executable = source["executable"]
    name = executable["path"]
    if Path(name).name != name:
        raise ValueError("executable must be a file next to the manifest")
    binary = (manifest.parent / name).read_bytes()
    digest = hashlib.sha256(binary).hexdigest()
    if executable["sha256"] != digest or executable["size"] != len(binary):
        raise ValueError("original executable length or digest differs from input manifest")
    if not fixture and (
        source.get("schema") != 1
        or source.get("bundle_id") != "com.ea.deadspace.bv"
        or source.get("bundle_version") != "1.3.34"
        or (dependency is None and digest != PINNED_IMAGE_SHA256)
    ):
        raise ValueError("expected the certifiable Dead Space 1.3.34 ARMv7 slice")
    if dependency is not None and (
        source["dylib_name"] != dependency["name"]
        or digest != dependency["sha256"]
        or source["image"]["load_address"] != dependency["load_address"]
    ):
        raise ValueError(f"dependency differs from registry: {manifest}")
    return source["image"], binary, digest


class Compiler:
    def __init__(self, image, binary):
        self.image = image
        self.binary = binary
        self.sections = [
            Section(part["name"], part["vm_address"], part["file_offset"], part["size"])
            for part in image["executable_sections"]
        ]
        self.hints = {entry["address"]: set(entry["modes"]) for entry in image["isa_hints"]}
        self.starts = {int(start) for start in image["function_starts"]}
        self.data_ranges = sorted(
            (item["file_offset"], item["file_offset"] + item["size"])
            for item in image.get("data_in_code", [])
        )
        self.data_starts = [item[0] for item in self.data_ranges]
        self.disassemblers = [
            capstone.Cs(capstone.CS_ARCH_ARM, capstone.CS_MODE_ARM),
            capstone.Cs(capstone.CS_ARCH_ARM, capstone.CS_MODE_THUMB),
        ]
        for decoder in self.disassemblers:
            decoder.detail = True
        self.instructions = defaultdict(list)
        self.covered = Counter()
        self.unsupported = Counter()
        self.problem_samples = defaultdict(list)
        self.unresolved = Counter()

    def source_at(self, address):
        for part in self.sections:
            if part.address <= address < part.address + part.size:
                file_offset = part.offset + address - part.address
                end = part.offset + part.size
                if end > len(self.binary):
                    return None
                if self.data_ranges:
                    i = bisect_right(self.data_starts, file_offset)
                    if i > 0 and self.data_ranges[i - 1][1] > file_offset:
                        return None
                    if i < len(self.data_starts):
                        end = min(end, self.data_starts[i])
                return self.binary[file_offset : min(file_offset + 4, end)]
        return None

    def next_paths(self, insn, thumb):
        mnemonic = insn.insn_name()
        ops = insn.operands
        next_linear = (insn.address + insn.size) | thumb
        if mnemonic in BRANCHES and ops:
            if ops[-1].type == a.ARM_OP_IMM and mnemonic in {"b", "bl", "blx", "cbz", "cbnz"}:
                target_mode = (not thumb) if mnemonic == "blx" else thumb
                yield (ops[-1].imm & ~1) | target_mode
            if mnemonic in {"bl", "blx", "cbz", "cbnz"} or insn.cc not in {0, a.ARM_CC_AL}:
                yield next_linear
            return
        if mnemonic in {"bkpt", "udf", "hvc", "smc"}:
            return
        # Includes implicit PC writes and every style of load-multiple. Keep the
        # fallthrough edge of conditional ARM instructions.
        writes_pc = a.ARM_REG_PC in insn.regs_access()[1]
        if not writes_pc or insn.cc not in {0, a.ARM_CC_AL}:
            yield next_linear

    def recover(self, seeds, limit=None):
        queue = deque(seeds)
        seen = set()
        while queue and (limit is None or len(seen) < limit):
            key = queue.popleft()
            if key in seen:
                continue
            seen.add(key)
            pc, thumb = key & ~1, bool(key & 1)
            if not thumb and pc & 3:
                self.unresolved["unaligned_arm"] += 1
                continue
            hint = self.hints.get(pc)
            if hint and ("thumb" if thumb else "arm") not in hint:
                self.unresolved["mode_conflict"] += 1
                continue
            data = self.source_at(pc)
            if data is None:
                self.unresolved["target_outside_code"] += 1
                continue
            instruction = next(self.disassemblers[thumb].disasm(data, pc, 1), None)
            if instruction is None:
                self.unresolved["cannot_decode"] += 1
                continue
            raw = int.from_bytes(instruction.bytes, "little")
            if thumb and instruction.size == 4:
                raw = ((raw & 0xffff) << 16) | (raw >> 16)
            status = integer_ops.lower(instruction, thumb)
            if status is None and float_ops is not None:
                status = float_ops.lower(instruction, thumb)
            if instruction.insn_name() == "it" and thumb:
                status = [f"aot_set_itstate(s, {raw & 255});"]
            if instruction.insn_name() == "svc" and len(instruction.operands) == 1:
                status = [f"s->svc_number = {integer_ops.hex32(instruction.operands[0].imm)};",
                          "return DS_AOT_SVC;"]
            mode_name = "thumb" if thumb else "arm"
            self.covered[mode_name + "_decoded"] += 1
            if status is None:
                name = mode_name + ":" + instruction.mnemonic
                self.unsupported[name] += 1
                if len(self.problem_samples[name]) < 6:
                    self.problem_samples[name].append({
                        "pc": pc, "encoding": raw, "operands": instruction.op_str,
                    })
            else:
                self.covered[mode_name + "_lowered"] += 1

            condition = 14 if instruction.cc in {0, a.ARM_CC_AL} else instruction.cc - 1
            linear = (instruction.insn_name() not in BRANCHES | {"svc"}
                      and capstone.CS_GRP_JUMP not in instruction.groups
                      and a.ARM_REG_PC not in instruction.regs_access()[1])
            self.instructions[pc >> PAGE_SHIFT].append(Instruction(
                key, raw, instruction.size, instruction.mnemonic, condition, linear,
                None if status is None else tuple(status),
            ))
            queue.extend(self.next_paths(instruction, thumb))

        return {"addresses_seen": len(seen), "pending_targets": len(queue),
                "coverage": dict(self.covered), "unresolved": dict(self.unresolved),
                "unsupported_counts": dict(self.unsupported.most_common()),
                "unsupported_examples": dict(self.problem_samples)}


def render_case(instruction, label=False, successor=None):
    key, pc = instruction.key, instruction.pc
    raw = f"UINT32_C(0x{instruction.encoding:08x})"
    next_pc = f"UINT32_C(0x{pc + instruction.size:08x})"
    lines = [f"    case 0x{key:08x}: {{"]
    if label:
        lines += [f"      guest_{key:08x}:;"]
    check_it = key & 1 and not instruction.mnemonic.startswith("it")

    def finish(indent, check_state=False):
        lead = " " * indent
        out = []
        if successor is not None:
            pc_literal = f"UINT32_C(0x{successor & ~1:08x})"
            # The compiler knows the sequential PC and mode for most
            # instructions. Confirm both for the few with an implicit write.
            state = (f" && s->regs[15] == {pc_literal} && ((s->cpsr >> 5) & 1) == {key & 1}"
                     if check_state else "")
            out += [f"{lead}if (s->ticks_left && --span_left && {pc_literal} < s->stop_before_pc{state})",
                    f"{lead}    goto guest_{successor:08x};"]
        return out + [f"{lead}return DS_AOT_CONTINUE;"]

    if check_it:
        lines += ["        uint32_t itstate = aot_itstate(s);",
                  "        bool in_it = (itstate & 15) != 0;",
                  "        if (in_it && !aot_condition(s, itstate >> 4)) {",
                  "            --s->ticks_left;",
                  f"            s->regs[15] = {next_pc};",
                  "            aot_advance_it(s, itstate);",
                  *finish(12), "        }"]
    if instruction.condition != 14:
        lines += [f"        if (!aot_condition(s, {instruction.condition})) {{",
                  "            --s->ticks_left;",
                  f"            s->regs[15] = {next_pc};"]
        if check_it:
            lines += ["            if (in_it) aot_advance_it(s, itstate);"]
        lines += [*finish(12), "        }"]

    if instruction.statements is None:
        lines += [f"        s->fault_encoding = {raw};",
                  "        return DS_AOT_UNSUPPORTED;", "    }"]
        return lines
    lines += ["        --s->ticks_left;", f"        s->regs[15] = {next_pc};"]

    for statement in instruction.statements:
        fault = (f"do {{ s->regs[15] = UINT32_C(0x{pc:08x}); s->fault_encoding = {raw}; "
                 "return DS_AOT_MEMORY_FAULT; } while (0);")
        lines.append("        " + statement.replace("return DS_AOT_MEMORY_FAULT;", fault))
    if check_it:
        lines += ["        if (in_it) aot_advance_it(s, itstate);"]
    lines += [*finish(8, check_state=True), "    }"]
    return lines


def render_pages(instructions, output, digest, base, linear=False):
    output.mkdir(parents=True, exist_ok=True)
    numbers = sorted(instructions)
    page_files = []
    for first in range(0, len(numbers), PAGES_PER_SOURCE):
        pages = numbers[first:first + PAGES_PER_SOURCE]
        lines = ['#include "native.h"', ""]
        if float_ops is not None:
            lines += [float_ops.C_HELPERS.replace("static inline ", "static inline __attribute__((unused)) "), ""]
        for number in pages:
            page_instructions = sorted(instructions[number], key=lambda item: item.key)
            linked = {}
            if linear:
                starts = {item.key for item in page_instructions}
                for insn in page_instructions:
                    successor = insn.key + insn.size
                    if successor in starts and insn.linear and insn.statements is not None:
                        linked[insn.key] = successor
            targets = set(linked.values())
            lines += [f"uint32_t ds_aot_page_{number}(DSAotFrame *s, uint32_t address) {{",
                      "    DSAotFrame *b = s;", "    (void)b;"]
            if linked:
                lines += ["    uint32_t span_left = 32;"]
            lines += ["    switch (address) {"]
            for instruction in page_instructions:
                lines.extend(render_case(
                    instruction, instruction.key in targets, linked.get(instruction.key),
                ))
            lines += ["    default: return DS_AOT_MISSING_PC;", "    }", "}", ""]
        name = f"page-{pages[0]:04x}.c"
        (output / name).write_text("\n".join(lines), encoding="utf-8", newline="\n")
        page_files.append(name)

    hash_bytes = ", ".join(f"0x{byte:02x}" for byte in bytes.fromhex(digest))
    abi_define = "DS_AOT_BLOCK_ABI_VERSION" if linear else "DS_AOT_ABI_VERSION"
    lines = ['#include "aot_abi.h"', "",
             "uint32_t ds_aot_abi_version(void) { return " + ("2" if linear else "1") + "; }",
             f"uint32_t ds_aot_guest_image_base(void) {{ return 0x{base:08x}; }}",
             "const uint8_t *ds_aot_guest_sha256(void) {",
             f"    static const uint8_t digest[32] = {{{hash_bytes}}};",
             "    return digest;",
             "}", ""]
    lines += [f"uint32_t ds_aot_page_{i}(DSAotFrame *, uint32_t);" for i in numbers]
    lines += ["", "uint32_t ds_aot_dispatch(DSAotFrame *s, uint32_t address) {",
              "    if (!s->ticks_left) return DS_AOT_CONTINUE;",
              "    if (address != (s->regs[15] | ((s->cpsr >> 5) & 1))) return DS_AOT_MISSING_PC;",
              f"    switch (address >> {PAGE_SHIFT}) {{"]
    lines += [f"    case {i}: return ds_aot_page_{i}(s, address);" for i in numbers]
    lines += ["    default: return DS_AOT_MISSING_PC;", "    }", "}", ""]
    (output / "dispatch.c").write_text("\n".join(lines), encoding="utf-8", newline="\n")
    return ["dispatch.c", *page_files]


def roots_for(image, start, seeds, whole):
    roots = [*seeds]
    if start is not None:
        roots.insert(0, start)
    roots.extend(item["address"] | (item["isa"] == "thumb") for item in image.get("initializers", []))
    if whole:
        roots.extend(image["function_starts"])
        # Darwin dyld calls static initializers and callbacks without a direct
        # branch from the entry. Include all known executable symbol starts.
        for item in image["isa_hints"]:
            roots.extend(item["address"] | (mode == "thumb") for mode in item["modes"])
    return list(dict.fromkeys(roots))


def append_instructions(aggregate, compiler):
    for page, members in compiler.instructions.items():
        if page in aggregate:
            occupied = {insn.key for insn in aggregate[page]}
            if any(insn.key in occupied for insn in members):
                raise ValueError(f"overlapping native guest PCs in page {page:#x}")
        aggregate[page].extend(members)


def compile_manifest(manifest, output, seeds=(), whole=False, limit=None, fixture=False,
                     dylibs=None, linear=False):
    image, binary, digest = load_input(manifest, fixture=fixture)
    entry = image["entry"]["address"] | int(image["entry"]["isa"] == "thumb")
    roots = roots_for(image, entry, seeds, whole)
    compiler = Compiler(image, binary)
    report = compiler.recover(roots, limit=limit)
    instructions = compiler.instructions
    dep_metadata = []
    if dylibs is not None:
        registry = json.loads(dylibs.read_text(encoding="utf-8"))
        if registry["schema"] != 1:
            raise ValueError("unsupported dependency registry")
        names = set()
        dep_reports = {}
        for dependency in registry["libraries"]:
            name = dependency["name"]
            if Path(name).name != name or name in names:
                raise ValueError(f"invalid or repeated dependency name: {name}")
            names.add(name)
            dependency_manifest = (dylibs.parent / dependency["manifest"]).resolve()
            if not dependency_manifest.is_relative_to(dylibs.parent.resolve()):
                raise ValueError(f"dependency manifest leaves its registry directory: {name}")
            dependency_image, code, code_digest = load_input(
                dependency_manifest, dependency=dependency,
            )
            dep = Compiler(dependency_image, code)
            dep_roots = roots_for(dependency_image, None, (), True)
            if not dep_roots:
                raise ValueError(f"dependency has no verified code starts: {name}")
            dep_reports[name] = dep.recover(dep_roots, limit=limit)
            append_instructions(instructions, dep)
            dep_metadata.append({
                "name": name, "image_base": dependency_image["load_address"],
                "sha256": code_digest,
            })
        report["dependency_coverage"] = dep_reports
    files = render_pages(instructions, output, digest, image["load_address"], linear=linear)
    report.update({"guest_sha256": digest, "entry": entry, "whole_input": whole,
                   "root_count": len(roots), "capstone": capstone.__version__,
                   "instruction_budget": limit, "generated_sources": files,
                   "dependency_images": dep_metadata, "abi": 2 if linear else 1})
    (output / "coverage.json").write_text(
        json.dumps(report, indent=2) + "\n", encoding="utf-8", newline="\n",
    )
    return report


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--input", required=True, type=Path, help="verified aot-input.json")
    parser.add_argument("--output", required=True, type=Path,
                        help="private directory for generated guest-derived sources")
    parser.add_argument("--all-symbols", action="store_true",
                        help="seed recovery from LC_FUNCTION_STARTS and nlist modes")
    parser.add_argument("--seed", action="append", type=lambda s: int(s, 0), default=[],
                        help="extra known entry VA, bit zero selects Thumb")
    parser.add_argument("--limit", type=int, help="bound the exploratory address sweep per image")
    parser.add_argument("--dylibs", type=Path, help="verified dependency registry dylibs.json")
    parser.add_argument("--linear", action="store_true",
                        help="emit ABI v2 straight-line paths within the runtime hook boundary")
    args = parser.parse_args()
    try:
        if args.limit is not None and args.limit <= 0:
            raise ValueError("instruction limit must be positive")
        if (args.output / "coverage.json").exists():
            raise ValueError("use a fresh output directory so old generated files can't be linked")
        report = compile_manifest(
            args.input, args.output, args.seed, args.all_symbols, args.limit,
            dylibs=args.dylibs, linear=args.linear,
        )
        print(json.dumps({field: report[field] for field in
                          ("guest_sha256", "entry", "coverage", "unresolved", "pending_targets")}))
    except (OSError, ValueError, KeyError) as error:
        print(f"guest_aot: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
