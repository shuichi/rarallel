"""Generate a reproducible CSV of Julia set rendering jobs for rarallel."""
import argparse
import cmath
import csv
import math
from pathlib import Path
import sys


def write_jobs(stream, args):
    writer = csv.writer(stream, lineterminator="\n")
    writer.writerow(["job_id", "real", "imag", "size", "iterations"])
    # The golden angle spreads even small batches around the main cardioid.
    # Vary the radius so some jobs have more pixels reaching the iteration limit.
    golden_angle = math.pi * (3 - math.sqrt(5))
    for job_id in range(1, args.jobs + 1):
        radius = 1.08 if job_id % 3 == 1 else 0.96
        w = cmath.rect(radius, job_id * golden_angle)
        c = w / 2 - w * w / 4
        writer.writerow([
            job_id, f"{c.real:.10f}", f"{c.imag:.10f}", args.size, args.iterations
        ])


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("-n", "--jobs", type=int, default=12, help="number of images (default: %(default)s)")
    parser.add_argument("--size", type=int, default=1600,
                        help="width and height in pixels (default: %(default)s)")
    parser.add_argument("--iterations", type=int, default=400,
                        help="iteration limit per pixel (default: %(default)s)")
    parser.add_argument("-o", "--output", type=Path, help="CSV path (default: stdout)")
    args = parser.parse_args()
    if min(args.jobs, args.size, args.iterations) < 1:
        parser.error("--jobs, --size and --iterations must be positive")

    if args.output is None:
        write_jobs(sys.stdout, args)
    else:
        args.output.parent.mkdir(parents=True, exist_ok=True)
        with args.output.open("w", encoding="utf-8", newline="") as stream:
            write_jobs(stream, args)


if __name__ == "__main__":
    main()
