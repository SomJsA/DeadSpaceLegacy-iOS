# This Source Code Form is subject to the Mozilla Public License, v. 2.0.
"""Prepare the four guest support libraries used by the iOS 1.3.34 AOT guest."""

import argparse
from dataclasses import dataclass
import hashlib
from io import BytesIO
from pathlib import Path
import struct
import tempfile
from zipfile import BadZipFile, ZipFile

from package_bundled_game import APP, archive_index, checksum, exact_file, write_json
from prepare_aot_input import (
    BUNDLE, VERSION, LOAD_COMMAND, MACH_HEADER, SECTION, SEGMENT, SYMBOL,
    contains, function_starts, span,
)


@dataclass(frozen=True)
class Library:
    name: str
    resource: str
    slide: int
    resource_sha256: str
    slice_sha256: str


# Runtime aliases are set in src/fs.rs. The slides match Environment::new.
LIBRARIES = (
    Library(
        "libsqlite3.dylib", "libsqlite3.dylib", 0,
        "d3795f741db6ade461fa07edf13962858fcebc75c738c4c32634c390c93131b6",
        "d3795f741db6ade461fa07edf13962858fcebc75c738c4c32634c390c93131b6",
    ),
    Library(
        "libz.1.dylib", "libz.1.2.3.dylib", 0,
        "046a6ebfce00c9156091cac09ed5abfb43d6f9713b3fcb7855febe3461b01067",
        "0ea38190fae178dea7cbe737f3e15da4b52c1fe247c66f501c51f26e9f9d9d21",
    ),
    Library(
        "libstdc++.6.dylib", "libstdc++.6.0.9.dylib", 0x3748A000,
        "22bb45b80a1e590ca6f2e0bd07581084ac56b347b0c6005b05ca5551ef27142a",
        "f2758d1ef83ca223573162f2dd5cdb771e994a6c3aae84f70f4a6f0a6dfa66d7",
    ),
    Library(
        "libgcc_s.1.dylib", "libgcc_s.1.dylib", 0x30000000,
        "d758fbf1ac952532955d62866bd02df55315c0599f64bdd978ff941fccbdcf83",
        "36cfa04cdc4b986de85e42e57178002502725a191ad581060cc6f65a25cf24fb",
    ),
)

ARM = 12
ARM_V6 = 6
ARM_V7 = 9
ARCH_NAMES = {ARM_V6: "armv6", ARM_V7: "armv7"}
FAT_ARCH = struct.Struct(">5I")
HOST_RESOURCES = APP + "host-resources.zip"
MAX_ARCHIVE_SIZE = 64 * 1024 * 1024
MAX_LIBRARY_SIZE = 4 * 1024 * 1024


def sha256(data):
    return hashlib.sha256(data).hexdigest()


def library_header(data):
    header = MACH_HEADER.unpack_from(data)
    magic, cpu, subtype, kind, *_ = header
    if (magic, cpu, kind) != (0xFEEDFACE, ARM, 6) or subtype not in ARCH_NAMES:
        raise ValueError("Expected a little-endian ARMv6 or ARMv7 Mach-O dylib")
    return header


def select_slice(data):
    """Match the preferred ARM slice order in src/mach_o.rs."""
    if data[:4] != b"\xca\xfe\xba\xbe":
        return data, library_header(data)[2], 0
    count = struct.unpack_from(">I", data, 4)[0]
    table_size = FAT_ARCH.size * count
    rows = FAT_ARCH.iter_unpack(span(data, 8, table_size))
    best = None
    for cpu, subtype, offset, size, _ in rows:
        if cpu != ARM or offset < 8 + table_size or offset + size > len(data):
            continue
        if best is None or subtype == ARM_V7 or (subtype == ARM_V6 and best[0] != ARM_V7):
            best = subtype, offset, size
    if best is None:
        raise ValueError("No supported ARM slice inside the FAT library")
    subtype, offset, size = best
    selected = bytes(span(data, offset, size))
    if library_header(selected)[2] != subtype:
        raise ValueError("FAT ARM subtype does not match the selected slice")
    return selected, subtype, offset


def load_commands(data):
    *_, count, size, _ = library_header(data)
    commands = span(data, MACH_HEADER.size, size)
    offset = 0
    for _ in range(count):
        command, length = LOAD_COMMAND.unpack_from(commands, offset)
        if length < LOAD_COMMAND.size or length % 4:
            raise ValueError("Invalid Mach-O dylib command size")
        yield command, span(commands, offset, length)
        offset += length
    if offset != len(commands):
        raise ValueError("Mach-O dylib command size total does not match the header")


