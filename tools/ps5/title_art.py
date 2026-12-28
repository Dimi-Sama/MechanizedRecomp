"""Makes the two backgrounds that a PS5 shows for a title from a picture: python title_art.py PICTURE FOLDER

FOLDER is the title's sce_sys. pic0.dds is shown when the title is chosen in the console's menu, pic1.dds while it starts. Both are
3840x2160 in BC7. Needs Pillow. A picture from the game's disc is for the owner's own console only: never put it into the
repository or into an archive for others.
"""

import struct
import sys
from multiprocessing import Pool
from pathlib import Path

W, H = 3840, 2160
# The header that consoles are known to take: one level, depth 1, straight alpha.
HEADER = (
    b"DDS " + struct.pack("<7I", 124, 0xA1007, H, W, W * H, 1, 1) + bytes(44) + struct.pack("<2I4s", 32, 4, b"DX10")
    + bytes(20) + struct.pack("<I", 0x1000) + bytes(16) + struct.pack("<5I", 98, 3, 0, 1, 1)
)
assert len(HEADER) == 148


def block(px):
    """16 opaque colours in mode 6: two ends of a line with 16 steps between them."""
    lo, hi = [min(p[c] for p in px) for c in range(3)], [max(p[c] for p in px) for c in range(3)]
    size = [h - l for l, h in zip(lo, hi)]
    main = size.index(max(size))
    middle = [sum(p[c] for p in px) / 16 for c in range(3)]
    for c in range(3):
        # A colour that falls where the main one rises.
        if c != main and sum((p[c] - middle[c]) * (p[main] - middle[main]) for p in px) < 0:
            lo[c], hi[c] = hi[c], lo[c]
    # Seven bits and a last one that is always 1, which full alpha needs.
    a, b = [v >> 1 for v in lo], [v >> 1 for v in hi]
    way = [(y - x) * 2 for x, y in zip(a, b)]
    long = sum(d * d for d in way)
    steps = [0] * 16
    if long:
        start = [x * 2 + 1 for x in a]
        for n, p in enumerate(px):
            t = sum((p[c] - start[c]) * way[c] for c in range(3)) / long
            steps[n] = max(0, min(15, int(t * 15 + 0.5)))
    if steps[0] > 7:
        # The first step has only three bits.
        a, b, steps = b, a, [15 - s for s in steps]
    bits, at = 1 << 6, 7
    for value, width in [*((v, 7) for c in range(3) for v in (a[c], b[c])), (127, 7), (127, 7), (1, 1), (1, 1)]:
        bits |= value << at
        at += width
    for n, s in enumerate(steps):
        bits |= s << at
        at += 3 if n == 0 else 4
    return bits.to_bytes(16, "little")


def rows(data):
    """A strip of the picture, four lines high or a multiple of it."""
    out = []
    for top in range(0, len(data), W * 3 * 4):
        lines = [data[top + W * 3 * y : top + W * 3 * (y + 1)] for y in range(4)]
        for x in range(0, W * 3, 12):
            out.append(block([line[x + n : x + n + 3] for line in lines for n in (0, 3, 6, 9)]))
    return b"".join(out)


def convert(picture):
    from PIL import Image, ImageOps

    data = ImageOps.fit(Image.open(picture).convert("RGB"), (W, H), Image.Resampling.LANCZOS).tobytes()
    strip = W * 3 * 36
    with Pool(8) as pool:
        return HEADER + b"".join(pool.map(rows, [data[n : n + strip] for n in range(0, len(data), strip)]))


if __name__ == "__main__":
    made = convert(sys.argv[1])
    for name in ("pic0.dds", "pic1.dds"):
        Path(sys.argv[2], name).write_bytes(made)
        print(name, len(made))
