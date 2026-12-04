#!/usr/bin/env python3
# This Source Code Form is subject to the Mozilla Public License, v. 2.0.
"""Compile reachable ARMv7/Thumb instructions to C for the static iOS ABI."""
from __future__ import annotations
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

import dsp_ops
import exclusive_ops
import float_ops
import integer_ops
from control_tables import recover_jump_table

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
    def __init__(self, image, binary, page_shift=PAGE_SHIFT):
        self.image = image
        self.page_shift = page_shift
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
        self.control = Counter()
        self.table_bytes = []

    def source_at(self, address):
        for part in self.sections:
            if part.address <= address < part.address + part.size:
                inline_end = part.address + part.size
                for start, end in self.table_bytes:
                    if start <= address < end:
                        return None
                    if address < start < inline_end:
                        inline_end = start
                file_offset = part.offset + address - part.address
                end = part.offset + inline_end - part.address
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

    def raw_at(self, address, length):
        for part in self.sections:
            if part.address <= address and address + length <= part.address + part.size:
                offset = part.offset + address - part.address
                if offset + length <= len(self.binary):
                    return self.binary[offset : offset + length]
        return None

    def is_executable(self, address, length):
        data = self.source_at(address)
        return data is not None and len(data) >= length

    def decode(self, address, thumb):
        data = self.source_at(address)
        return next(self.disassemblers[thumb].disasm(data, address, 1), None) if data else None

    @staticmethod
    def needs_table_check(instruction):
        if instruction.id in {a.ARM_INS_TBB, a.ARM_INS_TBH}:
            return True
        operands = instruction.operands
        return (
            instruction.id == a.ARM_INS_ADD and len(operands) == 3
            and operands[0].type == a.ARM_OP_REG and operands[0].reg == a.ARM_REG_PC
            and operands[1].type == a.ARM_OP_REG and operands[1].reg == a.ARM_REG_PC
        )

    def table_predecessors(self, key, decoded, alternate_entries):
        # For Thumb an incoming branch can make a syntactically adjacent CMP
        # irrelevant. Require one observed sequential predecessor per step and
        # reject an alternate known entry while following the bounds check.
        thumb = bool(key & 1)
        needed = 2 if thumb else 1
        chain = []
        for _ in range(needed):
            if key in alternate_entries:
                break
            pc = key & ~1
            options = []
            for width in ((2, 4) if thumb else (4,)):
                preceding = pc - width
                if preceding < 0 or (preceding | thumb) not in decoded:
                    continue
                insn = self.decode(preceding, thumb)
                if insn is not None and insn.size == width and key in self.next_paths(insn, thumb):
                    options.append(insn)
            if len(options) != 1:
                break
            chain.insert(0, options[0])
            key = options[0].address | thumb
        return chain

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

    def add_table_targets(self, candidates, queue, decoded, alternate_entries):
        for key in candidates:
            thumb = bool(key & 1)
            insn = self.decode(key & ~1, thumb)
            if insn is None:
                continue
            prior = self.table_predecessors(key, decoded, alternate_entries)
            table = recover_jump_table(insn, prior, read_bytes=self.raw_at,
                                       is_executable=self.is_executable)
            if table is None:
                continue
            if table.unresolved:
                self.control["unresolved:" + table.unresolved] += 1
                continue
            if any((addr | mode) in decoded
                   for start, end in table.data_ranges
                   for addr in range(start & ~1, end, 2)
                   for mode in (0, 1)):
                # Don't silently reclassify known decoded addresses as data.
                self.control["unresolved:inline_bytes_already_claimed_as_code"] += 1
                continue
            self.table_bytes.extend(table.data_ranges)
            self.control["thumb_tables" if thumb else "arm_tables"] += 1
            self.control["case_count"] += len(table.targets)
            self.control["inline_data_bytes"] += sum(end - start for start, end in table.data_ranges)
            for target in table.case_entries or table.targets:
                dest = target | thumb
                alternate_entries.add(dest)
                queue.append(dest)

    def recover(self, seeds, limit=None, observed=(), exclusive=False):
        queue = deque(seeds)
        queue.extend(observed)
        observed_keys = set(observed)
        seen = set()
        decoded = set()
        alternate_entries = set(seeds)
        candidates = []
        while queue or candidates:
            if queue and limit is not None and len(seen) >= limit:
                break
            if not queue:
                self.add_table_targets(candidates, queue, decoded, alternate_entries)
                candidates.clear()
                continue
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
            decoded.add(key)
            if self.needs_table_check(instruction):
                candidates.append(key)
            raw = int.from_bytes(instruction.bytes, "little")
            if thumb and instruction.size == 4:
                raw = ((raw & 0xffff) << 16) | (raw >> 16)
            status = integer_ops.lower(instruction, thumb)
            if status is None:
                status = float_ops.lower(instruction, thumb)
            if status is None:
                status = dsp_ops.lower(instruction, thumb)
            if exclusive and status is None:
                status = exclusive_ops.lower(instruction, thumb)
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
                if key in observed_keys:
                    self.covered["observed_roots_lowered"] += 1

            # Capstone reports the predicate that IT writes, not a
            # predicate governing whether the IT instruction itself executes.
            unconditional = instruction.id == a.ARM_INS_IT or instruction.cc in {0, a.ARM_CC_AL}
            condition = 14 if unconditional else instruction.cc - 1
            linear = (instruction.insn_name() not in BRANCHES | {"svc"}
                      and capstone.CS_GRP_JUMP not in instruction.groups
                      and a.ARM_REG_PC not in instruction.regs_access()[1])
            self.instructions[pc >> self.page_shift].append(Instruction(
                key, raw, instruction.size, instruction.mnemonic, condition, linear,
                None if status is None else tuple(status),
            ))
            next_linear = (pc + instruction.size) | thumb
            for target in self.next_paths(instruction, thumb):
                if target != next_linear:
                    alternate_entries.add(target)
                queue.append(target)

        return {"addresses_seen": len(seen), "pending_targets": len(queue),
                "observed_roots": len(observed_keys),
                "observed_roots_decoded": len(decoded.intersection(observed_keys)),
                "coverage": dict(self.covered), "unresolved": dict(self.unresolved),
                "jump_tables": dict(self.control), "pending_jump_tables": len(candidates),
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


def write_source(path, text):
    with path.open("w", encoding="utf-8", newline="\n") as output:
        output.write(text)


def render_pages(instructions, output, digest, base, linear=False, page_shift=PAGE_SHIFT):
    output.mkdir(parents=True, exist_ok=True)
    numbers = sorted(instructions)
    page_files = []
    for first in range(0, len(numbers), PAGES_PER_SOURCE):
        pages = numbers[first:first + PAGES_PER_SOURCE]
        lines = ['#include "native.h"', ""]
        # Helpers live in each independent compilation unit.
        lines += [float_ops.C_HELPERS.replace("static inline ", "static inline __attribute__((unused)) "), ""]
        if any("ds_aot_exclusive_" in statement for number in pages
               for insn in instructions[number] for statement in (insn.statements or ())):
            lines += [exclusive_ops.C_DECLARATIONS, ""]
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
        write_source(output / name, "\n".join(lines))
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
              f"    switch (address >> {page_shift}) {{"]
    lines += [f"    case {i}: return ds_aot_page_{i}(s, address);" for i in numbers]
    lines += ["    default: return DS_AOT_MISSING_PC;", "    }", "}", ""]
    write_source(output / "dispatch.c", "\n".join(lines))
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


