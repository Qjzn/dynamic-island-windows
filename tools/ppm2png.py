"""PPM/RAW -> PNG, using only the standard library.

The island is excluded from screen capture by design (WDA_EXCLUDEFROMCAPTURE), so a
desktop screenshot cannot show it. Its own buffer is the honest picture: `--dump` writes
  <path>            P6, premultiplied source composited over mid grey
  <path>.straight   P6, the un-premultiplied source colour
  <path>.straight.alpha  P5-like raw alpha plane
  <path>.raw        "RAW w h" + premultiplied BGRA-as-RGBA bytes, no compositing

Usage:
  python tools/ppm2png.py <in> <out.png> [--scale N] [--bg R,G,B] [--alpha A] [--pad N]

--scale N   nearest-neighbour integer zoom (keeps pixels honest, no smoothing)
--bg R,G,B  composite the RAW/alpha over this colour instead of mid grey
--pad N     add N pixels of background around the picture
"""
import struct
import sys
import zlib


def read_p6(path):
    b = open(path, "rb").read()
    parts = b.split(b"\n", 3)
    if parts[0].strip() != b"P6":
        raise SystemExit(f"{path}: not a P6 PPM")
    w, h = (int(v) for v in parts[1].split())
    return w, h, parts[3][: w * h * 3]


def read_raw(path):
    b = open(path, "rb").read()
    nl = b.index(b"\n")
    head = b[:nl].split()
    if head[0] != b"RAW":
        raise SystemExit(f"{path}: not a RAW dump")
    w, h = int(head[1]), int(head[2])
    return w, h, b[nl + 1 :][: w * h * 4]


def read_alpha(path, w, h):
    try:
        b = open(path, "rb").read()
    except OSError:
        return None
    # the alpha plane is written with the same "P6 w h 255" header, one byte per pixel
    if b.startswith(b"P6"):
        parts = b.split(b"\n", 3)
        return parts[3][: w * h]
    return b[: w * h] if len(b) >= w * h else None


def write_png(path, w, h, rgb):
    def chunk(tag, data):
        c = tag + data
        return struct.pack(">I", len(data)) + c + struct.pack(">I", zlib.crc32(c) & 0xFFFFFFFF)

    raw = bytearray()
    for y in range(h):
        raw.append(0)  # filter: none
        raw += rgb[y * w * 3 : (y + 1) * w * 3]
    png = b"\x89PNG\r\n\x1a\n"
    png += chunk(b"IHDR", struct.pack(">IIBBBBB", w, h, 8, 2, 0, 0, 0))
    png += chunk(b"IDAT", zlib.compress(bytes(raw), 9))
    png += chunk(b"IEND", b"")
    open(path, "wb").write(png)


def main():
    a = sys.argv[1:]
    if len(a) < 2:
        raise SystemExit(__doc__)
    src, dst = a[0], a[1]
    scale, pad, bg = 1, 0, (60, 60, 60)
    alpha_path = None
    i = 2
    while i < len(a):
        if a[i] == "--scale":
            scale = int(a[i + 1]); i += 2
        elif a[i] == "--pad":
            pad = int(a[i + 1]); i += 2
        elif a[i] == "--bg":
            bg = tuple(int(v) for v in a[i + 1].split(",")); i += 2
        elif a[i] == "--alpha":
            alpha_path = a[i + 1]; i += 2
        else:
            raise SystemExit(f"unknown option {a[i]}")

    if src.endswith(".raw"):
        w, h, data = read_raw(src)
        # premultiplied over the chosen backdrop: out = premul + bg * (1 - a)
        rgb = bytearray(w * h * 3)
        for p in range(w * h):
            r, g, b, al = data[p * 4 : p * 4 + 4]
            k = 1.0 - al / 255.0
            rgb[p * 3] = min(255, int(r + bg[0] * k + 0.5))
            rgb[p * 3 + 1] = min(255, int(g + bg[1] * k + 0.5))
            rgb[p * 3 + 2] = min(255, int(b + bg[2] * k + 0.5))
        rgb = bytes(rgb)
    else:
        w, h, rgb = read_p6(src)
        if alpha_path:
            al = read_alpha(alpha_path, w, h)
            if al:
                out = bytearray(w * h * 3)
                for p in range(w * h):
                    k = al[p] / 255.0
                    for c in range(3):
                        out[p * 3 + c] = min(255, int(rgb[p * 3 + c] * k + bg[c] * (1 - k) + 0.5))
                rgb = bytes(out)

    if pad:
        pw, ph = w + 2 * pad, h + 2 * pad
        row = bytes(bg) * pw
        out = bytearray(row * ph)
        for y in range(h):
            off = ((y + pad) * pw + pad) * 3
            out[off : off + w * 3] = rgb[y * w * 3 : (y + 1) * w * 3]
        w, h, rgb = pw, ph, bytes(out)

    if scale > 1:
        out = bytearray(w * scale * h * scale * 3)
        for y in range(h * scale):
            sy = y // scale
            for x in range(w * scale):
                sx = x // scale
                si, di = (sy * w + sx) * 3, (y * w * scale + x) * 3
                out[di : di + 3] = rgb[si : si + 3]
        w, h, rgb = w * scale, h * scale, bytes(out)

    write_png(dst, w, h, rgb)
    print(f"{dst}: {w}x{h} from {src}")


if __name__ == "__main__":
    main()