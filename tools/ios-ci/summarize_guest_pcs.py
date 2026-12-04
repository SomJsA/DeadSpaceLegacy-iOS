"""Rank sampled ARM and Thumb addresses from a local performance capture."""

import argparse
from collections import Counter
import json
from pathlib import Path
import struct


def summarize(path: Path, first_frame: int, last_frame: int, limit: int) -> dict:
    addresses: Counter[int] = Counter()
    accepted_frames = []
    dropped = 0
    incomplete_tail = False
    with path.open("rb") as file:
        if file.read(8) != b"DSPC\x01\x00\x00\x00":
            raise ValueError("Unsupported guest PC trace header")
        while header := file.read(16):
            if len(header) != 16:
                incomplete_tail = True
                break
            frame, count, lost = struct.unpack("<QII", header)
            if count > 65_536:
                raise ValueError(f"Invalid sample count for frame {frame}: {count}")
            payload = file.read(count * 4)
            if len(payload) != count * 4:
                incomplete_tail = True
                break
            if first_frame <= frame <= last_frame:
                accepted_frames.append(frame)
                dropped += lost
                addresses.update(address for (address,) in struct.iter_unpack("<I", payload))

    sampled = addresses.total()
    page_samples: Counter[tuple[int, str]] = Counter()
    for address, count in addresses.items():
        page_samples[(address & ~0xFFF, "Thumb" if address & 1 else "ARM")] += count
    return {
        "sampled_instruction_addresses": sampled,
        "dropped": dropped,
        "sample_windows": len(accepted_frames),
        "first_batch_end_frame": min(accepted_frames, default=None),
        "last_batch_end_frame": max(accepted_frames, default=None),
        "incomplete_tail": incomplete_tail,
        "top_pc": [
            {
                "pc": f"0x{address & ~1:08x}",
                "isa": "Thumb" if address & 1 else "ARM",
                "samples": count,
                "share": count / sampled,
            }
            for address, count in addresses.most_common(limit)
        ],
        "top_pages": [
            {"base": f"0x{address:08x}", "isa": isa, "samples": count, "share": count / sampled}
            for (address, isa), count in page_samples.most_common(limit)
        ],
    }


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("trace", type=Path)
    parser.add_argument("--first-frame", type=int, default=0, help="First included batch end frame")
    parser.add_argument("--last-frame", type=int, default=2**64 - 1, help="Last included batch end frame")
    parser.add_argument("--limit", type=int, default=32)
    options = parser.parse_args()
    if not 0 <= options.first_frame <= options.last_frame or options.limit <= 0:
        parser.error("Expected an ordered non-negative frame range and a positive limit")
    print(json.dumps(summarize(options.trace, options.first_frame, options.last_frame, options.limit), indent=2))
