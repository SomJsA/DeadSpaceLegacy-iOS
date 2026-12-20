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
import mmap
from pathlib import Path
import re
import struct
import sys

import capstone
from capstone import arm as a

import dsp_ops
import exclusive_ops
import float_ops
import integer_ops
from control_tables import recover_jump_table, table_predecessor_count
from translation_record import digest_file, write_record

PAGE_SHIFT = 12
PAGES_PER_SOURCE = 16
POINTER_TABLE_MAX_PAGE_GAP = 1024
PAGE_SOURCE = re.compile(r"page-[0-9a-f]{4,7}(?:-[1-9][0-9]*)?\.c")
PAGE_DEFINITION_PREFIX = b"uint32_t ds_aot_page_"
PAGE_DEFINITION = re.compile(
    rb"uint32_t ds_aot_page_(0|[1-9][0-9]{0,6})\(DSAotFrame \*s, uint32_t address\) \{\r?(?=\n|\Z)"
)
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


def load_verified_input(manifest: Path, fixture=False, dependency=None):
    manifest_bytes = manifest.read_bytes()
    source = json.loads(manifest_bytes)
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
    return source["image"], binary, digest, hashlib.sha256(manifest_bytes).hexdigest()


def load_input(manifest: Path, fixture=False, dependency=None):
    image, binary, digest, _ = load_verified_input(manifest, fixture, dependency)
    return image, binary, digest


