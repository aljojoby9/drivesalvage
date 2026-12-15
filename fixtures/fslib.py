"""Minimal read-only FAT / exFAT / NTFS structure readers.

Used by the fixture builder (to measure true fragmentation / contiguity of
files before deleting them) and by corrupt.py (to locate the exact on-disk
structures to damage).  They are deliberately small and independent of the
tools that created the images; verify_manifests.py still reads content
through the real OS tools.
"""
from __future__ import annotations

import struct
from dataclasses import dataclass, field
from typing import Optional


def u16(b, o): return struct.unpack_from("<H", b, o)[0]
def u32(b, o): return struct.unpack_from("<I", b, o)[0]
def u64(b, o): return struct.unpack_from("<Q", b, o)[0]


def merge_runs(clusters: list[int]) -> list[tuple[int, int]]:
    """[c0,c1,...] -> [(start, count), ...] merging consecutive clusters."""
    runs: list[tuple[int, int]] = []
    for c in clusters:
        if runs and runs[-1][0] + runs[-1][1] == c:
            runs[-1] = (runs[-1][0], runs[-1][1] + 1)
        else:
            runs.append((c, 1))
    return runs


@dataclass
class Node:
    path: str
    is_dir: bool
    size: int
    runs: list  # [(first_cluster, n_clusters)] in file order (LCN for NTFS)
    dir_clusters: list = field(default_factory=list)  # clusters holding a directory's entries
    record: Optional[int] = None  # NTFS MFT record number
    resident: bool = False


def _read(f, off, n):
    f.seek(off)
    b = f.read(n)
    if len(b) != n:
        raise EOFError(f"short read at {off}: wanted {n}, got {len(b)}")
    return b


