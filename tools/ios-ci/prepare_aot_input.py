# This Source Code Form is subject to the Mozilla Public License, v. 2.0.
"""Prepare the fixed Dead Space 1.3.34 ARMv7 compiler input without modifying the IPA."""

import argparse
import hashlib
from pathlib import Path
import plistlib
import struct
import tempfile
from zipfile import ZipFile

from package_bundled_game import GAME_SHA, archive_index, checksum, exact_file, write_json


EXECUTABLE_SHA = "4732db2574300a5407b783c72e0caa6002e961441379cbb86ef5780fa06d36f0"
EXECUTABLE_SIZE = 18_428_848
APP = "Payload/Dead Space.app/"
BUNDLE = "com.ea.deadspace.bv"
VERSION = "1.3.34"
MACH_HEADER = struct.Struct("<7I")
LOAD_COMMAND = struct.Struct("<2I")
SEGMENT = struct.Struct("<2I16s8I")
SECTION = struct.Struct("<16s16s9I")
SYMBOL = struct.Struct("<IBBHI")


def span(data, offset, size):
    if offset < 0 or size < 0 or offset + size > len(data):
        raise ValueError(f"Mach-O range outside file: {offset:#x}+{size:#x}")
    return memoryview(data)[offset:offset + size]


def command_rows(data):
    magic, cpu, subtype, kind, count, size, _ = MACH_HEADER.unpack_from(data)
    if (magic, cpu, subtype & 0xFFFFFF, kind) != (0xFEEDFACE, 12, 9, 2):
        raise ValueError("Expected a little-endian, thin ARMv7 executable")
    commands = span(data, MACH_HEADER.size, size)
    offset = 0
    for _ in range(count):
        cmd, size = LOAD_COMMAND.unpack_from(commands, offset)
        if size < LOAD_COMMAND.size or size % 4:
            raise ValueError(f"Bad Mach-O command size {size:#x}")
        yield cmd, span(commands, offset, size)
        offset += size
    if offset != len(commands):
        raise ValueError("Mach-O command size total does not match the header")


def function_starts(encoded, base):
    address = base
    value = shift = 0
    for byte in encoded:
        value |= (byte & 0x7F) << shift
        if byte & 0x80:
            shift += 7
            if shift > 28:
                raise ValueError("Oversize function-start delta")
            continue
        if value == 0:
            return
        address += value
        if address > 0xFFFFFFFF:
            raise ValueError("Function start outside ARM address space")
        yield address
        value = shift = 0
    raise ValueError("Unterminated function-start table")


def contains(section, address):
    return section["vm_address"] <= address < section["vm_address"] + section["size"]