class Compiler:
    def __init__(self, image, binary, page_shift=PAGE_SHIFT):
        self.image = image
        self.group_combat_transfers = False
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
        self.thumb_it_slots = set()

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

    def table_predecessors(self, key, decoded, alternate_entries, needed, it_continuations=()):
        # An incoming branch can bypass a syntactically adjacent bounds check.
        # Require one decoded sequential predecessor per step and stop at any
        # known alternate entry before reaching that check.
        thumb = bool(key & 1)
        chain = []
        for _ in range(needed):
            if key in alternate_entries or key in it_continuations:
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
            predecessor = options[0]
            key = predecessor.address | thumb
            if thumb and predecessor.id == a.ARM_INS_LSR and key in self.thumb_it_slots:
                # A skipped shift cannot establish a bound on the old value.
                break
            chain.insert(0, predecessor)
        return chain

    def thumb_it_table_predecessors(self, key, decoded, alternate_entries, it_continuations):
        # A recorded skip proves the untaken POP edge only if the guard,
        # the POP and the table cannot also be entered mid-sequence.
        origins = it_continuations[key]
        if len(origins) != 1 or key in alternate_entries:
            return []
        it_key = next(iter(origins))
        pop_key = it_key + 2
        if pop_key not in decoded or pop_key in alternate_entries or pop_key in it_continuations:
            return []
        compare = self.table_predecessors(it_key, decoded, alternate_entries, 1, it_continuations)
        it = self.decode(it_key & ~1, True)
        pop = self.decode(pop_key & ~1, True)
        return [*compare, it, pop] if compare and it is not None and pop is not None else []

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
        if (not thumb and mnemonic in {"add", "sub"} and not insn.update_flags
                and len(ops) == 3 and ops[2].type == a.ARM_OP_IMM
                and all(op.type == a.ARM_OP_REG and op.reg == a.ARM_REG_PC for op in ops[:2])):
            # A32 reads the PC eight bytes ahead of the current instruction.
            # Recover aligned same-ISA destinations, leaving other forms to dispatch.
            offset = ops[2].imm if mnemonic == "add" else -ops[2].imm
            target = (insn.address + 8 + offset) & 0xffffffff
            if target % 4 == 0:
                yield target
        # Includes implicit PC writes and every style of load-multiple. Keep the
        # fallthrough edge of conditional ARM instructions.
        writes_pc = a.ARM_REG_PC in insn.regs_access()[1]
        if not writes_pc or insn.cc not in {0, a.ARM_CC_AL}:
            yield next_linear

    def thumb_it_continuation(self, pc, encoding):
        mask = encoding & 15
        first_condition = (encoding >> 4) & 15
        if encoding >> 8 != 0xBF or not mask or first_condition >= 14:
            return None
        # The least significant set mask bit marks the final predicated slot.
        slots = 5 - (mask & -mask).bit_length()
        address = pc + 2
        for index in range(slots):
            modes = self.hints.get(address)
            insn = self.decode(address, True) if not modes or "thumb" in modes else None
            if insn is None or insn.id in {a.ARM_INS_IT, a.ARM_INS_TBB, a.ARM_INS_TBH,
                                           a.ARM_INS_CBZ, a.ARM_INS_CBNZ}:
                return None
            self.thumb_it_slots.add(address | 1)
            address += insn.size
            writes_pc = a.ARM_REG_PC in insn.regs_access()[1]
            has_fallthrough = (address | 1) in self.next_paths(insn, True)
            if index + 1 < slots:
                if writes_pc or not has_fallthrough:
                    return None
            elif not writes_pc or has_fallthrough:
                return None
        modes = self.hints.get(address)
        if (not modes or "thumb" in modes) and self.decode(address, True) is not None:
            return address | 1
        return None

    def sjlj_landing_pad(self, branch_pc):
        """Recognize the A32 continuation saved beside an ordinary PC-relative skip."""
        words = []
        for address in range(branch_pc - 12, branch_pc + 12, 4):
            modes = self.hints.get(address)
            source = self.source_at(address)
            if (modes and "arm" not in modes) or source is None or len(source) != 4:
                return None
            words.append(int.from_bytes(source, "little"))

        compute_address, store_address = words[:2]
        register = compute_address & 0x0000F000
        if (register not in {0x0000, 0xD000, 0xF000}  # Keep the context base and stack intact.
                and compute_address == (0xE28F0008 | register)  # ADD Rd, PC, #8
                and store_address == (0xE5800004 | register)  # STR Rd, [r0, #4]
                and words[2:] == [
                    0xE3A00000,  # Normal return value: MOV r0, #0
                    0xE28FF000,  # ADD PC, PC, #0 skips the continuation.
                    0xE3A00001,  # Continuation return value: MOV r0, #1
                    0xE3500000,  # CMP r0, #0 joins both paths.
                ]):
            return branch_pc + 4
        return None

    def taken_arm_table_predecessors(self, key, prior, decoded, alternate_entries,
                                     taken_guards, observed_keys):
        # (setup instruction count, guard-to-setup bytes, CMP-to-guard words).
        # The longer schedule saves texture format locals around the dispatch.
        schedule = {3: (12, 1), 5: (16, 4)}.get(len(prior))
        if schedule is None:
            return []
        distance, before = schedule
        setup = prior[0].address
        guard = taken_guards.get(setup)
        if guard is None or observed_keys.intersection((guard, key, *(p.address for p in prior))):
            return []
        if setup - guard != distance:
            return []
        # Entering a scheduled store or MOVW independently can bypass CMP.
        prefix = self.table_predecessors(guard, decoded, alternate_entries, before)
        if len(prefix) != before or any(p.address in observed_keys for p in prefix[1:]):
            return []
        default_path = [self.decode(pc, False) for pc in range(guard, setup, 4) if pc in decoded]
        if len(default_path) != distance // 4 or any(p is None for p in default_path):
            return []
        return [*prefix, *default_path, *prior]

    def add_table_targets(self, candidates, queue, decoded, alternate_entries, it_continuations,
                          taken_guards, guard_proofs, observed_keys, unbounded_recovery):
        for key, needed in candidates:
            thumb = bool(key & 1)
            insn = self.decode(key & ~1, thumb)
            if insn is None:
                continue
            if thumb and key in it_continuations:
                prior = self.thumb_it_table_predecessors(key, decoded, alternate_entries, it_continuations)
            else:
                prior = self.table_predecessors(key, decoded, alternate_entries, needed, it_continuations)
            table = recover_jump_table(insn, prior, read_bytes=self.raw_at,
                                       is_executable=self.is_executable)
            taken_prior = []
            if not thumb and table is not None and table.unresolved and taken_guards:
                taken_prior = self.taken_arm_table_predecessors(
                    key, prior, decoded, alternate_entries, taken_guards, observed_keys)
                if taken_prior:
                    table = recover_jump_table(insn, taken_prior, read_bytes=self.raw_at,
                                               is_executable=self.is_executable, taken_arm_guard=True)
            if table is None:
                continue
            if table.unresolved:
                self.control["unresolved:" + table.unresolved] += 1
                continue
            if table.guarded_fallthrough is not None:
                guard = table.guarded_fallthrough
                no_other_entry = {key, *(p.address for p in prior if p.address >= guard)}
                if (not unbounded_recovery or no_other_entry & alternate_entries
                        or no_other_entry & observed_keys):
                    self.control["unresolved:arm_offset_guarded_fallthrough_bypass"] += 1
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
            if taken_prior:
                setup = prior[0].address
                guard = taken_guards[setup]
                # Protect the scheduled instructions on both sides of the
                # guard, but not the default path which never reads the table.
                no_other_entry = {key, *(p.address for p in taken_prior[1:]
                                        if p.address <= guard or p.address > setup)}
                guard_proofs.append((setup, guard, no_other_entry, table.data_ranges))
            elif table.guarded_fallthrough is not None:
                guard_proofs.append((None, guard, no_other_entry, table.data_ranges))
            for target in table.case_entries or table.targets:
                dest = target | thumb
                alternate_entries.add(dest)
                taken_guards.pop(dest, None)
                queue.append(dest)

    def recover(self, seeds, limit=None, observed=(), exclusive=False):
        queue = deque(seeds)
        queue.extend(observed)
        observed_keys = set(observed)
        seen = set()
        decoded = set()
        alternate_entries = set(seeds)
        # Retain only the source of a unique eligible taken guard. Any
        # competing edge or independent root makes the destination ineligible.
        taken_guards = {}
        guard_proofs = []
        it_continuations = defaultdict(set)
        candidates = []
        while queue or candidates:
            if queue and limit is not None and len(seen) >= limit:
                break
            if not queue:
                self.add_table_targets(candidates, queue, decoded, alternate_entries, it_continuations,
                                       taken_guards, guard_proofs, observed_keys, limit is None)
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
            predecessor_count = table_predecessor_count(instruction, thumb)
            if predecessor_count:
                candidates.append((key, predecessor_count))
            raw = int.from_bytes(instruction.bytes, "little")
            if thumb and instruction.size == 4:
                raw = ((raw & 0xffff) << 16) | (raw >> 16)
            status = integer_ops.lower(instruction, thumb)
            if status is None:
                status = float_ops.lower(instruction, thumb, group_combat=self.group_combat_transfers)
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
                    if target in alternate_entries:
                        taken_guards.pop(target, None)
                    elif (limit is None and not thumb and target - next_linear in (8, 12)
                          and instruction.id == a.ARM_INS_B
                          and instruction.cc in (a.ARM_CC_LS, a.ARM_CC_LO)):
                        taken_guards[target] = key
                    alternate_entries.add(target)
                queue.append(target)
            if thumb and instruction.id == a.ARM_INS_IT:
                continuation = self.thumb_it_continuation(pc, raw)
                if continuation is not None:
                    # Keep the proven skipped-IT edge distinct from paths that
                    # might reach the continuation without this predicate.
                    it_continuations[continuation].add(key)
                    queue.append(continuation)
            if not thumb and raw == 0xE28FF000:
                landing_pad = self.sjlj_landing_pad(pc)
                if landing_pad is not None:
                    # Unwinding may resume here independently of the direct edge.
                    alternate_entries.add(landing_pad)
                    taken_guards.pop(landing_pad, None)
                    queue.append(landing_pad)

        # A recursively discovered route can bypass an earlier proof. Stop
        # before emission if the final graph invalidates the claimed bound.
        for setup, guard, no_other_entry, data_ranges in guard_proofs:
            if ((setup is not None and taken_guards.get(setup) != guard)
                    or no_other_entry & alternate_entries
                    or any((addr | mode) in seen
                           for start, end in data_ranges
                           for addr in range(start, end, 2)
                           for mode in (0, 1))):
                raise ValueError(f"late alternate entry invalidated A32 table guard at {guard:#x}")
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


