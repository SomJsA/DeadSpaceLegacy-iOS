# This Source Code Form is subject to the Mozilla Public License, v. 2.0.
import struct
import tempfile
import unittest
from pathlib import Path
from zipfile import ZipFile

from prepare_aot_dylibs import describe_library, prepare, select_slice
from prepare_aot_input import MACH_HEADER, SECTION, SEGMENT, SYMBOL


def thin(subtype, commands=b"", count=0):
    return MACH_HEADER.pack(0xFEEDFACE, 12, subtype, 6, count, len(commands), 0) + commands


def fat(*slices):
    fat_header = bytes.fromhex("cafebabe") + struct.pack(">I", len(slices))
    offset = len(fat_header) + len(slices) * 20
    header = b""
    contents = b""
    for cpu, subtype, data in slices:
        header += struct.pack(">5I", cpu, subtype, offset, len(data), 0)
        contents += data
        offset += len(data)
    return fat_header + header + contents


def section(name, addr, size, offset, flags, stride=0):
    return SECTION.pack(name, b"__TEXT", addr, size, offset, 0, 0, 0, flags, 0, stride)


class GuestDylibInputTests(unittest.TestCase):
    def test_armv7_wins_and_armv6_is_supported(self):
        armv6 = thin(6)
        armv7 = thin(9)
        self.assertEqual(select_slice(armv6), (armv6, 6, 0))
        fat_binary = fat((12, 9, armv7), (12, 6, armv6))
        self.assertEqual(select_slice(fat_binary), (armv7, 9, 48))
        fat_binary = fat((12, 6, armv6), (12, 9, armv7))
        self.assertEqual(select_slice(fat_binary), (armv7, 9, 76))
        self.assertEqual(select_slice(fat_binary[:-1]), (armv6, 6, 48))
        with self.assertRaisesRegex(ValueError, "subtype does not match"):
            select_slice(fat((12, 9, armv6)))

    def test_slid_symbols_thumb_starts_and_file_offsets(self):
        payload = 512
        segment_size = SEGMENT.size + 3 * SECTION.size
        text = segment_size
        segment = SEGMENT.pack(1, text, b"__TEXT", 0x1000, 0x1000, 0, 1024, 5, 5, 3, 0)
        segment += section(b"__text", 0x1100, 8, payload, 0x80000400)
        segment += section(b"__thumb_stubs", 0x1110, 16, payload + 8, 0x80000408, 16)
        segment += section(b"__mod_init_func", 0x1120, 4, payload + 24, 0x9)
        symbols = SYMBOL.pack(1, 0x0F, 1, 0x8, 0x1100)
        strings = bytes((0,)) + b"thumb_entry" + bytes((0,))
        locations = struct.pack("<6I", 2, 24, payload + 28, 1, payload + 40, len(strings))
        starts_offset = payload + 40 + len(strings)
        starts = struct.pack("<4I", 0x26, 16, starts_offset, 3)
        exclusions = struct.pack("<4I", 0x29, 16, starts_offset + 3, 8)
        binary = thin(9, segment + locations + starts + exclusions, 4).ljust(payload, bytes((0,)))
        binary += bytes(24) + struct.pack("<I", 0x1101) + symbols + strings
        binary += bytes((0x81, 0x02, 0x00)) + struct.pack("<IHH", payload + 4, 2, 1)
        image = describe_library(binary, 0x30000000)
        self.assertEqual(image["load_address"], 0x30001000)
        self.assertIsNone(image["entry"])
        self.assertEqual(image["function_starts"], [0x30001101])
        self.assertEqual(image["initializers"], [{"address": 0x30001100, "isa": "thumb"}])
        self.assertEqual(image["isa_hints"], [{"address": 0x30001100, "modes": ["thumb"]}])
        self.assertEqual(image["symbol_hints"][0]["name"], "thumb_entry")
        self.assertEqual(image["data_in_code"], [{"file_offset": payload + 4, "size": 2, "kind": 1}])
        self.assertEqual(image["stub_sections"][0]["stride"], 16)
        self.assertEqual(image["stub_sections"][0]["vm_address"], 0x30001110)

    def test_unverified_library_leaves_no_output(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            archive = root / "host-resources.zip"
            with ZipFile(archive, "w") as zip_file:
                zip_file.writestr("touchHLE_dylibs/libsqlite3.dylib", thin(9))
            output = root / "inputs"
            with self.assertRaisesRegex(ValueError, "Guest library SHA-256 differs"):
                prepare(archive, output)
            self.assertFalse(output.exists())


if __name__ == "__main__":
    unittest.main()
