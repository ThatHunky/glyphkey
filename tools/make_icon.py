"""Draws Glyphkey's artwork into assets/: the app icons (a keycap with an accent bar) and the
installer's side panel and header strip.

Standard library only. Run from the project root:  python tools/make_icon.py
"""

import struct
import zlib
from pathlib import Path

SIZES = [16, 20, 24, 32, 40, 48, 64, 256]
SS = 4  # supersamples per axis, for anti-aliased edges

YELLOW = (245, 196, 0)
GREY = (140, 140, 140)
BODY = (52, 57, 68)
FACE_TOP = (108, 116, 132)
FACE_BOTTOM = (82, 89, 104)
PANEL = (30, 33, 40)  # installer side panel
WHITE = (255, 255, 255)


def in_rrect(x, y, x0, y0, x1, y1, r):
    cx = min(max(x, x0 + r), x1 - r)
    cy = min(max(y, y0 + r), y1 - r)
    return x0 <= x <= x1 and y0 <= y <= y1 and (x - cx) ** 2 + (y - cy) ** 2 <= r * r


def color_at(x, y, accent):
    """Colour of the keycap at (x, y) in 0..1 units, or None where it's transparent."""
    if in_rrect(x, y, 0.32, 0.40, 0.68, 0.50, 0.05):
        return accent
    if in_rrect(x, y, 0.14, 0.10, 0.86, 0.78, 0.14):
        t = (y - 0.10) / 0.68
        return tuple(round(a + (b - a) * t) for a, b in zip(FACE_TOP, FACE_BOTTOM))
    if in_rrect(x, y, 0.04, 0.06, 0.96, 0.96, 0.20):
        return BODY
    return None


def keycap(size, accent):
    """size×size RGBA pixels, rows top to bottom."""
    rows = []
    for py in range(size):
        row = []
        for px in range(size):
            r = g = b = n = 0
            for sy in range(SS):
                for sx in range(SS):
                    c = color_at((px + (sx + 0.5) / SS) / size, (py + (sy + 0.5) / SS) / size, accent)
                    if c:
                        r, g, b, n = r + c[0], g + c[1], b + c[2], n + 1
            row.append((r // n, g // n, b // n, round(255 * n / SS**2)) if n else (0, 0, 0, 0))
        rows.append(row)
    return rows


def png(rows):
    size = len(rows)
    raw = b"".join(b"\0" + b"".join(bytes(p) for p in row) for row in rows)

    def chunk(kind, data):
        return struct.pack(">I", len(data)) + kind + data + struct.pack(">I", zlib.crc32(kind + data))

    header = struct.pack(">IIBBBBB", size, size, 8, 6, 0, 0, 0)  # 8-bit RGBA
    return b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", header) + chunk(b"IDAT", zlib.compress(raw, 9)) + chunk(b"IEND", b"")


def write_ico(path, accent):
    images = [png(keycap(s, accent)) for s in SIZES]
    out = struct.pack("<HHH", 0, 1, len(images))
    offset = 6 + 16 * len(images)
    for size, data in zip(SIZES, images):
        dim = 0 if size >= 256 else size
        out += struct.pack("<BBBBHHII", dim, dim, 0, 0, 1, 32, len(data), offset)
        offset += len(data)
    path.write_bytes(out + b"".join(images))
    print(f"wrote {path}")


def canvas(w, h, fill):
    return [[fill] * w for _ in range(h)]


def paste(dst, rows, x0, y0):
    """Alpha-blends RGBA `rows` onto the RGB canvas `dst` at (x0, y0)."""
    for y, row in enumerate(rows):
        for x, (r, g, b, a) in enumerate(row):
            if a:
                br, bg, bb = dst[y0 + y][x0 + x]
                dst[y0 + y][x0 + x] = tuple(round(c * a / 255 + d * (255 - a) / 255) for c, d in ((r, br), (g, bg), (b, bb)))


def write_bmp(path, img):
    """24-bit BMP, the format WiX wants for its dialog bitmaps."""
    h, w = len(img), len(img[0])
    stride = (w * 3 + 3) & ~3
    pixels = b"".join(
        b"".join(bytes((b, g, r)) for r, g, b in row).ljust(stride, b"\0") for row in reversed(img)
    )
    header = struct.pack("<2sIHHI", b"BM", 54 + len(pixels), 0, 0, 54)
    info = struct.pack("<IiiHHIIiiII", 40, w, h, 1, 24, 0, len(pixels), 2835, 2835, 0, 0)
    path.write_bytes(header + info + pixels)
    print(f"wrote {path}")


def installer_art(assets):
    # Welcome/finish pages: 493×312, WiX writes its text on the right (x ≥ 164), so keep that white.
    dialog = canvas(493, 312, WHITE)
    for y in range(312):
        for x in range(164):
            dialog[y][x] = PANEL
    paste(dialog, keycap(96, YELLOW), (164 - 96) // 2, 96)
    write_bmp(assets / "installer-dialog.bmp", dialog)

    # Header strip on the other pages: 493×58, title text is on the left, so the keycap goes right.
    banner = canvas(493, 58, WHITE)
    paste(banner, keycap(42, YELLOW), 493 - 42 - 12, 8)
    write_bmp(assets / "installer-banner.bmp", banner)


if __name__ == "__main__":
    assets = Path(__file__).resolve().parent.parent / "assets"
    assets.mkdir(exist_ok=True)
    write_ico(assets / "glyphkey.ico", YELLOW)
    write_ico(assets / "glyphkey-paused.ico", GREY)
    installer_art(assets)
    (assets / "preview.png").write_bytes(png(keycap(256, YELLOW)))
