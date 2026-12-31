"""Exercise the built Unix binary in an isolated directory, including a PTY."""
import errno
import fcntl
import json
import os
from pathlib import Path
import pty
import re
import select
import sqlite3
import struct
import subprocess
import sys
import tempfile
import termios
import time


def terminal(command, options):
    master, slave = pty.openpty()
    try:
        fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 24, 100, 0, 0))
        child = subprocess.Popen(
            command, stdin=subprocess.DEVNULL, stdout=slave, stderr=slave, **options
        )
    except BaseException:
        os.close(master)
        raise
    finally:
        os.close(slave)
    output = bytearray()
    deadline = time.monotonic() + 15
    try:
        while True:
            remaining = max(0, deadline - time.monotonic())
            if not select.select([master], [], [], remaining)[0]:
                raise TimeoutError("TUI failed to finish")
            try:
                data = os.read(master, 8192)
            except OSError as error:
                if error.errno == errno.EIO:  # Linux PTY EOF
                    break
                raise
            if not data:
                break
            output.extend(data)
        assert child.wait(timeout=3) == 0, output[-1024:]
    finally:
        os.close(master)
        if child.poll() is None:
            child.kill()
            child.wait()
    # Ratatui positions cells using cursor movement as well as literal spaces.
    return re.sub(rb"\x1b\[[\d;]*[a-zA-Z]", b" ", output)


def test(binary, cwd):
    options = dict(
        cwd=cwd,
        env=dict(os.environ, TERM="xterm-256color", PARALLEL_SHELL="/bin/sh",
                 PARALLEL_HOME=str(cwd)),
    )
    base = [str(binary), "--plain"]

    def run(args, data=b"", status=0):
        result = subprocess.run(
            base + args, input=data, capture_output=True, timeout=30, **options
        )
        assert result.returncode == status, (result.returncode, result.stderr[:512])
        assert not result.stderr, result.stderr[:512]
        return result.stdout

    jobs = ["-j2", "-k", "--tui", "--pool", "gpu=0,1"]
    logs = ["--joblog", "jobs.tsv", "--joblog-jsonl", "jobs.jsonl",
            "--joblog-sqlite", "jobs.db"]
    args = jobs + logs + ["echo {#} {@gpu} {}; test -e {}", ":::", "a", "b", "c"]
    for name in ["a", "c"]:
        (cwd / name).touch()
    first = run(args, status=1).splitlines()
    assert len(first) == 3 and all(
        re.fullmatch(f"{i} [01] {name}".encode(), row)
        for i, (name, row) in enumerate(zip("abc", first), 1)
    ), first
    (cwd / "b").touch()
    resumed = run(["--resume-verified"] + args)
    assert re.fullmatch(rb"2 [01] b\n", resumed), resumed
    db = sqlite3.connect(cwd / "jobs.db")
    try:
        assert db.execute("select count(*) from rarallel_jobs").fetchone() == (4,)
    finally:
        db.close()
    assert len([json.loads(row) for row in (cwd / "jobs.jsonl").read_bytes().splitlines()]) == 4
    assert len((cwd / "jobs.tsv").read_bytes().splitlines()) == 5

    # A partial final record follows the blocks containing every possible byte.
    data = bytes(range(256)) * 32768 + b"partial\x00"
    assert run(["-kj4", "--pipe", "--block", "512KiB", "--memory-limit",
                "256KiB", "--buffer-limit", "32KiB", "cat"], data=data) == data

    display = terminal(
        base + jobs + ["sleep 0.4; echo {}", ":::", "job-one", "job-two"], options
    )
    for token in [b"rarallel", b"running", b"gpu=", b"job-one", b"job-two"]:
        assert token in display, (token, display[:512])
    print("Passed terminal, resource, resume, and binary pipe checks")


if __name__ == "__main__":
    binary = Path(sys.argv[1] if len(sys.argv) > 1 else "target/release/rarallel").resolve()
    with tempfile.TemporaryDirectory() as tmp:
        test(binary, Path(tmp))
