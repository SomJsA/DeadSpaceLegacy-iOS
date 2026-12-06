# This Source Code Form is subject to the Mozilla Public License, v. 2.0.
"""Build a private set of ARM64 iPhoneOS AOT objects on a local Clang machine."""

import argparse
from concurrent.futures import ThreadPoolExecutor
import json
from pathlib import Path
import shutil
import struct
import subprocess
import tempfile

from aot_build import assert_link_inputs, digest, write_link_inputs


TARGET = "arm64-apple-ios15.0"
REQUIRED_FLAGS = (
    f"--target={TARGET}", "-std=c11", "-ffreestanding", "-ffp-contract=off",
    "-fno-fast-math", "-Werror",
)
OPTIMIZATION_LEVELS = (1, 2)


def compile_flags(level):
    return (*REQUIRED_FLAGS, f"-O{level}")


def check_object(path):
    with path.open("rb") as stream:
        header = stream.read(32)
        if len(header) != 32:
            raise ValueError(f"Missing ARM64 object header: {path.name}")
        magic, cpu, _, kind, count, size, _, _ = struct.unpack("<8I", header)
        if (magic, cpu, kind) != (0xFEEDFACF, 0x0100000C, 1) or size > 65_536:
            raise ValueError(f"Expected ARM64 Mach-O object: {path.name}")
        commands = stream.read(size)
    offset = 0
    device_target = None
    for _ in range(count):
        cmd, length = struct.unpack_from("<2I", commands, offset)
        if length < 8 or offset + length > len(commands):
            raise ValueError(f"Malformed ARM64 Mach-O commands: {path.name}")
        if cmd == 0x32 and length >= 24:
            platform, minimum, _, _ = struct.unpack_from("<4I", commands, offset + 8)
            device_target = (platform, minimum)
        offset += length
    if offset != len(commands) or device_target != (2, 0xF0000):
        raise ValueError(f"Expected iPhoneOS 15.0 device object: {path.name}")


def compile_objects(clang, code, output, abi, helpers, jobs, reuse=(), opt_level=2):
    if output.exists():
        raise ValueError("AOT object output already exists")
    if jobs < 1:
        raise ValueError("AOT compile jobs must be positive")
    flags = compile_flags(opt_level)
    fingerprint = {
        "schema": 1,
        "target": TARGET,
        "compiler": subprocess.check_output([str(clang), "--version"], text=True).splitlines()[0],
        "compiler_sha256": digest(clang),
        "flags": list(flags),
        "abi_sha256": digest(abi / "aot_abi.h"),
        "helper_sha256": digest(helpers / "native.h"),
    }
    previous = {}
    for directory in reuse:
        cached = json.loads((directory / "aot-objects.json").read_text(encoding="utf-8"))
        if all(cached.get(key) == value for key, value in fingerprint.items()):
            previous.update({
                (item["source"], item["source_sha256"]): (directory, item)
                for item in cached["objects"]
            })

    output.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="aot-compiled-", dir=output.parent) as folder:
        stage = Path(folder) / "result"
        stage.mkdir()
        _, receipt = write_link_inputs(code, Path(folder))
        inputs = receipt["compiled_inputs"]

        def compile_one(item):
            to_compile = Path(item["path"])
            obj = stage / (to_compile.stem + ".o")
            old = previous.get((to_compile.name, item["sha256"]))
            reused = False
            if old is not None:
                directory, artifact = old
                candidate = directory / obj.name
                if (artifact["name"] == obj.name and candidate.is_file() and not candidate.is_symlink()
                        and artifact["size"] == candidate.stat().st_size
                        and artifact["sha256"] == digest(candidate)):
                    shutil.copyfile(candidate, obj)
                    reused = digest(obj) == artifact["sha256"]
            if not reused:
                subprocess.run([str(clang), *flags, "-I", str(abi), "-I", str(helpers),
                                "-c", str(to_compile), "-o", str(obj)], check=True)
            check_object(obj)
            return {"name": obj.name, "size": obj.stat().st_size, "sha256": digest(obj),
                    "source": to_compile.name, "source_sha256": item["sha256"], "reused": reused}

        with ThreadPoolExecutor(max_workers=jobs) as pool:
            objects = []
            for item in pool.map(compile_one, inputs):
                objects.append(item)
                if len(objects) % 16 == 0 or len(objects) == len(inputs):
                    print(f"ARM64 AOT objects {len(objects)}/{len(inputs)}", flush=True)
        assert_link_inputs(receipt)
        manifest = {
            **fingerprint,
            "coverage_sha256": receipt["coverage_sha256"],
            "reused_objects": sum(item["reused"] for item in objects),
            "objects": objects,
        }
        if "translation_record" in receipt:
            manifest["translation_record"] = receipt["translation_record"]
        (stage / "aot-objects.json").write_text(json.dumps(manifest, indent=2) + "\n", encoding="utf-8")
        stage.rename(output)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--clang", required=True, type=Path)
    parser.add_argument("--aot-code", required=True, type=Path)
    parser.add_argument("--output", required=True, type=Path)
    parser.add_argument("--jobs", type=int, default=4)
    parser.add_argument("--opt-level", type=int, choices=OPTIMIZATION_LEVELS, default=2)
    parser.add_argument("--reuse", type=Path, action="append", default=[],
                        help="previous verified object directory (repeatable)")
    args = parser.parse_args()
    root = Path(__file__).resolve().parents[2]
    compile_objects(args.clang, args.aot_code, args.output, root / "src/cpu",
                    root / "tools/ios-ci/guest_aot", args.jobs, args.reuse, args.opt_level)


if __name__ == "__main__":
    main()
