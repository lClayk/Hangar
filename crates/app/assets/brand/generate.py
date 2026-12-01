# /// script
# requires-python = ">=3.12"
# dependencies = ["resvg-py==0.5.0", "pillow==13.0.0"]
# ///
"""Builds Hangar's icon files from the Gate mark. Run from anywhere: `uv run crates/app/assets/brand/generate.py`.

gate.svg (the app icon) and gate-glyph.svg (the one-color tray glyph) are the masters. Sizes up to 64 px are
redrawn from the same shape with their straight edges on whole pixels (the table below), so small icons stay crisp
instead of being blurry downscales. Writes:

- hangar.ico: the app icon (Hangar.exe, its window and taskbar button), 16 to 256 px.
- tray-white.ico, tray-black.ico: the tray glyph for dark and light taskbars, 16 to 48 px.
- site/public/favicon.svg and apple-touch-icon.png for the landing page.
"""

import io
import re
import struct
from pathlib import Path

from PIL import Image
from resvg_py import svg_to_bytes

BRAND = Path(__file__).resolve().parent
SITE = BRAND.parents[3] / "site" / "public"
TILE = (BRAND / "gate.svg").read_text(encoding="utf-8")
GLYPH = (BRAND / "gate-glyph.svg").read_text(encoding="utf-8")

# The arch's curve as fractions of its half width and height: the tile's mark and the tray glyph differ a little.
TILE_CURVE = ((19 / 73, 25 / 44), (45 / 73, 1))
GLYPH_CURVE = ((2 / 7, 2.5 / 4), (4.5 / 7, 1))

# Per size: tile margin and corner radius, then the mark's left, right, jamb width, crown, shoulder, bay top, bottom.
APP = {
    16: (0, 4.5, (3, 13, 2, 5, 8, 8, 11)),
    20: (1, 5, (4, 16, 2, 6, 10, 10, 13)),
    24: (1, 6.5, (5, 19, 2, 7.5, 12, 12, 16)),
    32: (1, 8.5, (7, 25, 3, 10, 16, 16, 21)),
    40: (1, 11, (8, 32, 4, 13, 21, 21, 27)),
    48: (2, 12.5, (11, 37, 4, 16.5, 25, 25, 32)),
    64: (2, 17, (14, 50, 6, 22, 33, 33, 43)),
}
# The tray glyph's small sizes run heavier than the master (wider jambs, a solid band under the roof's shoulders,
# taller), so it reads as strongly as the tray's other icons instead of a thin arch.
TRAY = {
    16: (1, 15, 3, 4, 8, 9, 13),
    20: (1, 19, 3, 5, 10, 11, 16),
    24: (2, 22, 4, 6, 12, 13, 19),
    32: (2, 30, 5, 8, 16, 17, 25),
    40: (3, 37, 5, 12, 22, 22, 30),
    48: (3, 45, 6, 15, 27, 26, 36),
}


def num(value: float) -> str:
    return f"{value:.3f}".rstrip("0").rstrip(".")


def mark(left, right, jamb, crown, shoulder, bay, bottom, curve) -> str:
    """The Gate outline: two jambs and an arched roof around a bay open at the bottom."""
    (ax, ay), (bx, by) = curve
    half, rise = (right - left) / 2, shoulder - crown
    points = [
        (left + ax * half, shoulder - ay * rise),
        (left + bx * half, shoulder - by * rise),
        (left + half, crown),
        (right - bx * half, shoulder - by * rise),
        (right - ax * half, shoulder - ay * rise),
        (right, shoulder),
    ]
    p = [f"{num(x)} {num(y)}" for x, y in points]
    return (
        f"M{num(left)} {num(bottom)}V{num(shoulder)}C{p[0]} {p[1]} {p[2]}C{p[3]} {p[4]} {p[5]}"
        f"V{num(bottom)}H{num(right - jamb)}V{num(bay)}H{num(left + jamb)}V{num(bottom)}Z"
    )


def squircle(size: float, margin: float, radius: float) -> str:
    """The tile's rounded square, with the master's smooth corners."""
    a, b, k = margin, size - margin, radius * 0.671
    r = radius
    return (
        f"M{num(a + r)} {num(a)}H{num(b - r)}C{num(b - r + k)} {num(a)} {num(b)} {num(a + r - k)} {num(b)} {num(a + r)}"
        f"V{num(b - r)}C{num(b)} {num(b - r + k)} {num(b - r + k)} {num(b)} {num(b - r)} {num(b)}"
        f"H{num(a + r)}C{num(a + r - k)} {num(b)} {num(a)} {num(b - r + k)} {num(a)} {num(b - r)}"
        f"V{num(a + r)}C{num(a)} {num(a + r - k)} {num(a + r - k)} {num(a)} {num(a + r)} {num(a)}Z"
    )


