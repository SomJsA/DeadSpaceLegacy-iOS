# This Source Code Form is subject to the Mozilla Public License, v. 2.0.
"""Validate generated sources and write local iPhoneOS AOT link inputs."""

import hashlib
import json
from pathlib import Path
import re

from package_bundled_game import file_record
from prepare_aot_input import EXECUTABLE_SHA


RUNTIME_DEPENDENCIES = {
    "libgcc_s.1.dylib": 0x30000000,
    "libz.1.dylib": 0x301F6000,
    "libsqlite3.dylib": 0x36422000,
    "libstdc++.6.dylib": 0x3748A000,
}
SAFE_C_NAME = re.compile(r"[a-z0-9][a-z0-9_-]*\.c")
SHA256 = re.compile(r"[a-f0-9]{64}")


def digest(file):
    return file_record(file)["sha256"]


def dependency_glue(rows):
    dependencies = {}
    for dep in rows:
        name, base, image_hash = (dep["name"], dep["image_base"], dep["sha256"])
        if (name in dependencies or RUNTIME_DEPENDENCIES.get(name) != base
                or not isinstance(image_hash, str) or not SHA256.fullmatch(image_hash)):
            raise ValueError(f"Invalid AOT dependency image: {name}")
        dependencies[name] = dep
    code = ['#include "aot_abi.h"', '']
    if dependencies:
        code.append("static const DSAotImage dependency_images[] = {")
        for name, dep in sorted(dependencies.items()):
            raw = bytes.fromhex(dep["sha256"])
            values = ", ".join(f"0x{value:02x}" for value in raw)
            code.append(f'    {{"{name}", UINT32_C(0x{dep["image_base"]:08x}), {{{values}}}}},')
        code.append("};")
    code.extend(["", "const DSAotImage *ds_aot_dependency_images(uint32_t *count) {",
                 f"    *count = {len(dependencies)};"])
    code.append("    return dependency_images;" if dependencies else "    return 0;")
    code.append("}")
    return "\n".join(code) + "\n"


def write_link_inputs(code_dir, output):
    code_dir = code_dir.resolve(strict=True)
    coverage = json.loads((code_dir / "coverage.json").read_text(encoding="utf-8"))
    if coverage["guest_sha256"] != EXECUTABLE_SHA or coverage["entry"] != 0x3AF0:
        raise ValueError("Generated sources do not target the fixed 1.3.34 executable")
    files = coverage["generated_sources"]
    if (not isinstance(files, list) or len(files) != len(set(files)) or "dispatch.c" not in files
            or any(not isinstance(name, str) or not SAFE_C_NAME.fullmatch(name) for name in files)):
        raise ValueError("Invalid generated source list")
    sources = []
    for name in files:
        path = code_dir / name
        if path.is_symlink() or not path.is_file():
            raise ValueError(f"Expected a regular AOT source file: {name}")
        sources.append({"path": str(path), "sha256": digest(path), "bytes": path.stat().st_size})
    dependencies = coverage.get("dependency_images", [])
    output.mkdir(parents=True, exist_ok=True)
    glue = output / "aot-dependency-images.c"
    glue_text = dependency_glue(dependencies)
    with glue.open("w", encoding="utf-8", newline="\n") as output_file:
        output_file.write(glue_text)
    sources.append({"path": str(glue), "sha256": digest(glue), "bytes": glue.stat().st_size})
    source_list = output / "aot-link-inputs.txt"
    with source_list.open("w", encoding="utf-8", newline="\n") as link_inputs:
        link_inputs.write("\n".join(f["path"] for f in sources) + "\n")
    receipt = {
        "guest_sha256": EXECUTABLE_SHA,
        "guest_entry": 0x3AF0,
        "coverage_sha256": digest(code_dir / "coverage.json"),
        "whole_input_scan": coverage.get("whole_input", False),
        "addresses_seen": coverage["addresses_seen"],
        "lowered": coverage["coverage"],
        "unresolved": coverage["unresolved"],
        "pending_targets": coverage["pending_targets"],
        "dependency_images": dependencies,
        "compiled_inputs": sources,
    }
    (output / "aot-link-inputs.json").write_text(json.dumps(receipt, indent=2) + "\n", encoding="utf-8")
    return source_list, receipt


def assert_link_inputs(receipt):
    for item in receipt["compiled_inputs"]:
        file = Path(item["path"])
        if file.stat().st_size != item["bytes"] or digest(file) != item["sha256"]:
            raise ValueError(f"AOT source changed while building: {file.name}")


def assert_native_dispatch(nm_output):
    names = {line.split()[-1] for line in nm_output.splitlines() if line.split()}
    expected = {
        "_ds_aot_dispatch", "_ds_aot_abi_version", "_ds_aot_guest_sha256",
        "_ds_aot_guest_image_base", "_ds_aot_dependency_images",
    }
    if not expected <= names:
        raise ValueError("Strict AOT dispatch or identity symbols missing from the native host")
    if any("arm_interpreter" in name or "Dynarmic" in name for name in names):
        raise ValueError("Interpreter or JIT symbols found in the strict AOT host")


def header_digests(path):
    # Git may check out the same header with CRLF on the Windows builder.
    normalized = path.read_bytes().replace(b"\r\n", b"\n")
    return {hashlib.sha256(data).hexdigest()
            for data in (normalized, normalized.replace(b"\n", b"\r\n"))}


def accept_precompiled_objects(directory, receipt, root, output):
    # Import lazily: the standalone compiler uses the source-list helpers above.
    from compile_aot_objects import OPTIMIZATION_LEVELS, TARGET, check_object, compile_flags

    manifest = json.loads((directory / "aot-objects.json").read_text(encoding="utf-8"))
    flags = manifest.get("flags")
    if (manifest.get("schema"), manifest.get("target")) != (1, TARGET) or flags not in [
        list(compile_flags(level)) for level in OPTIMIZATION_LEVELS
    ]:
        raise ValueError("AOT object set has the wrong target or compiler flags")
    expected = {
        "abi_sha256": header_digests(root / "src/cpu/aot_abi.h"),
        "helper_sha256": header_digests(root / "tools/ios-ci/guest_aot/native.h"),
        "coverage_sha256": {receipt["coverage_sha256"]},
    }
    if any(manifest.get(key) not in values for key, values in expected.items()):
        raise ValueError("AOT objects were compiled from a different ABI, header or coverage")
    objects = manifest["objects"]
    if len(objects) != len(receipt["compiled_inputs"]):
        raise ValueError("AOT object set is incomplete")
    added = []
    for obj, original in zip(objects, receipt["compiled_inputs"]):
        source = Path(original["path"])
        name = source.stem + ".o"
        path = directory / name
        if (obj["name"] != name or obj["source"] != source.name
                or obj["source_sha256"] != original["sha256"]
                or path.is_symlink() or not path.is_file()
                or obj["size"] != path.stat().st_size or obj["sha256"] != digest(path)):
            raise ValueError(f"AOT object disagrees with its source: {source.name}")
        check_object(path)
        added.append({"path": str(path.resolve()), "sha256": obj["sha256"], "bytes": obj["size"]})
    list_path = output / "aot-link-objects.txt"
    with list_path.open("w", encoding="utf-8", newline="\n") as links:
        links.write("\n".join(item["path"] for item in added) + "\n")
    receipt["cross_compiler"] = manifest["compiler"]
    receipt["cross_compiler_optimization"] = flags[-1]
    receipt["compiled_inputs"].extend(added)
    return list_path
