#!/usr/bin/env python3
"""Draw the Tenure icon and write tenure.ico (and tenure-256.png for the window icon).

Four rounded squares in the kind hues of the interface (heap dump indigo, javacore teal,
Snap trace orange, system core magenta) close in on a light keystone at the centre: the
four files of one dump set, brought together. Standard library only, so it runs anywhere:

    python3 crates/tenure-app/assets/make_icon.py [--preview DIR]

Every size is drawn directly on its own pixel grid, not scaled from a master, so tile edges
and gaps land on whole pixels and stay sharp at 16 px. Coverage is 16x16 supersampled.
"""

import os
import struct
import sys
import zlib

HERE = os.path.dirname(os.path.abspath(__file__))
SIZES = [16, 20, 24, 32, 40, 48, 64, 128, 256]

# Light-theme kind hues from theme.rs: they hold up on both light and dark taskbars.
INDIGO = (0x4B, 0x48, 0xD6)
TEAL = (0x0E, 0x8A, 0x9C)
ORANGE = (0xC7, 0x5B, 0x12)
MAGENTA = (0xA8, 0x3A, 0x8C)
KEYSTONE = (0xF8, 0xF8, 0xFA)
# The keystone's rim is the interface's text graphite: it keeps the white keystone visible on
# a white Explorer window, and disappears into a dark taskbar, where the white alone reads.
RIM = (0x1B, 0x1B, 0x20)
SS = 16


def geometry(n):
    """Whole-pixel layout for an n-pixel icon: margin, gap between tiles, tile side."""
    margin = {16: 0, 20: 1, 24: 1, 32: 1, 40: 2}.get(n, round(n / 16))
    gap = {16: 2, 20: 2, 24: 2, 32: 2, 40: 4}.get(n, round(n / 16))
    if (n - 2 * margin - gap) % 2:
        gap += 1
    return margin, gap, (n - 2 * margin - gap) // 2


def rounded_box(px, py, x0, y0, x1, y1, r):
    """Signed distance from (px, py) to a rounded rectangle; negative inside."""
    cx, cy = (x0 + x1) / 2, (y0 + y1) / 2
    hx, hy = (x1 - x0) / 2 - r, (y1 - y0) / 2 - r
    dx, dy = abs(px - cx) - hx, abs(py - cy) - hy
    ox, oy = max(dx, 0.0), max(dy, 0.0)
    return (ox * ox + oy * oy) ** 0.5 + min(max(dx, dy), 0.0) - r


def diamond(px, py, c, h, r):
    """Signed distance to a square of half-diagonal h rotated 45 degrees, corners rounded by r."""
    # Rotate into the square's frame; half side is h / sqrt(2).
    s = 0.7071067811865476
    u, v = (px - c) * s + (py - c) * s, (px - c) * s - (py - c) * s
    a = h * s
    return rounded_box(u, v, -a, -a, a, a, r)


def render(n):
    margin, gap, tile = geometry(n)
    radius = tile * 0.30
    c = n / 2
    # Keystone: a diamond sitting in the crossing of the gaps, biting into each tile's inner
    # corner. Below 24 px there is no room for it to read, so the small sizes show the tiles.
    keystone = n >= 24
    h = tile * 0.50 if keystone else 0.0
    rim = max(1.0, n / 64)
    cut = h + gap * 0.75  # the transparent channel around the keystone matches the gaps
    tiles = [
        (margin, margin, INDIGO),
        (margin + tile + gap, margin, TEAL),
        (margin, margin + tile + gap, ORANGE),
        (margin + tile + gap, margin + tile + gap, MAGENTA),
    ]
    pixels = bytearray(n * n * 4)
    step = 1.0 / SS
    for y in range(n):
        for x in range(n):
            acc = [0.0, 0.0, 0.0, 0.0]
            for sy in range(SS):
                py = y + (sy + 0.5) * step
                for sx in range(SS):
                    px = x + (sx + 0.5) * step
                    colour, shade = None, 1.0
                    d = diamond(px, py, c, h, h * 0.18) if keystone else 1.0
                    if d <= 0:
                        colour = KEYSTONE if d < -rim else RIM
                    else:
                        for tx, ty, hue in tiles:
                            if rounded_box(px, py, tx, ty, tx + tile, ty + tile, radius) <= 0:
                                if keystone and diamond(px, py, c, cut, cut * 0.18) <= 0:
                                    break
                                colour = hue
                                # A faint top-to-bottom lift, the interface's one-pixel highlight
                                # in spirit; only where there are enough pixels to carry it.
                                if n >= 48:
                                    shade = 1.08 - 0.16 * (py - ty) / tile
                                break
                    if colour:
                        acc[0] += min(255.0, colour[0] * shade)
                        acc[1] += min(255.0, colour[1] * shade)
                        acc[2] += min(255.0, colour[2] * shade)
                        acc[3] += 1.0
            o = (y * n + x) * 4
            if acc[3]:
                for i in range(3):
                    pixels[o + i] = round(acc[i] / acc[3])
                pixels[o + 3] = round(255 * acc[3] / (SS * SS))
    return bytes(pixels)


