"""Compare local GNU Parallel 20261222 and rarallel on verified workloads."""

import argparse
import csv
from dataclasses import dataclass
from datetime import datetime
import gzip
import hashlib
import json
import os
from pathlib import Path
import platform
import shlex
import shutil
import signal
from statistics import median
import subprocess
import sys
import tempfile
import time

ROOT = Path(__file__).resolve().parents[1]
TARGET = ROOT / "target"
GNU = TARGET / "parallel-20261222/src/parallel"
SHELL = "/bin/sh"
MIB = 1024 * 1024
CASES = {
    "startup": "Launch one echo job (-j1)",
    "short": "Echo 1,000 distinct IDs in order",
    "cksum": "Checksum 256 files, one per job",
    "batch": "Checksum the same files, 16 per job",
    "gzip": "Compress 16 log files of 4 MiB each",
    "pipe": "Filter 64 MiB of access logs from stdin with awk",
    "pipe-part": "Filter the same log by file ranges with awk",
    "render": "Render 12 Julia set PNGs from CSV and write a TSV joblog",
}


@dataclass
class Case:
    name: str
    args: list
    amount: int
    unit: str
    stdin: Path = Path(os.devnull)
    stdout: bytes = b""


def environment(home):
    home.mkdir()
    return dict(HOME=str(home), PARALLEL_HOME=str(home), TMPDIR=str(home),
                LC_ALL="C", SHELL=SHELL, PARALLEL_SHELL=SHELL,
                PATH="/usr/bin:/bin:/usr/sbin:/sbin", PERL5LIB=str(TARGET / "Text-CSV-2.06/lib"))


