#!/usr/bin/env python3
"""Generates the DriveSalvage app icon (SVG, PNG, ICO, ICNS) from one geometry definition.

Requires only Pillow:  pip install pillow

    python scripts/make_icons.py                 # writes assets/icon.{svg,png,ico,icns}
    python scripts/make_icons.py --iconset DIR   # also writes DIR (a macOS .iconset folder)

On macOS, `iconutil -c icns DIR` turns an .iconset into an .icns; the Pillow-written
assets/icon.icns is used otherwise.
"""
import argparse
import sys
from pathlib import Path

from PIL import Image, ImageDraw

SIZE = 1024
SUPERSAMPLE = 2
ICO_SIZES = [16, 24, 32, 48, 64, 128, 256]
ICONSET_SIZES = [16, 32, 128, 256, 512]  # each also written at @2x

GRAD_FROM = (20, 184, 166)   # teal
GRAD_TO = (37, 99, 235)      # blue
SHIELD_FILL = (15, 52, 96)
WHITE = (255, 255, 255)
SLOT = (148, 163, 184)
LED = (20, 184, 166)

BG_RADIUS = 224
DRIVE = (176, 560, 848, 824, 56)  # x0, y0, x1, y1, radius
DRIVE_SLOT = (232, 672, 312, 712, 20)
LED_CENTER = (760, 692, 24)

# Shield outline as SVG-style path commands, shared by the SVG and the raster renderer.
SHIELD_PATH = [
    ("M", (512, 150)),
    ("L", (790, 250)),
    ("L", (790, 470)),
    ("C", (790, 620), (670, 720), (512, 790)),
    ("C", (354, 720), (234, 620), (234, 470)),
    ("L", (234, 250)),
    ("Z",),
]
SHIELD_INSET = 0.93
SHIELD_CENTER = (512, 470)
CHECK = [(400, 460), (485, 545), (630, 380)]
CHECK_WIDTH = 48


def path_to_svg(path):
    parts = []
    for cmd in path:
        coords = " ".join(f"{x},{y}" for x, y in cmd[1:])
        parts.append(f"{cmd[0]}{coords}")
    return " ".join(parts)


def flatten(path, steps=24):
    """Polyline approximation of the path, enough for a filled polygon."""
    points, cur = [], (0, 0)
    for cmd in path:
        if cmd[0] in ("M", "L"):
            cur = cmd[1]
            points.append(cur)
        elif cmd[0] == "C":
            p0, (p1, p2, p3) = cur, cmd[1:]
            for i in range(1, steps + 1):
                t = i / steps
                u = 1 - t
                points.append(tuple(
                    u**3 * p0[k] + 3 * u * u * t * p1[k] + 3 * u * t * t * p2[k] + t**3 * p3[k]
                    for k in (0, 1)
                ))
            cur = p3
    return points


def scale_about(points, center, factor):
    cx, cy = center
    return [(cx + (x - cx) * factor, cy + (y - cy) * factor) for x, y in points]


def make_svg():
    x0, y0, x1, y1, r = DRIVE
    sx0, sy0, sx1, sy1, sr = DRIVE_SLOT
    lx, ly, lr = LED_CENTER
    cx, cy = SHIELD_CENTER
    shield = path_to_svg(SHIELD_PATH)
    check = " ".join(f"{x},{y}" for x, y in CHECK)
    rgb = lambda c: "#%02x%02x%02x" % c
    return f"""<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {SIZE} {SIZE}" width="{SIZE}" height="{SIZE}">
  <defs>
    <linearGradient id="bg" x1="0" y1="0" x2="1" y2="1">
      <stop offset="0" stop-color="{rgb(GRAD_FROM)}"/>
      <stop offset="1" stop-color="{rgb(GRAD_TO)}"/>
    </linearGradient>
  </defs>
  <rect width="{SIZE}" height="{SIZE}" rx="{BG_RADIUS}" fill="url(#bg)"/>
  <rect x="{x0}" y="{y0}" width="{x1 - x0}" height="{y1 - y0}" rx="{r}" fill="{rgb(WHITE)}"/>
  <rect x="{sx0}" y="{sy0}" width="{sx1 - sx0}" height="{sy1 - sy0}" rx="{sr}" fill="{rgb(SLOT)}"/>
  <circle cx="{lx}" cy="{ly}" r="{lr}" fill="{rgb(LED)}"/>
  <path d="{shield}" fill="{rgb(WHITE)}"/>
  <path d="{shield}" fill="{rgb(SHIELD_FILL)}" transform="translate({cx} {cy}) scale({SHIELD_INSET}) translate({-cx} {-cy})"/>
  <polyline points="{check}" fill="none" stroke="{rgb(WHITE)}" stroke-width="{CHECK_WIDTH}" stroke-linecap="round" stroke-linejoin="round"/>
</svg>
"""


