"""Deterministic test-file generation for the filesystem fixtures.

Every byte is derived from random.Random(<profile>:<path>), so repeated runs
produce identical files (and identical sha256 values in the manifests).
"""
from __future__ import annotations

import io
import os
import random
import subprocess
import unicodedata
import zipfile
from dataclasses import dataclass, field
from pathlib import Path

from common import sha256_bytes

KiB, MiB = 1024, 1024 * 1024
ZIP_TIME = (2024, 1, 1, 0, 0, 0)


@dataclass
class Profile:
    name: str
    fs: str               # fat12|fat16|fat32|exfat|ntfs
    cluster: int          # bytes per cluster the volume is formatted with
    big: int              # size of the "large" file
    deleted_big: int      # size of the large deleted file
    emoji: bool = True    # supplementary-plane characters in names
    small_media: bool = False   # floppy: tiny images, no video
    seed: str = ""


@dataclass
class Entry:
    path: str
    data: bytes | None      # None -> file already staged on disk (large)
    size: int
    sha256: str
    role: str = "normal"    # normal | delete | frag | frag_delete | filler | filler_delete
    mtime: int = 1700000000


# --------------------------------------------------------------- generators
def rng_bytes(seed: str, n: int) -> bytes:
    return random.Random(seed).randbytes(n)


def text_blob(seed: str, n: int, title: str) -> bytes:
    r = random.Random(seed)
    words = ("recovery sector cluster volume journal bitmap record entry chain "
             "orphan carve signature header footer offset inode stream index").split()
    out, size = [title, ""], len(title) + 2
    while size < n:
        line = " ".join(r.choice(words) for _ in range(r.randint(6, 14)))
        out.append(line)
        size += len(line) + 1
    return ("\n".join(out)[:n]).encode()


