#!/usr/bin/env python3
"""Helper for make_ntfs_fixtures.sh: fills a mounted NTFS volume and writes the manifest,
then (offline) flags selected MFT records as deleted the way Windows does."""
import hashlib, json, os, random, struct, sys


def sha(path):
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


class Corpus:
    def __init__(self, root):
        self.root = root
        self.rng = random.Random(1234)
        self.items = []  # dicts: path, is_dir, deleted

    def p(self, rel):
        return os.path.join(self.root, rel)

    def mkdir(self, rel, deleted=False):
        os.makedirs(self.p(rel), exist_ok=True)
        self.items.append({"path": rel, "is_dir": True, "deleted": deleted})

    def write(self, rel, data, deleted=False, mtime=None):
        os.makedirs(os.path.dirname(self.p(rel)), exist_ok=True)
        with open(self.p(rel), "wb") as f:
            f.write(data)
        if mtime is not None:
            os.utime(self.p(rel), (mtime, mtime))
        self.items.append({"path": rel, "is_dir": False, "deleted": deleted})

    def rand(self, n):
        return self.rng.randbytes(n)

    def text(self, n):
        words = ["alpha", "bravo", "charlie", "delta", "echo", "foxtrot", "golf", "hotel"]
        out = bytearray()
        while len(out) < n:
            out += (self.rng.choice(words) + " ").encode()
        return bytes(out[:n])

    def manifest(self):
        out = []
        for it in self.items:
            full = self.p(it["path"])
            e = dict(it)
            if os.path.exists(full):
                st = os.stat(full)
                e["mtime"] = int(st.st_mtime)
                if not it["is_dir"]:
                    e["size"] = st.st_size
                    e["sha256"] = sha(full)
            if it["is_dir"]:
                e["size"] = 0
                e["sha256"] = None
            out.append(e)
        return out


def populate_basic(c, scale):
    c.mkdir("docs")
    c.mkdir("docs/nested/deeper")
    c.mkdir("unicode")
    c.mkdir("empty_dir")
    c.mkdir("big")
    c.write("hello.txt", b"Hello, NTFS!\n")
    c.write("zero.txt", b"")
    c.write("docs/readme.txt", c.text(300))
    c.write("docs/nested/deeper/leaf_resident.bin", c.rand(300))
    c.write("docs/nested/deeper/leaf_nonresident.bin", c.rand(5000))
    for n in (1, 100, 400, 700):
        c.write("docs/tiny_%d.txt" % n, c.text(n))
    c.write("unicode/r\u00e9sum\u00e9.txt", c.text(1500))
    c.write("unicode/\u65e5\u672c\u8a9e.txt", c.text(200))
    c.write("unicode/emoji_\U0001F600.txt", c.text(900))
    c.write("unicode/with space & (parens).txt", c.text(64))
    c.write("timestamps.txt", b"fixed mtime\n", mtime=1600000000)
    c.write("big/random_%dk.bin" % (scale * 1024), c.rand(scale * 1024 * 1024))
    c.write("big/pattern.txt", c.text(2 * 1024 * 1024 + 777))

    # Fragmentation: grow three files in lockstep so their clusters interleave, free one,
    # then write a larger file that must fill the holes.
    handles = {n: open(c.p("big/frag_%s.bin" % n), "wb") for n in "abc"}
    chunks = {n: [] for n in "abc"}
    for _ in range(30):
        for n, f in handles.items():
            d = c.rand(64 * 1024 + 123)
            f.write(d)
            f.flush()
            os.fsync(f.fileno())
            chunks[n].append(d)
    for f in handles.values():
        f.close()
    os.remove(c.p("big/frag_b.bin"))
    c.items.append({"path": "big/frag_a.bin", "is_dir": False, "deleted": False})
    c.items.append({"path": "big/frag_c.bin", "is_dir": False, "deleted": False})
    c.write("big/frag_d.bin", c.rand(3 * 1024 * 1024))

    # Sparse file: data only in the middle and at the very end.
    with open(c.p("big/sparse.bin"), "wb") as f:
        f.truncate(10 * 1024 * 1024)
        f.seek(5 * 1024 * 1024)
        f.write(c.rand(4096))
        f.seek(10 * 1024 * 1024 - 100)
        f.write(c.rand(100))
    c.items.append({"path": "big/sparse.bin", "is_dir": False, "deleted": False})

    # To be flagged deleted offline. Leaf names start with del_ and are unique.
    c.mkdir("del_dir", deleted=True)
    c.mkdir("del_dir/del_sub", deleted=True)
    c.write("del_dir/del_child1.txt", c.text(250), deleted=True)
    c.write("del_dir/del_sub/del_child2.bin", c.rand(50000), deleted=True)
    c.write("del_small.txt", c.text(120), deleted=True)
    c.write("big/del_big.bin", c.rand(3 * 1024 * 1024 + 5), deleted=True)
    c.write("unicode/del_r\u00e9sum\u00e9_note.txt", c.text(333), deleted=True)