def write_source(path, text, records=None):
    data = text.encode("utf-8")
    path.write_bytes(data)
    if records is not None:
        records.append({"name": path.name, "bytes": len(data),
                        "sha256": hashlib.sha256(data).hexdigest()})


def read_page_layout(directory, *, page_shift, abi, digest):
    coverage = directory / "coverage.json"
    if not coverage.is_file() or coverage.is_symlink():
        raise ValueError("previous layout requires a regular coverage.json")
    report = json.loads(coverage.read_text(encoding="utf-8"))
    if not isinstance(report, dict):
        raise ValueError("previous layout coverage.json must contain a report")
    if type(report.get("abi")) is not int or report["abi"] != abi:
        raise ValueError("previous layout uses a different AOT ABI")
    if type(report.get("page_shift")) is not int or report["page_shift"] != page_shift:
        raise ValueError("previous layout uses a different page shift")
    if report.get("guest_sha256") != digest:
        raise ValueError("previous layout is for a different guest image")
    names = report.get("generated_sources")
    if (not isinstance(names, list) or not names or names[0] != "dispatch.c"
            or not all(isinstance(name, str) and PAGE_SOURCE.fullmatch(name) for name in names[1:])
            or len(set(names)) != len(names)):
        raise ValueError("invalid or repeated previous layout source names")

    layout = {}
    seen_pages = set()
    for name in names:
        path = directory / name
        if not path.is_file() or path.is_symlink():
            raise ValueError(f"invalid previous layout source: {name}")
        if name == "dispatch.c":
            continue
        pages = []
        # The full generated tree can exceed a gigabyte. Search for anchored
        # definitions without loading all C sources or splitting every line.
        if path.stat().st_size == 0:
            raise ValueError(f"empty source in previous layout: {name}")
        with path.open("rb") as source, mmap.mmap(source.fileno(), 0, access=mmap.ACCESS_READ) as code:
            index = code.find(PAGE_DEFINITION_PREFIX)
            while index != -1:
                if index == 0 or code[index - 1] == 10:
                    match = PAGE_DEFINITION.match(code, index)
                    if match is None:
                        raise ValueError(f"malformed page definition in previous layout: {name}")
                    page = int(match[1])
                    if page >= (1 << (32 - page_shift)) or page in seen_pages:
                        raise ValueError(f"invalid or repeated page {page:#x} in previous layout")
                    pages.append(page)
                    seen_pages.add(page)
                index = code.find(PAGE_DEFINITION_PREFIX, index + len(PAGE_DEFINITION_PREFIX))
        if not 1 <= len(pages) <= PAGES_PER_SOURCE:
            raise ValueError(f"invalid page count in previous layout: {name}")
        layout[name] = pages
    return layout


