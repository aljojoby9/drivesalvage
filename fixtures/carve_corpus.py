#!/usr/bin/env python3
"""Build carve_raw.img: random noise with real files at sector-aligned offsets and no
filesystem at all, so only signature carving can find them.

Usage: carve_corpus.py <images_dir> <cache_dir>
"""
from __future__ import annotations

import hashlib
import io
import json
import random
import sqlite3
import struct
import subprocess
import sys
import tempfile
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from content import make_docx, make_image, make_mp4, make_pdf, make_xlsx, make_zip, text_blob

SIZE = 64 << 20
ALIGN = 512


def wav(seconds: float = 0.5, rate: int = 8000) -> bytes:
    r = random.Random("wav")
    frames = bytes(r.randrange(256) for _ in range(int(seconds * rate)))
    fmt = struct.pack("<4sIHHIIHH", b"fmt ", 16, 1, 1, rate, rate, 1, 8)
    data = b"data" + struct.pack("<I", len(frames)) + frames
    body = b"WAVE" + fmt + data
    return b"RIFF" + struct.pack("<I", len(body)) + body


def sqlite_db() -> bytes:
    with tempfile.TemporaryDirectory() as d:
        path = Path(d) / "t.db"
        con = sqlite3.connect(path)
        con.execute("CREATE TABLE notes(id INTEGER PRIMARY KEY, body TEXT)")
        con.executemany("INSERT INTO notes(body) VALUES (?)", [(f"note {i} " * 20,) for i in range(300)])
        con.commit()
        con.close()
        return path.read_bytes()


def seven_zip() -> bytes | None:
    with tempfile.TemporaryDirectory() as d:
        src = Path(d) / "payload.txt"
        src.write_bytes(text_blob("7z", 40_000, "seven zip payload"))
        out = Path(d) / "a.7z"
        try:
            subprocess.run(["7z", "a", "-bd", "-mtm=off", "-mtc=off", "-mta=off", str(out), str(src)],
                           check=True, capture_output=True)
        except (OSError, subprocess.CalledProcessError):
            return None
        return out.read_bytes()


def ffmpeg_clip(cache: Path, name: str, args: list[str]) -> bytes:
    """A short deterministic clip in the container/codec given by `args`."""
    dst = cache / name
    if not dst.exists():
        cmd = ["ffmpeg", "-v", "error", "-y",
               "-f", "lavfi", "-i", "testsrc2=size=160x120:rate=10:duration=1",
               "-f", "lavfi", "-i", "sine=frequency=330:duration=1",
               "-map_metadata", "-1", "-fflags", "+bitexact", "-threads", "1", *args, str(dst)]
        subprocess.run(cmd, check=True, capture_output=True)
    return dst.read_bytes()


def pillow_image(seed: str, fmt: str, **save_args) -> bytes:
    from PIL import Image
    r = random.Random(seed)
    img = Image.new("RGB", (120, 80))
    img.putdata([(r.randrange(256), r.randrange(256), r.randrange(256)) for _ in range(120 * 80)])
    out = io.BytesIO()
    img.save(out, fmt, **save_args)
    return out.getvalue()


def media_samples(cache: Path) -> list[tuple[str, bytes]]:
    """Formats commonly found on phones, cameras and USB sticks, made by real encoders."""
    video = ["-c:v", "libx264", "-preset", "veryfast", "-pix_fmt", "yuv420p", "-c:a", "aac"]
    return [
        ("mov", ffmpeg_clip(cache, "clip.mov", [*video, "-f", "mov"])),
        ("m4a", ffmpeg_clip(cache, "clip.m4a", ["-vn", "-c:a", "aac", "-f", "ipod"])),
        ("avi", ffmpeg_clip(cache, "clip.avi", ["-c:v", "mjpeg", "-c:a", "pcm_s16le", "-f", "avi"])),
        ("mp3", ffmpeg_clip(cache, "clip.mp3", ["-vn", "-c:a", "libmp3lame", "-b:a", "64k", "-f", "mp3"])),
        ("mkv", ffmpeg_clip(cache, "clip.mkv", [*video, "-f", "matroska"])),
        ("webm", ffmpeg_clip(cache, "clip.webm",
                             ["-c:v", "libvpx", "-b:v", "200k", "-c:a", "libvorbis", "-f", "webm"])),
        ("flac", ffmpeg_clip(cache, "clip.flac", ["-vn", "-c:a", "flac", "-f", "flac"])),
        ("ogg", ffmpeg_clip(cache, "clip.ogg", ["-vn", "-c:a", "libvorbis", "-f", "ogg"])),
        ("opus", ffmpeg_clip(cache, "clip.opus", ["-vn", "-c:a", "libopus", "-ar", "48000", "-f", "opus"])),
        ("tif", pillow_image("carve-tiff", "TIFF")),
        ("webp", pillow_image("carve-webp", "WEBP", quality=80)),
    ]


def samples(cache: Path) -> list[tuple[str, bytes]]:
    items = [
        ("jpg", make_image("carve-a", 320, 200, "JPEG")),
        ("jpg", make_image("carve-b", 64, 64, "JPEG")),
        ("png", make_image("carve-c", 200, 120, "PNG")),
        ("gif", make_image("carve-d", 90, 90, "GIF")),
        ("bmp", make_image("carve-e", 50, 40, "BMP")),
        ("pdf", make_pdf("Carved quarterly report")),
        ("docx", make_docx("Carved letter")),
        ("xlsx", make_xlsx("carve-sheet")),
        ("zip", make_zip({"readme.txt": text_blob("z", 9000, "zip"), "data/x.bin": b"\x00" * 5000})),
        ("wav", wav()),
        ("sqlite", sqlite_db()),
    ]
    mp4 = make_mp4(cache, seed=7)
    if mp4:
        items.append(("mp4", mp4))
    sz = seven_zip()
    if sz:
        items.append(("7z", sz))
    items.extend(media_samples(cache))
    return items


def main(images: Path, cache: Path) -> None:
    cache.mkdir(parents=True, exist_ok=True)
    rng = random.Random("carve-noise")
    disk = bytearray(rng.randbytes(SIZE))
    truth = []
    pos = 1 << 20
    for ext, blob in samples(cache):
        pos = (pos + ALIGN - 1) // ALIGN * ALIGN
        if pos + len(blob) > SIZE:
            raise RuntimeError("carve corpus does not fit")
        disk[pos:pos + len(blob)] = blob
        truth.append({"offset": pos, "len": len(blob), "ext": ext, "sha256": hashlib.sha256(blob).hexdigest()})
        pos += len(blob) + rng.randrange(1, 64) * ALIGN + rng.randrange(1, 300)
    (images / "carve_raw.img").write_bytes(disk)
    manifest = {"image": "carve_raw.img", "derived_from": None, "corruption": "no filesystem: files only in raw noise",
                "size": SIZE, "partition_table": "none", "volumes": [], "files": [], "carve": truth}
    (images / "carve_raw.manifest.json").write_text(json.dumps(manifest, indent=2) + "\n", encoding="utf-8")
    print(f"[fixtures] carve_raw.img: {len(truth)} files ({', '.join(t['ext'] for t in truth)})")


if __name__ == "__main__":
    main(Path(sys.argv[1]), Path(sys.argv[2]))
