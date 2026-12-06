# This Source Code Form is subject to the Mozilla Public License, v. 2.0.
"""Resolve a strict-device AOT stop against verified local guest images."""

import argparse
from bisect import bisect_right
import json
from pathlib import Path

from translate import Compiler, load_input


def locate(key, images):
    address = key & ~1
    thumb = bool(key & 1)
    for name, compiler in images:
        code = compiler.source_at(address)
        if code is None:
            continue
        stops = sorted({raw & ~1 for raw in compiler.image.get("function_starts", [])}
                       | set(compiler.hints))
        at = bisect_right(stops, address)
        instruction = next(compiler.disassemblers[thumb].disasm(code, address, 1), None)
        record = {
            "image": name,
            "address": address,
            "mode": "thumb" if thumb else "arm",
            "nearest_preceding_function": stops[at - 1] if at else None,
        }
        if instruction is not None:
            data = instruction.bytes
            if thumb and len(data) == 4:
                encoding = int.from_bytes(data[:2], "little") << 16
                encoding |= int.from_bytes(data[2:], "little")
            else:
                encoding = int.from_bytes(data, "little")
            record.update(encoding=encoding, size=instruction.size,
                          mnemonic=instruction.mnemonic, operands=instruction.op_str)
        return record
    return {"image": None, "address": address, "mode": "thumb" if thumb else "arm"}


def diagnose(startup, main_input, registry_path):
    data = json.loads(startup.read_text(encoding="utf-8"))
    fault = data.get("aot_fault")
    if fault is None and isinstance(data.get("cpu_aot"), dict):
        fault = data["cpu_aot"].get("fault")
    if not isinstance(fault, dict) or not isinstance(fault.get("pc"), int):
        raise ValueError("Startup report does not contain an AOT stop")
    if not 0 <= fault["pc"] <= 0xFFFFFFFF or not isinstance(fault.get("thumb"), bool):
        raise ValueError("AOT stop has an invalid PC or instruction state")
    main, binary, _ = load_input(main_input)
    images = [("Dead Space", Compiler(main, binary))]
    if registry_path is not None:
        root = registry_path.parent.resolve()
        registry = json.loads(registry_path.read_text(encoding="utf-8"))
        for dependency in registry["libraries"]:
            path = (root / dependency["manifest"]).resolve()
            if not path.is_relative_to(root):
                raise ValueError(f"Dependency manifest leaves its registry: {dependency['name']}")
            image, library, _ = load_input(path, dependency=dependency)
            images.append((dependency["name"], Compiler(image, library)))
    key = (fault["pc"] & ~1) | fault["thumb"]
    target = locate(key, images)
    result = {"fault": fault, "encoded_pc": key, "original": target}
    if fault.get("encoding") is not None and "encoding" in target:
        result["same_encoding_as_original"] = fault["encoding"] == target["encoding"]
    if isinstance(fault.get("lr"), int):
        result["return_target"] = locate(fault["lr"], images)
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--startup", required=True, type=Path)
    parser.add_argument("--input", required=True, type=Path)
    parser.add_argument("--dylibs", type=Path)
    parser.add_argument("--output", type=Path)
    args = parser.parse_args()
    result = diagnose(args.startup, args.input, args.dylibs)
    text = json.dumps(result, indent=2)
    if args.output:
        with args.output.open("x", encoding="utf-8") as output:
            output.write(text + "\n")
    print(text)


if __name__ == "__main__":
    main()
