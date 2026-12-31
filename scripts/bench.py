"""Compare warm runs after cargo build --release, using identical shells and input."""
import os
import statistics
import subprocess
import tempfile
import time
from pathlib import Path

root = Path(__file__).resolve().parents[1]
cases = [
    ("startup", ["-j1", "true", ":::", "x"], b""),
    ("short x1000", ["-j4", "true"], b"x\n"*1000),
    ("pipe 16 MiB", ["-j4", "--pipe", "--block", "1M", "cat"], b"0123456789abcde\n"*1048576),
]
with tempfile.TemporaryDirectory() as tmp:
    env = dict(os.environ, PARALLEL_HOME=tmp, PARALLEL_SHELL="/bin/sh", LC_ALL="C")
    for name, args, data in cases:
        for tool in [os.getenv("GNU_PARALLEL", "parallel"), str(root/"target/release/rarallel")]:
            times = []
            for _ in range(4):
                start = time.perf_counter()
                subprocess.run([tool, "--plain", "--will-cite", *args], input=data, check=True,
                               env=env, stdout=subprocess.DEVNULL, timeout=120)
                times.append(time.perf_counter()-start)
            print(f"{name:16} {Path(tool).name:10} {statistics.median(times[1:])*1000:9.2f} ms", flush=True)