def populate_compressed(c):
    c.mkdir("plain")
    c.write("plain/plain.txt", c.text(100000))
    c.mkdir("comp")
    os.system("setfattr -n system.ntfs_attrib_be -v 0x00000800 '%s'" % c.p("comp"))
    c.write("comp/text_1M.txt", c.text(1024 * 1024))
    c.write("comp/random_1M.bin", c.rand(1024 * 1024))
    mixed = bytearray()
    for i in range(24):
        mixed += (b"\0" * 65536) if i % 3 == 0 else (c.rand(20000) + c.text(45536) if i % 3 == 1 else c.text(65536))
    c.write("comp/mixed.bin", bytes(mixed))
    c.write("comp/small_text.txt", c.text(10000))
    c.write("comp/odd_size.txt", c.text(70001))
    c.write("comp/zeros_512k.bin", b"\0" * (512 * 1024))
    c.write("comp/tiny.txt", c.text(50))
    c.write("comp/del_comp.txt", c.text(200000), deleted=True)


def populate_many(c, count):
    rng = c.rng
    for d in range(20):
        c.mkdir("d%02d" % d)
    for i in range(count):
        d = "d%02d" % (i % 20)
        n = rng.choice([0, 10, 80, 300, 600])
        c.write("%s/file_%05d.txt" % (d, i), c.text(n))
    deep = "deep"
    for i in range(25):
        deep += "/l%d" % i
    c.mkdir(deep)
    c.write(deep + "/bottom.txt", b"bottom of a deep tree\n")


# ---- offline: flag records deleted -------------------------------------------------

def parse_runs(data):
    runs, pos, lcn = [], 0, 0
    while pos < len(data) and data[pos] != 0:
        h = data[pos]
        ls, os_ = h & 15, h >> 4
        pos += 1
        ln = int.from_bytes(data[pos:pos + ls], "little")
        pos += ls
        if os_:
            lcn += int.from_bytes(data[pos:pos + os_], "little", signed=True)
            runs.append((lcn, ln))
        else:
            runs.append((None, ln))
        pos += os_
    return runs


def fix(rec, rs):
    rec = bytearray(rec)
    uo, uc = struct.unpack_from("<HH", rec, 4)
    for i in range(1, uc):
        rec[i * 512 - 2:i * 512] = rec[uo + 2 * i:uo + 2 * i + 2]
    return rec


def attrs(rec):
    off = struct.unpack_from("<H", rec, 0x14)[0]
    while off + 8 <= len(rec):
        t, ln = struct.unpack_from("<II", rec, off)
        if t == 0xFFFFFFFF or ln == 0:
            return
        yield t, rec[off:off + ln]
        off += ln


def mark_deleted(img, prefix="del_"):
    with open(img, "r+b") as f:
        boot = f.read(512)
        bps = struct.unpack_from("<H", boot, 11)[0]
        spc = boot[13]
        cs = bps * spc
        mft_lcn = struct.unpack_from("<Q", boot, 0x30)[0]
        crs = struct.unpack_from("<b", boot, 0x40)[0]
        rs = (1 << -crs) if crs < 0 else crs * cs
        f.seek(mft_lcn * cs)
        rec0 = fix(f.read(rs), rs)
        runs, real = [], 0
        for t, a in attrs(rec0):
            if t == 0x80:
                mp = struct.unpack_from("<H", a, 32)[0]
                runs = parse_runs(a[mp:])
                real = struct.unpack_from("<Q", a, 48)[0]
        count = real // rs
        idx, flagged = 0, 0
        for lcn, ln in runs:
            f.seek(lcn * cs)
            data = f.read(ln * cs)
            for i in range(0, len(data), rs):
                if idx >= count:
                    break
                raw = data[i:i + rs]
                if raw[:4] == b"FILE" and struct.unpack_from("<H", raw, 0x16)[0] & 1:
                    rec = fix(raw, rs)
                    for t, a in attrs(rec):
                        if t == 0x30:
                            vo = struct.unpack_from("<H", a, 20)[0]
                            nl, ns = a[vo + 64], a[vo + 65]
                            name = a[vo + 66:vo + 66 + nl * 2].decode("utf-16-le")
                            if ns != 2 and name.startswith(prefix):
                                flags = struct.unpack_from("<H", raw, 0x16)[0] & ~1
                                f.seek(lcn * cs + i + 0x16)
                                f.write(struct.pack("<H", flags))
                                f.seek(lcn * cs + ln * cs)
                                flagged += 1
                                break
                idx += 1
        return flagged


if __name__ == "__main__":
    mode = sys.argv[1]
    if mode == "populate":
        _, _, kind, mnt, manifest = sys.argv[:5]
        c = Corpus(mnt)
        if kind == "basic":
            populate_basic(c, 5)
        elif kind == "small":
            populate_basic(c, 2)
        elif kind == "compressed":
            populate_compressed(c)
        elif kind == "many":
            populate_many(c, int(sys.argv[5]))
        os.sync()
        with open(manifest, "w") as f:
            json.dump(c.manifest(), f, indent=1, ensure_ascii=False)
    elif mode == "mark-deleted":
        print("flagged deleted:", mark_deleted(sys.argv[2]))