def page_groups(numbers, previous_layout):
    remaining = set(numbers)
    used_names = set(previous_layout)
    for name, previous_pages in previous_layout.items():
        pages = [page for page in previous_pages if page in remaining]
        if pages:
            yield name, pages
            remaining.difference_update(pages)

    new_pages = sorted(remaining)
    for first in range(0, len(new_pages), PAGES_PER_SOURCE):
        pages = new_pages[first:first + PAGES_PER_SOURCE]
        stem = f"page-{pages[0]:04x}"
        name = f"{stem}.c"
        suffix = 1
        while name in used_names:
            name = f"{stem}-{suffix}.c"
            suffix += 1
        yield name, pages
        used_names.add(name)


def pointer_dispatch_code(numbers, page_shift):
    if not numbers:
        return [], ["    return DS_AOT_MISSING_PC;"]

    regions = []
    for page in numbers:
        if not regions or page - regions[-1][-1] > POINTER_TABLE_MAX_PAGE_GAP:
            regions.append([])
        regions[-1].append(page)

    declarations = ["typedef uint32_t (*AotPage)(DSAotFrame *, uint32_t);", ""]
    body = ["    AotPage target;", f"    uint32_t page = address >> {page_shift};"]
    for index, region in enumerate(regions):
        first = region[0]
        length = region[-1] - first + 1
        name = f"pages_{index}"
        declarations.append(f"static AotPage const {name}[{length}] = {{")
        declarations.extend(f"    [{page - first}] = ds_aot_page_{page}," for page in region)
        declarations.extend(["};", ""])
        # Unsigned subtraction rejects pages below the region as well.
        branch = "if" if index == 0 else "else if"
        body.extend([f"    {branch} (page - {first}u < {length}u)",
                     f"        target = {name}[page - {first}u];"])
    body.extend(["    else", "        return DS_AOT_MISSING_PC;",
                 "    return target ? target(s, address) : DS_AOT_MISSING_PC;"])
    return declarations, body


