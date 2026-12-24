#!/usr/bin/env python3
"""Make a Windows .ico from PNG files (stored as PNG inside the icon, as Windows Vista and later
read them). Usage: png2ico.py OUT.ico IN.png..."""
import struct
import sys


def main(out, pngs):
    images = []
    for p in pngs:
        data = open(p, "rb").read()
        w, h = struct.unpack(">II", data[16:24])
        images.append((w, h, data))
    head = struct.pack("<HHH", 0, 1, len(images))
    offset = 6 + 16 * len(images)
    entries, blobs = b"", b""
    for w, h, data in images:
        # 256 is written as 0.
        entries += struct.pack("<BBBBHHII", w % 256, h % 256, 0, 0, 1, 32, len(data), offset)
        offset += len(data)
        blobs += data
    open(out, "wb").write(head + entries + blobs)


if __name__ == "__main__":
    main(sys.argv[1], sys.argv[2:])
