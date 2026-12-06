#!/usr/bin/env python3
# This Source Code Form is subject to the Mozilla Public License, v. 2.0.
"""Extract AOT roots from a trusted fixed-IPA interpreter startup capture."""
from __future__ import annotations

import argparse
from collections import Counter
import hashlib
import json
from pathlib import Path
import re
from struct import Struct

from translate import Compiler, load_input, validate_observed_roots

HEADER = b"DSED\x01\x00\x00\x00"
EXTENDED_HEADER = b"DSED\x02\x00\x00\x00"
FIRST_PRESENT, CPU_ERROR, CAPPED, WINDOW_LIMIT = 1, 2, 4, 8
STAGES = ("menu_visible", "chapter_selected", "playable_begin", "playable_end")
BATCH = Struct("<QII")
EDGE = Struct("<III")
MAX_EDGES = 131_072
IMAGE = re.compile(r'\[DSGuestEdge\] image=("(?:[^"\\]|\\.)*") base=(0x[0-9a-f]+) end=(0x[0-9a-f]+)')


def capture_name(capture):
    metadata = dict(line.split("=", 1) for line in
                    (capture.parent / "capture.txt").read_text(encoding="utf-8-sig").splitlines()
                    if "=" in line)
    name = f'{metadata["started_unix_ms"]}-{metadata["pid"]}'
    if capture.parent.name != name:
        raise ValueError("capture directory does not match its PID/time")
    return name


def read_stage_map(path, capture):
    """Read explicit same-launch frame anchors supplied by the external test."""
    if path is None:
        return {}
    note = json.loads(path.read_text(encoding="utf-8"))
    if note.get("capture") != capture_name(capture):
        raise ValueError("stage map does not match the capture PID/time")
    anchors = note["frames"]
    if not isinstance(anchors, dict) or set(anchors) != set(STAGES[:len(anchors)]):
        raise ValueError("stage names must be an ordered prefix of the route")
    values = [anchors[stage] for stage in STAGES if stage in anchors]
    if any(type(frame) is not int or frame < 1 for frame in values) or values != sorted(set(values)):
        raise ValueError("stage frames must be positive and strictly increasing")
    return anchors


def batch_stage(first_frame, last_frame, stages, after_first_present):
    if not after_first_present:
        return "before_first_present"
    current = "post_present_unmarked"
    for stage in STAGES:
        if stage not in stages:
            break
        boundary = stages[stage]
        # No exact per-edge timestamp is stored. Treat an anchor at either
        # end as ambiguous too, rather than assigning the batch to one side.
        if first_frame <= boundary <= last_frame:
            return "stage_boundary_uncertain"
        if boundary < first_frame:
            current = stage
    return current


def read_capture(path, *, stages=None, details=None):
    with path.open("rb") as stream:
        # Non-marker batches have at least one edge; the first-present marker
        # and terminal footer may each have zero.
        maximum = len(HEADER) + (BATCH.size + EDGE.size) * MAX_EDGES + 2 * BATCH.size
        data = stream.read(maximum + 1)
    extended = data.startswith(EXTENDED_HEADER)
    if len(data) > maximum or not (extended or data.startswith(HEADER)):
        raise ValueError("invalid DSED header or file length")
    if stages and not extended:
        raise ValueError("stage maps require an extended DSED capture")
    targets = set()
    kinds = Counter()
    cursor = len(HEADER)
    previous_frame = 0
    saw_first_present = False
    total = 0
    state = "partial"
    target_stages = {} if details is not None and extended else None
    while cursor + BATCH.size <= len(data):
        frame, count, flags = BATCH.unpack_from(data, cursor)
        first_present = bool(flags & FIRST_PRESENT)
        terminal = flags & (CAPPED | WINDOW_LIMIT) or (first_present and not extended)
        allowed_flags = FIRST_PRESENT | CPU_ERROR | CAPPED | (WINDOW_LIMIT if extended else 0)
        if not extended:
            valid_frame = frame == int(first_present)
        elif first_present:
            valid_frame = frame == 1 and not saw_first_present
        elif saw_first_present:
            valid_frame = frame >= previous_frame
        else:
            valid_frame = frame == 0
        if (flags & ~allowed_flags or total + count > MAX_EDGES
                or (not terminal and not first_present and not count) or not valid_frame):
            raise ValueError("invalid DSED batch header")
        cursor += BATCH.size
        end = cursor + EDGE.size * count
        if end > len(data):
            # Stop at the last complete write if the process was interrupted.
            break
        stage = batch_stage(previous_frame, frame, stages or {}, saw_first_present)
        for kind, source, target in EDGE.iter_unpack(data[cursor:end]):
            if kind not in (0, 1) or (kind == 0 and source):
                raise ValueError("invalid DSED edge")
            if extended and saw_first_present and target in targets:
                raise ValueError("repeated target after DSED first present")
            kinds["entry" if kind == 0 else "transfer"] += 1
            targets.add(target)
            if target_stages is not None:
                target_stages.setdefault(target, stage)
        total += count
        cursor = end
        previous_frame = frame
        saw_first_present = saw_first_present or first_present
        if terminal:
            if cursor != len(data) or (flags & CAPPED and total != MAX_EDGES):
                raise ValueError("invalid DSED terminal batch")
            state = ("capped" if flags & CAPPED else
                     "window-limit" if flags & WINDOW_LIMIT else "first-present")
            break
    if details is not None and extended:
        details.update(last_frame=previous_frame, saw_first_present=saw_first_present,
                       target_stages=target_stages)
    return targets, kinds, state, hashlib.sha256(data).hexdigest()