def read_observed_roots(path):
    if path is None:
        return {}, None
    source = path.read_bytes()
    grouped = json.loads(source)["verified_code_roots"]
    if not isinstance(grouped, dict):
        raise ValueError("observed roots must be grouped by Mach-O name")
    verified = {}
    for name, items in grouped.items():
        if not isinstance(items, list) or not all(type(key) is int and 0 < key < 2**32 for key in items):
            raise ValueError(f"invalid encoded observed PC for {name}")
        verified[name] = tuple(dict.fromkeys(items))
    return verified, hashlib.sha256(source).hexdigest()


def validate_observed_roots(compiler, roots, name):
    for key in roots:
        pc, thumb = key & ~1, bool(key & 1)
        if not thumb and pc % 4:
            raise ValueError(f"observed ARM PC is unaligned in {name}: {key:#010x}")
        if not compiler.is_executable(pc, 2 if thumb else 4):
            raise ValueError(f"observed PC leaves verified executable sections in {name}: {key:#010x}")
        modes = compiler.hints.get(pc)
        if modes is not None and ("thumb" if thumb else "arm") not in modes:
            raise ValueError(f"observed PC mode disagrees with nlist in {name}: {key:#010x}")
    return roots


def compile_manifest(manifest, output, seeds=(), whole=False, limit=None, fixture=False,
                     dylibs=None, linear=False, observed_seeds=None, exclusive=False, page_shift=PAGE_SHIFT):
    image, binary, digest = load_input(manifest, fixture=fixture)
    entry = image["entry"]["address"] | int(image["entry"]["isa"] == "thumb")
    roots = roots_for(image, entry, seeds, whole)
    compiler = Compiler(image, binary, page_shift=page_shift)
    observed, observed_digest = read_observed_roots(observed_seeds)
    used = validate_observed_roots(compiler, observed.pop("Dead Space", ()), "Dead Space")
    report = compiler.recover(roots, limit=limit, observed=used, exclusive=exclusive)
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
            dep = Compiler(dependency_image, code, page_shift=page_shift)
            dep_roots = roots_for(dependency_image, None, (), True)
            if not dep_roots:
                raise ValueError(f"dependency has no verified code starts: {name}")
            used = validate_observed_roots(dep, observed.pop(name, ()), name)
            dep_reports[name] = dep.recover(dep_roots, limit=limit, observed=used, exclusive=exclusive)
            append_instructions(instructions, dep)
            dep_metadata.append({
                "name": name, "image_base": dependency_image["load_address"],
                "sha256": code_digest,
            })
        report["dependency_coverage"] = dep_reports
    files = render_pages(instructions, output, digest, image["load_address"], linear=linear, page_shift=page_shift)
    report.update({"guest_sha256": digest, "entry": entry, "whole_input": whole,
                   "root_count": len(roots), "capstone": capstone.__version__, "page_shift": page_shift,
                   "instruction_budget": limit, "generated_sources": files,
                   "dependency_images": dep_metadata, "abi": 2 if linear else 1,
                   "observed_seed_sha256": observed_digest, "exclusive_monitor": exclusive,
                   "unmatched_observed_roots": {name: len(items) for name, items in observed.items()}})
    write_source(output / "coverage.json", json.dumps(report, indent=2) + "\n")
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
    parser.add_argument("--observed-seeds", type=Path,
                        help="admit observed PC roots after checking the image and ISA mode")
    parser.add_argument("--exclusive", action="store_true",
                        help="compile exclusive operations for the native guest monitor")
    parser.add_argument("--page-shift", choices=(9, 10, 11, 12), type=int, default=PAGE_SHIFT,
                        help="guest address bits per native dispatch function")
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
            dylibs=args.dylibs, linear=args.linear, observed_seeds=args.observed_seeds,
            exclusive=args.exclusive, page_shift=args.page_shift,
        )
        print(json.dumps({field: report[field] for field in
                          ("guest_sha256", "entry", "coverage", "unresolved", "pending_targets")}))
    except (OSError, ValueError, KeyError) as error:
        print(f"guest_aot: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
