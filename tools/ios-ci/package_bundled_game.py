"""Assemble local iOS DATA and HD IPAs from the same Apple-built host."""
import argparse
from copy import copy
import hashlib
import json
from pathlib import Path, PurePosixPath
import plistlib
import re
import shutil
import stat
import tempfile
from zipfile import ZIP_STORED, ZipFile

from package_host import SETTINGS_PLIST, ICON_FILES, validate_icons

APP = "Payload/DSNoJITHost.app/"
BUNDLED = APP + "BundledGame/"
SCHEMA = 1
GAME_SHA = "1381cbd7de15bcaf8085edf8f191cc54261c00376087d4893ac62fb9b9f2da1c"
HD_TIER = "4"
INVENTORY_LIMIT = 16 * 1024 * 1024
BLOCK = 1024 * 1024


def checksum(reader, output=None, limit=None):
    """Hash over the exact copied stream."""
    hash_value = hashlib.sha256()
    size = 0
    while chunk := reader.read(BLOCK):
        size += len(chunk)
        if limit is not None and size > limit:
            raise ValueError("Resource exceeds its declared size")
        hash_value.update(chunk)
        if output is not None:
            output.write(chunk)
    return {"size": size, "sha256": hash_value.hexdigest()}


def file_record(path):
    with path.open("rb") as source:
        return checksum(source)


def write_json(path, value):
    with path.open("x", encoding="utf-8") as output:
        json.dump(value, output, indent=2)
        output.write("\n")


def regular(path):
    return stat.S_ISREG(path.lstat().st_mode)


def archive_index(archive):
    index = {}
    for entry in archive.infolist():
        name = entry.filename.casefold()
        if name in index:
            raise ValueError(f"Duplicate archive member: {entry.filename}")
        index[name] = entry
    return index


def exact_file(archive, name):
    entry = archive.getinfo(name)
    mode = stat.S_IFMT(entry.external_attr >> 16)
    if entry.is_dir() or mode not in (0, stat.S_IFREG):
        raise ValueError(f"Unsupported archive member: {name}")
    return entry


def read_bounded(archive, name):
    info = exact_file(archive, name)
    if info.file_size > INVENTORY_LIMIT:
        raise ValueError(f"Metadata is too large: {name}")
    return json.loads(archive.read(info))


def check_inventory(record, actual, name):
    if record.get("size") != actual["size"] or record.get("sha256") != actual["sha256"]:
        raise ValueError(f"SHA-256 or size mismatch: {name}")


def marker_member(archive, record, destination):
    name = record["path"]
    member = exact_file(archive, name)
    if record.get("size") != member.file_size:
        raise ValueError(f"Declared size differs from ZIP directory: {name}")
    with archive.open(member) as source, destination.open("xb") as output:
        actual = checksum(source, output, member.file_size)
    check_inventory(record, actual, name)
    return actual


def textures_inventory(prepared):
    records = prepared["textures"]
    if not isinstance(records, dict) or "PACK.json" not in records or len(records) < 2:
        raise ValueError("The 4× pack is incomplete")
    if any(name != "PACK.json" and not re.fullmatch(r"[0-9a-f]{8}\.png", name) for name in records):
        raise ValueError("Unexpected member name in the 4× pack")
    return records


def prepare(marker, destination):
    """Copy the same byte-verified base IPA and 4× texture set used on Android."""
    if destination.exists():
        raise ValueError("Prepared data output already exists")
    destination.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="ios-bundle-input-", dir=destination.parent) as work:
        stage = Path(work) / "result"
        textures = stage / "textures"
        textures.mkdir(parents=True)
        with ZipFile(marker) as archive:
            archive_index(archive)
            manifest = read_bounded(archive, "vandal.json")
            game = manifest["game"]
            if (
                manifest.get("schema") != 1
                or manifest.get("kind") != "deadspace-vandal-marker"
                or game.get("bundle_id") != "com.ea.deadspace.bv"
                or game.get("target_version") != "1.3.34"
                or game.get("ipa_sha256") != GAME_SHA
            ):
                raise ValueError("Expected the 1.3.34 marker used by Android DATA and HD")
            prefix = f"payload/texture-packs/{HD_TIER}/"
            rows = manifest["entries"]
            ipa_source = game["ipa_path"]
            if ipa_source != "payload/DeadSpace.ipa":
                raise ValueError("Unexpected original IPA member path")
            ipa, = [row for row in rows if row.get("role") == "ipa" and row.get("path") == ipa_source]
            base = marker_member(archive, ipa, stage / "DeadSpace.ipa")
            if base["sha256"] != GAME_SHA or base["size"] != game["ipa_size"]:
                raise ValueError("The embedded IPA differs from Android's base data")
            prepared = {"schema": SCHEMA, "game_version": "1.3.34", "ipa": base,
                        "texture_tier": HD_TIER, "textures": {}}
            for row in rows:
                name = row.get("path", "")
                if row.get("role") != "texture" or not name.startswith(prefix):
                    continue
                name = name.removeprefix(prefix)
                if name in prepared["textures"]:
                    raise ValueError(f"Duplicate texture member: {name}")
                if name != "PACK.json" and not re.fullmatch(r"[0-9a-f]{8}\.png", name):
                    raise ValueError(f"Unsupported texture member: {name}")
                prepared["textures"][name] = marker_member(archive, row, textures / name)
            textures_inventory(prepared)
        write_json(stage / "prepared.json", prepared)
        stage.rename(destination)
    return prepared


