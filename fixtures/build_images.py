#!/usr/bin/env python3
"""Build the clean filesystem disk images and their manifests.

Runs inside WSL as root (needs mkfs.*, mtools, mount, sfdisk/sgdisk).
Usage: build_images.py <work_dir> [image_name ...]
Output: <work_dir>/images/<name>.img + <name>.manifest.json
"""
from __future__ import annotations

import os
import shutil
import sys
import zlib
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import fslib
from common import (log, mounted, partition_volumes, run, sha256_file, splice,
                    write_manifest)
from content import (Entry, Profile, build_entries, frag_entries, GAP_CLUSTERS,
                     FRAG_A_CLUSTERS, FRAG_B_CLUSTERS, FRAG_C_CLUSTERS)

MiB = 1 << 20
FS_NAME = {"fat12": "Fat12", "fat16": "Fat16", "fat32": "Fat32", "exfat": "ExFat", "ntfs": "Ntfs"}


# ----------------------------------------------------------------- formatting
def volid(name: str) -> str:
    return f"{zlib.crc32(name.encode()):08x}"


def mkfs(p: Profile, vol: Path, size: int, label: str, hidden_sectors: int) -> None:
    if vol.exists():
        vol.unlink()
    with open(vol, "wb") as f:
        f.truncate(size)
    if p.fs.startswith("fat"):
        bits = p.fs[3:]
        cmd = ["mkfs.vfat", "-F", bits, "-s", p.cluster // 512, "-n", label,
               "-i", volid(p.name), "-h", hidden_sectors]
        if p.fs == "fat12":  # standard 1.44 MB floppy geometry
            cmd += ["-r", 224, "-f", 2, "-g", "2/18", "-M", "0xF0", "-D", 0]
        run(cmd + [vol])
    elif p.fs == "exfat":
        run(["mkfs.exfat", "-L", label, "-c", p.cluster, vol])
    elif p.fs == "ntfs":
        run(["mkfs.ntfs", "-F", "-Q", "-L", label, "-c", p.cluster,
             "-p", hidden_sectors, vol])


# ---------------------------------------------------------------- populating
def mtools(img: Path, tool: str, *args):
    return run([tool, "-i", img, *args])


def fat_mkdirs(img: Path, dirs: set[str]):
    for d in sorted(dirs, key=lambda x: (x.count("/"), x)):
        mtools(img, "mmd", f"::{d}")


def fat_put(img: Path, stage: Path, e: Entry):
    # -m keeps the staged mtime; -D a auto-renames colliding 8.3 aliases
    mtools(img, "mcopy", "-m", "-D", "a", stage / e.path, f"::{e.path}")


def interleave_write(mnt: Path, stage: Path, entries: list[Entry], chunk: int):
    """Write several files in lock-step, fsync'ing each chunk, so the
    allocator is forced to interleave their clusters (=> fragmentation)."""
    handles = []
    try:
        for e in entries:
            dst = mnt / e.path
            dst.parent.mkdir(parents=True, exist_ok=True)
            handles.append((os.open(dst, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o644),
                            open(stage / e.path, "rb")))
        live = list(handles)
        while live:
            for h in list(live):
                data = h[1].read(chunk)
                if not data:
                    live.remove(h)
                    continue
                os.write(h[0], data)
                os.fsync(h[0])
    finally:
        for fd, src in handles:
            os.close(fd)
            src.close()
    for e in entries:
        os.utime(mnt / e.path, (e.mtime, e.mtime))


def reset_fat32_alloc_hint(img: Path):
    """mtools starts allocating at the FSInfo 'next free cluster' hint, which
    would skip the holes we want to fill. Mark the hint 'unknown'."""
    with open(img, "r+b") as f:
        bs = f.read(512)
        if bs[82:87] != b"FAT32":
            return
        fsinfo = int.from_bytes(bs[48:50], "little") * 512
        f.seek(fsinfo + 492)
        f.write(b"\xff\xff\xff\xff")


def parents(paths) -> set[str]:
    out = set()
    for p in paths:
        parts = p.split("/")[:-1]
        for i in range(1, len(parts) + 1):
            out.add("/".join(parts[:i]))
    return out


