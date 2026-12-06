#!/usr/bin/env python3
# This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0.
"""Attribute timed strict-AOT dispatch samples to verified guest functions."""

import argparse
from bisect import bisect_right
from collections import Counter
import csv
from functools import lru_cache
import hashlib
import json
from pathlib import Path
import struct

from prepare_aot_input import SYMBOL, command_rows, span
from prepare_aot_dylibs import find_symbol_names


HEADER = struct.Struct("<8sII")
BATCH = struct.Struct("<QQII")
SAMPLE = struct.Struct("<QIIII")


def digest(data):
    return hashlib.sha256(data).hexdigest()


def load_sections(path, identity):
    manifest_bytes = path.read_bytes()
    if digest(manifest_bytes) != identity["input_manifest_sha256"]:
        raise ValueError(f"Guest input manifest mismatch: {path}")
    manifest = json.loads(manifest_bytes)
    image = manifest["image"]
    executable = manifest["executable"]
    binary_path = (path.parent / executable["path"]).resolve()
    if not binary_path.is_relative_to(path.parent.resolve()):
        raise ValueError(f"Guest image leaves its input folder: {path}")
    binary = binary_path.read_bytes()
    if (len(binary) != executable["size"] or digest(binary) != identity["image_sha256"]
            or image["load_address"] != identity["image_base"]):
        raise ValueError(f"Guest image mismatch: {binary_path}")

    sections = {part["section"]: part for part in image["executable_sections"]}
    names = image.get("symbol_hints", [])
    if "dylib_name" not in manifest:
        for command, command_data in command_rows(binary):
            if command == 2:  # LC_SYMTAB
                offset, count, strings_at, strings_size = struct.unpack_from("<4I", command_data, 8)
                names = find_symbol_names(span(binary, offset, count * SYMBOL.size),
                                          bytes(span(binary, strings_at, strings_size)), sections, 0)
                break
    named = {}
    for row in names:
        if row["name"] and not row["name"].startswith(("$", "ltmp", "Ltmp")):
            named.setdefault(row["address"], []).append(row["name"])
    boundaries = {item & ~1 for item in image["function_starts"]} | named.keys()
    for part in sections.values():
        low, high = part["vm_address"], part["vm_address"] + part["size"]
        starts = sorted(pc for pc in boundaries if low <= pc < high)
        yield low, high, part["name"], identity["name"], starts, named


def symbolizer(inputs, registry, translation_record):
    identities = {image["name"]: image for image in json.loads(translation_record.read_bytes())["images"]}
    paths = {"Dead Space": inputs}
    for entry in json.loads(registry.read_bytes())["libraries"]:
        path = (registry.parent / entry["manifest"]).resolve()
        if not path.is_relative_to(registry.parent.resolve()):
            raise ValueError(f"Dependency manifest leaves its registry: {path}")
        paths[entry["name"]] = path
    if set(paths) != set(identities):
        raise ValueError("Guest input set differs from the linked coverage record")
    sections = sorted(section for name, path in paths.items() for section in load_sections(path, identities[name]))
    first_pc = [section[0] for section in sections]

    @lru_cache(maxsize=32768)
    def resolve(key):
        pc = key & ~1
        section_index = bisect_right(first_pc, pc) - 1
        if section_index < 0 or pc >= sections[section_index][1]:
            return "unmapped", "", pc, None
        _, _, segment, image, starts, symbols = sections[section_index]
        index = bisect_right(starts, pc) - 1
        if index < 0:
            return image, segment, pc, None
        address = starts[index]
        aliases = symbols.get(address)
        return image, segment, address, aliases[0] if aliases else None

    return resolve


def frame_filter(path, start_ms, end_ms):
    if path is None:
        return lambda frame: start_ms <= frame <= end_ms
    with path.open(encoding="utf-8-sig", newline="") as stream:
        selected = {int(row["guest_frame"]) for row in csv.DictReader(stream)
                    if start_ms <= int(row["elapsed_us"]) / 1000 <= end_ms}
    return selected.__contains__


def analyze(samples, resolve, keep):
    groups = {}
    dropped = batches = count = elapsed = 0
    trailing_bytes = False
    with samples.open("rb") as stream:
        magic, thread, interval = HEADER.unpack(stream.read(HEADER.size))
        if magic != b"DSHS\x01\0\0\0" or thread != 3 or interval == 0:
            raise ValueError("Expected a v1 thread 3 AOT hotspot stream")
        while header := stream.read(BATCH.size):
            if len(header) != BATCH.size:
                trailing_bytes = True
                break
            time, last_present, rows, lost = BATCH.unpack(header)
            if rows > 2048 or time < elapsed:
                raise ValueError("Invalid hotspot batch size or ordering")
            raw = stream.read(rows * SAMPLE.size)
            if len(raw) != rows * SAMPLE.size:
                trailing_bytes = True
                break
            elapsed = time
            dropped += lost
            batches += 1
            for frame, key, caller, ticks, wall in SAMPLE.iter_unpack(raw):
                if not 0 < frame <= last_present + 1 or not ticks:
                    raise ValueError("Invalid frame or tick count in hotspot sample")
                if not keep(frame):
                    continue
                count += 1
                group = groups.setdefault(resolve(key), {
                    "samples": 0, "sampled_ticks": 0, "sampled_wall_ns": 0,
                    "peak_dispatch_wall_ns": 0, "entry_keys": Counter(), "return_keys": Counter(),
                })
                group["samples"] += 1
                group["sampled_ticks"] += ticks
                group["sampled_wall_ns"] += wall
                group["peak_dispatch_wall_ns"] = max(group["peak_dispatch_wall_ns"], wall)
                group["entry_keys"][key] += wall
                group["return_keys"][caller] += wall

    ranked = sorted(groups.items(), key=lambda pair: (-pair[1]["sampled_wall_ns"], -pair[1]["samples"]))
    output = []
    for (image, section, start, name), group in ranked[:30]:
        keys = group.pop("entry_keys")
        callers = group.pop("return_keys")
        output.append({"image": image, "section": section, "function_start_or_unmapped_pc": hex(start),
                       "name": name, **group,
                       "top_entry_keys_by_wall": [(hex(k), ns) for k, ns in keys.most_common(5)],
                       "top_return_keys_by_wall": [(hex(k), ns) for k, ns in callers.most_common(5)]})
    return {"thread": thread, "mean_dispatches_per_sample": interval, "complete_batches": batches,
            "batch_drops_total": dropped, "last_batch_elapsed_us": elapsed,
            "incomplete_tail": trailing_bytes, "samples_in_selection": count,
            "matched_functions_or_pcs": len(groups), "top_by_sampled_wall": output}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("samples", type=Path)
    parser.add_argument("--input", required=True, type=Path)
    parser.add_argument("--dylibs", required=True, type=Path)
    parser.add_argument("--translation-record", required=True, type=Path)
    parser.add_argument("--swaps", type=Path, help="gameplay-frame-times.csv, to select by elapsed time")
    parser.add_argument("--start", type=float, default=0, help="inclusive elapsed ms with --swaps, else guest frame")
    parser.add_argument("--end", type=float, default=float("inf"), help="inclusive elapsed ms with --swaps, else guest frame")
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    if args.start > args.end:
        parser.error("--start must precede --end")
    resolve = symbolizer(args.input, args.dylibs, args.translation_record)
    result = analyze(args.samples, resolve, frame_filter(args.swaps, args.start, args.end))
    args.out.write_text(json.dumps(result, indent=2) + "\n", encoding="utf-8")


if __name__ == "__main__":
    main()
