#!/usr/bin/env python3
# f43: ui-test pixel probe (no third-party modules). Prints the RGB at each point of a PNG shot.
#   png-probe.py <shot.png> <window-width-pt> x,y [x,y …]     (points, top-left origin, like ctl rects)
# The shot's scale is its pixel width / the window width in points.
import struct, sys, zlib


def decode(path):
    data = open(path, "rb").read()
    assert data[:8] == b"\x89PNG\r\n\x1a\n", "not a png"
    pos, idat, w = 8, b"", 0
    while pos < len(data):
        n, kind = struct.unpack(">I4s", data[pos:pos + 8])
        body = data[pos + 8:pos + 8 + n]
        if kind == b"IHDR":
            w, h, depth, ctype = struct.unpack(">IIBB", body[:10])
            assert depth == 8 and ctype in (2, 6), "want 8-bit RGB/RGBA"
            bpp = 4 if ctype == 6 else 3
        elif kind == b"IDAT":
            idat += body
        pos += 12 + n
    return w, h, bpp, zlib.decompress(idat)


def rows_upto(w, bpp, raw, last):
    stride, prev, out = w * bpp, bytearray(w * bpp), []
    for y in range(last + 1):
        off = y * (stride + 1)
        f, line = raw[off], bytearray(raw[off + 1:off + 1 + stride])
        if f == 1:
            for i in range(bpp, stride): line[i] = (line[i] + line[i - bpp]) & 255
        elif f == 2:
            for i in range(stride): line[i] = (line[i] + prev[i]) & 255
        elif f == 3:
            for i in range(stride): line[i] = (line[i] + ((line[i - bpp] if i >= bpp else 0) + prev[i]) // 2) & 255
        elif f == 4:
            for i in range(stride):
                a = line[i - bpp] if i >= bpp else 0
                b, c = prev[i], (prev[i - bpp] if i >= bpp else 0)
                p = a + b - c
                pa, pb, pc = abs(p - a), abs(p - b), abs(p - c)
                line[i] = (line[i] + (a if pa <= pb and pa <= pc else b if pb <= pc else c)) & 255
        out.append(line)
        prev = line
    return out


def main():
    path, win_w, pts = sys.argv[1], float(sys.argv[2]), [tuple(map(float, p.split(","))) for p in sys.argv[3:]]
    w, h, bpp, raw = decode(path)
    s = w / win_w
    px = [(min(w - 1, int(x * s)), min(h - 1, int(y * s))) for x, y in pts]
    rows = rows_upto(w, bpp, raw, max(y for _, y in px))
    for x, y in px:
        r, g, b = rows[y][x * bpp:x * bpp + 3]
        print(r, g, b)


main()