def populate_and_snapshot(p: Profile, vol: Path, stage: Path, entries: list[Entry]):
    """Write all content, then delete the 'delete' files as the final
    operation. Returns {path: Node} measured *before* the deletions."""
    main = [e for e in entries if e.role in ("normal", "delete")]
    deletes = [e for e in entries if e.role in ("delete", "frag_delete")]
    dirs = parents(e.path for e in entries) | {"Empty/dir_empty"}
    snap_fn = lambda: snapshot(p, vol)
    fillers = [e for e in entries if e.role.startswith("filler")]
    frag = [e for e in entries if e.role.startswith("frag")]

    if p.fs.startswith("fat"):
        fat_mkdirs(vol, dirs)
        for e in main:
            fat_put(vol, stage, e)
        for e in fillers:                      # 1. many small files ...
            fat_put(vol, stage, e)
        for e in fillers:                      # 2. ... delete every other one
            if e.role == "filler_delete":
                mtools(vol, "mdel", f"::{e.path}")
        reset_fat32_alloc_hint(vol)
        for e in frag:                         # 3. big files land in the gaps
            fat_put(vol, stage, e)
        nodes = snap_fn()
        for e in deletes:                      # last operation
            mtools(vol, "mdel", f"::{e.path}")
        mtools(vol, "mdeltree", "::Trash_me")
        return nodes

    fs = p.fs
    chunk = GAP_CLUSTERS * p.cluster
    with mounted(fs, vol, stage.parent / f"mnt_{p.name}") as mnt:
        for d in sorted(dirs):
            (mnt / d).mkdir(parents=True, exist_ok=True)
        for e in main:
            dst = mnt / e.path
            shutil.copyfile(stage / e.path, dst)
            os.utime(dst, (e.mtime, e.mtime))
        interleave_write(mnt, stage, frag, chunk)
    nodes = snap_fn()
    with mounted(fs, vol, stage.parent / f"mnt_{p.name}") as mnt:
        for e in deletes:                      # last operation
            (mnt / e.path).unlink()
        shutil.rmtree(mnt / "Trash_me")
    return nodes


def snapshot(p: Profile, vol: Path):
    with open(vol, "rb") as f:
        reader = fslib.detect(f, 0)
        if reader is None:
            raise RuntimeError(f"{vol}: unrecognised filesystem")
        return reader(f, 0).walk()


# --------------------------------------------------------------- one volume
def build_volume(p: Profile, vol: Path, size: int, label: str, hidden_sectors: int,
                 work: Path, vol_index: int) -> tuple[list[dict], dict]:
    stage = work / "stage" / p.name
    if stage.exists():
        shutil.rmtree(stage)
    stage.mkdir(parents=True)
    cache = work / "cache"
    cache.mkdir(exist_ok=True)

    log(f"  [{p.name}] generating content")
    entries = build_entries(p, stage, cache) + frag_entries(p, stage)
    log(f"  [{p.name}] mkfs.{p.fs} {size} bytes, label {label}")
    mkfs(p, vol, size, label, hidden_sectors)
    log(f"  [{p.name}] populating {len(entries)} files")
    nodes = populate_and_snapshot(p, vol, stage, entries)

    files = []
    for e in entries:
        node = nodes.get(e.path)
        if node is None:
            if e.role == "filler_delete":      # deleted before snapshot
                node = None
            else:
                raise RuntimeError(f"[{p.name}] {e.path} missing from on-disk walk")
        if node is not None and node.size != e.size:
            raise RuntimeError(f"[{p.name}] {e.path}: size {node.size} != {e.size}")
        runs = node.runs if node else []
        fragmented = len(runs) > 1
        deleted = e.role in ("delete", "frag_delete", "filler_delete")
        if e.role in ("frag", "frag_delete") and not fragmented:
            # The allocator decides placement; the manifest records what actually happened.
            log(f"  note: {e.path} came out contiguous ({runs}); recorded as not fragmented")
        if e.role == "normal" and fragmented and e.size > 0:
            log(f"  note: {e.path} happened to be fragmented ({len(runs)} runs)")
        expect = "exact"
        if deleted and (fragmented or e.role == "filler_delete" or e.size == 0):
            expect = "best_effort"
        files.append({"path": e.path, "size": e.size, "sha256": e.sha256,
                      "deleted": deleted, "fragmented": fragmented, "expect": expect,
                      "_runs": len(runs)})
    stats = {"files": len(files)}
    shutil.rmtree(stage)
    return files, stats


# ------------------------------------------------------------- disk assembly
def make_sparse(path: Path, size: int):
    if path.exists():
        path.unlink()
    with open(path, "wb") as f:
        f.truncate(size)


def partition(disk: Path, table: str, name: str, layout: list[str] | None = None):
    uid = volid(name)
    if table == "mbr":
        script = f"label: dos\nlabel-id: 0x{uid}\nunit: sectors\n\n" + "\n".join(layout) + "\n"
        run(["sfdisk", "--no-reread", "--no-tell-kernel", disk], input=script.encode())
    elif table == "gpt":
        guid = f"{uid}-0000-4000-8000-{uid}0000"
        run(["sgdisk", "-o", "-U", guid, disk])
        run(["sgdisk", "-a", 1, "-n", "1:2048:0", "-t", "1:0700", "-c", "1:SALVAGE",
             "-u", f"1:{uid}-0001-4000-8000-{uid}0001", disk])


