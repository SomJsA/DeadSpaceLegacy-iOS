"""Verify exact resource selection and rejection before publishing candidates."""
import hashlib
import json
from pathlib import Path
import plistlib
import tempfile
import unittest
from unittest.mock import patch
from zipfile import ZipFile, ZipInfo

import package_bundled_game as bundles
from package_host import SETTINGS_PLIST, bundle_metadata, ICON_SPECS, ICON_FILES, validate_icons
import struct


def record(content):
    return {"size": len(content), "sha256": hashlib.sha256(content).hexdigest()}


class BundledGameTest(unittest.TestCase):
    def setup_inputs(self, root):
        game = b"test guest data"
        textures = {"PACK.json": b"{}", "8472ab19.png": b"texture data"}
        ipa_path = "payload/DeadSpace.ipa"
        texture_base = "payload/texture-packs/4/"
        manifest = {
            "schema": 1,
            "kind": "deadspace-vandal-marker",
            "game": {"bundle_id": "com.ea.deadspace.bv", "target_version": "1.3.34", "ipa_path": ipa_path,
                     "ipa_sha256": record(game)["sha256"], "ipa_size": len(game)},
            "entries": [{"role": "ipa", "path": ipa_path, **record(game)}] + [
                {"role": "texture", "path": texture_base + name, **record(content)}
                for name, content in textures.items()
            ],
        }
        marker = root / "fixture.marker"
        with ZipFile(marker, "x") as archive:
            archive.writestr("vandal.json", json.dumps(manifest))
            archive.writestr(ipa_path, game)
            for name, content in textures.items():
                archive.writestr(texture_base + name, content)

        host = root / "host.ipa"
        info, _ = bundle_metadata(device_family="universal")
        name = bundles.APP + info["CFBundleExecutable"]
        with ZipFile(host, "x") as archive:
            executable = ZipInfo(name)
            executable.create_system = 3
            executable.external_attr = 0o100755 << 16
            archive.writestr(executable, b"fake runtime")
            archive.writestr(bundles.APP + "Info.plist", plistlib.dumps(info))
            archive.writestr(bundles.APP + SETTINGS_PLIST, b"fake settings")
            archive.writestr(bundles.APP + "host-resources.zip", b"fake resources")
            archive.writestr(bundles.APP + "Assets.car", bytes(4096))
            for *_, px, icon in ICON_SPECS:
                archive.writestr(bundles.APP + icon, b'\x89PNG\r\n\x1a\n\0\0\0\rIHDR'
                                 + struct.pack('>II',px,px) + b'\x08\x02')
        metadata = root / "device-manifest.json"
        metadata.write_text(json.dumps({
            "bundled_game_schema": 1, "device_family": [1, 2], "game_ipa_bundled": False,
            "developer_signed": False, "jit": False, "implementation_commit": "a" * 40,
            "bundle_id": info["CFBundleIdentifier"], "sha256": record(host.read_bytes())["sha256"],
            "file_bytes": host.stat().st_size,
        }), encoding="utf-8")
        return game, textures, marker, host, metadata, name

    def test_both_variants_preserve_the_same_host_and_guest_bytes(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            game, textures, marker, host, metadata, executable = self.setup_inputs(root)
            prepared = root / "data"
            output = root / "delivery"
            with patch.object(bundles, "GAME_SHA", record(game)["sha256"]):
                bundles.prepare(marker, prepared)
                report = bundles.package(host, metadata, prepared, output)
            self.assertEqual(report["guest_ipa"], record(game))
            for edition, inventory in [("DATA", {}), ("HD", textures)]:
                with ZipFile(output / report["artifacts"][edition]["name"]) as app:
                    info = plistlib.loads(app.read(bundles.APP + "Info.plist"))
                    self.assertIs(info["CADisableMinimumFrameDurationOnPhone"], True)
                    validate_icons(info, lambda name: app.read(bundles.APP + name))
                    with self.assertRaises(ValueError):
                        validate_icons(info, lambda name: b'wrong-size')
                    with self.assertRaises(ValueError):
                        validate_icons({}, lambda name: b'')
                    self.assertEqual(app.read(bundles.BUNDLED + "DeadSpace.ipa"), game)
                    self.assertEqual(app.getinfo(executable).external_attr >> 16, 0o100755)
                    self.assertEqual({
                        name.removeprefix(bundles.BUNDLED + "textures/"): app.read(name)
                        for name in app.namelist()
                        if name.startswith(bundles.BUNDLED + "textures/")
                    }, inventory)

    def test_rejects_a_changed_payload_without_publishing_either_candidate(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            game, _, marker, host, metadata, _ = self.setup_inputs(root)
            prepared = root / "data"
            output = root / "delivery"
            with patch.object(bundles, "GAME_SHA", record(game)["sha256"]):
                bundles.prepare(marker, prepared)
                (prepared / "DeadSpace.ipa").write_bytes(b"x" + game[1:])
                with self.assertRaisesRegex(ValueError, "SHA-256 or size mismatch"):
                    bundles.package(host, metadata, prepared, output)
                self.assertFalse(output.exists())

    def test_rejects_an_older_host_without_bundled_game_support(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            game, _, marker, host, metadata, _ = self.setup_inputs(root)
            prepared = root / "data"
            output = root / "delivery"
            record_value = json.loads(metadata.read_bytes())
            record_value.pop("bundled_game_schema")
            metadata.write_text(json.dumps(record_value), encoding="utf-8")
            with patch.object(bundles, "GAME_SHA", record(game)["sha256"]):
                bundles.prepare(marker, prepared)
                with self.assertRaisesRegex(ValueError, "bundled-game support"):
                    bundles.package(host, metadata, prepared, output)
                self.assertFalse(output.exists())


if __name__ == "__main__":
    unittest.main()