def address_at(address, slide):
    address += slide
    if address > 0xFFFFFFFF:
        raise ValueError("Library address overflows ARM guest memory")
    return address


def find_symbol_names(symbols, strings, sections, slide):
    names = []
    for name_offset, kind, number, flags, relative in SYMBOL.iter_unpack(symbols):
        view = sections.get(number)
        if view is None or kind & 0xEE != 0x0E:
            continue
        address = address_at(relative & ~1, slide)
        if not contains(view, address):
            continue
        isa = "thumb" if flags & 0x8 or relative & 1 else "arm"
        name_end = strings.find(b"\0", name_offset)
        if name_end < 0:
            raise ValueError("Unterminated Mach-O symbol name")
        name = strings[name_offset:name_end].decode("utf-8", errors="replace")
        names.append({"address": address, "isa": isa, "name": name})
    return sorted(names, key=lambda row: (row["address"], row["isa"], row["name"]))


def describe_library(data, slide):
    subtype = library_header(data)[2]
    code = []
    stub_sections = []
    initializers = []
    data_in_code = []
    base = end = starts = symbol_rows = symbol_strings = None
    section_number = 0
    for command, row in load_commands(data):
        if command == 0x1:  # LC_SEGMENT
            _, _, segment, vmaddr, vmsize, _, _, _, protection, count, _ = SEGMENT.unpack_from(row)
            if segment.rstrip(b"\0") == b"__TEXT":
                base = address_at(vmaddr, slide)
            segment_end = address_at(vmaddr + vmsize, slide)
            end = max(end or 0, segment_end)
            sections = SECTION.iter_unpack(span(row, SEGMENT.size, SECTION.size * count))
            for fields in sections:
                section_number += 1
                name, segment, vmaddr, size, offset, _, _, _, flags, _, stride = fields
                kind = flags & 0xFF
                if kind == 0x9:  # S_MOD_INIT_FUNC_POINTERS
                    for (target,) in struct.iter_unpack("<I", span(data, offset, size)):
                        if target:
                            initializers.append({
                                "address": address_at(target & ~1, slide),
                                "isa": "thumb" if target & 1 else "arm",
                            })
                if not (size and protection & 4 and flags & 0x80000400):
                    continue
                span(data, offset, size)
                item = {
                    "section": section_number,
                    "name": name.rstrip(b"\0").decode("ascii"),
                    "segment": segment.rstrip(b"\0").decode("ascii"),
                    "vm_address": address_at(vmaddr, slide),
                    "file_offset": offset,
                    "size": size,
                }
                code.append(item)
                if kind == 0x8:  # S_SYMBOL_STUBS
                    if not stride or size % stride:
                        raise ValueError("Invalid Mach-O symbol stub stride")
                    stub_sections.append({**item, "stride": stride})
        elif command == 0x2:  # LC_SYMTAB
            offset, count, strings_offset, strings_size = struct.unpack_from("<4I", row, 8)
            symbol_rows = span(data, offset, SYMBOL.size * count)
            symbol_strings = bytes(span(data, strings_offset, strings_size))
        elif command == 0x21:  # LC_ENCRYPTION_INFO
            _, _, crypt_id = struct.unpack_from("<3I", row, 8)
            if crypt_id:
                raise ValueError("Library has encrypted ranges")
        elif command in (0x26, 0x29):  # LC_FUNCTION_STARTS, LC_DATA_IN_CODE
            offset, size = struct.unpack_from("<2I", row, 8)
            encoded = span(data, offset, size)
            if command == 0x26:
                starts = encoded
            else:
                for file_offset, length, kind in struct.iter_unpack("<IHH", encoded):
                    span(data, file_offset, length)
                    data_in_code.append({"file_offset": file_offset, "size": length, "kind": kind})

    if base is None or not code:
        raise ValueError("Library has no file-backed executable sections")
    numbered_code = {item["section"]: item for item in code}
    names = (
        find_symbol_names(symbol_rows, symbol_strings, numbered_code, slide)
        if symbol_rows is not None else []
    )
    # LC_FUNCTION_STARTS uses bit 0 to tag Thumb functions. Keep the value as
    # recorded in the original table and expose normalized addresses in isa_hints.
    recorded = list(function_starts(starts, base)) if starts else []
    if any(not any(contains(item, address & ~1) for item in code) for address in recorded):
        raise ValueError("Library function start outside executable sections")
    if any(not any(contains(item, seed["address"]) for item in code) for seed in initializers):
        raise ValueError("Library initializer outside executable sections")
    hints = {}
    for seed in names + initializers:
        hints.setdefault(seed["address"], set()).add(seed["isa"])
    for tagged_address in recorded:
        hints.setdefault(tagged_address & ~1, set()).add("thumb" if tagged_address & 1 else "arm")

    return {
        "isa_profile": ARCH_NAMES[subtype] + "-apple-ios",
        "load_address": base,
        "image_end": end,
        "slide": slide,
        "entry": None,
        "initializers": initializers,
        "executable_sections": code,
        "function_starts": recorded,
        "isa_hints": [
            {"address": address, "modes": sorted(modes)}
            for address, modes in sorted(hints.items())
        ],
        "symbol_hints": names,
        "data_in_code": data_in_code,
        "stub_sections": stub_sections,
    }