def render_pages(instructions, output, digest, base, linear=False, page_shift=PAGE_SHIFT,
                 previous_layout=None, pointer_dispatch=False, source_records=None):
    output.mkdir(parents=True, exist_ok=True)
    numbers = sorted(instructions)
    page_files = []
    for name, pages in page_groups(numbers, previous_layout or {}):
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
        write_source(output / name, "\n".join(lines), source_records)
        page_files.append(name)

    hash_bytes = ", ".join(f"0x{byte:02x}" for byte in bytes.fromhex(digest))
    lines = ['#include "aot_abi.h"', "",
             "uint32_t ds_aot_abi_version(void) { return " + ("2" if linear else "1") + "; }",
             f"uint32_t ds_aot_guest_image_base(void) {{ return 0x{base:08x}; }}",
             "const uint8_t *ds_aot_guest_sha256(void) {",
             f"    static const uint8_t digest[32] = {{{hash_bytes}}};",
             "    return digest;",
             "}", ""]
    lines += [f"uint32_t ds_aot_page_{i}(DSAotFrame *, uint32_t);" for i in numbers]
    declarations = []
    if pointer_dispatch:
        declarations, body = pointer_dispatch_code(numbers, page_shift)
    else:
        body = [f"    switch (address >> {page_shift}) {{",
                *(f"    case {i}: return ds_aot_page_{i}(s, address);" for i in numbers),
                "    default: return DS_AOT_MISSING_PC;", "    }"]
    lines += ["", *declarations, "uint32_t ds_aot_dispatch(DSAotFrame *s, uint32_t address) {",
              "    if (!s->ticks_left) return DS_AOT_CONTINUE;",
              "    if (address != (s->regs[15] | ((s->cpsr >> 5) & 1))) return DS_AOT_MISSING_PC;",
              *body, "}", ""]
    write_source(output / "dispatch.c", "\n".join(lines), source_records)
    return ["dispatch.c", *page_files]