def read_images(path, launch=None):
    images = {}
    in_launch = launch is None
    with path.open(encoding="utf-8", errors="replace") as stream:
        for line in stream:
            if launch is not None and "[IOSPerf] CAPTURE_BEGIN " in line:
                if in_launch:
                    break
                in_launch = line.rstrip().replace("\\", "/").endswith("/" + launch)
            if not in_launch:
                continue
            match = IMAGE.search(line)
            if match:
                name, start, end = match.groups()
                name = json.loads(name)
                start, end = int(start, 16), int(end, 16)
                if name in images or not 0 < start < end:
                    raise ValueError(f"duplicate or invalid image: {name}")
                images[name] = (start, end)
    if not in_launch:
        raise ValueError("host log has no start marker for the extended capture")
    return images


def verified_compilers(main, registry_path, mappings):
    registry = json.loads(registry_path.read_text(encoding="utf-8"))
    if registry["schema"] != 1:
        raise ValueError("unsupported dependency registry")
    inputs = {"Dead Space": (main, None)}
    for dep in registry["libraries"]:
        name = dep["name"]
        manifest = (registry_path.parent / dep["manifest"]).resolve()
        if name in inputs or Path(name).name != name or not manifest.is_relative_to(registry_path.parent.resolve()):
            raise ValueError(f"invalid dependency registry entry: {name}")
        inputs[name] = manifest, dep
    if set(inputs) != set(mappings):
        raise ValueError("capture must contain one load mapping for each fixed image")
    result = {}
    for name, (manifest, dep) in inputs.items():
        image, binary, _ = load_input(manifest, dependency=dep)
        lower, upper = mappings[name]
        if lower != image["load_address"] or (dep is not None and upper != dep["image_end"]):
            raise ValueError(f"capture image mapping differs from verified input: {name}")
        result[name] = Compiler(image, binary)
    return result


def classify_targets(targets, mappings, compilers):
    groups = {name: [] for name in compilers}
    skipped = Counter()
    for key in sorted(targets):
        pc = key & ~1
        name = next((name for name, (start, end) in mappings.items() if start <= pc < end), None)
        if name is None:
            skipped["outside-image"] += 1
            continue
        compiler = compilers[name]
        if any(span["vm_address"] <= pc < span["vm_address"] + span["size"]
               for span in compiler.image.get("stub_sections", [])):
            skipped["dynamic-stub"] += 1
            continue
        try:
            validate_observed_roots(compiler, (key,), name)
        except ValueError:
            skipped["invalid-static-root"] += 1
            continue
        if compiler.decode(pc, bool(key & 1)) is None:
            skipped["undecodable-static-root"] += 1
            continue
        groups[name].append(key)
    return groups, skipped


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("capture", type=Path)
    parser.add_argument("--host-log", type=Path, required=True, help="host log for this launch only")
    parser.add_argument("--input", type=Path, required=True, help="verified original aot-input.json")
    parser.add_argument("--dylibs", type=Path, required=True, help="verified dependency registry")
    parser.add_argument("--stage-map", type=Path, help="optional same-PID route frame anchors for DSED v2")
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    stages = read_stage_map(args.stage_map, args.capture)
    details = {}
    targets, kinds, state, digest = read_capture(args.capture, stages=stages, details=details)
    mappings = read_images(args.host_log, capture_name(args.capture) if details else None)
    compilers = verified_compilers(args.input, args.dylibs, mappings)
    groups, skipped = classify_targets(targets, mappings, compilers)
    if not any(groups.values()):
        parser.error("capture did not produce any verified executable roots")
    phase_summary = {}
    if details:
        target_stages = details.pop("target_stages")
        phase_summary = {
            "extended_capture": details,
            "external_stage_frames": stages,
            "verified_first_targets_by_stage": Counter(
                target_stages[key] for keys in groups.values() for key in keys
            ),
        }
    with args.output.open("x", encoding="utf-8") as output:
        json.dump({
            "capture_sha256": digest,
            "completion": state,
            "edge_counts": kinds,
            "skipped_target_counts": skipped,
            "verified_code_roots": groups,
            **phase_summary,
        }, output, indent=2)
        output.write("\n")
    print(f"{state}: {sum(kinds.values())} edges, {sum(map(len, groups.values()))} verified roots")


if __name__ == "__main__":
    main()