def build_disk(work: Path, name: str, size: int, table: str, layout, volumes_spec):
    """volumes_spec: list of (Profile, label). Volumes are matched in order
    to the partitions (or the whole device when table == 'none')."""
    disks = work / "images"
    disks.mkdir(parents=True, exist_ok=True)
    disk = disks / f"{name}.img"
    make_sparse(disk, size)
    if table != "none":
        partition(disk, table, name, layout)
        parts = partition_volumes(disk)
    else:
        parts = [{"offset": 0, "len": size}]
    assert len(parts) == len(volumes_spec), (parts, volumes_spec)

    manifest_vols, all_files = [], []
    for idx, ((profile, label), part) in enumerate(zip(volumes_spec, parts)):
        vol = work / f"vol_{name}_{idx}.img"
        files, _ = build_volume(profile, vol, part["len"], label, part["offset"] // 512,
                                work, idx)
        splice(vol, disk, part["offset"])
        vol.unlink()
        manifest_vols.append({"index": idx, "offset": part["offset"], "len": part["len"],
                              "fs": FS_NAME[profile.fs], "label": label})
        for f in files:
            f["volume"] = idx
            all_files.append(f)
    order = ("volume", "path", "size", "sha256", "deleted", "fragmented", "expect")
    all_files = [{k: f[k] for k in order} for f in all_files]
    manifest = {"image": f"{name}.img", "derived_from": None, "corruption": None,
                "size": size, "partition_table": table,
                "volumes": manifest_vols, "files": all_files}
    write_manifest(disks / f"{name}.manifest.json", manifest)
    log(f"built {name}.img: {len(all_files)} files, "
        f"{sum(1 for f in all_files if f['fragmented'])} fragmented, "
        f"{sum(1 for f in all_files if f['deleted'])} deleted")
    return disk


# ----------------------------------------------------------------- the images
def specs():
    P = Profile
    def single(t): return [f"start=2048, type={t}"]
    multi_layout = ["start=2048, size=81920, type=c",
                    "start=83968, type=5",
                    "start=86016, size=81920, type=7",
                    "start=169984, type=7"]
    return {
        "fat12_floppy": (1474560, "none", None,
            [(P("fat12_floppy", "fat12", 512, 400 * 1024, 100 * 1024, False, True), "SALVAGE")]),
        "fat16_mbr": (32 * MiB, "mbr", single("6"),
            [(P("fat16_mbr", "fat16", 1024, 20 * MiB, 2 * MiB, False), "SALVAGE")]),
        "fat32_mbr": (64 * MiB, "mbr", single("c"),
            [(P("fat32_mbr", "fat32", 512, 30 * MiB, 2 * MiB, False), "SALVAGE")]),
        "fat32_superfloppy": (64 * MiB, "none", None,
            [(P("fat32_superfloppy", "fat32", 512, 25 * MiB, 2 * MiB, False), "SALVAGE")]),
        "exfat_mbr": (64 * MiB, "mbr", single("7"),
            [(P("exfat_mbr", "exfat", 4096, 30 * MiB, 2 * MiB), "SALVAGE")]),
        "exfat_gpt": (64 * MiB, "gpt", None,
            [(P("exfat_gpt", "exfat", 16384, 35 * MiB, 2 * MiB), "SALVAGE")]),
        "ntfs_mbr": (64 * MiB, "mbr", single("7"),
            [(P("ntfs_mbr", "ntfs", 4096, 30 * MiB, 2 * MiB), "SALVAGE")]),
        "ntfs_gpt": (64 * MiB, "gpt", None,
            [(P("ntfs_gpt", "ntfs", 2048, 22 * MiB, 2 * MiB), "SALVAGE")]),
        "multi_mbr": (128 * MiB, "mbr", multi_layout,
            [(P("multi_fat32", "fat32", 512, 12 * MiB, MiB, False), "FAT32VOL"),
             (P("multi_exfat", "exfat", 4096, 12 * MiB, MiB), "EXFATVOL"),
             (P("multi_ntfs", "ntfs", 4096, 12 * MiB, MiB), "NTFSVOL")]),
    }


def main(argv):
    work = Path(argv[1])
    wanted = argv[2:]
    all_specs = specs()
    for name in (wanted or all_specs):
        size, table, layout, vols = all_specs[name]
        log(f"=== {name}")
        build_disk(work, name, size, table, layout, vols)


if __name__ == "__main__":
    main(sys.argv)
