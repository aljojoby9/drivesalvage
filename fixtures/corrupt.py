#!/usr/bin/env python3
"""Derive deliberately corrupted images from the clean ones.

Each variant damages exactly one structure that has an on-disk redundancy (backup boot
sector, second FAT, $MFTMirr, backup GPT) or that the scanner must work around (wiped
partition table), so every file stays recoverable and keeps its manifest expectation.

Usage: corrupt.py <images_dir>
"""
from __future__ import annotations

import json
import random
import shutil
import struct
import sys
from pathlib import Path

SECTOR = 512


def garbage(seed: str, n: int) -> bytes:
    return random.Random(seed).randbytes(n)


def patch(img: Path, offset: int, data: bytes) -> None:
    with open(img, "r+b") as f:
        f.seek(offset)
        f.write(data)


def read(img: Path, offset: int, n: int) -> bytes:
    with open(img, "rb") as f:
        f.seek(offset)
        return f.read(n)


def vol(manifest: dict, index: int = 0) -> dict:
    return manifest["volumes"][index]


# ------------------------------------------------------------------ damage kinds
def zero_vbr(img: Path, m: dict) -> str:
    patch(img, vol(m)["offset"], bytes(SECTOR))
    return "primary boot sector of the volume zeroed (backup intact)"


def fat1_garbage(img: Path, m: dict) -> str:
    base = vol(m)["offset"]
    bpb = read(img, base, SECTOR)
    bps, reserved = struct.unpack_from("<H", bpb, 11)[0], struct.unpack_from("<H", bpb, 14)[0]
    fat_sectors = struct.unpack_from("<I", bpb, 36)[0]
    length = fat_sectors * bps
    patch(img, base + reserved * bps, garbage(img.name, length))
    return f"FAT #1 ({length} bytes) overwritten with random data (FAT #2 intact)"


def mbr_zeroed(img: Path, m: dict) -> str:
    patch(img, 0, bytes(SECTOR))
    return "partition table sector (LBA 0) zeroed; volumes must be found by signature scan"


def primary_gpt_zeroed(img: Path, m: dict) -> str:
    patch(img, SECTOR, bytes(33 * SECTOR))
    return "primary GPT header and entry array (LBA 1-33) zeroed; backup GPT intact"


def boot_garbage(img: Path, m: dict) -> str:
    patch(img, vol(m)["offset"], garbage(img.name, 446))
    return "first 446 bytes of the boot sector randomised (BPB destroyed, FAT32 backup at sector 6 intact)"


def mft0_garbage(img: Path, m: dict) -> str:
    base = vol(m)["offset"]
    boot = read(img, base, SECTOR)
    bps = struct.unpack_from("<H", boot, 11)[0]
    cluster = bps * boot[13]
    mft_lcn = struct.unpack_from("<Q", boot, 48)[0]
    raw = struct.unpack_from("<b", boot, 64)[0]
    record = raw * cluster if raw > 0 else 1 << -raw
    patch(img, base + mft_lcn * cluster, garbage(img.name, record))
    return "MFT record 0 ($MFT) overwritten with random data ($MFTMirr intact)"


VARIANTS = [
    ("fat32_mbr", "boot_zeroed", zero_vbr),
    ("fat32_mbr", "fat1_garbage", fat1_garbage),
    ("fat32_mbr", "mbr_zeroed", mbr_zeroed),
    ("fat32_superfloppy", "boot_garbage", boot_garbage),
    ("exfat_mbr", "boot_zeroed", zero_vbr),
    ("exfat_mbr", "mbr_zeroed", mbr_zeroed),
    ("exfat_gpt", "primary_gpt_zeroed", primary_gpt_zeroed),
    ("ntfs_mbr", "boot_zeroed", zero_vbr),
    ("ntfs_mbr", "mft0_garbage", mft0_garbage),
    ("ntfs_mbr", "mbr_zeroed", mbr_zeroed),
]


def main(images: Path) -> None:
    for base, kind, damage in VARIANTS:
        src_img, src_manifest = images / f"{base}.img", images / f"{base}.manifest.json"
        name = f"{base}__{kind}"
        dst_img = images / f"{name}.img"
        shutil.copyfile(src_img, dst_img)
        manifest = json.loads(src_manifest.read_text(encoding="utf-8"))
        manifest.update(image=dst_img.name, derived_from=src_img.name, corruption=damage(dst_img, manifest))
        (images / f"{name}.manifest.json").write_text(
            json.dumps(manifest, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
        print(f"[fixtures] {name}: {manifest['corruption']}")


if __name__ == "__main__":
    main(Path(sys.argv[1]))