# --------------------------------------------------------------------- FAT
class Fat:
    def __init__(self, f, base: int):
        self.f, self.base = f, base
        bs = _read(f, base, 512)
        self.bps = u16(bs, 11)
        self.spc = bs[13]
        self.reserved = u16(bs, 14)
        self.nfats = bs[16]
        self.root_entries = u16(bs, 17)
        total16 = u16(bs, 19)
        self.fat_sectors = u16(bs, 22) or u32(bs, 36)
        self.total = total16 or u32(bs, 32)
        self.hidden = u32(bs, 28)
        self.root_cluster = u32(bs, 44) if self.fat_sectors and u16(bs, 22) == 0 else 0
        root_sectors = (self.root_entries * 32 + self.bps - 1) // self.bps
        self.root_off_sec = self.reserved + self.nfats * self.fat_sectors
        self.data_sec = self.root_off_sec + root_sectors
        self.clusters = (self.total - self.data_sec) // self.spc
        if self.clusters < 4085:
            self.kind = 12
        elif self.clusters < 65525:
            self.kind = 16
        else:
            self.kind = 32
        self.cluster_size = self.bps * self.spc
        self.fats = [
            _read(f, base + (self.reserved + i * self.fat_sectors) * self.bps,
                  self.fat_sectors * self.bps)
            for i in range(self.nfats)
        ]

    # --- addressing
    def fat_offset(self, i=0): return self.base + (self.reserved + i * self.fat_sectors) * self.bps
    def cluster_offset(self, c): return self.base + (self.data_sec + (c - 2) * self.spc) * self.bps
    def root_offset(self): return self.base + self.root_off_sec * self.bps

    def next(self, c, fat=0):
        t = self.fats[fat]
        if self.kind == 32:
            return u32(t, c * 4) & 0x0FFFFFFF
        if self.kind == 16:
            return u16(t, c * 2)
        v = u16(t, c + c // 2)
        return (v >> 4) if c & 1 else (v & 0xFFF)

    def is_eoc(self, v):
        return v >= {12: 0xFF8, 16: 0xFFF8, 32: 0x0FFFFFF8}[self.kind]

    def chain(self, c, fat=0):
        out, seen = [], set()
        while 2 <= c < self.clusters + 2 and c not in seen:
            out.append(c)
            seen.add(c)
            n = self.next(c, fat)
            if self.is_eoc(n) or n < 2:
                break
            c = n
        return out

    def read_clusters(self, chain):
        return b"".join(_read(self.f, self.cluster_offset(c), self.cluster_size) for c in chain)

    # --- directories
    @staticmethod
    def _parse_dir(data):
        out, lfn = [], []
        for i in range(0, len(data), 32):
            e = data[i:i + 32]
            if e[0] == 0x00:
                break
            if e[0] == 0xE5:
                lfn = []
                continue
            attr = e[11]
            if attr == 0x0F:
                lfn.append(e)
                continue
            if attr & 0x08:  # volume label
                lfn = []
                continue
            if lfn:
                parts = sorted(lfn, key=lambda x: x[0] & 0x3F)
                raw = b"".join(p[1:11] + p[14:26] + p[28:32] for p in parts)
                name = raw.decode("utf-16-le", "surrogatepass")
                name = name.split("\x00")[0]
            else:
                base = bytes([0xE5]) + e[1:8] if e[0] == 0x05 else e[0:8]
                b = base.decode("cp437").rstrip()
                x = e[8:11].decode("cp437").rstrip()
                if e[12] & 0x08: b = b.lower()
                if e[12] & 0x10: x = x.lower()
                name = b + ("." + x if x else "")
            lfn = []
            if name in (".", "..") or name.startswith(".") and name.strip(".") == "":
                continue
            start = (u16(e, 20) << 16) | u16(e, 26)
            out.append((name, bool(attr & 0x10), start, u32(e, 28)))
        return out

    def walk(self):
        """All live files and directories as {path: Node}."""
        result: dict[str, Node] = {}

        def rec(prefix, entries):
            for name, is_dir, start, size in entries:
                path = prefix + name
                if is_dir:
                    chain = self.chain(start)
                    result[path] = Node(path, True, 0, merge_runs(chain), chain)
                    rec(path + "/", self._parse_dir(self.read_clusters(chain)))
                else:
                    chain = self.chain(start) if start else []
                    result[path] = Node(path, False, size, merge_runs(chain), [])

        if self.kind == 32:
            chain = self.chain(self.root_cluster)
            rec("", self._parse_dir(self.read_clusters(chain)))
        else:
            n = self.root_entries * 32
            rec("", self._parse_dir(_read(self.f, self.root_offset(), n)))
        return result


# ------------------------------------------------------------------- exFAT
class ExFat:
    def __init__(self, f, base: int):
        self.f, self.base = f, base
        bs = _read(f, base, 512)
        if bs[3:11] != b"EXFAT   ":
            raise ValueError("not exFAT")
        self.bps = 1 << bs[108]
        self.spc = 1 << bs[109]
        self.fat_off_sec = u32(bs, 80)
        self.fat_len_sec = u32(bs, 84)
        self.heap_off_sec = u32(bs, 88)
        self.clusters = u32(bs, 92)
        self.root_cluster = u32(bs, 96)
        self.cluster_size = self.bps * self.spc
        self.fat = _read(f, base + self.fat_off_sec * self.bps, self.fat_len_sec * self.bps)

    def cluster_offset(self, c): return self.base + (self.heap_off_sec + (c - 2) * self.spc) * self.bps

    def next(self, c): return u32(self.fat, c * 4)

    def chain(self, c, no_fat_chain=False, size=0):
        if no_fat_chain:
            n = (size + self.cluster_size - 1) // self.cluster_size
            return list(range(c, c + n))
        out, seen = [], set()
        while 2 <= c < self.clusters + 2 and c not in seen:
            out.append(c)
            seen.add(c)
            c = self.next(c)
            if c >= 0xFFFFFFF8 or c < 2:
                break
        return out

    def read_clusters(self, chain):
        return b"".join(_read(self.f, self.cluster_offset(c), self.cluster_size) for c in chain)

    def _parse_dir(self, data):
        out, i = [], 0
        while i + 32 <= len(data):
            t = data[i]
            if t == 0x00:
                break
            if t == 0x85:
                n = data[i + 1]
                attr = u16(data, i + 4)
                stream = data[i + 32:i + 64]
                flags = stream[1]
                name_len = stream[3]
                first = u32(stream, 20)
                size = u64(stream, 24)
                name = b"".join(data[i + 64 + 32 * k + 2:i + 64 + 32 * k + 32] for k in range(n - 1))
                name = name[:2 * name_len].decode("utf-16-le", "surrogatepass")
                out.append((name, bool(attr & 0x10), first, size, bool(flags & 2)))
                i += 32 * (n + 1)
                continue
            i += 32
        return out

    def walk(self):
        result: dict[str, Node] = {}

        def rec(prefix, entries):
            for name, is_dir, first, size, nofat in entries:
                path = prefix + name
                chain = self.chain(first, nofat, size) if first else []
                if is_dir:
                    chain = self.chain(first, nofat, size) if nofat else self.chain(first)
                    result[path] = Node(path, True, 0, merge_runs(chain), chain)
                    rec(path + "/", self._parse_dir(self.read_clusters(chain)))
                else:
                    result[path] = Node(path, False, size, merge_runs(chain), [])

        chain = self.chain(self.root_cluster)
        rec("", self._parse_dir(self.read_clusters(chain)))
        return result


# -------------------------------------------------------------------- NTFS
def parse_runlist(b: bytes) -> list[tuple[int, int]]:
    runs, pos, lcn = [], 0, 0
    while pos < len(b) and b[pos]:
        hdr = b[pos]
        ln, lo = hdr & 0xF, hdr >> 4
        pos += 1
        length = int.from_bytes(b[pos:pos + ln], "little")
        pos += ln
        if lo:
            delta = int.from_bytes(b[pos:pos + lo], "little", signed=True)
            lcn += delta
            runs.append((lcn, length))
        else:  # sparse
            runs.append((-1, length))
        pos += lo
    return runs


class Ntfs:
    def __init__(self, f, base: int):
        self.f, self.base = f, base
        bs = _read(f, base, 512)
        if bs[3:11] != b"NTFS    ":
            raise ValueError("not NTFS")
        self.bps = u16(bs, 11)
        self.spc = bs[13]
        self.cluster_size = self.bps * self.spc
        self.total_sectors = u64(bs, 40)
        self.mft_lcn = u64(bs, 48)
        self.mftmirr_lcn = u64(bs, 56)
        c = struct.unpack_from("<b", bs, 64)[0]
        self.record_size = c * self.cluster_size if c > 0 else 1 << -c
        self.mft_offset = base + self.mft_lcn * self.cluster_size
        self.mftmirr_offset = base + self.mftmirr_lcn * self.cluster_size
        self._mft_runs = None

    def _fixup(self, rec: bytes) -> bytes:
        rec = bytearray(rec)
        usa_off, usa_n = u16(rec, 4), u16(rec, 6)
        usn = bytes(rec[usa_off:usa_off + 2])
        for i in range(1, usa_n):
            end = i * self.bps - 2
            if end + 2 > len(rec) or bytes(rec[end:end + 2]) != usn:
                raise ValueError("bad fixup")
            rec[end:end + 2] = rec[usa_off + 2 * i:usa_off + 2 * i + 2]
        return bytes(rec)

    @staticmethod
    def _attrs(rec: bytes):
        pos = u16(rec, 20)
        while pos + 8 <= len(rec):
            t = u32(rec, pos)
            if t == 0xFFFFFFFF:
                break
            ln = u32(rec, pos + 4)
            if ln == 0:
                break
            yield t, pos, ln
            pos += ln

    def _data_runs(self, rec):
        for t, pos, ln in self._attrs(rec):
            if t == 0x80 and rec[pos + 9] == 0:  # unnamed $DATA
                if rec[pos + 8]:
                    ro = u16(rec, pos + 0x20)
                    return parse_runlist(rec[pos + ro:pos + ln]), u64(rec, pos + 0x30), False
                return [], u32(rec, pos + 0x10), True
        return [], 0, False

    def mft_runs(self):
        if self._mft_runs is None:
            raw = self._fixup(_read(self.f, self.mft_offset, self.record_size))
            self._mft_runs = self._data_runs(raw)[0]
        return self._mft_runs

    def record_offset(self, n: int) -> int:
        byte = n * self.record_size
        for lcn, length in self.mft_runs():
            span = length * self.cluster_size
            if byte < span:
                return self.base + lcn * self.cluster_size + byte
            byte -= span
        raise IndexError(n)

    def record_count(self):
        return sum(l for _, l in self.mft_runs()) * self.cluster_size // self.record_size

    def read_record(self, n):
        raw = _read(self.f, self.record_offset(n), self.record_size)
        if raw[:4] != b"FILE":
            return None
        try:
            return self._fixup(raw)
        except ValueError:
            return None

    def walk(self):
        """Live non-system files/dirs as {path: Node} (record >= 24)."""
        names: dict[int, tuple[int, str]] = {}
        info: dict[int, tuple[bool, int, list, bool]] = {}
        for n in range(self.record_count()):
            rec = self.read_record(n)
            if rec is None:
                continue
            flags = u16(rec, 22)
            if not flags & 1:
                continue
            best = None
            for t, pos, ln in self._attrs(rec):
                if t == 0x30 and rec[pos + 8] == 0:
                    c = pos + u16(rec, pos + 0x14)
                    ns = rec[c + 0x41]
                    if ns == 2:  # DOS-only alias
                        continue
                    parent = u64(rec, c) & 0xFFFFFFFFFFFF
                    nm = rec[c + 0x42:c + 0x42 + 2 * rec[c + 0x40]].decode("utf-16-le", "surrogatepass")
                    best = (parent, nm)
            if best is None:
                continue
            names[n] = best
            runs, size, res = self._data_runs(rec)
            info[n] = (bool(flags & 2), size, runs, res)

        def path_of(n):
            parts, seen = [], set()
            while n != 5:
                if n not in names or n in seen:
                    return None
                seen.add(n)
                parts.append(names[n][1])
                n = names[n][0]
            return "/".join(reversed(parts))

        result: dict[str, Node] = {}
        for n in names:
            if n < 24:
                continue
            p = path_of(n)
            if p is None:
                continue
            is_dir, size, runs, res = info[n]
            result[p] = Node(p, is_dir, size, [r for r in runs if r[0] >= 0], [], n, res)
        return result


def detect(f, base):
    """Return the reader class for the volume at `base`, or None."""
    bs = _read(f, base, 512)
    if bs[3:11] == b"NTFS    ":
        return Ntfs
    if bs[3:11] == b"EXFAT   ":
        return ExFat
    if bs[510:512] == b"\x55\xaa" and u16(bs, 11) in (512, 1024, 2048, 4096) and bs[13] and bs[16]:
        return Fat
    return None
