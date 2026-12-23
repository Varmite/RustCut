# Draws the app's icon: a play button dissolving on its left.  python tools/icon.py  writes assets/icon.svg, .png and .ico
import math, os, struct, zlib

RED, DARK = (230, 75, 61), (30, 31, 38)
LEFT, WIDTH, HALF = 0.25, 0.58, 0.31  # the triangle, in icon sizes
STRIPS = [(0.0, 0.10), (0.21, 0.40), (0.51, 1.0)]  # what's left of it, from its left side to its tip; as in manager::logo

def strips():
    for a, b in STRIPS:
        ya, yb = HALF * (1 - a), HALF * (1 - b)
        xa, xb = LEFT + a * WIDTH, LEFT + b * WIDTH
        yield [(xa, 0.5 - ya), (xb, 0.5 - yb), (xb, 0.5 + yb), (xa, 0.5 + ya)]

def colour(x, y):
    if abs(2 * x - 1) ** 5 + abs(2 * y - 1) ** 5 > 1:
        return None
    u = (x - LEFT) / WIDTH
    return RED if any(a <= u <= b for a, b in STRIPS) and abs(y - 0.5) <= HALF * (1 - u) else DARK

def pixels(n, ss):
    out = bytearray()
    for y in range(n):
        out.append(0)  # PNG: no filter on this row
        for x in range(n):
            hits = [c for j in range(ss) for i in range(ss) if (c := colour((x + (i + .5) / ss) / n, (y + (j + .5) / ss) / n))]
            out += bytes(round(sum(c[k] for c in hits) / len(hits)) if hits else 0 for k in range(3)) + bytes([round(255 * len(hits) / ss ** 2)])
    return bytes(out)

def png(n):
    chunk = lambda t, d: struct.pack(">I", len(d)) + t + d + struct.pack(">I", zlib.crc32(t + d))
    return b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", n, n, 8, 6, 0, 0, 0)) + chunk(b"IDAT", zlib.compress(pixels(n, 4), 9)) + chunk(b"IEND", b"")

def dib(n):
    """The uncompressed kind that Windows wants for the small sizes: bottom row first, BGRA, then an empty mask."""
    p, row = pixels(n, 8), 4 * n + 1
    rows = [p[i + 1:i + row] for i in range(0, len(p), row)][::-1]
    bgra = b"".join(bytes((r[i + 2], r[i + 1], r[i], r[i + 3])) for r in rows for i in range(0, 4 * n, 4))
    return struct.pack("<IiiHHIIiiII", 40, n, 2 * n, 1, 32, 0, 0, 0, 0, 0, 0) + bgra + bytes((n + 31) // 32 * 4 * n)

here = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "assets")
images = {n: png(n) if n == 256 else dib(n) for n in (16, 20, 24, 32, 40, 48, 64, 256)}
open(os.path.join(here, "icon.png"), "wb").write(images[256])
at, head, body = 6 + 16 * len(images), struct.pack("<HHH", 0, 1, len(images)), b""
for n, d in images.items():
    head += struct.pack("<BBBBHHII", n % 256, n % 256, 0, 0, 1, 32, len(d), at + len(body))
    body += d
open(os.path.join(here, "icon.ico"), "wb").write(head + body)

power = lambda v: math.copysign(abs(v) ** (2 / 5), v)
tile = [(256 + 256 * power(math.cos(i * math.tau / 160)), 256 + 256 * power(math.sin(i * math.tau / 160))) for i in range(160)]
poly = lambda pts, c: '<polygon fill="#%02x%02x%02x" points="%s"/>' % (*c, " ".join(f"{x:.1f},{y:.1f}" for x, y in pts))
svg = [poly(tile, DARK)] + [poly([(x * 512, y * 512) for x, y in s], RED) for s in strips()]
open(os.path.join(here, "icon.svg"), "w", newline="\n").write('<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 512 512">\n' + "\n".join(svg) + "\n</svg>\n")
