"""Makes the pictures that the PS5 shows behind a title on its home screen.

usage: presentation.py PICTURE TITLE_FOLDER

PICTURE is any 16:9 picture. The folder gets pic0.dds and pic1.dds (3840x2160, BC7) and pic1.png (1920x1080), which
link_title.sh takes along. They are not kept in the repository, only the picture is. Needs pillow and etcpak.

The music there is `snd0.at9`, at most 2 MiB, made with https://github.com/blackbearreloaded/ps5-at9-converter:
ps5_at9.py --input MUSIC --output TITLE_FOLDER/snd0.at9 --duration max
"""

import struct
import sys
from pathlib import Path

import etcpak
from PIL import Image

W, H = 3840, 2160
BC7_UNORM = 98


def main(source, folder):
    picture = Image.open(source).convert("RGB")
    w, h = picture.size
    if abs(w * 9 - h * 16) > h:
        # Cut as little as possible, and evenly.
        wide = w * 9 > h * 16
        size = (h * 16 // 9, h) if wide else (w, w * 9 // 16)
        left, top = (w - size[0]) // 2, (h - size[1]) // 2
        picture = picture.crop((left, top, left + size[0], top + size[1]))
        print(f"{w}x{h} is not 16:9, cut to {size[0]}x{size[1]}")
    if w < W:
        print(f"note: enlarged from {w} pixels of width")
    large = picture.resize((W, H), Image.Resampling.LANCZOS)
    params = etcpak.BC7CompressBlockParams()
    blocks = etcpak.compress_bc7(large.convert("RGBA").tobytes(), W, H, params)
    assert len(blocks) == W * H
    # Size, pixel format and the number of bytes are given; one picture without smaller versions.
    head = struct.pack("<4s7I44x", b"DDS ", 124, 0xA1007, H, W, W * H, 1, 1)
    head += struct.pack("<2I4s5I", 32, 4, b"DX10", 0, 0, 0, 0, 0) + struct.pack("<5I", 0x1000, 0, 0, 0, 0)
    head += struct.pack("<5I", BC7_UNORM, 3, 0, 1, 1)
    assert len(head) == 148
    folder = Path(folder)
    for name in ("pic0.dds", "pic1.dds"):
        (folder / name).write_bytes(head + blocks)
    picture.resize((1920, 1080), Image.Resampling.LANCZOS).save(folder / "pic1.png", optimize=True)


if __name__ == "__main__":
    if len(sys.argv) != 3:
        sys.exit(__doc__)
    main(*sys.argv[1:])
