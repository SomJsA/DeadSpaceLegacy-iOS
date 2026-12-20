# This Source Code Form is subject to the Mozilla Public License, v. 2.0.
"""Contract tests for opt-in grouped ARM transfers, without the guest game."""

import re
import unittest
from unittest.mock import patch
from pathlib import Path

from capstone import Cs, CS_ARCH_ARM, CS_MODE_ARM

import float_ops
import translate


class GroupedTransfers(unittest.TestCase):
    def setUp(self):
        self.arm = Cs(CS_ARCH_ARM, CS_MODE_ARM)
        self.arm.detail = True

    def instruction(self, pc, word):
        return next(self.arm.disasm(word.to_bytes(4, "little"), pc, count=1))

    def test_one_callback_per_measured_instruction_with_scalar_fallback(self):
        self.assertEqual(len(float_ops._COMBAT_TRANSFERS), 138)
        solver = [pc for pc in float_ops._COMBAT_TRANSFERS if 0x370d34 <= pc < 0x3720ac]
        self.assertEqual(len(solver), 84)
        for pc, word in float_ops._COMBAT_TRANSFERS.items():
            with self.subTest(pc=hex(pc)):
                insn = self.instruction(pc, word)
                old = float_ops.lower(insn, False)
                new = float_ops.lower(insn, False, group_combat=True)
                self.assertIsNotNone(old)
                self.assertEqual(new[:2], old[:2])
                self.assertIn("s->memory, fp_address,", new[2])
                width = int(re.search(r", (\d+)u\)\) \{$", new[2]).group(1))
                count = sum("return DS_AOT_MEMORY_FAULT;" in line for line in old)
                self.assertEqual(width, 4 * count)
                self.assertIn("s->read" if "aot_read" in "\n".join(old) else "s->write", new[2])
                end = new.index("}", 3)
                self.assertEqual(new[:2] + new[3:end] + new[end + 1:], old)
                self.assertFalse(any("s->regs[" in line for line in new[3:end]))

    def test_mode_address_and_word_must_match(self):
        for pc, word in float_ops._COMBAT_TRANSFERS.items():
            self.assertFalse(float_ops._combat_transfer(self.instruction(pc, word), True))
            self.assertFalse(float_ops._combat_transfer(self.instruction(0x1000, word), False))
            self.assertFalse(float_ops._combat_transfer(self.instruction(pc, 0xe1a00000), False))

    def test_unexpected_register_lists_remain_scalar(self):
        for regs in ([], [2], [0, 2], [1, 1], [2, 1], [63, 64], [-1, 0], [0, 1, 2]):
            for load in (True, False):
                self.assertEqual(float_ops.transfer_words(regs, "ptr", load, grouped=True),
                                 float_ops.transfer_words(regs, "ptr", load))

    def test_fixture_or_wrong_image_rejected_before_recovery(self):
        image = {"entry": {"address": 0x1000, "isa": "arm"}}
        for fixture, linear, digest in ((True, True, float_ops.COMBAT_GUEST_SHA256),
                                        (False, False, float_ops.COMBAT_GUEST_SHA256),
                                        (False, True, "0" * 64)):
            with patch.object(translate, "load_verified_input", return_value=(image, b"", digest, "")), \
                    patch.object(translate, "Compiler"), patch.object(translate, "roots_for"):
                with self.assertRaisesRegex(ValueError, "require the verified"):
                    translate.compile_manifest(Path("unused"), Path("unused"), fixture=fixture,
                                               linear=linear, group_combat_transfers=True)


if __name__ == "__main__":
    unittest.main()