def with_vertex_array_cases(seeds, binary, digest, *, whole, fixture):
    """Include the five ARM cases of VertexArray::Get(int,int,float*) const.

    The 1.3.34 switch uses LR as a scaled index, with unrelated field loads
    between the bound check and ADD pc,r0,r8. Only the first two cases were
    otherwise reachable. Keep the table and following FP constants as data.
    """
    if not whole or fixture or digest != PINNED_IMAGE_SHA256:
        return tuple(seeds)
    table = 0x53D200
    # In this exact slice, __TEXT starts at VM 0x1000 and file offset zero.
    offsets = struct.unpack_from("<5I", binary, table - 0x1000)
    cases = tuple(table + offset for offset in offsets)
    if cases != (0x53D214, 0x53D228, 0x53D23C, 0x53D364, 0x53D2A8):
        raise ValueError("Unexpected VertexArray::Get switch in the pinned guest")
    return tuple(dict.fromkeys((*seeds, *cases)))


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
            aggregate[page] = aggregate[page] + members
        else:
            aggregate[page] = members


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
                     dylibs=None, linear=False, observed_seeds=None, exclusive=False, page_shift=PAGE_SHIFT,
                     reuse_layout=None, pointer_dispatch=False, translation_history=None,
                     group_combat_transfers=False):
    compiler_sources = {name: Path(__file__).with_name(name) for name in (
        "translate.py", "translation_record.py", "control_tables.py", "integer_ops.py",
        "float_ops.py", "dsp_ops.py", "exclusive_ops.py", "native.h",
    )}
    compiler_fingerprint = {name: digest_file(path) for name, path in compiler_sources.items()}
    image, binary, digest, image_manifest_sha256 = load_verified_input(manifest, fixture=fixture)
    abi = 2 if linear else 1
    previous_layout = None
    layout_sha256 = None
    if reuse_layout is not None:
        if reuse_layout.resolve() == output.resolve():
            raise ValueError("previous layout and output must use separate directories")
        layout_coverage = reuse_layout / "coverage.json"
        layout_sha256 = digest_file(layout_coverage)
        previous_layout = read_page_layout(reuse_layout, page_shift=page_shift, abi=abi, digest=digest)
        if digest_file(layout_coverage) != layout_sha256:
            raise ValueError("previous layout changed while reading it")
    entry = image["entry"]["address"] | int(image["entry"]["isa"] == "thumb")
    seeds = with_vertex_array_cases(seeds, binary, digest, whole=whole, fixture=fixture)
    roots = roots_for(image, entry, seeds, whole)
    compiler = Compiler(image, binary, page_shift=page_shift)
    if group_combat_transfers:
        # Dependencies retain scalar transfers even if their virtual addresses overlap.
        if fixture or not linear or digest != float_ops.COMBAT_GUEST_SHA256:
            raise ValueError("grouped combat transfers require the verified 1.3.34 image and block ABI")
        compiler.group_combat_transfers = True
    observed, observed_digest = read_observed_roots(observed_seeds)
    used = validate_observed_roots(compiler, observed.pop("Dead Space", ()), "Dead Space")
    report = compiler.recover(roots, limit=limit, observed=used, exclusive=exclusive)
    instructions = compiler.instructions.copy()
    batches = [("Dead Space", image_manifest_sha256, image, compiler.instructions, digest)]
    dep_metadata = []
    registry_sha256 = None
    if dylibs is not None:
        registry_bytes = dylibs.read_bytes()
        registry_sha256 = hashlib.sha256(registry_bytes).hexdigest()
        registry = json.loads(registry_bytes)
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
            dependency_image, code, code_digest, dep_manifest_sha256 = load_verified_input(
                dependency_manifest, dependency=dependency,
            )
            dep = Compiler(dependency_image, code, page_shift=page_shift)
            dep_roots = roots_for(dependency_image, None, (), True)
            if not dep_roots:
                raise ValueError(f"dependency has no verified code starts: {name}")
            used = validate_observed_roots(dep, observed.pop(name, ()), name)
            dep_reports[name] = dep.recover(dep_roots, limit=limit, observed=used, exclusive=exclusive)
            append_instructions(instructions, dep)
            batches.append((name, dep_manifest_sha256, dependency_image,
                            dep.instructions, code_digest))
            dep_metadata.append({
                "name": name, "image_base": dependency_image["load_address"],
                "sha256": code_digest,
            })
        report["dependency_coverage"] = dep_reports
    sources = []
    files = render_pages(instructions, output, digest, image["load_address"], linear=linear,
                         page_shift=page_shift, previous_layout=previous_layout,
                         pointer_dispatch=pointer_dispatch, source_records=sources)
    report.update({"guest_sha256": digest, "entry": entry, "whole_input": whole,
                   "root_count": len(roots), "capstone": capstone.__version__, "page_shift": page_shift,
                   "instruction_budget": limit, "generated_sources": files,
                   "dependency_images": dep_metadata, "abi": abi,
                   "observed_seed_sha256": observed_digest, "exclusive_monitor": exclusive,
                   "unmatched_observed_roots": {name: len(items) for name, items in observed.items()}})
    if pointer_dispatch:
        report["pointer_dispatch"] = True
    coverage_text = json.dumps(report, indent=2) + "\n"
    shards = {page: name for name, pages in page_groups(instructions, previous_layout or {})
              for page in pages}
    options = {
        "abi": abi, "page_shift": page_shift, "capstone": capstone.__version__,
        "whole_input": whole, "instruction_budget": limit, "exclusive_monitor": exclusive,
        "pointer_dispatch": pointer_dispatch, "extra_root_keys": list(seeds),
        "observed_seed_sha256": observed_digest,
        "dependency_registry_sha256": registry_sha256,
        "reused_layout_coverage_sha256": layout_sha256,
        "compiler_source_sha256": compiler_fingerprint,
    }
    if group_combat_transfers:
        options["group_combat_transfers"] = True
    if any(digest_file(path) != compiler_fingerprint[name] for name, path in compiler_sources.items()):
        raise ValueError("AOT compiler sources changed during generation")
    write_record(output, batches, shards, sources, options, coverage_text, translation_history)
    write_source(output / "coverage.json", coverage_text)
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
    parser.add_argument("--reuse-layout", type=Path,
                        help="retain the C shard membership from a previous generated directory")
    parser.add_argument("--pointer-dispatch", action="store_true",
                        help="route native guest pages through statically linked function tables")
    parser.add_argument("--group-combat-transfers", action="store_true",
                        help="batch verified 1.3.34 ARM VFP transfers on little-endian iOS")
    parser.add_argument("--translation-history", type=Path,
                        help="retain metadata here (default: translation-history next to the output)")
    args = parser.parse_args()
    try:
        if args.limit is not None and args.limit <= 0:
            raise ValueError("instruction limit must be positive")
        if (args.output / "coverage.json").exists():
            raise ValueError("use a fresh output directory so old generated files can't be linked")
        report = compile_manifest(
            args.input, args.output, args.seed, args.all_symbols, args.limit,
            dylibs=args.dylibs, linear=args.linear, observed_seeds=args.observed_seeds,
            exclusive=args.exclusive, page_shift=args.page_shift, reuse_layout=args.reuse_layout,
            pointer_dispatch=args.pointer_dispatch,
            group_combat_transfers=args.group_combat_transfers,
            translation_history=(args.translation_history if args.translation_history is not None
                                 else args.output.parent / "translation-history"),
        )
        print(json.dumps({field: report[field] for field in
                          ("guest_sha256", "entry", "coverage", "unresolved", "pending_targets")}))
    except (OSError, ValueError, KeyError) as error:
        print(f"guest_aot: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
