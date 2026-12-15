"""Shared helpers for the fixture build scripts (run inside WSL as root)."""
from __future__ import annotations

import contextlib
import hashlib
import json
import os
import subprocess
import sys
import time
from pathlib import Path

LOCALE_ENV = {**os.environ, "LC_ALL": "C.UTF-8", "LANG": "C.UTF-8",
              "MTOOLS_SKIP_CHECK": "1", "SOURCE_DATE_EPOCH": "1704067200"}


def log(msg: str) -> None:
    print(f"[fixtures] {msg}", file=sys.stderr, flush=True)


def run(cmd, *, input=None, capture=False, check=True, env=None):
    """subprocess.run with readable failures; cmd is a list of str."""
    cmd = [str(c) for c in cmd]
    res = subprocess.run(cmd, input=input, capture_output=True, env=env or LOCALE_ENV)
    if check and res.returncode != 0:
        raise RuntimeError(
            f"command failed ({res.returncode}): {' '.join(cmd)}\n"
            f"{res.stdout.decode(errors='replace')}\n{res.stderr.decode(errors='replace')}")
    return res.stdout if capture else res


def sha256_bytes(b: bytes) -> str:
    return hashlib.sha256(b).hexdigest()


def sha256_file(p) -> str:
    h = hashlib.sha256()
    with open(p, "rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


@contextlib.contextmanager
def mounted(fs: str, image: Path, mountpoint: Path):
    """Mount an exFAT (kernel, loop) or NTFS (ntfs-3g) image file read-write.

    Always syncs and unmounts, so a failing build never leaves a mount or a
    loop device behind.
    """
    mountpoint.mkdir(parents=True, exist_ok=True)
    if fs == "exfat":
        run(["mount", "-t", "exfat", "-o", "loop,iocharset=utf8", image, mountpoint])
    elif fs == "ntfs":
        run(["ntfs-3g", "-o", "big_writes,noatime,windows_names", image, mountpoint])
    else:
        raise ValueError(fs)
    try:
        yield mountpoint
    finally:
        os.sync()
        for attempt in range(5):
            r = run(["umount", mountpoint], check=False)
            if r.returncode == 0:
                break
            time.sleep(1)
        else:
            run(["umount", "-l", mountpoint], check=False)
        os.sync()


def splice(volume: Path, disk: Path, offset: int) -> None:
    """Copy a standalone volume image into a disk image at a byte offset."""
    with open(volume, "rb") as src, open(disk, "r+b") as dst:
        dst.seek(offset)
        while chunk := src.read(1 << 22):
            dst.write(chunk)


def write_manifest(path: Path, manifest: dict) -> None:
    order = ["image", "derived_from", "corruption", "size", "partition_table",
             "volumes", "files", "carve"]
    out = {k: manifest[k] for k in order if k in manifest}
    out.update({k: v for k, v in manifest.items() if k not in out})
    path.write_text(json.dumps(out, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")


def partition_volumes(disk: Path) -> list[dict]:
    """Volumes (non-container partitions) of a disk image via sfdisk -J."""
    out = run(["sfdisk", "-J", disk], capture=True)
    table = json.loads(out)["partitiontable"]
    vols = []
    for p in table["partitions"]:
        ptype = str(p["type"]).lower()
        if ptype in ("5", "f", "85"):  # extended containers
            continue
        vols.append({"offset": p["start"] * 512, "len": p["size"] * 512})
    return vols
