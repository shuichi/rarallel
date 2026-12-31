"""Render one Julia set from a row of demo-job-generator.py output."""
import argparse
import math
import os
from pathlib import Path
import struct
import time
import zlib


def palette():
    # Index 0 is the interior. The other 255 entries form five gradients.
    stops = [(12, 16, 40), (44, 56, 152), (34, 201, 218),
             (255, 235, 168), (253, 80, 27), (12, 16, 40)]
    colors = bytearray([5, 8, 20])
    for start, end in zip(stops, stops[1:]):
        for i in range(51):
            colors.extend(round(a + (b - a) * i / 51) for a, b in zip(start, end))
    return bytes(colors)


def render(c, size, iterations):
    # Each PNG scanline begins with a zero filter byte, then one byte per pixel.
    stride = size + 1
    pixels = bytearray(stride * size)
    scale = 3.4 / size
    for y in range(size):
        imag = (size / 2 - y - 0.5) * scale
        row = y * stride + 1
        for x in range(size):
            z = complex((x + 0.5 - size / 2) * scale, imag)
            for step in range(1, iterations + 1):
                z = z * z + c
                if abs(z) > 2:
                    # Two extra steps let the escape-time colors blend smoothly.
                    z = z * z + c
                    z = z * z + c
                    smooth = step + 3 - math.log2(math.log(abs(z)))
                    pixels[row + x] = 1 + int(105 * math.log2(smooth) - 50) % 255
                    break
    return pixels


def chunk(tag, data):
    return struct.pack(">I", len(data)) + tag + data + struct.pack(">I", zlib.crc32(tag + data))


def png(size, pixels):
    # PNG, 8-bit indexed color. No third-party image library required.
    header = struct.pack(">IIBBBBB", size, size, 8, 3, 0, 0, 0)
    return (b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", header) + chunk(b"PLTE", palette())
            + chunk(b"IDAT", zlib.compress(pixels)) + chunk(b"IEND", b""))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("job_id", type=int)
    parser.add_argument("real", type=float)
    parser.add_argument("imag", type=float)
    parser.add_argument("size", type=int)
    parser.add_argument("iterations", type=int)
    parser.add_argument("--output-dir", type=Path, default=Path("target/demo"))
    args = parser.parse_args()
    if min(args.job_id, args.size, args.iterations) < 1:
        parser.error("job_id, size and iterations must be positive")
    c = complex(args.real, args.imag)
    if not abs(c) <= 2:
        parser.error("the magnitude of the Julia parameter must not exceed 2")

    args.output_dir.mkdir(parents=True, exist_ok=True)
    path = args.output_dir / f"julia-{args.job_id:03d}.png"
    start = time.perf_counter()
    pixels = render(c, args.size, args.iterations)
    path.write_bytes(png(args.size, pixels))
    elapsed = time.perf_counter() - start
    slot = os.environ.get("PARALLEL_JOBSLOT", "-")
    print(f"slot={slot}  pid={os.getpid()}  {elapsed:6.2f}s  {path}")


if __name__ == "__main__":
    main()