def describe_macho(data):
    code = []
    section_ordinal = 0
    base = entry = starts = symbols = None
    exclusions = []
    initializers = []
    stub_sections = []
    for cmd, row in command_rows(data):
        if cmd == 0x1:  # LC_SEGMENT
            _, _, segment, vmaddr, _, _, _, _, prot, count, _ = SEGMENT.unpack_from(row)
            if segment.rstrip(b"\0") == b"__TEXT":
                base = vmaddr
            for fields in SECTION.iter_unpack(span(row, SEGMENT.size, count * SECTION.size)):
                section_ordinal += 1
                name, segment, address, size, offset, _, _, _, flags, _, stub_size = fields
                if flags & 0xFF == 9:  # S_MOD_INIT_FUNC_POINTERS
                    initializers.extend(
                        address for (address,) in struct.iter_unpack("<I", span(data, offset, size))
                        if address
                    )
                if flags & 0xFF == 8:  # S_SYMBOL_STUBS
                    if not stub_size or size % stub_size:
                        raise ValueError("Invalid Mach-O stub section stride")
                    stub_sections.append({
                        "vm_address": address,
                        "size": size,
                        "stride": stub_size,
                    })
                if not (prot & 4 and flags & 0x80000400):
                    continue
                span(data, offset, size)
                code.append({
                    "section": section_ordinal,
                    "name": name.rstrip(b"\0").decode("ascii"),
                    "segment": segment.rstrip(b"\0").decode("ascii"),
                    "vm_address": address,
                    "file_offset": offset,
                    "size": size,
                })
        elif cmd == 0x2:  # LC_SYMTAB
            offset, count, _, _ = struct.unpack_from("<4I", row, 8)
            symbols = span(data, offset, SYMBOL.size * count)
        elif cmd == 0x5:  # LC_UNIXTHREAD, ARM_THREAD_STATE
            flavor, count = struct.unpack_from("<2I", row, 8)
            if (flavor, count) != (1, 17):
                raise ValueError("Unexpected ARM thread state in executable entry")
            pc, cpsr = struct.unpack_from("<2I", row, 16 + 15 * 4)
            entry = {"address": pc & ~1, "isa": "thumb" if (cpsr & 0x20 or pc & 1) else "arm"}
        elif cmd == 0x21:  # LC_ENCRYPTION_INFO
            _, _, crypt_id = struct.unpack_from("<3I", row, 8)
            if crypt_id:
                raise ValueError("Executable has encrypted ranges")
        elif cmd in (0x26, 0x29):  # LC_FUNCTION_STARTS, LC_DATA_IN_CODE
            offset, size = struct.unpack_from("<2I", row, 8)
            items = span(data, offset, size)
            if cmd == 0x26:
                starts = items
            else:
                exclusions = [
                    {"file_offset": file_offset, "size": length, "kind": kind}
                    for file_offset, length, kind in struct.iter_unpack("<IHH", items)
                ]
    if base is None or entry is None or not any(contains(s, entry["address"]) for s in code):
        raise ValueError("Entry is not in a file-backed executable section")

    by_section = {s["section"]: s for s in code}
    isa_modes = {entry["address"]: {entry["isa"]}}
    if symbols is not None:
        for _, kind, ordinal, flags, address in SYMBOL.iter_unpack(symbols):
            section = by_section.get(ordinal)
            # N_SECT without N_STAB. The nlist low bit and N_ARM_THUMB_DEF
            # carry distinct ARM/Thumb entry-state hints.
            if section is None or kind & 0xEE != 0x0E or not contains(section, address & ~1):
                continue
            mode = "thumb" if (flags & 0x8 or address & 1) else "arm"
            isa_modes.setdefault(address & ~1, set()).add(mode)

    starts = list(function_starts(starts, base)) if starts is not None else []
    if any(not any(contains(section, address & ~1) for section in code)
           for address in (*starts, *initializers)):
        raise ValueError("Function starts or initializer addresses outside executable sections")
    for encoded in starts:
        mode = "thumb" if encoded & 1 else "arm"
        if mode not in isa_modes.get(encoded & ~1, ()):
            raise ValueError(f"Conflicting ARM/Thumb hints for function start {encoded:#x}")
    return {
        "isa_profile": "armv7-apple-ios",
        "load_address": base,
        "entry": entry,
        "executable_sections": code,
        "function_starts": starts,
        "isa_hints": [
            {"address": address, "modes": sorted(modes)}
            for address, modes in sorted(isa_modes.items())
        ],
        "data_in_code": exclusions,
        "initializers": [
            {"address": address & ~1, "isa": "thumb" if address & 1 else "arm"}
            for address in initializers
        ],
        "stub_sections": stub_sections,
    }


def prepare(ipa, destination):
    if destination.exists():
        raise ValueError("AOT input directory already exists")
    with ipa.open("rb") as source:
        ipa_hash = checksum(source)
        if ipa_hash["sha256"] != GAME_SHA:
            raise ValueError("IPA SHA-256 differs from the fixed 1.3.34 DATA input")
        with ZipFile(source) as archive:
            archive_index(archive)
            info = exact_file(archive, APP + "Info.plist")
            if info.file_size > 64 * 1024:
                raise ValueError("Info.plist exceeds expected size")
            metadata = plistlib.loads(archive.read(info))
            if (metadata.get("CFBundleIdentifier"), metadata.get("CFBundleVersion"),
                    metadata.get("CFBundleExecutable")) != (BUNDLE, VERSION, "Dead Space"):
                raise ValueError("Unexpected game bundle identity")
            member = exact_file(archive, APP + metadata["CFBundleExecutable"])
            if member.file_size != EXECUTABLE_SIZE:
                raise ValueError("Executable size differs from the fixed ARMv7 input")
            executable = archive.read(member)
    executable_hash = hashlib.sha256(executable).hexdigest()
    if executable_hash != EXECUTABLE_SHA:
        raise ValueError("ARMv7 executable SHA-256 differs from the fixed input")

    manifest = {
        "schema": 1,
        "bundle_id": BUNDLE,
        "bundle_version": VERSION,
        "ipa": ipa_hash,
        "executable": {
            "zip_member": member.filename,
            "path": "guest-armv7.macho",
            "size": len(executable),
            "sha256": executable_hash,
        },
        "image": describe_macho(executable),
    }
    destination.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="aot-input-", dir=destination.parent) as temp:
        staged = Path(temp) / "input"
        staged.mkdir()
        (staged / manifest["executable"]["path"]).write_bytes(executable)
        write_json(staged / "aot-input.json", manifest)
        staged.rename(destination)
    return manifest


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--ipa", required=True, type=Path)
    parser.add_argument("--output", required=True, type=Path)
    args = parser.parse_args()
    try:
        manifest = prepare(args.ipa, args.output)
    except (OSError, ValueError, struct.error) as error:
        parser.exit(1, f"{error}\n")
    image = manifest["image"]
    print(f"Verified {manifest['executable']['sha256']}")
    print(f"Entry {image['entry']['address']:#x} ({image['entry']['isa']}); "
          f"{len(image['executable_sections'])} code sections, "
          f"{len(image['function_starts'])} recorded function starts")


if __name__ == "__main__":
    main()