def read_member(archive, path, maximum):
    member = exact_file(archive, path)
    if member.file_size > maximum:
        raise ValueError(f"Unexpected resource size: {path}")
    return archive.read(member)


def prepare(source, destination, host_ipa=False):
    if destination.exists():
        raise ValueError("AOT dylib input directory already exists")
    host_record = None
    if host_ipa:
        with source.open("rb") as stream:
            host_record = checksum(stream)
            with ZipFile(stream) as archive:
                archive_index(archive)
                resources = read_member(archive, HOST_RESOURCES, MAX_ARCHIVE_SIZE)
        host_record["resources_member"] = HOST_RESOURCES
    else:
        if source.stat().st_size > MAX_ARCHIVE_SIZE:
            raise ValueError("Host-resources archive is too large")
        resources = source.read_bytes()

    source_record = {"size": len(resources), "sha256": sha256(resources)}
    index = {"schema": 1, "host_resources": source_record, "libraries": []}
    if host_record is not None:
        index["host_ipa"] = host_record
    destination.parent.mkdir(parents=True, exist_ok=True)
    with ZipFile(BytesIO(resources)) as archive, tempfile.TemporaryDirectory(
        prefix="aot-dylibs-", dir=destination.parent,
    ) as temporary:
        archive_index(archive)
        staged = Path(temporary) / "input"
        staged.mkdir()
        for library in LIBRARIES:
            member = "touchHLE_dylibs/" + library.resource
            raw = read_member(archive, member, MAX_LIBRARY_SIZE)
            if sha256(raw) != library.resource_sha256:
                raise ValueError(f"Guest library SHA-256 differs from fixed input: {library.name}")
            selected, subtype, slice_offset = select_slice(raw)
            if sha256(selected) != library.slice_sha256:
                raise ValueError(f"Selected ARM slice differs from fixed input: {library.name}")
            image = describe_library(selected, library.slide)
            directory = staged / library.name
            directory.mkdir()
            binary = f"guest-{ARCH_NAMES[subtype]}.macho"
            (directory / binary).write_bytes(selected)
            manifest = {
                "schema": 1,
                "bundle_id": BUNDLE,
                "bundle_version": VERSION,
                "dylib_name": library.name,
                "host_resources": source_record,
                "executable": {
                    "zip_member": member,
                    "path": binary,
                    "size": len(selected),
                    "sha256": library.slice_sha256,
                    "resource_sha256": library.resource_sha256,
                    "resource_size": len(raw),
                    "slice_offset": slice_offset,
                    "cpu_subtype": subtype,
                },
                "image": image,
            }
            write_json(directory / "aot-input.json", manifest)
            index["libraries"].append({
                "name": library.name,
                "manifest": f"{library.name}/aot-input.json",
                "sha256": library.slice_sha256,
                "load_address": image["load_address"],
                "image_end": image["image_end"],
                "slide": library.slide,
            })
        write_json(staged / "dylibs.json", index)
        staged.rename(destination)
    return index


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    inputs = parser.add_mutually_exclusive_group(required=True)
    inputs.add_argument("--host-ipa", type=Path)
    inputs.add_argument("--host-resources", type=Path)
    parser.add_argument("--output", required=True, type=Path)
    args = parser.parse_args()
    try:
        index = prepare(args.host_ipa or args.host_resources, args.output, args.host_ipa is not None)
    except (BadZipFile, KeyError, OSError, ValueError, struct.error) as error:
        parser.exit(1, f"{error}\n")
    print(f"Verified four guest libraries from host resources {index['host_resources']['sha256']}")
    for library in index["libraries"]:
        print(f"{library['name']} at {library['load_address']:#010x}: {library['sha256']}")


if __name__ == "__main__":
    main()