def app_svg(size: int) -> str:
    """The app icon redrawn for one small size: the master's colors on a pixel-snapped tile and mark."""
    if size not in APP:
        return TILE
    margin, radius, shape = APP[size]
    svg = TILE.replace('width="256" height="256" viewBox="0 0 256 256"', f'width="{size}" height="{size}" viewBox="0 0 {size} {size}"')
    tile, rim = squircle(size, margin, radius), squircle(size, margin + 0.5, radius - 0.5)
    # The first tile path is the fill; the second carries the light and the edge, here a one-pixel rim inside the
    # tile, since the master's two-unit edge straddling it would smear at these sizes.
    svg = re.sub(r'd="M77 8[^"]*"', f'd="{tile}"', svg, count=1)
    svg = re.sub(r'd="M77 8[^"]*"(.*?)stroke-width="2"', lambda m: f'd="{rim}"{m[1]}stroke-width="1"', svg, count=1)
    return re.sub(r'd="M55 171[^"]*"', f'd="{mark(*shape, TILE_CURVE)}"', svg)


def glyph_svg(size: int, color: str) -> str:
    svg = GLYPH.replace('width="16" height="16" viewBox="0 0 16 16"', f'width="{size}" height="{size}" viewBox="0 0 {size} {size}"')
    svg = re.sub(r'd="M1 12[^"]*"', f'd="{mark(*TRAY[size], GLYPH_CURVE)}"', svg)
    return svg.replace('fill="currentColor"', f'fill="{color}"')


def render(svg: str, size: int) -> Image.Image:
    data = svg_to_bytes(svg_string=svg, width=size, height=size)
    return Image.open(io.BytesIO(bytes(data))).convert("RGBA")


def ico(images: list[Image.Image]) -> bytes:
    """An .ico with one entry per image: 32-bit bitmaps for small sizes, PNG for 256 px."""
    entries = []
    for image in images:
        w, h = image.size
        if w >= 256:
            buffer = io.BytesIO()
            image.save(buffer, "PNG", optimize=True)
            entries.append((w, buffer.getvalue()))
            continue
        rows = [image.crop((0, y, w, y + 1)).tobytes("raw", "BGRA") for y in reversed(range(h))]
        stride = (w + 31) // 32 * 4
        mask = bytearray()
        for y in reversed(range(h)):
            row = bytearray(stride)
            for x in range(w):
                if image.getpixel((x, y))[3] == 0:
                    row[x // 8] |= 0x80 >> x % 8
            mask += row
        header = struct.pack("<IiiHHIIiiII", 40, w, h * 2, 1, 32, 0, len(mask) + w * h * 4, 0, 0, 0, 0)
        entries.append((w, header + b"".join(rows) + mask))
    out = struct.pack("<HHH", 0, 1, len(entries))
    offset = 6 + 16 * len(entries)
    for size, data in entries:
        out += struct.pack("<BBBBHHII", size % 256, size % 256, 0, 0, 1, 32, len(data), offset)
        offset += len(data)
    return out + b"".join(data for _, data in entries)


def main() -> None:
    app = [render(app_svg(size), size) for size in (*APP, 256)]
    (BRAND / "hangar.ico").write_bytes(ico(app))
    for name, color in (("white", "#ffffff"), ("black", "#000000")):
        glyphs = [render(glyph_svg(size, color), size) for size in TRAY]
        (BRAND / f"tray-{name}.ico").write_bytes(ico(glyphs))
    (SITE / "favicon.svg").write_text(TILE, encoding="utf-8", newline="\n")
    # Apple rounds the corners itself, so the touch icon is the tile's colors edge to edge.
    touch = TILE.replace('width="256" height="256" viewBox="0 0 256 256"', 'width="180" height="180" viewBox="8 8 240 240"')
    touch = touch.replace('stroke="url(#edge)" stroke-width="2"', "")
    touch = re.sub(r'd="M77 8[^"]*"', 'd="M8 8h240v240H8Z"', touch)
    render(touch, 180).convert("RGB").save(SITE / "apple-touch-icon.png", optimize=True)


if __name__ == "__main__":
    main()
