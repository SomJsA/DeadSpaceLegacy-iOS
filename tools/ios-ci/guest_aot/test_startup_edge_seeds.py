"""Regression checks for consuming interpreter captures as AOT roots."""

import hashlib
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest

from startup_edge_seeds import (
    BATCH, CPU_ERROR, EDGE, EXTENDED_HEADER, FIRST_PRESENT, HEADER, WINDOW_LIMIT,
    read_capture, read_images, read_stage_map,
)


class StartupEdgeCaptureTests(unittest.TestCase):
    def setUp(self):
        directory = TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.launch = Path(directory.name) / "1796441595485-13713"
        self.launch.mkdir()
        (self.launch / "capture.txt").write_text(
            "started_unix_ms=1796441595485\npid=13713\n", encoding="utf-8",
        )
        self.capture = self.launch / "guest-startup-edges.bin"

    def test_v1_still_stops_at_first_present(self):
        content = HEADER + BATCH.pack(1, 1, FIRST_PRESENT) + EDGE.pack(0, 0, 0x1000)
        self.capture.write_bytes(content)
        targets, kinds, completion, digest = read_capture(self.capture)
        self.assertEqual(targets, {0x1000})
        self.assertEqual(kinds, {"entry": 1})
        self.assertEqual(completion, "first-present")
        self.assertEqual(digest, hashlib.sha256(content).hexdigest())

    def test_v2_keeps_closed_batches_and_excludes_partial_tail(self):
        complete = (
            EXTENDED_HEADER + BATCH.pack(0, 1, 0) + EDGE.pack(0, 0, 0x1000)
            + BATCH.pack(1, 0, FIRST_PRESENT) + BATCH.pack(8, 1, CPU_ERROR)
            + EDGE.pack(1, 0x1000, 0x2001)
        )
        self.capture.write_bytes(complete + BATCH.pack(9, 1, 0) + EDGE.pack(0, 0, 0x3000)[:7])
        details = {}
        targets, kinds, completion, _ = read_capture(
            self.capture, stages={"menu_visible": 6}, details=details,
        )
        self.assertEqual(targets, {0x1000, 0x2001})
        self.assertEqual(kinds, {"entry": 1, "transfer": 1})
        self.assertEqual(completion, "partial")
        self.assertEqual(details["last_frame"], 8)
        self.assertEqual(details["target_stages"][0x2001], "stage_boundary_uncertain")

        self.capture.write_bytes(complete + BATCH.pack(9, 0, WINDOW_LIMIT))
        self.assertEqual(read_capture(self.capture)[2], "window-limit")

    def test_v2_does_not_take_stage_or_mappings_from_another_launch(self):
        stages = self.launch / "stages.json"
        stages.write_text('{"capture":"1796441595485-13712","frames":{"menu_visible":6}}',
                          encoding="utf-8")
        with self.assertRaisesRegex(ValueError, "does not match the capture"):
            read_stage_map(stages, self.capture)

        log = self.launch / "host.log"
        log.write_text(
            '[IOSPerf] CAPTURE_BEGIN /Performance/1796441595485-13712\n'
            '[DSGuestEdge] image="Dead Space" base=0x3000 end=0x4000\n'
            '[IOSPerf] CAPTURE_BEGIN /Performance/1796441595485-13713\n'
            '[DSGuestEdge] image="Dead Space" base=0x1000 end=0x2000\n'
            '[IOSPerf] CAPTURE_BEGIN /Performance/1796441595485-13714\n'
            '[DSGuestEdge] image="Dead Space" base=0x5000 end=0x6000\n',
            encoding="utf-8",
        )
        self.assertEqual(read_images(log, self.launch.name), {"Dead Space": (0x1000, 0x2000)})