def write_log(path, size):
    # Unique request IDs, one 64-byte record per line, generated 1 MiB at a time.
    with path.open("wb") as log:
        for block in range(size):
            start = block * (MIB // 64)
            log.writelines(
                b"%08d\tGET\t/api/items/%06d\t%d\t%06d\tuser-%05d\t%010d\n" %
                (i, i % 50021, 503 if i % 47 == 0 else 200, i * 317 % 999983,
                 i % 997, 1798700000 + i // 16)
                for i in range(start, start + MIB // 64)
            )


def workloads(root, selected, quick):
    data, reference = root / "input", root / "reference"
    data.mkdir()
    reference.mkdir()
    env = environment(root / "serial")
    if "startup" in selected:
        yield Case("startup", ["echo", ":::", "x"], 1, "jobs", stdout=b"x\n")
    if "short" in selected:
        count = 50 if quick else 1000
        ids = data / "ids"
        ids.write_bytes(b"".join(b"%d\n" % n for n in range(count)))
        yield Case("short", ["-k", "echo"], count, "jobs", ids, ids.read_bytes())

    if selected & {"cksum", "batch"}:
        count = 32 if quick else 256
        files = []
        for i in range(count):
            path = data / f"chunk {i:03}.dat"
            path.write_bytes(i.to_bytes(2, "big") * 32768)
            files.append(f"../input/{path.name}")
        manifest = data / "names"
        manifest.write_bytes(b"".join(os.fsencode(f) + b"\0" for f in files))
        expected = subprocess.check_output(["cksum", *files], cwd=reference, env=env)
        for name, options in (("cksum", []), ("batch", ["-n16"])):
            if name in selected:
                yield Case(name, ["-0", "-k", *options, "cksum"], count, "files", manifest, expected)

    if selected & {"gzip", "pipe", "pipe-part"}:
        size = 4 if quick else 64
        log = data / "access.tsv"
        write_log(log, size)
        if log.stat().st_size != size * MIB:
            raise ValueError("expected fixed-width 64-byte log records")
        if "gzip" in selected:
            count = 4 if quick else 16
            parts = []
            with log.open("rb") as source:
                for i in range(count):
                    part = data / f"part-{i:02}.tsv"
                    part.write_bytes(source.read(size * MIB // count))
                    parts.append(f"../input/{part.name}")
            yield Case("gzip", ["gzip -n -c {} > {/}.gz", ":::", *parts], size, "MiB")
        if selected & {"pipe", "pipe-part"}:
            expected = subprocess.check_output(["awk", "$4 >= 500", log], env=env)
            flags = ["-k", "--block", "1M"]
            command = "awk '$4 >= 500'"
            if "pipe" in selected:
                yield Case("pipe", [*flags, "--pipe", command], size, "MiB", log, expected)
            if "pipe-part" in selected:
                args = [*flags, "--pipe-part", "-a", "../input/access.tsv", command]
                yield Case("pipe-part", args, size, "MiB", stdout=expected)

    if "render" in selected:
        count, size, iterations = (4, 96, 50) if quick else (12, 448, 160)
        jobs = data / "jobs.csv"
        worker = [sys.executable, str(ROOT / "scripts/demo-worker.py"), "--output-dir", "images"]
        subprocess.run([sys.executable, ROOT / "scripts/demo-job-generator.py", "--jobs", str(count),
                        "--size", str(size), "--iterations", str(iterations), "-o", jobs], check=True)
        with jobs.open() as stream:
            rows = csv.reader(stream)
            fields = ["{" + name + "}" for name in next(rows)]
            for row in rows:
                subprocess.run([*worker, *row], cwd=reference, env=env, stdout=subprocess.DEVNULL, check=True)
        # The worker prints variable PIDs and durations. Compare its PNG files instead.
        args = ["--csv", "--header", ":", "--joblog", "jobs.tsv", shlex.join(worker),
                *fields, ">/dev/null", "::::", "../input/jobs.csv"]
        yield Case("render", args, count, "images")


def verify(case, directory, stdout):
    if stdout != case.stdout:
        raise ValueError(f"stdout mismatch (expected {len(case.stdout)} bytes, got {len(stdout)})")
    if case.name == "gzip":
        parts = list((directory.parent / "input").glob("part-*.tsv"))
        if {f.name for f in directory.glob("*.gz")} != {part.name + ".gz" for part in parts}:
            raise ValueError("missing or unexpected gzip files")
        for part in parts:
            with gzip.open(directory / (part.name + ".gz")) as archive:
                if archive.read() != part.read_bytes():
                    raise ValueError(f"gzip content mismatch for {part.name}")
    if case.name == "render":
        def images(base):
            return {p.name: p.read_bytes() for p in (base / "images").glob("*.png")}

        actual = images(directory)
        if len(actual) != case.amount or actual != images(directory.parent / "reference"):
            raise ValueError("PNG files differ from serial rendering")
        with (directory / "jobs.tsv").open() as stream:
            rows = csv.DictReader(stream, delimiter="\t")
            jobs = sorted((int(r["Seq"]), r["Exitval"], r["Signal"]) for r in rows)
        if jobs != [(i, "0", "0") for i in range(1, case.amount + 1)]:
            raise ValueError("missing, duplicate or failed job in jobs.tsv")


def invoke(command, directory, env, timeout, stdin=Path(os.devnull)):
    with stdin.open("rb") as source:
        start = time.perf_counter_ns()
        with subprocess.Popen(command, cwd=directory, env=env, stdin=source, stdout=subprocess.PIPE,
                              stderr=subprocess.PIPE, start_new_session=True) as child:
            try:
                stdout, stderr = child.communicate(timeout=timeout)
            except (subprocess.TimeoutExpired, KeyboardInterrupt):
                # Give the runner a chance to stop jobs in separate process groups.
                child.send_signal(signal.SIGINT)
                try:
                    child.communicate(timeout=3)
                except subprocess.TimeoutExpired:
                    try:
                        os.killpg(child.pid, signal.SIGKILL)
                    except ProcessLookupError:
                        pass
                    child.communicate()
                raise
        elapsed = (time.perf_counter_ns() - start) / 1e6
    if child.returncode or stderr:
        raise ValueError(f"exit {child.returncode}, stderr: {stderr[:500]!r}")
    return elapsed, stdout


def summarize(samples, amount):
    center = median(samples)
    return dict(samples_ms=samples, median_ms=center,
                mad_ms=median(abs(t - center) for t in samples), per_second=1000 * amount / center)


def measure(case, jobs, tools, root, config):
    args = ["--plain", f"-j{jobs}", *case.args]
    samples = {name: [] for name in tools}
    for i in range(config.warmup + config.repeat):
        for name in (tools if i % 2 == 0 else reversed(tools)):
            program, env = tools[name]
            with tempfile.TemporaryDirectory(dir=root) as tmp:
                directory = Path(tmp)
                try:
                    ms, stdout = invoke([program, *args], directory, env, config.timeout, case.stdin)
                    verify(case, directory, stdout)
                except (ValueError, OSError, EOFError, KeyError, subprocess.TimeoutExpired) as error:
                    raise ValueError(f"{case.name} -j{jobs}, {name}, round {i+1}: {error}") from error
                if i >= config.warmup:
                    samples[name].append(ms)

    gnu, rarallel = (summarize(samples[name], case.amount) for name in ("gnu", "rarallel"))
    ratio = gnu["median_ms"] / rarallel["median_ms"]
    print(f"{case.name:10} {jobs:3} {case.amount:5} {case.unit:6} "
          f"{gnu['median_ms']:10.2f} {rarallel['median_ms']:11.2f} {ratio:7.2f}x "
          f"{gnu['per_second']:9.1f} {rarallel['per_second']:10.1f} {case.unit}/s", flush=True)
    stdin = case.stdin.name if case.stdin != Path(os.devnull) else None
    return dict(case=case.name, jobs=jobs, argv=args, stdin=stdin,
                amount=case.amount, unit=case.unit, gnu=gnu, rarallel=rarallel, ratio=ratio)


def run(config, root):
    tools, versions = {}, {}
    for name, program in (("gnu", config.gnu), ("rarallel", config.bin)):
        found = shutil.which(str(program))
        if not found:
            hint = "sh scripts/reference.sh" if name == "gnu" else "cargo build --locked --release"
            raise ValueError(f"cannot execute {program}, run {hint}")
        path = Path(found).resolve()
        if name == "rarallel" and path.samefile(tools["gnu"][0]):
            raise ValueError("expected distinct executables")
        env = environment(root / name)
        _, out = invoke([path, "--plain", "--version"], root, env, config.timeout)
        version = out.decode().partition("\n")[0]
        if name == "gnu" and version != "GNU parallel 20261222":
            raise ValueError(f"expected GNU parallel 20261222, got {version!r}. Run sh scripts/reference.sh")
        if name == "rarallel" and not version.startswith("rarallel "):
            raise ValueError(f"expected rarallel, got {version!r}")
        versions[name] = dict(path=str(path), version=version, sha256=hashlib.sha256(path.read_bytes()).hexdigest())
        tools[name] = path, env
        print(f"{version}  ({path})")
    selected = set(config.case or CASES)
    if "render" in selected:
        probe = subprocess.run(["perl", "-MText::CSV", "-e", "1"], cwd=root,
                               env=tools["gnu"][1], capture_output=True, timeout=config.timeout)
        if probe.returncode:
            raise ValueError("render requires Perl Text::CSV, run sh scripts/reference.sh")
    print(f"{config.warmup} warmup + {config.repeat} measured pairs, alternating first program. "
          "Median wall time, ratio = GNU / rarallel.")
    if config.quick:
        print("Quick check with reduced inputs. Do not compare with full runs.")
    print("case        -j      input          GNU ms rarallel ms    ratio     GNU/s rarallel/s", flush=True)
    report = dict(started=datetime.now().astimezone().isoformat(), platform=platform.platform(),
                  cpus=os.cpu_count(), python=platform.python_version(), tools=versions,
                  shell=SHELL, locale="C", warmup=config.warmup, repeat=config.repeat,
                  quick=config.quick, results=[])
    for case in workloads(root, selected, config.quick):
        for jobs in ([1] if case.name == "startup" else config.jobs):
            report["results"].append(measure(case, jobs, tools, root, config))
    config.report.parent.mkdir(parents=True, exist_ok=True)
    config.report.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    print(f"Verified all runs. Report: {config.report}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--gnu", default=os.getenv("GNU_PARALLEL", GNU if GNU.exists() else "parallel"))
    parser.add_argument("--bin", default=os.getenv("RARALLEL_BIN", TARGET / "release/rarallel"))
    parser.add_argument("--list", action="store_true", help="list full workloads and exit")
    parser.add_argument("--case", choices=CASES, action="append", help="select workloads (repeatable)")
    parser.add_argument("-j", "--jobs", type=int, action="append", help="parallelism (repeatable, default 4)")
    parser.add_argument("--warmup", type=int, default=1, help="untimed pairs per case (default 1)")
    parser.add_argument("--repeat", type=int, help="measured pairs per case (default 6, quick 1)")
    parser.add_argument("--quick", action="store_true", help="smoke test with reduced inputs")
    parser.add_argument("--timeout", type=int, default=120, help="seconds per invocation (default 120)")
    parser.add_argument("--report", type=Path, help="JSON output (default target/bench[-quick].json)")
    config = parser.parse_args()
    if config.list:
        for name, description in CASES.items():
            print(f"{name:10} {description}")
        return
    config.jobs = config.jobs or [4]
    if config.repeat is None:
        config.repeat = 1 if config.quick else 6
    if min(*config.jobs, config.repeat, config.timeout) < 1 or config.warmup < 0:
        parser.error("jobs, repeat and timeout must be positive, warmup must be nonnegative")
    if os.name != "posix":
        parser.error("GNU comparison requires macOS or Linux")
    if config.report is None:
        config.report = TARGET / ("bench-quick.json" if config.quick else "bench.json")
    TARGET.mkdir(exist_ok=True)
    try:
        with tempfile.TemporaryDirectory(dir=TARGET, prefix="bench-") as directory:
            run(config, Path(directory))
    except (ValueError, OSError, subprocess.SubprocessError) as error:
        parser.exit(1, f"benchmark failed: {error}\n")


if __name__ == "__main__":
    main()