def verify_host(host, metadata, archive):
    if (
        metadata.get("bundled_game_schema") != SCHEMA
        or metadata.get("device_family") != [1, 2]
        or metadata.get("game_ipa_bundled") is not False
        or metadata.get("developer_signed") is not False
        or metadata.get("jit") is not False
        or not re.fullmatch(r"[0-9a-f]{40}", metadata.get("implementation_commit") or "")
    ):
        raise ValueError("Expected an unsigned universal host with bundled-game support")
    check_inventory({"sha256": metadata["sha256"], "size": metadata["file_bytes"]}, file_record(host), host.name)
    archive_index(archive)
    plist = plistlib.loads(archive.read(exact_file(archive, APP + "Info.plist")))
    executable = plist["CFBundleExecutable"]
    if (executable != PurePosixPath(executable).name or executable in ("", ".", "..")
        or not re.fullmatch(r"[A-Za-z0-9_.-]+", executable)):
        raise ValueError("Invalid host executable name")
    expected = {APP + path for path in (executable, "Info.plist", SETTINGS_PLIST, "host-resources.zip", *ICON_FILES)}
    if set(archive.namelist()) != expected:
        raise ValueError("Host IPA has unexpected members")
    for member in expected:
        exact_file(archive, member)
    def read_icon(name):
        entry = exact_file(archive, APP + name)
        if entry.file_size > 8 * 1024 * 1024:
            raise ValueError("Icon asset is too large")
        return archive.read(entry)
    validate_icons(plist, read_icon)
    if (
        plist.get("UIDeviceFamily") != [1, 2]
        or plist.get("CFBundleSupportedPlatforms") != ["iPhoneOS"]
        or plist.get("CFBundleIdentifier") != metadata["bundle_id"]
        or not plist.get("UIFileSharingEnabled")
        or not plist.get("LSSupportsOpeningDocumentsInPlace")
    ):
        raise ValueError("Host platform or Files support does not match the device manifest")
    if not re.fullmatch(r"[0-9]+(?:\.[0-9]+){1,3}", plist.get("CFBundleShortVersionString") or ""):
        raise ValueError("Invalid host release version")
    aot = metadata.get("aot")
    if ("cpu-aot-strict" in metadata.get("cpu_features", [])) != (aot is not None):
        raise ValueError("Strict AOT metadata and CPU feature disagree")
    if aot is not None:
        if (plist.get("DSLStrictAOT") is not True
                or aot.get("runtime_interpreter_fallback") is not False):
            raise ValueError("Strict AOT host must disable runtime interpreter fallback")
    return plist, expected


def copy_host_members(original, result):
    for info in original.infolist():
        with original.open(info) as source, result.open(copy(info), "w") as output:
            shutil.copyfileobj(source, output, BLOCK)


def verify_variant(path, host, host_members, prepared, edition):
    records = textures_inventory(prepared) if edition == "HD" else {}
    with ZipFile(path) as archive:
        archive_index(archive)
        payload = BUNDLED + "DeadSpace.ipa"
        expected = host_members | {payload, BUNDLED + "manifest.json"}
        expected |= {BUNDLED + "textures/" + name for name in records}
        if set(archive.namelist()) != expected:
            raise ValueError(f"Unexpected entries in {path.name}")
        for member in host_members:
            with host.open(member) as original, archive.open(exact_file(archive, member)) as packed:
                if checksum(original) != checksum(packed):
                    raise ValueError(f"Host member differs in {edition}: {member}")
        bundled = read_bounded(archive, BUNDLED + "manifest.json")
        if bundled != variant_manifest(prepared, edition):
            raise ValueError(f"Wrong data manifest in {edition}")
        with archive.open(exact_file(archive, payload)) as original:
            check_inventory(prepared["ipa"], checksum(original), payload)
        for name, record in records.items():
            member = BUNDLED + "textures/" + name
            with archive.open(exact_file(archive, member)) as texture:
                check_inventory(record, checksum(texture), member)
    return file_record(path)