def make_image(seed: str, w: int, h: int, fmt: str) -> bytes:
    from PIL import Image, ImageDraw
    r = random.Random(seed)
    img = Image.new("RGB", (w, h))
    px = img.load()
    c0 = [r.randint(0, 255) for _ in range(3)]
    c1 = [r.randint(0, 255) for _ in range(3)]
    for y in range(h):
        for x in range(w):
            t = (x + y) / (w + h)
            px[x, y] = tuple(int(c0[i] * (1 - t) + c1[i] * t) for i in range(3))
    d = ImageDraw.Draw(img)
    for _ in range(25):
        x0, y0 = r.randint(0, w - 1), r.randint(0, h - 1)
        x1, y1 = min(w, x0 + r.randint(5, w // 3)), min(h, y0 + r.randint(5, h // 3))
        col = tuple(r.randint(0, 255) for _ in range(3))
        (d.ellipse if r.random() < .5 else d.rectangle)([x0, y0, x1, y1], fill=col)
    noise = Image.frombytes("L", (w, h), r.randbytes(w * h)).convert("RGB")
    img = Image.blend(img, noise, 0.12)
    buf = io.BytesIO()
    if fmt == "JPEG":
        img.save(buf, "JPEG", quality=85)
    elif fmt in ("GIF", "BMP"):
        img.save(buf, fmt)
    else:
        img.save(buf, "PNG")
    return buf.getvalue()


def make_zip(files: dict[str, bytes], deflate=True) -> bytes:
    buf = io.BytesIO()
    with zipfile.ZipFile(buf, "w", zipfile.ZIP_DEFLATED if deflate else zipfile.ZIP_STORED) as z:
        for name, data in files.items():
            zi = zipfile.ZipInfo(name, ZIP_TIME)
            zi.compress_type = zipfile.ZIP_DEFLATED if deflate else zipfile.ZIP_STORED
            z.writestr(zi, data)
    return buf.getvalue()


def make_stored_zip_of_size(seed: str, total: int) -> bytes:
    """A valid ZIP (one stored member of random bytes) of exactly `total` bytes."""
    name = "payload.bin"
    overhead = 30 + len(name) + 46 + len(name) + 22
    data = rng_bytes(seed, total - overhead)
    out = make_zip({name: data}, deflate=False)
    assert len(out) == total, (len(out), total)
    return out


def make_docx(title: str) -> bytes:
    body = f'<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>{title}</w:t></w:r></w:p></w:body></w:document>'
    return make_zip({
        "[Content_Types].xml": '<?xml version="1.0" encoding="UTF-8"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/></Types>',
        "_rels/.rels": '<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/></Relationships>',
        "word/document.xml": body,
    })


def make_xlsx(seed: str) -> bytes:
    r = random.Random(seed)
    rows = "".join(f'<row r="{i}"><c r="A{i}"><v>{i}</v></c><c r="B{i}"><v>{r.randint(1, 9999)}</v></c></row>' for i in range(1, 40))
    return make_zip({
        "[Content_Types].xml": '<?xml version="1.0" encoding="UTF-8"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/><Override PartName="/xl/worksheets/sheet1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/></Types>',
        "_rels/.rels": '<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>',
        "xl/workbook.xml": '<?xml version="1.0" encoding="UTF-8"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Sheet1" sheetId="1" r:id="rId1"/></sheets></workbook>',
        "xl/_rels/workbook.xml.rels": '<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/></Relationships>',
        "xl/worksheets/sheet1.xml": f'<?xml version="1.0" encoding="UTF-8"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData>{rows}</sheetData></worksheet>',
    })


def make_pdf(title: str) -> bytes:
    stream = f"BT /F1 18 Tf 72 720 Td ({title}) Tj ET".encode()
    objs = [
        b"<< /Type /Catalog /Pages 2 0 R >>",
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>",
        b"<< /Length %d >>\nstream\n" % len(stream) + stream + b"\nendstream",
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>",
    ]
    out = bytearray(b"%PDF-1.4\n%\xe2\xe3\xcf\xd3\n")
    offsets = []
    for i, o in enumerate(objs, 1):
        offsets.append(len(out))
        out += b"%d 0 obj\n" % i + o + b"\nendobj\n"
    xref = len(out)
    out += b"xref\n0 %d\n0000000000 65535 f \n" % (len(objs) + 1)
    for off in offsets:
        out += b"%010d 00000 n \n" % off
    out += b"trailer\n<< /Size %d /Root 1 0 R >>\nstartxref\n%d\n%%%%EOF\n" % (len(objs) + 1, xref)
    return bytes(out)


def make_mp4(cache: Path, seed: int = 1) -> bytes | None:
    """Tiny deterministic H.264 clip via ffmpeg (None if ffmpeg missing)."""
    dst = cache / f"clip{seed}.mp4"
    if not dst.exists():
        cmd = ["ffmpeg", "-v", "error", "-y", "-f", "lavfi", "-i",
               f"testsrc2=size=320x240:rate=15:duration=2", "-f", "lavfi", "-i",
               "sine=frequency=440:duration=2", "-c:v", "libx264", "-preset", "veryfast",
               "-crf", "30", "-pix_fmt", "yuv420p", "-c:a", "aac", "-b:a", "48k",
               "-bitexact", "-fflags", "+bitexact", "-flags:v", "+bitexact",
               "-flags:a", "+bitexact", "-map_metadata", "-1", "-threads", "1",
               "-movflags", "+faststart", str(dst)]
        try:
            subprocess.run(cmd, check=True, capture_output=True)
        except (OSError, subprocess.CalledProcessError):
            return None
    return dst.read_bytes()


# ------------------------------------------------------------------- plans
def nfc(s: str) -> str:
    return unicodedata.normalize("NFC", s)


def build_entries(p: Profile, stage: Path, cache: Path) -> list[Entry]:
    """Generate all files for a profile into `stage`; return ordered entries."""
    entries: list[Entry] = []
    cs = p.cluster
    n = 0

    def add(path, data, role="normal"):
        nonlocal n
        n += 1
        path = nfc(path)
        dst = stage / path
        dst.parent.mkdir(parents=True, exist_ok=True)
        dst.write_bytes(data)
        mtime = 1672531200 + (n * 86399 * 7) % (3 * 365 * 86400)  # spread over 2023-2025
        os.utime(dst, (mtime, mtime))
        entries.append(Entry(path, None, len(data), sha256_bytes(data), role, mtime))

    S = lambda tag: f"{p.name}:{tag}"
    img = (160, 120) if p.small_media else (800, 600)
    img_s = (96, 72) if p.small_media else (320, 240)

    add("README.txt", text_blob(S("readme"), 1200, "DriveSalvage fixture volume"))
    # --- documents, deep nesting, unicode
    add("Photos/2024/beach.jpg", make_image(S("beach"), *img, "JPEG"))
    add("Photos/2024/trip/IMG_0001.png", make_image(S("img1"), *img_s, "PNG"))
    add("Photos/2024/trip/IMG_0002.jpg", make_image(S("img2"), *img_s, "JPEG"))
    add("Photos/2024/trip/notes.txt", text_blob(S("tripnotes"), 3000, "Trip notes"))
    add("Photos/2023/Summer/Italy/Rome/colosseum.jpg", make_image(S("colosseum"), *img_s, "JPEG"))
    add("Documents/Work/Reports/Q3/résumé.docx", make_docx("Résumé of J. Salvage"))
    add("Documents/Work/Reports/Q3/budget.xlsx", make_xlsx(S("budget")))
    add("Documents/Work/Reports/Q3/report.pdf", make_pdf("Quarterly report Q3"))
    add("Documents/日本語のファイル.txt", ("これは復旧テスト用のファイルです。\n" * 40).encode())
    add("Documents/Ελληνικά.pdf", make_pdf("Greek-named document"))
    long_dir = "a_deliberately_long_directory_name_" + "x" * 70       # 105 chars
    long_file = "a_deliberately_long_file_name_" + "0123456789" * 10 + ".txt"  # 134 chars
    assert len(long_dir) > 100 and len(long_file) > 100
    add(f"Documents/{long_dir}/{long_file}", text_blob(S("long"), 2500, "Long names"))
    add("Archive/bundle.zip", make_zip({"a.txt": text_blob(S("za"), 5000, "a"),
                                        "sub/b.txt": text_blob(S("zb"), 7000, "b")}))
    if p.emoji:
        add("Media/📷 holiday snaps.jpg", make_image(S("emoji"), *img_s, "JPEG"))
    if not p.small_media:
        mp4 = make_mp4(cache)
        if mp4:
            add("Media/clip.mp4", mp4)
    # --- size edge cases
    add("Empty/zero.bin", b"")
    add("Sizes/one_byte.bin", rng_bytes(S("s1"), 1))
    add("Sizes/cluster_minus_1.bin", rng_bytes(S("sm"), cs - 1))
    add("Sizes/cluster.bin", rng_bytes(S("sc"), cs))
    add("Sizes/cluster_plus_1.bin", rng_bytes(S("sp"), cs + 1))
    add("Sizes/three_clusters_minus_1.bin", rng_bytes(S("s3"), 3 * cs - 1))
    add("Big/large.bin", rng_bytes(S("big"), p.big))
    # --- files that get deleted as the very last operation
    add("Documents/Work/old_notes.txt", text_blob(S("old"), 9000, "Old notes"), "delete")
    add("Photos/2024/deleted_snapshot.jpg", make_image(S("del1"), *img_s, "JPEG"), "delete")
    add("Big/deleted_backup.bin", rng_bytes(S("delbig"), p.deleted_big), "delete")
    add("Trash_me/readme_old.txt", text_blob(S("tm1"), 6000, "Old readme"), "delete")
    add("Trash_me/inner/photo.jpg", make_image(S("tm2"), *img_s, "JPEG"), "delete")
    add("Trash_me/inner/data.bin", rng_bytes(S("tm3"), 3 * cs + 100), "delete")
    return entries


FRAG_A_CLUSTERS = 48   # live fragmented ZIP
FRAG_B_CLUSTERS = 32   # fragmented ZIP that is deleted
FRAG_C_CLUSTERS = 40   # live fragmented spacer
GAP_CLUSTERS = 2
N_FILLERS = 80


def frag_entries(p: Profile, stage: Path) -> list[Entry]:
    """Files used to force fragmentation (see build_images.populate_*)."""
    entries: list[Entry] = []
    cs = p.cluster

    def add(path, data, role):
        dst = stage / path
        dst.parent.mkdir(parents=True, exist_ok=True)
        dst.write_bytes(data)
        os.utime(dst, (1700000000, 1700000000))
        entries.append(Entry(path, None, len(data), sha256_bytes(data), role, 1700000000))

    S = lambda tag: f"{p.name}:{tag}"
    add("Frag/fragmented.zip", make_stored_zip_of_size(S("fa"), FRAG_A_CLUSTERS * cs), "frag")
    add("Archive/old_fragmented.zip", make_stored_zip_of_size(S("fb"), FRAG_B_CLUSTERS * cs), "frag_delete")
    if p.fs.startswith("fat"):
        # FAT: classic recipe - fillers, delete every other, write into the gaps
        for i in range(N_FILLERS):
            add(f"Frag/filler_{i:03d}.bin", rng_bytes(S(f"fill{i}"), GAP_CLUSTERS * cs),
                "filler_delete" if i % 2 == 0 else "filler")
    else:
        # exFAT / NTFS: allocators ignore holes, so interleave three writers
        add("Frag/spacer.bin", rng_bytes(S("fc"), FRAG_C_CLUSTERS * cs), "frag")
    return entries
