# This Source Code Form is subject to the Mozilla Public License, v. 2.0.
"""Check the carry input and flag output independently."""

import unittest

from capstone import CS_ARCH_ARM, CS_MODE_ARM, CS_MODE_THUMB, Cs
from integer_ops import emit_arithmetic, sets_flags


def decode(raw, thumb=False):
    decoder = Cs(CS_ARCH_ARM, CS_MODE_THUMB if thumb else CS_MODE_ARM)
    decoder.detail = True
    return next(decoder.disasm(bytes.fromhex(raw), 0x1000))


class CarryFlagTests(unittest.TestCase):
    def test_a32_adc_in_libgcc_preserves_nzcv_when_s_is_clear(self):
        # 0x30001420 in the fixed libgcc performs ADC between CMP and SUBHS.
        # ADC consumes the carry from CMP. SUBHS must see that same carry.
        adc = decode("0000a0e0")
        self.assertIsNone(sets_flags(adc, False))
        self.assertIn("aot_add(s, lhs, rhs.value, aot_c(s), 0)",
                      "\n".join(emit_arithmetic(adc, False, "adc")))

    def test_a32_s_controls_adc_sbc_and_rsc_flag_writes(self):
        for name, bare, with_s in (
            ("adc", "0000a0e0", "0000b0e0"),
            ("sbc", "0100c1e2", "0100d1e2"),
            ("rsc", "0000e010", "0000f010"),
        ):
            with self.subTest(name=name):
                for raw, expected in ((bare, None), (with_s, "1")):
                    instruction = decode(raw)
                    self.assertEqual(instruction.insn_name(), name)
                    self.assertEqual(sets_flags(instruction, False), expected)

    def test_thumb2_register_and_immediate_use_encoded_s_bit(self):
        for name, bare, with_s in (
            ("adc", "40eb0000", "50eb0000"),
            ("sbc", "60eb0000", "70eb0000"),
            ("adc", "40f10100", "50f10100"),
            ("sbc", "60f10100", "70f10100"),
        ):
            with self.subTest(name=name, encoding=bare):
                for raw, expected in ((bare, None), (with_s, "1")):
                    instruction = decode(raw, True)
                    self.assertEqual(instruction.insn_name(), name)
                    self.assertEqual(sets_flags(instruction, True), expected)

    def test_thumb16_uses_implicit_flags_outside_it(self):
        for raw in ("4041", "8041"):
            self.assertEqual(sets_flags(decode(raw, True), True), "!in_it")
        self.assertEqual(sets_flags(decode("0028", True), True), "1")