def variant_manifest(prepared, edition):
    return {
        "schema": SCHEMA,
        "edition": edition,
        "game_version": "1.3.34",
        "ipa": prepared["ipa"],
        "texture_tier": HD_TIER if edition == "HD" else None,
        "textures": prepared["textures"] if edition == "HD" else {},
    }


def package(host, device_manifest, prepared_dir, destination):
    """Put the immutable data directly in the app bundle; no install-time copy."""
    if destination.exists():
        raise ValueError("IPA output directory already exists")
    with (prepared_dir / "prepared.json").open(encoding="utf-8") as source:
        prepared = json.load(source)
    if (
        prepared.get("schema") != SCHEMA
        or prepared.get("texture_tier") != HD_TIER
        or prepared["ipa"]["sha256"] != GAME_SHA
    ):
        raise ValueError("Wrong prepared game data")
    with device_manifest.open(encoding="utf-8") as source:
        metadata = json.load(source)

    destination.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="ios-bundle-output-", dir=destination.parent) as work:
        stage = Path(work) / "result"
        stage.mkdir()
        with ZipFile(host) as original:
            plist, expected = verify_host(host, metadata, original)
            receipts = {}
            for edition in ("DATA", "HD"):
                variant = f"AOT-{edition}" if metadata.get("aot") is not None else edition
                filename = f"DeadSpaceMobile-iOS-{variant}-{plist['CFBundleShortVersionString']}-unsigned.ipa"
                path = stage / filename
                game = prepared_dir / "DeadSpace.ipa"
                if not regular(game):
                    raise ValueError("Prepared game must be a regular file")
                with ZipFile(path, "x", compression=ZIP_STORED) as output:
                    copy_host_members(original, output)
                    output.write(game, BUNDLED + "DeadSpace.ipa")
                    bundle_info = variant_manifest(prepared, edition)
                    output.writestr(BUNDLED + "manifest.json", json.dumps(bundle_info, indent=2) + "\n")
                    for name in bundle_info["textures"]:
                        source = prepared_dir / "textures" / name
                        if not regular(source):
                            raise ValueError(f"Prepared texture must be a regular file: {name}")
                        output.write(source, BUNDLED + "textures/" + name)
                actual = verify_variant(path, original, expected, prepared, edition)
                receipts[edition] = {"name": filename, **actual, "texture_count": len(bundle_info["textures"])}
        receipt = {
            "status": "verified_unsigned_candidates",
            "implementation_commit": metadata["implementation_commit"],
            "bundle_id": metadata["bundle_id"],
            "bundle_version": plist["CFBundleVersion"],
            "minimum_ios": plist["MinimumOSVersion"],
            "device_family": [1, 2],
            "guest_ipa": prepared["ipa"],
            "HD_tier": HD_TIER,
            "artifacts": receipts,
        }
        if metadata.get("aot") is not None:
            receipt["aot"] = metadata["aot"]
        write_json(stage / "IOS-DATA-HD-VERIFIED.json", receipt)
        (stage / "SHA256SUMS.txt").write_text(
            "".join(f"{entry['sha256']}  {entry['name']}\n" for entry in receipts.values()),
            encoding="ascii",
        )
        stage.rename(destination)
    return receipt


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    stages = parser.add_subparsers(dest="stage", required=True)
    preparation = stages.add_parser("prepare")
    preparation.add_argument("--marker", type=Path, required=True)
    preparation.add_argument("--out", type=Path, required=True)
    packing = stages.add_parser("package")
    packing.add_argument("--host", type=Path, required=True)
    packing.add_argument("--host-manifest", type=Path, required=True)
    packing.add_argument("--prepared", type=Path, required=True)
    packing.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    if args.stage == "prepare":
        prepared = prepare(args.marker, args.out)
        result = {"ipa": prepared["ipa"], "HD_tier": HD_TIER,
                  "texture_members": len(prepared["textures"]), "output": str(args.out)}
    else:
        result = package(args.host, args.host_manifest, args.prepared, args.out)
    print(json.dumps(result, indent=2))


if __name__ == "__main__":
    main()