def png(n, rgba):
    def chunk(kind, data):
        return struct.pack(">I", len(data)) + kind + data + struct.pack(">I", zlib.crc32(kind + data))

    raw = b"".join(b"\0" + rgba[y * n * 4:(y + 1) * n * 4] for y in range(n))
    return (b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", n, n, 8, 6, 0, 0, 0))
            + chunk(b"IDAT", zlib.compress(raw, 9)) + chunk(b"IEND", b""))


def dib(n, rgba):
    """A 32-bit BMP icon image: BITMAPINFOHEADER, bottom-up BGRA rows, then the AND mask."""
    header = struct.pack("<IiiHHIIiiII", 40, n, n * 2, 1, 32, 0, 0, 0, 0, 0, 0)
    rows = []
    for y in reversed(range(n)):
        row = rgba[y * n * 4:(y + 1) * n * 4]
        rows.append(b"".join(bytes((row[i + 2], row[i + 1], row[i], row[i + 3])) for i in range(0, len(row), 4)))
    stride = ((n + 31) // 32) * 4
    mask = []
    for y in reversed(range(n)):
        bits = bytearray(stride)
        for x in range(n):
            if rgba[(y * n + x) * 4 + 3] == 0:
                bits[x // 8] |= 0x80 >> (x % 8)
        mask.append(bytes(bits))
    return header + b"".join(rows) + b"".join(mask)


def ico(images):
    """images: list of (size, bytes). PNG for 128 px and up, BMP below, as Windows expects."""
    out = struct.pack("<HHH", 0, 1, len(images))
    offset = 6 + 16 * len(images)
    for n, data in images:
        out += struct.pack("<BBBBHHII", n % 256, n % 256, 0, 0, 1, 32, len(data), offset)
        offset += len(data)
    return out + b"".join(data for _, data in images)


def preview(path, rendered):
    """A contact sheet on light and dark grounds, each size magnified to read single pixels."""
    zoom = 4
    cells = [(n, rgba, z) for n, rgba in rendered for z in [max(1, min(zoom, 256 // n))]]
    width = sum(n * z + 16 for n, _, z in cells) + 16
    height = 2 * (256 + 32)
    sheet = bytearray(width * height * 4)
    for band, ground in enumerate([(0xF3, 0xF3, 0xF3), (0x20, 0x20, 0x20)]):
        for y in range(band * 288, (band + 1) * 288):
            for x in range(width):
                sheet[(y * width + x) * 4:(y * width + x) * 4 + 4] = bytes(ground + (255,))
        x0 = 16
        for n, rgba, z in cells:
            for y in range(n * z):
                for x in range(n * z):
                    s = ((y // z) * n + x // z) * 4
                    a = rgba[s + 3] / 255
                    d = ((band * 288 + 16 + y) * width + x0 + x) * 4
                    for i in range(3):
                        sheet[d + i] = round(rgba[s + i] * a + ground[i] * (1 - a))
            x0 += n * z + 16
    with open(path, "wb") as f:
        f.write(png_wh(width, height, bytes(sheet)))


def png_wh(w, h, rgba):
    def chunk(kind, data):
        return struct.pack(">I", len(data)) + kind + data + struct.pack(">I", zlib.crc32(kind + data))

    raw = b"".join(b"\0" + rgba[y * w * 4:(y + 1) * w * 4] for y in range(h))
    return (b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", w, h, 8, 6, 0, 0, 0))
            + chunk(b"IDAT", zlib.compress(raw, 9)) + chunk(b"IEND", b""))


def main():
    rendered = [(n, render(n)) for n in SIZES]
    images = [(n, png(n, rgba) if n >= 128 else dib(n, rgba)) for n, rgba in rendered]
    with open(os.path.join(HERE, "tenure.ico"), "wb") as f:
        f.write(ico(images))
    with open(os.path.join(HERE, "tenure-256.png"), "wb") as f:
        f.write(png(256, dict(rendered)[256]))
    if "--preview" in sys.argv:
        out = sys.argv[sys.argv.index("--preview") + 1]
        os.makedirs(out, exist_ok=True)
        preview(os.path.join(out, "sheet.png"), rendered)
        for n, rgba in rendered:
            with open(os.path.join(out, f"tenure-{n}.png"), "wb") as f:
                f.write(png(n, rgba))


if __name__ == "__main__":
    main()
