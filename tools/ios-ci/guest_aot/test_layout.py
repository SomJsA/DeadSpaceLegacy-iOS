# This Source Code Form is subject to the Mozilla Public License, v. 2.0.
"""Check incremental AOT C shard reuse with synthetic ARM pages."""

import csv
import gzip
import hashlib
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

from translate import compile_manifest, page_groups, read_page_layout, render_pages
from translation_record import INDEX_NAME, RECORD_NAME, digest_file, read_record


class LayoutTest(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        self.manifest = self.root / "aot-input.json"
        self.pages = list(range(0x20, 0x60, 2))
        self.extra = 0x25
        start = self.pages[0] << 10
        code = bytearray(((self.pages[-1] << 10) - start) + 4)
        for page in [*self.pages, self.extra]:
            offset = (page << 10) - start
            code[offset:offset + 4] = bytes.fromhex("1eff2fe1")  # bx lr
        (self.root / "guest.bin").write_bytes(code)
        self.digest = hashlib.sha256(code).hexdigest()
        self.manifest.write_text(json.dumps({
            "executable": {"path": "guest.bin", "size": len(code), "sha256": self.digest},
            "image": {
                "entry": {"address": start, "isa": "arm"}, "load_address": start,
                "executable_sections": [{"name": "__text", "vm_address": start,
                                         "file_offset": 0, "size": len(code)}],
                "function_starts": [], "isa_hints": [],
            },
        }), encoding="utf-8")

    def compile(self, label, pages, previous=None):
        output = self.root / label
        report = compile_manifest(self.manifest, output, seeds=[page << 10 for page in pages],
                                  fixture=True, linear=True, page_shift=10, reuse_layout=previous)
        return output, report

    def read_layout(self, directory, page_shift=10, abi=2, digest=None):
        return read_page_layout(directory, page_shift=page_shift, abi=abi,
                                digest=self.digest if digest is None else digest)

    def test_inserted_page_keeps_previous_shards_byte_identical(self):
        baseline, before = self.compile("baseline", self.pages)
        regular, _ = self.compile("regular", [*self.pages, self.extra])
        next_build, after = self.compile("next", [*self.pages, self.extra], previous=baseline)
        self.assertEqual(after["generated_sources"], [*before["generated_sources"], "page-0025.c"])
        for name in before["generated_sources"][1:]:
            self.assertEqual((baseline / name).read_bytes(), (next_build / name).read_bytes())
        first_shard = before["generated_sources"][1]
        self.assertNotEqual((baseline / first_shard).read_bytes(), (regular / first_shard).read_bytes())
        self.assertEqual((regular / "dispatch.c").read_bytes(), (next_build / "dispatch.c").read_bytes())
        self.assertEqual(self.read_layout(next_build)["page-0025.c"], [self.extra])

    def test_translation_record_keeps_thumb_and_unsupported_cases_distinct(self):
        code = bytes.fromhex("1eff2fe1 00de")  # ARM bx lr, Thumb udf #0
        (self.root / "guest.bin").write_bytes(code)
        source = json.loads(self.manifest.read_text(encoding="utf-8"))
        pc = source["image"]["load_address"]
        source["executable"].update(size=len(code), sha256=hashlib.sha256(code).hexdigest())
        source["image"]["executable_sections"][0]["size"] = len(code)
        self.manifest.write_text(json.dumps(source), encoding="utf-8")
        out = self.root / "recorded"
        report = compile_manifest(self.manifest, out, seeds=(pc + 5,), fixture=True)
        metadata = json.loads((out / RECORD_NAME).read_bytes())
        with gzip.open(out / INDEX_NAME, mode="rt", encoding="utf-8", newline="") as stream:
            rows = list(csv.DictReader(stream, delimiter="\t"))
        self.assertEqual([(row["image_offset"], row["isa"], row["status"])
                          for row in rows], [("0x0", "arm", "lowered"),
                                              ("0x4", "thumb", "unsupported_case")])
        self.assertNotIn(INDEX_NAME, report["generated_sources"])
        self.assertEqual(metadata["coverage_sha256"], digest_file(out / "coverage.json"))
        self.assertEqual(metadata["images"][0]["dispatch_case_counts"]["thumb"],
                         {"lowered": 0, "unsupported_case": 1})

    def test_history_dedupes_runs_and_provenance_verifies_shards(self):
        history = self.root / "translation-history"
        for label in ("first", "second"):
            output = self.root / label
            report = compile_manifest(self.manifest, output, fixture=True, translation_history=history)
        coverage_sha256 = digest_file(output / "coverage.json")
        files = [output / name for name in report["generated_sources"]]
        sources = lambda: [{"path": str(path), "bytes": path.stat().st_size, "sha256": digest_file(path)}
                           for path in files]
        record = read_record(output, coverage_sha256, sources())
        self.assertEqual(list(history.iterdir()), [history / record["record_sha256"]])
        self.assertEqual(read_record(history / record["record_sha256"], coverage_sha256), record)
        self.assertEqual((self.root / "first" / INDEX_NAME).read_bytes(), (output / INDEX_NAME).read_bytes())
        with files[-1].open("ab") as source:
            source.write(b"/* modified */\n")
        with self.assertRaisesRegex(ValueError, "generated source shards"):
            read_record(output, coverage_sha256, sources())
        with (output / INDEX_NAME).open("ab") as index:
            index.write(b"extra")
        with self.assertRaisesRegex(ValueError, "instruction index"):
            read_record(output, coverage_sha256)

    def test_record_checksums_the_manifest_that_was_read(self):
        original = digest_file(self.manifest)

        def render_then_change_input(*args, **kwargs):
            names = render_pages(*args, **kwargs)
            self.manifest.write_bytes(b"{}\n")
            return names

        out = self.root / "snapshot"
        with patch("translate.render_pages", side_effect=render_then_change_input):
            compile_manifest(self.manifest, out, fixture=True)
        record = json.loads((out / RECORD_NAME).read_bytes())
        self.assertEqual(record["images"][0]["input_manifest_sha256"], original)
        self.assertNotEqual(digest_file(self.manifest), original)

    def test_collision_after_removing_a_previous_first_page(self):
        previous = {"page-0025.c": [0x27]}
        self.assertEqual(list(page_groups([0x25, 0x27], previous)),
                         [("page-0025.c", [0x27]), ("page-0025-1.c", [0x25])])

    def test_wrong_abi_page_shift_or_input_is_rejected(self):
        previous, _ = self.compile("previous", self.pages[:2])
        with self.assertRaisesRegex(ValueError, "different AOT ABI"):
            self.read_layout(previous, abi=1)
        with self.assertRaisesRegex(ValueError, "different page shift"):
            self.read_layout(previous, page_shift=12)
        with self.assertRaisesRegex(ValueError, "different guest image"):
            self.read_layout(previous, digest="0" * 64)

    def test_escaping_source_and_duplicate_page_are_rejected(self):
        previous, report = self.compile("previous", self.pages[:2])
        source_name = report["generated_sources"][1]
        manifest = previous / "coverage.json"
        report["generated_sources"].append("../page-0025.c")
        manifest.write_text(json.dumps(report), encoding="utf-8")
        with self.assertRaisesRegex(ValueError, "source names"):
            self.read_layout(previous)
        report["generated_sources"][-1] = "page-0025.c"
        manifest.write_text(json.dumps(report), encoding="utf-8")
        (previous / "page-0025.c").write_bytes((previous / source_name).read_bytes())
        with self.assertRaisesRegex(ValueError, "repeated page"):
            self.read_layout(previous)


if __name__ == "__main__":
    unittest.main()