def gradient_background():
    img = Image.new("RGB", (SIZE, SIZE))
    px = img.load()
    span = 2 * (SIZE - 1)
    for y in range(SIZE):
        for x in range(SIZE):
            t = (x + y) / span
            px[x, y] = tuple(round(a + (b - a) * t) for a, b in zip(GRAD_FROM, GRAD_TO))
    return img


def render_master():
    k = SUPERSAMPLE
    big = SIZE * k
    s = lambda v: v * k

    mask = Image.new("L", (big, big), 0)
    ImageDraw.Draw(mask).rounded_rectangle((0, 0, big - 1, big - 1), radius=s(BG_RADIUS), fill=255)
    mask = mask.resize((SIZE, SIZE), Image.LANCZOS)

    base = gradient_background().convert("RGBA")
    base.putalpha(mask)

    layer = Image.new("RGBA", (big, big), (0, 0, 0, 0))
    d = ImageDraw.Draw(layer)
    x0, y0, x1, y1, r = DRIVE
    d.rounded_rectangle((s(x0), s(y0), s(x1), s(y1)), radius=s(r), fill=WHITE)
    sx0, sy0, sx1, sy1, sr = DRIVE_SLOT
    d.rounded_rectangle((s(sx0), s(sy0), s(sx1), s(sy1)), radius=s(sr), fill=SLOT)
    lx, ly, lr = LED_CENTER
    d.ellipse((s(lx - lr), s(ly - lr), s(lx + lr), s(ly + lr)), fill=LED)

    outline = flatten(SHIELD_PATH)
    d.polygon([(s(x), s(y)) for x, y in outline], fill=WHITE)
    inner = scale_about(outline, SHIELD_CENTER, SHIELD_INSET)
    d.polygon([(s(x), s(y)) for x, y in inner], fill=SHIELD_FILL)

    check = [(s(x), s(y)) for x, y in CHECK]
    d.line(check, fill=WHITE, width=s(CHECK_WIDTH), joint="curve")
    for x, y in (check[0], check[-1]):
        rr = s(CHECK_WIDTH) / 2
        d.ellipse((x - rr, y - rr, x + rr, y + rr), fill=WHITE)

    layer = layer.resize((SIZE, SIZE), Image.LANCZOS)
    return Image.alpha_composite(base, layer)


def write_iconset(master, directory):
    directory.mkdir(parents=True, exist_ok=True)
    for base in ICONSET_SIZES:
        for scale, suffix in ((1, ""), (2, "@2x")):
            px = base * scale
            master.resize((px, px), Image.LANCZOS).save(directory / f"icon_{base}x{base}{suffix}.png")


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--out", type=Path, default=Path(__file__).resolve().parent.parent / "assets")
    parser.add_argument("--iconset", type=Path, help="also write a macOS .iconset folder here")
    args = parser.parse_args()

    args.out.mkdir(parents=True, exist_ok=True)
    master = render_master()

    (args.out / "icon.svg").write_text(make_svg(), encoding="utf-8")
    master.save(args.out / "icon.png")
    master.save(args.out / "icon.ico", sizes=[(n, n) for n in ICO_SIZES])
    master.save(args.out / "icon.icns", format="ICNS")
    if args.iconset:
        write_iconset(master, args.iconset)
    print(f"wrote icons to {args.out}")


if __name__ == "__main__":
    sys.exit(main())
