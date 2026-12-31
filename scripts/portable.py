"""Cross-platform, isolated CLI checks for the native binary. Python 3.9+."""
import json
import os
from pathlib import Path
import shutil
import sqlite3
import subprocess
import sys
import tempfile
import time


def test(binary, root):
    work = root / "日本語 and spaces"
    work.mkdir()
    # All runners start in work. Keep the semaphore cache in root without
    # exposing special characters in the host's temp path to CLI diagnostics.
    env = dict(os.environ, PARALLEL_HOME=os.pardir, TMPDIR=os.curdir, PYTHONIOENCODING="utf-8")
    env.pop("PARALLEL", None)
    if os.name == "nt":
        env.pop("PARALLEL_SHELL", None)
        env["SHELL"] = "cmd.exe"  # Windows must ignore SHELL and default to pwsh.exe.
    else:
        env["PARALLEL_SHELL"] = "/bin/sh"

    def run(args, data=b"", code=0, stderr=b"", *, overrides=None):
        # A bare invocation must have no flags, even --plain.
        cmd = [str(binary), "--plain", *args] if args else [str(binary)]
        child_env = env if args else dict(env, HOME=str(root), USERPROFILE=str(root),
                                          XDG_CONFIG_HOME=str(root), XDG_CONFIG_DIRS="")
        if overrides:
            child_env = {**child_env, **overrides}
        proc = subprocess.run(
            cmd, input=data, cwd=work, env=child_env,
            capture_output=True, timeout=30
        )
        assert proc.returncode == code, (args, proc.returncode, proc.stderr[:1000])
        if callable(stderr):
            assert stderr(proc.stderr), (args, proc.stderr[:1000])
        else:
            assert proc.stderr == stderr, (args, proc.stderr[:1000])
        return proc.stdout

    assert run([]) == b""
    assert run([], b"echo ready\n").splitlines() == [b"ready"]
    assert run([], b"exit 2\n", code=1) == b""
    version = run(["--version"])
    assert version == run(["-V"]) and version.startswith(b"rarallel ")
    assert len(version.splitlines()) == 1 and b"\x1b" not in version
    assert run(["--min-version", "20261222"]).strip() == b"20261222"
    assert run(["--min-version", "99999999"], code=255).strip() == b"20261222"
    print("PASS piped commands without arguments and version output")
    python = ["--exec", sys.executable, "-c"]
    args = ["a b", "日本語", "ab'c", "dollar$1", "%TEMP%", "a&b", 'a"b', "trail\\"]
    out = run(["-kj3", "--tui", *python, "import sys;print(sys.argv[1])", "{}", ":::", *args])
    assert out.decode("utf-8").splitlines() == args, out
    out = run(["--tui", *python, "import sys;sys.stdout.write(sys.argv[1])", "{}", ":::", "end"])
    assert out == b"end", out
    sep = os.sep
    file = sep.join(["dir", "sub folder", "data.tar.gz"])
    out = run([*python, "import sys; print('|'.join(sys.argv[1:]))", "{/}", "{//}", "{/.}",
               ":::", file])
    assert out.strip().decode() == f"data.tar.gz|dir{sep}sub folder|data.tar", out

    display = [*python, "import sys;print(sys.argv[1])"]
    out = run(["-k", "--plus", "--tagstring", "{#}/{##}", "--csv", *display, "{2}"],
              '1,"a,b"\r\n2,水\r\n'.encode())
    assert out.decode().splitlines() == ["1/2\ta,b", "2/2\t水"], out
    out = run(["--filter", "{} == 9007199254740993", *display, "{}",
               ":::", "9007199254740992", "9007199254740993"])
    assert out.splitlines() == [b"9007199254740993"], out
    completion = run(["--shell-completion", "pwsh"])
    assert b"Register-ArgumentCompleter" in completion
    assert run(["--shell", "pwsh.exe", "--shell-completion", "auto"]) == completion
    print("PASS CSV, CRLF, job totals, integer filters and PowerShell completion")

    # First try writes a marker and fails. Only the retry can read it back.
    directory = Path("作業 フォルダ") / "{#}"
    retry = """import sys, pathlib
p = pathlib.Path("marker")
if not p.exists():
    p.write_bytes(sys.argv[1].encode())
    sys.exit(1)
sys.stdout.buffer.write(p.read_bytes())
"""
    out = run(["-kj2", "--workdir", str(directory), "--retries", " 2 ", *python,
               retry, "{}", ":::", "一", "二"])
    assert out == "一二".encode(), out
    for n, value in enumerate(["一", "二"], 1):
        assert (work / directory.parent / str(n) / "marker").read_bytes() == value.encode()
    out = run(["-k", "--plus", "--filter", "{} > +5e-1", "--tagstring", "0", *display,
               "{seq*3}", ":::", "0.5", "1", "2"])
    assert out.splitlines() == [b"6", b"9"], out
    warning = b"parallel: Warning: --cleanup ignored as there are no remote --sshlogin.\n"
    assert run(["--cleanup", *display, "{}", ":::", "ok"], stderr=warning).splitlines() == [b"ok"]
    print("PASS per-job directories, retries, scientific filters, arithmetic, tags and cleanup")

    # Mark each job in binary mode so CRLF and block boundaries are both observable.
    mark = [*python, "import sys; sys.stdout.buffer.write(b'|' + sys.stdin.buffer.read())"]
    data = b'1,"two\r\nlines"\r\n2,end\r\n'
    assert run(["-k", "--pipe", "--csv", "-N1", *mark], data) == b"|" + data
    (work / "列名.csv").write_bytes(b"v,key\r\n1,a\r\n2,a\r\n3,b\r\n4,a")
    out = run(["-k", "--pipe-part", "-a", "列名.csv", "-C", ",", "--group-by", "key",
               "-N1", *mark])
    assert out == b"|v,key\r\n1,a\r\n2,a\r\n|3,b\r\n|4,a", out
    print("PASS CSV pipe boundaries and named file groups")

    payload = bytes(range(256)) * 8192 + b"\x00final"
    assert run(["-kj3", "--pipe", "--block", "256KiB", "--memory-limit", "16KiB",
                "--buffer-limit", "4KiB", *python,
                "import sys;sys.stdout.buffer.write(sys.stdin.buffer.read())"], payload) == payload

    jobs = ["-k", "-j2", "--tui", "--pool", "gpu=0,1", "--joblog", "log.tsv",
            "--joblog-jsonl", "log.jsonl", "--joblog-sqlite", "log.db", *python,
            "import os,sys; a,g=sys.argv[1:]; assert g==os.environ['RARALLEL_POOL_GPU']; "
            "print(a);sys.exit(3 if a=='b' and not os.path.isfile('ready') else 0)",
            "{}", "{@gpu}", ":::", "a", "b", "c"]
    assert run(jobs, code=1).splitlines() == [b"a", b"b", b"c"]
    (work / "ready").touch()
    assert run(["--resume-verified", *jobs]).splitlines() == [b"b"]
    assert run(["--resume-failed", *jobs]) == b""
    db = sqlite3.connect(work / "log.db")
    try:
        rows = db.execute("select seq,exit from rarallel_jobs order by id").fetchall()
    finally:
        db.close()
    assert rows == [(1, 0), (2, 3), (3, 0), (2, 0)], rows
    events = [json.loads(line) for line in (work / "log.jsonl").read_bytes().splitlines()]
    assert len(events) == 4 and len((work / "log.tsv").read_bytes().splitlines()) == 5
    print("PASS native argv, Unicode, paths, ordered spill, pool, TSV, JSONL, SQLite, resume")

    # The helper signals admission, then holds the slot until we close stdin.
    sem = ["--semaphore", "--id", "test/日本語", "--fg", "-j1", "--semaphore-timeout", "-0.1"]
    hold = "import sys,pathlib; pathlib.Path('held').touch(); sys.stdin.read(1)"
    probe = [*sem, *python, "print('admitted')"]
    with subprocess.Popen([str(binary), "--plain", *sem, *python, hold],
                          stdin=subprocess.PIPE, cwd=work, env=env) as holder:
        try:
            deadline = time.monotonic() + 10
            while not (work / "held").exists():
                if holder.poll() is not None or time.monotonic() >= deadline:
                    raise AssertionError("semaphore holder failed to start")
                time.sleep(0.01)
            assert len(list((root / "rarallel-semaphores").glob("*/1"))) == 1
            warning = b"parallel: Warning: Semaphore timed out. Exiting.\n"
            assert run(probe, code=1, stderr=warning) == b""
        finally:
            holder.stdin.close()
            try:
                holder.wait(timeout=10)
            except subprocess.TimeoutExpired:
                holder.kill()
                raise
    assert holder.returncode == 0
    assert run(probe).splitlines() == [b"admitted"]
    print("PASS foreground semaphore contention, timeout and release")

    def requires_pwsh(data):
        return b"pwsh" in data.lower()

    unsupported = ["cmd.exe", "powershell.exe"]
    if os.name == "nt":
        unsupported.append("sh.exe")
    for shell in unsupported:
        opts = ["--shell", shell, "echo", "{}", ":::", "unused"]
        assert run(["--fast", *opts], code=255, stderr=requires_pwsh) == b""
        if os.name == "nt":
            assert run(opts, code=255, stderr=requires_pwsh) == b""

    pwsh = shutil.which("pwsh.exe" if os.name == "nt" else "pwsh")
    if os.name == "nt":
        assert pwsh, "pwsh.exe is required for Windows shell jobs"
        assert run([], b"Write-Output $PSVersionTable.PSEdition\n").splitlines() == [b"Core"]
        legacy = {"PARALLEL_SHELL": "cmd.exe"}
        assert run(["echo", "{}", ":::", "unused"], overrides=legacy,
                   code=255, stderr=requires_pwsh) == b""
        # --exec needs neither a usable shell setting nor pwsh on PATH.
        out = run([*display, "{}", ":::", "direct"], overrides={**legacy, "PATH": str(work)})
        assert out.splitlines() == [b"direct"], out
        out = run(["--fast", "-k"], b"Write-Output before\nexit 7\nWrite-Output after\n")
        assert out.splitlines() == [b"before", b"after"], out
        print("PASS default pwsh, unsupported shells and direct execution without pwsh")

    if pwsh:
        opts = ["--shell", pwsh, "-k"]
        values = ["one two", "one'two", "$HOME", "日本語’水", "a&b"]
        expected = [s.encode() for s in values]
        if os.name == "nt":
            value = " ".join(values)
            out = run([*opts, "Write-Output", "{}", ":::", value], overrides=legacy)
            assert out.splitlines() == [value.encode()], out
        # A repeated PID distinguishes batching from one PowerShell per input.
        lines = run([*opts, "--fast", "Write-Output $PID; Write-Output {}", ":::",
                     *values]).splitlines()
        assert lines[1::2] == expected, lines
        assert lines[::2] == [lines[0]] * len(values) and lines[0].isdigit(), lines
        failure = (b"& $env:RARALLEL_TEST_PYTHON -c 'import sys; sys.exit(7)'"
                   if os.name == "nt" else b"/bin/sh -c 'exit 7'")
        # Exception formatting is localized. An earlier error in that job must survive it.
        out = run(["-k", "--fast", "--halt", "never"],
                  failure + b"\nWrite-Output between\nWrite-Error bad -ErrorAction SilentlyContinue\n"
                  b"exit 4\nexit 0\nWrite-Error first; throw 'last'\nWrite-Output after\n", code=4,
                  overrides={"PARALLEL_SHELL": pwsh, "RARALLEL_TEST_PYTHON": sys.executable},
                  stderr=lambda data: data.startswith(b"first") and b"last" in data)
        assert out.splitlines() == [b"between", b"after"], out
        print("PASS", pwsh, "and --fast")


if __name__ == "__main__":
    exe = "rarallel.exe" if os.name == "nt" else "rarallel"
    target = Path(sys.argv[1]) if len(sys.argv) > 1 else Path("target/release") / exe
    with tempfile.TemporaryDirectory(prefix="rarallel~") as directory:
        test(target.resolve(strict=True), Path(directory))
