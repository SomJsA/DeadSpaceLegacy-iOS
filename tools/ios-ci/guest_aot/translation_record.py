# This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0.
"""Retain a backend-neutral inventory of the dispatch entries emitted by AOT."""
from __future__ import annotations

import csv
import gzip
import hashlib
import io
import json
import os
from pathlib import Path
from shutil import copyfile
from tempfile import TemporaryDirectory

RECORD_NAME = "translation-record.json"
INDEX_NAME = "translation-instructions.tsv.gz"
COLUMNS = (
    "image", "guest_pc", "image_offset", "isa", "size", "mnemonic", "status", "source_shard",
)


def digest_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def read_record(directory: Path, coverage_sha256: str, sources=None) -> dict | None:
    """Return a compact binding for link/object receipts, accepting legacy trees."""
    record_path = directory / RECORD_NAME
    index_path = directory / INDEX_NAME
    if not any(path.exists() or path.is_symlink() for path in (record_path, index_path)):
        return None
    if any(path.is_symlink() or not path.is_file() for path in (record_path, index_path)):
        raise ValueError("incomplete AOT translation record")
    content = record_path.read_bytes()
    record = json.loads(content)
    index = record["instruction_index"]
    if (record["schema"] != 1 or record["stage"] != "generated"
            or record["coverage_sha256"] != coverage_sha256
            or index["file"] != INDEX_NAME or index["bytes"] != index_path.stat().st_size
            or index["sha256"] != digest_file(index_path)):
        raise ValueError("AOT translation record does not match its coverage or instruction index")
    if sources is not None:
        declared = {row["name"]: (row["sha256"], row["bytes"]) for row in record["source_shards"]}
        actual = {Path(row["path"]).name: (row["sha256"], row["bytes"]) for row in sources}
        if len(declared) != len(record["source_shards"]) or declared != actual:
            raise ValueError("AOT translation record does not match its generated source shards")
    return {
        "schema": record["schema"],
        "record_sha256": hashlib.sha256(content).hexdigest(),
        "instruction_index_sha256": index["sha256"],
    }


def retain_record(source: Path, history: Path, coverage_sha256: str) -> None:
    binding = read_record(source, coverage_sha256)
    history.mkdir(parents=True, exist_ok=True)
    final = history / binding["record_sha256"]
    if final.exists():
        if read_record(final, coverage_sha256) != binding:
            raise ValueError(f"existing AOT translation history record differs: {final}")
        return
    with TemporaryDirectory(prefix=".translation-", dir=history) as staging:
        pending = Path(staging) / "record"
        pending.mkdir()
        for name in (RECORD_NAME, INDEX_NAME):
            copyfile(source / name, pending / name)
        try:
            pending.rename(final)
        except OSError:
            # Another generator may have published this exact record first.
            if not final.is_dir() or read_record(final, coverage_sha256) != binding:
                raise


def write_record(output, batches, shards, sources, options, coverage_text, history=None):
    coverage_sha256 = hashlib.sha256(coverage_text.encode("utf-8")).hexdigest()
    images = []
    rows = 0
    with TemporaryDirectory(prefix=".translation-", dir=output) as staging:
        staged = Path(staging)
        index_path = staged / INDEX_NAME
        with index_path.open("wb") as sink:
            with gzip.GzipFile(filename="", fileobj=sink, mode="wb", mtime=0) as packed:
                with io.TextIOWrapper(packed, encoding="utf-8", newline="") as stream:
                    index = csv.writer(stream, delimiter="\t", lineterminator="\n")
                    index.writerow(COLUMNS)
                    for name, manifest_sha256, image, instructions, image_sha256 in batches:
                        base = image["load_address"]
                        counts = {mode: {"lowered": 0, "unsupported_case": 0}
                                  for mode in ("arm", "thumb")}
                        for page in sorted(instructions):
                            for insn in sorted(instructions[page], key=lambda item: item.key):
                                isa = "thumb" if insn.key & 1 else "arm"
                                status = "unsupported_case" if insn.statements is None else "lowered"
                                index.writerow((name, f"0x{insn.pc:08x}", hex(insn.pc - base),
                                                isa, insn.size, insn.mnemonic, status, shards[page]))
                                counts[isa][status] += 1
                                rows += 1
                        images.append({
                            "name": name, "image_sha256": image_sha256,
                            "input_manifest_sha256": manifest_sha256, "image_base": base,
                            "executable_sections": image["executable_sections"],
                            "dispatch_case_counts": counts,
                        })
        record = {
            "schema": 1, "stage": "generated", "guest_isa": "armv7-little-endian",
            "emitter": "c", "coverage_sha256": coverage_sha256,
            "options": options, "images": images, "source_shards": sources,
            "instruction_index": {
                "file": INDEX_NAME, "sha256": digest_file(index_path),
                "bytes": index_path.stat().st_size, "rows": rows, "columns": list(COLUMNS),
            },
        }
        (staged / RECORD_NAME).write_bytes((json.dumps(record, indent=2) + "\n").encode("utf-8"))
        if history is not None:
            retain_record(staged, history, coverage_sha256)
        for name in (INDEX_NAME, RECORD_NAME):
            os.replace(staged / name, output / name)
