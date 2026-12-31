"""Reproducible, byte-exact local comparisons against GNU Parallel 20261222."""

import argparse
import base64
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
from dataclasses import dataclass
import hashlib
import json
import os
from pathlib import Path
import signal
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parents[1]
CSV = ROOT / "target/Text-CSV-2.06/lib"
PRINT = ("printf", "'[%s]\\n'")
COMMON = ("--plain", "-j1", "-k")


@dataclass(frozen=True)
class Case:
    name: str
    args: tuple
    data: bytes = b""
    files: tuple = ()
    outputs: tuple = ()


def matrix():
    # Each case starts a fresh pair of processes, even for the same input.
    paths = ("abc", "a.b.c", ".hidden", ".a.b", "f.", "a/b.txt", "a.b/c",
             "./d/a", "../x/a.tgz", "/dir/f.c", "a b/c d.e", "d//file",
             "a/b/", "a/../b", "0", "test/日本語.txt")
    patterns = ("{}", "{.}", "{/}", "{//}", "{/.}", "{1}", "{1.}", "{1/}",
                "{1//}", "{1/.}", "{#}-{%}-{}", "out/{/.}.log", "{//}/{/}",
                "{}-{}", "base={/}", "dir={//}", "file={.}.gz", "{#}:{1/}")
    for i, name in enumerate(paths):
        for j, pattern in enumerate(patterns):
            for kind, opts, words, data in (
                ("argv", (), (":::", name), b""),
                ("dry", ("--dry-run",), (), (name + "\n").encode()),
                ("nul", ("-0", "--tag"), (), (name + "\0").encode()),
            ):
                yield Case(f"paths-{kind}-{i}-{j}", opts + PRINT + (pattern,) + words, data)

    values = ("a b", "  x", "x  ", "a'b", 'a"b', "a\\b", "[a]", "*", "x;y",
              "a&b", "$HOME", "a=b", "(ab)", "a,b", "a\tb", "田中", "{}", "a:b")
    for i, value in enumerate(values):
        for j, pattern in enumerate(("{}", "{1}", "a{}b", "{#}:{}", "{%}={}", "x={1}", "{}/{}")):
            for k, flags in enumerate(((), ("--tag",), ("--dry-run",), ("--tagstring", "row-{#}"))):
                yield Case(f"quoting-{i}-{j}-{k}", flags + PRINT + (pattern, ":::", value))

    # Multiple jobs, linked inputs of unequal length and positional substitutions.
    for n in (1, 2, 3, 4):
        for m in (1, 2, 3):
            for mode, opts, sep in (("product", (), ":::"), ("link", ("--link",), ":::"),
                                    ("short", (), ":::+")):
                for k, pat in enumerate(("{1}", "{2}", "{#}:{1}:{2}", "{2}/{1}", "{1/.}-{2.}", "{%}:{2}")):
                    for dry in (False, True):
                        flags = opts + (("--dry-run",) if dry else ())
                        args = flags + PRINT + (pat, ":::") + paths[1:1+n] + (sep,) + paths[6:6+m]
                        yield Case(f"multi-{mode}-{n}-{m}-{k}-{int(dry)}", args)

    for n in (1, 2, 3, 4, 5, 7, 9, 11):
        for limit in (1, 2, 3, 4, 6):
            for opt in ("-n", "-N", "-L"):
                for k, pat in enumerate(("{}", "{1}", "{#}", "{#}-{}", "{1/}")):
                    data = "".join(f"dir/a{x}.txt\n" for x in range(n)).encode()
                    yield Case(f"batch-{opt[1]}-{n}-{limit}-{k}", ("--dry-run", opt, str(limit)) + PRINT + (pat,), data)

    for i, delim in enumerate((",", ":", "\t", ";", " +", "[,;]")):
        sep = (",", ":", "\t", ";", "  ", ";")[i]
        for j, fields in enumerate((("one", "two", "three"), ("a", "", "c"),
                                    ("", "b", "c"), ("a b", "2", "3"), ("a", " b ", "c"))):
            for trim in ("l", "r", "lr", "n"):
                for k, pat in enumerate(("{1}", "{2}", "{3}", "{#}-{1}-{2}-{3}")):
                    data = (sep.join(fields) + "\n").encode()
                    yield Case(f"columns-{i}-{j}-{trim}-{k}", ("--colsep", delim, "--trim", trim) + PRINT + (pat,), data)

    for i, data in enumerate((b"a,b\n", b'"a,b",c\n', b'"a""b",c\n', b"a,\n", b",b\n",
                              b'"a\nb",c\n', b"one,two\n\nthree,four\n", b"\na,b\n", b"a,b\n\n", b",\n")):
        for k, pat in enumerate(("{1}", "{2}", "{#}:{1}:{2}", "{1/}-{2}")):
            for j, flags in enumerate(((), ("--dry-run",), ("--tagstring", "{#}"))):
                yield Case(f"csv-{i}-{k}-{j}", ("--csv",) + flags + PRINT + (pat,), data)

    for i, data in enumerate((b"", b"a\n", b"a\nb\nc\n", b"one\n\ntwo\n", b"a,b\nno newline",
                              b"a\x00b\n", b"\xff\xfe\n", b"ab\r\ncd\r\n")):
        for j, args in enumerate(((), ("-N1",), ("-N2",), ("--recend", ","), ("--recend", "\\0"))):
            for k, command in enumerate(("cat", "tr a A", "cat; echo END")):
                yield Case(f"pipe-{i}-{j}-{k}", ("--pipe", "--block", "4K") + args + (command,), data)
    for n in (1, 2, 3, 5):
        for code in (0, 1, 2, 7, 42):
            for k, opts in enumerate(((), ("--halt", "soon,fail=1"), ("--halt", "now,fail=1"),
                                      ("--retries", "2"), ("--tag",))):
                args = opts + (f"echo {{}} >&2; exit {code}", ":::") + tuple(map(str, range(n)))
                yield Case(f"exit-{n}-{code}-{k}", args)
    for n in (1, 2, 3, 6):
        for k, opts in enumerate(((), ("--tag",), ("--dry-run",), ("--tagstring", "{#}"))):
            for j, data in enumerate((b"", b"a\n", b"a\nb\nc\n", b"a b\nc\nd\ne\n", b"a\nb\nc")):
                args = ("-n", str(n), "-a", "input") + opts + PRINT + ("{}",)
                yield Case(f"file-{n}-{k}-{j}", args, files=(("input", data),))

    # Override the -j1 default. With -k the stream order is deterministic
    # even when job completion order and slot assignment differ.
    for jobs in (2, 3, 4):
        for i, value in enumerate(("a b", "a'b", "d/f.txt", "alpha", "23", "日本語",
                                   "$HOME", "a&b", "a,b", ".hidden")):
            data = (value + "\nnext\nlast\nmore\nend\n").encode()
            for k, args in enumerate((
                PRINT + ("{#}:{}",),
                ("--tag", "echo", "{/}"),
                ("--tagstring", "job-{#}", "echo {} >&2"),
                ("--line-buffer", "echo", "{#}", "{}"),
                ("--colsep", "(,)", "echo", "{1}/{2}/{3}"),
                ("--filter", "{#} % 2 == 1", "echo", "{#}", "{}"),
                ("--retries", "2", "echo {}; test {#} != 2"),
                ("-n2", "echo", "{}"),
                ("--pipe", "-N1", "cat"),
                ("--pipe", "-N2", "cat; echo END"),
            )):
                yield Case(f"parallel-{jobs}-{i}-{k}", (f"-j{jobs}",) + args, data)

    yield from substitutions()
    yield from structured_input()
    yield from generated_files()
    yield from scheduling()
    yield from streaming()
    yield from helpers()
    yield from working_directories()
    yield from csv_blocks()
    yield from arithmetic()
    yield from tag_values()
    yield from retry_counts()
    yield from numeric_filters()
    yield from named_groups()
    yield from cleanup()


def working_directories():
    for i, name in enumerate(("a", "b c", "d/sub", "a.b", "日本語", "a'b", "x+y", "x&y", "0", "A-B")):
        for j, path in enumerate(("wd/shared", "wd/{#}", "wd/{}/sub", "wd/{/.}", "wd/{%}/{#}")):
            for k, (opts, cmd) in enumerate((
                ((), "echo {} > data-{#}"),
                ((("-j1" if "{%}" in path else "-j2"),), "echo {#}:{} > data-{#}; cat data-{#}"),
                (("--dry-run",), "echo {} > data-{#}"),
                (("--filter", "{#} == 2"), "echo {} > data-{#}"),
                (("--tag",), "echo {#}:{} | tee data-{#}"),
                (("--retries", "2"), "echo {} >> data-{#}; test -e tried-{#} || (touch tried-{#}; exit 1)"),
            )):
                args = ("--workdir", path) + opts + (cmd, ":::", name, "next")
                yield Case(f"workdir-{i}-{j}-{k}", args, outputs=("wd/**/*", "wd/**/"))


def csv_blocks():
    rows = (b"a,b\nc,d\n", b'1,"a\nb"\n2,x\n3,y\n', b'"a,b",x\n"c,d",y\n',
            b'"a""b",x\nb,c\n', b"a,b\rc,d\n", b"1,b\n2,c", b"\na,b\n\n",
            b"1,\x00\n2,\xff\n", b"a,b\r\nc,d\r\n", b'x,""\n,y\n',
            b"a,b\nc,d\ne,f\ng,h\ni,j\n", b"1,a\n2,b\n" * 7)
    for i, data in enumerate(rows):
        for j, flags in enumerate(((), ("-N1",), ("-N2",), ("-n3",), ("-L1",), ("-L2",),
                                   ("-L1", "-N2"), ("--block", "16"), ("-N1", "--block", "16"),
                                   ("-N2", "--block", "24"))):
            for k, cmd in enumerate(("echo {#}; cat", "cat; echo END", "wc -c | tr -d ' '")):
                yield Case(f"csvblocks-{i}-{j}-{k}", ("--pipe", "--csv") + flags + (cmd,), data)


def arithmetic():
    for i, op in enumerate(("{seq*2}", "{slot*3}", "{seq/2}", "{seq%2}", "{slot%3}",
                            "{seq*-2}", "{seq%-2}", "{slot/2}", "{seq*0}", "{seq/3}",
                            "{/(a)/$1}", "{//a/$$}", "{/#a/$0}", "{/%c/$1}", "{//(a)/$1}")):
        for j, name in enumerate(("abc", "aaa", "x a", "a", "b", "axc", "abca", "0")):
            for k, words in enumerate((PRINT + (op,), ("--dry-run",) + PRINT + ("{#}:" + op,),
                                       ("--tagstring", "r-" + op, "echo", "{}"))):
                yield Case(f"arithmetic-{i}-{j}-{k}", ("--plus",) + words + (":::", name, "ac", "ab"))


def tag_values():
    for i, tag in enumerate(("", "0", "00", "0-{#}", r"a\12b", r"\101", r"a\tb", r"\x41", "{}", "{1/.}")):
        for j, name in enumerate(("abc", "a b", "0", "1", "foo.tar", "d/0", "雪", "a'b", "d/c", "+")):
            for k, opts in enumerate(((), ("--tag",), ("--line-buffer",))):
                args = ("--tagstring", tag) + opts + ("echo {}; echo ERR >&2", ":::", name)
                yield Case(f"tagvalues-{i}-{j}-{k}", args)


def retry_counts():
    for i, (count, value) in enumerate(((" 2 ", "x"), ("2 ", "y"), (" 1", "z"),
                                         ("{1}", " 2 "), ("{1}", " 1 "))):
        for j, cmd in enumerate(("echo {}", "echo {#}; false", "echo {} >&2; exit 3",
                                  "echo {#}; test -f ok || (touch ok; exit 1)", "echo {#}:{}; exit 7")):
            for k, name in enumerate(("a", "a b", "x.y", "0")):
                for m, opts in enumerate(((), ("--tagstring", "{2}"),)):
                    args = ("--retries", count) + opts + (cmd, ":::", value, ":::", name)
                    yield Case(f"retrycounts-{i}-{j}-{k}-{m}", args)


def numeric_filters():
    for i, expr in enumerate(("{} == 2e0", "{} > -1E+1", "+2.0 <= {}", "{} < .5", "{} >= -.2",
                              "{} != 0e3", "{} > +1", "{} >= 1e-2", "{} <= 2.5E+1", "-.5 > {}",
                              "1e2 != {}", "{} == +0.0")):
        for j, values in enumerate((("1", "2", "3"), ("-11", "-10", "0"), ("0", "0.25", "0.5"),
                                     ("25", "26", "100"), ("0.01", "-0.25", "-1"))):
            for k, flags in enumerate(((), ("--tag",), ("--dry-run",), ("--tagstring", "x-{#}"))):
                args = ("--filter", expr) + flags + ("echo", "{#}:{}", ":::") + values
                yield Case(f"numeric-{i}-{j}-{k}", args)


def named_groups():
    rows = ("a,1,x\na,1,y\nb,2,z\n", "a,1,x\nb,1,y\nb,2,z\n", "a,1,x\na,2,y\na,2,z\n",
            "a,1,x\nb,2,y\nc,3,z\n", "a,1,x\na,1,y\na,1,z\n")
    for i, data in enumerate(rows):
        for j, sep in enumerate((",", "\t")):
            files = (("input", ("key,id,value\n" + data).replace(",", sep).encode()),)
            for k, col in enumerate(("key", "id")):
                for m, flags in enumerate(((), ("--header", ":"))):
                    for n, cmd in enumerate(("cat", "echo {#}; cat", "wc -c | tr -d ' '")):
                        args = ("--pipe-part", "-a", "input", "--group-by", col, "-C", sep, "--block", "64K")
                        yield Case(f"namedgroups-{i}-{j}-{k}-{m}-{n}", args + flags + (cmd,), files=files)


def cleanup():
    for i, name in enumerate(("alpha", "a b", "a.b", "a/b", "0", "a'b", "水", "a&b", "1", "x")):
        silent = ("-v", "--silent") if i % 2 == 0 else ("--silent", "-v")
        for j, opts in enumerate(((), ("--dry-run",), silent)):
            for k, cmd in enumerate(("echo {}", "echo {#}:{}", "echo {} >&2", "echo {}; exit 3")):
                yield Case(f"cleanup-{i}-{j}-{k}", ("--cleanup",) + opts + (cmd, ":::", name))


def substitutions():
    # Include values on both sides of the first inexact binary64 integer.
    groups = (
        ("0", "1", "2"), ("-3", "-2", "-1"), ("-10", "0", "10"),
        ("1", "1", "3", "5"), ("11", "22"), ("7",), ("-11", "12", "13"),
        ("9007199254740992", "9007199254740993"),
        ("-9007199254740993", "-9007199254740992"),
        ("010", "10", "100"),
    )
    for i, expression in enumerate((
        "{} == 9007199254740993", "{} > 9007199254740992", "{} < -9007199254740992",
        "{} != 0", "{} >= 1", "{} <= 1", "{} > -1", "{} % -2 == -1",
        "{} % 3 == 1", "{} % 2 == 0", "{#} > 1", "{#} <= {##}", "{#} == {##}",
        '"{}" eq "1"', '"{}" ne "10"', '"{}" gt "2"', "'{}' =~ /^-/",
        "'{}' !~ /0$/", "'{}' =~ /(?<=1)0/", r"'{}' =~ /([0-9])\1/",
    )):
        for j, values in enumerate(groups):
            for k, flags in enumerate(((), ("--tag",), ("--tagstring", "{#}/{##}"), ("--dry-run",))):
                args = ("--plus", "--filter", expression) + flags + ("echo", "{#}:{}", ":::") + values
                yield Case(f"filter-{i}-{j}-{k}", args)

    for i, op in enumerate(("{##}", "{0#}", "{0%}", "{seq-1}", "{slot+2}",
                            "{..}", "{/...}", "{+.}", "{+..}", "{+/}", "{:1}",
                            "{:1:2}", "{:-none}", "{/a/z}", "{//a/z}")):
        for j, value in enumerate(("a", "a.b.c", "x/a.b.c.d", "a a", "0", "ababa",
                                   ".tar.gz", "dir/", "d.e/file", "a'b")):
            data = (value + "\nother.a\n").encode()
            for k, args in enumerate((PRINT + (op,), ("--dry-run",) + PRINT + (op,),
                                      ("--tagstring", op, "echo", "{}"),
                                      ("--tagstring", "{0#}/{##}", "echo", op))):
                yield Case(f"plus-{i}-{j}-{k}", ("--plus",) + args, data)


def structured_input():
    patterns = ("{1}", "{2}", "{1}:{2}:{3}", "{#}:{2}/{1}", "{1/.}-{2}")
    for i, sep in enumerate((",", ";", ":", "|", "\t")):
        for j, row in enumerate(("x@y@z", '"x@y"@z', '@""@', '"a""b"@c', '"a\nb"@c',
                                 "a@@b", " x @ y ", "d/a.txt@b", "雪@水", "@@")):
            data = (row.replace("@", sep) + "\n\nx" + sep + "y\n").encode()
            for k, pat in enumerate(patterns):
                for dry in (False, True):
                    args = ("--csv", "--colsep", sep) + (("--dry-run",) if dry else ())
                    yield Case(f"records-{i}-{j}-{k}-{int(dry)}", args + PRINT + (pat,), data)

    for i, sep in enumerate(("(,)", r"\d+", r"(\d+)", "(?<=a),", ",(?=b)",
                             "[,;]", r"\s+", "(:+)", "([a-z])=", "[|]")):
        for j, value in enumerate(("a,b,c", "X２Y", "a21b42c", "a,b;b", "a=1 b=2",
                                   "a::b:c", "1|2|3", "a,,b", "a \tb c", "a,b,")):
            for k, pat in enumerate(("{1}", "{2}", "{3}", "{4}", "{#}:{1}:{2}:{3}:{4}")):
                args = ("--colsep", sep, "--trim", "n") + PRINT + (pat,)
                yield Case(f"captures-{i}-{j}-{k}", args, (value + "\n").encode())


def generated_files():
    # Compare output trees, including relative paths and missing/empty files.
    rows = ("a", "b c", "d/a.txt", "one.two", "x:y", "日本語", "a'b", "a&b", "0", " x ")
    for i, row in enumerate(rows):
        for n in (1, 2, 3):
            data = ("\n".join((row, "z.tmp", "last")[:n]) + "\n").encode()
            for j, body in enumerate(("{}", "{#}/{##}", "{0#}={/.}", "{1} {#}", "{%}\n{.}")):
                for cleanup in (False, True):
                    args = ("--plus", "--template", "source=dest-{#}")
                    if cleanup:
                        args += ("--cleanup",)
                    yield Case(f"template-{i}-{n}-{j}-{int(cleanup)}", args + ("cat dest-{#}",),
                               data, (("source", (body + "\n").encode()),), ("dest-*",))
            for j, target in enumerate(("out/{#}", "out/{#}/", "out/{0#}", "out/{#}-{##}/", "out/{#}-{%}")):
                for k, cmd in enumerate(("echo {}", "echo {#}:{} >&2; exit 3")):
                    yield Case(f"results-{i}-{n}-{j}-{k}", ("--plus", "--results", target, cmd),
                               data, outputs=("out/**/*",))


def scheduling():
    for i, data in enumerate((b"1\n", b"2\n1\n", b"1\n3\n2\n", b"3\n", b"2\n2\n")):
        for j, attempts in enumerate(("1", "2", "3", "{1}")):
            for k, command in enumerate(("echo {}", "echo {} >&2; false", "echo {}; test {} != 2",
                                         "echo {#}; test -f done-{#} || (touch done-{#}; exit 1)",
                                         "echo {#}:{}; exit 7")):
                for m, opts in enumerate(((), ("--tag",), ("--halt", "soon,fail=1"))):
                    yield Case(f"attempts-{i}-{j}-{k}-{m}", ("--retries", attempts) + opts + (command,), data)
    for i, data in enumerate(("a\nX\nb", "X\nz", "a\nX", "a\nX\nX\nb", "a\nb\nc\nX\nd")):
        for j, jobs in enumerate(("1", "2", "3", "+0")):
            for k, pattern in enumerate(("{}", "{#}", "{#}:{}", "{/.}", "{1}")):
                for m, opts in enumerate(((), ("--tag",), ("--dry-run",))):
                    yield Case(f"milestone-{i}-{j}-{k}-{m}",
                               ("--milestone", "X", "-j", jobs) + opts + PRINT + (pattern,),
                               (data + "\n").encode())

    for i, flags in enumerate((("-j2",), ("-j3",), ("-j4",), ("-j", "slots"), ("-j", "+1"),
                               ("--timeout", "10"), ("--timeout", "1M"), ("--timeout", "1m5s"),
                               ("--timeout", "200%"), ("--timeout", "10S"))):
        files = (("slots", b"2\n"),) if "slots" in flags else ()
        # With printf alone, small fluctuations in shell startup time can
        # exceed twice the median. Give each job a measurable duration.
        command = ("sleep 0.1; printf", PRINT[1]) if "200%" in flags else PRINT
        for n in (1, 2, 3, 5, 8):
            data = "".join(f"d/a {x}.txt\n" for x in range(n)).encode()
            for j, mode in enumerate((("-n2",), ("-N3",), ("-L2",), ("-m", "-s", "16K"))):
                for k, pat in enumerate(("{}", "{#}:{}", "{/.}", "{1}")):
                    yield Case(f"limits-{i}-{n}-{j}-{k}", flags + mode + command + (pat,), data, files)


def streaming():
    for i, data in enumerate((b"1,a\n2,b\n", b"1,a\n1,c\n2,b\n", b"0,\n", b"1,2\n3,4",
                              b"2,a\n\n1,b\n", b"1,\x00b\n", b"1,\xff\n", b"-1,A\n2,Z\n",
                              b"1,a|2,b|3,c|", b"1,a\n2,b\n3,c\n4,d\n")):
        for j, mode in enumerate((("--block-timeout", "1M"), ("--block-timeout", "1s"),
                                  ("--recend", "|"), ("--recend", ",", "--remove-rec-sep"),
                                  ("--regexp", "--recend", r"\n"), ("--regexp", "--recend", r"\|"),
                                  ("--recstart", "1,"), ("--group-by", "1", "-C", ","),
                                  ("--group-by", "2", "-C", ","), ("--recend", r"\0"))):
            for k, size in enumerate(((), ("-N1",), ("-N2",), ("-N3",))):
                for m, command in enumerate(("cat", "tr a A", "cat; echo ---")):
                    args = ("--pipe", "--block", "8K") + mode + size + (command,)
                    yield Case(f"stream-{i}-{j}-{k}-{m}", args, data)


def helpers():
    for i, flags in enumerate((("--env", "LC_ALL"), ("--env", "SHELL,LC_ALL"),
                               ("--unsafe",), ("--env", "RARALLEL_MISSING"), ("-S", ":"),
                               ("--compress",), ("--use-compress-program", "cat", "--use-decompress-program", "cat"),
                               ("--compress", "--use-compress-program", "gzip -1", "--use-decompress-program", "gzip -dc"))):
        for j, value in enumerate(("abc", "d/e", "a b", "a'b", "a&b", "a.tar.gz", "0", "+", "水", ".env")):
            for k, cmd in enumerate(("echo {}", "echo {#}:{/.} >&2", "echo {}; echo err >&2",
                                     "echo {1}; exit 1", "echo $LC_ALL {}")):
                for m, opts in enumerate(((), ("--tagstring", "job-{#}"))):
                    yield Case(f"helpers-{i}-{j}-{k}-{m}", flags + opts + (cmd, ":::", value))


def invoke(program, args, data, directory, timeout):
    env = dict(HOME=directory, PARALLEL_HOME=directory, TMPDIR=directory,
               LC_ALL="C", SHELL="/bin/sh", PARALLEL_SHELL="/bin/sh",
               PATH=f"{program.parent}:/usr/bin:/bin:/usr/sbin:/sbin", PERL5LIB=str(CSV))
    with subprocess.Popen([program, *COMMON, *args], cwd=directory, env=env,
                          stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                          start_new_session=True) as child:
        try:
            out, err = child.communicate(data, timeout=timeout)
            return child.returncode, out, err
        except subprocess.TimeoutExpired:
            try:
                os.killpg(child.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            out, err = child.communicate()
            return None, out, err


def execute(case, binary, timeout):
    with tempfile.TemporaryDirectory(prefix="rr-") as directory:
        root = Path(directory)
        for name, data in case.files:
            (root / name).write_bytes(data)
        streams = invoke(binary, case.args, case.data, directory, timeout)
        files = {str(p.relative_to(root)): p.read_bytes() for pattern in case.outputs
                 for p in root.glob(pattern) if p.is_file()}
        # Patterns ending in / also check creation of empty directories,
        # in particular for --workdir combined with --dry-run.
        for pattern in case.outputs:
            if pattern.endswith("/"):
                files.update({str(p.relative_to(root)) + "/": b"" for p in root.glob(pattern) if p.is_dir()})
        return (*streams, files)


def compare(case, gnu, expected, actual):
    if expected == actual and expected[0] is not None:
        return None
    # Only this exact Perl runtime diagnostic is intentional. Keep the
    # original bytes in the report even when all other observations match.
    warning = b"Wide character in print at " + os.fsencode(gnu) + b" line 10781.\n"
    intentional = (case.name.startswith("records-") and "--csv" in case.args
                   and "--dry-run" in case.args and not case.data.isascii()
                   and expected == (0, actual[1], warning, actual[3])
                   and actual[0] == 0 and not actual[2])
    return dict(case=case.name, argv=list(COMMON + case.args), intentional=intentional,
                stdin_base64=base64.b64encode(case.data).decode(),
                fixtures={p: base64.b64encode(data).decode() for p, data in case.files},
                **{name: dict(status=status, stdout=repr(out), stderr=repr(err),
                              files={p: repr(data) for p, data in files.items()})
                   for name, (status, out, err, files) in zip(("gnu", "rarallel"), (expected, actual))})


def run(case, config):
    return compare(case, config.gnu, execute(case, config.gnu, config.timeout),
                   execute(case, config.bin, config.timeout))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--gnu", type=Path, default=os.getenv("GNU_PARALLEL", ROOT / "target/parallel-20261222/src/parallel"))
    parser.add_argument("--bin", type=Path, default=os.getenv("RARALLEL_BIN", ROOT / "target/release/rarallel"))
    parser.add_argument("--workers", type=int, default=min(4, os.cpu_count() or 1))
    parser.add_argument("--timeout", type=float, default=30)
    parser.add_argument("--case", help="Exact case ID or suite prefix, e.g. csv")
    parser.add_argument("--quick", action="store_true", help="Stable 10%% sample from each suite")
    parser.add_argument("--strict", action="store_true", help="Fail even on intentional differences")
    parser.add_argument("--shard", default="1/1", help="One-based shard I/N")
    parser.add_argument("--report", type=Path, default=ROOT / "target/differential.jsonl")
    parser.add_argument("--list", action="store_true")
    config = parser.parse_args()
    cases = list(matrix())
    assert len(set(cases)) == len({c.name for c in cases}) == len(cases)
    assert len({(c.args, c.data, c.files) for c in cases}) == len(cases)
    if config.case:
        cases = [c for c in cases if c.name == config.case or c.name.startswith(config.case + "-")]
    elif config.quick:
        # Sample across all axes, including the fastest-varying flag.
        suites = {}
        for c in cases:
            suites.setdefault(c.name.split("-")[0], []).append(c)
        cases = []
        for suite in suites.values():
            suite.sort(key=lambda c: hashlib.sha256(c.name.encode()).digest())
            cases.extend(suite[:(len(suite) + 9) // 10])
    try:
        index, count = map(int, config.shard.split("/"))
    except ValueError:
        parser.error("--shard expects I/N")
    if not 1 <= index <= count or config.workers < 1 or config.timeout <= 0:
        parser.error("invalid shard, workers or timeout")
    cases = cases[index-1::count]
    if not cases:
        parser.error("no matching cases")
    print(f"{len(cases)} cases", dict(Counter(c.name.split("-")[0] for c in cases)), flush=True)
    if config.list:
        return
    config.gnu, config.bin = config.gnu.resolve(strict=True), config.bin.resolve(strict=True)
    if config.gnu.samefile(config.bin) or not (CSV / "Text/CSV.pm").is_file():
        parser.error("need distinct binaries and Text::CSV (run scripts/reference.sh)")
    with tempfile.TemporaryDirectory() as directory:
        version = invoke(config.gnu, ("--version",), b"", directory, config.timeout)
        if version[0] != 0 or version[1].splitlines()[:1] != [b"GNU parallel 20261222"]:
            parser.error("expected GNU Parallel 20261222")
    config.report.parent.mkdir(parents=True, exist_ok=True)
    failed = intentional = 0
    with config.report.open("w", encoding="utf-8") as report, ThreadPoolExecutor(config.workers) as pool:
        for i, result in enumerate(pool.map(lambda c: run(c, config), cases), 1):
            if result:
                print(json.dumps(result), file=report, flush=True)
                if result["intentional"]:
                    intentional += 1
                else:
                    failed += 1
                    if failed <= 5:
                        print(result, flush=True)
            if i % 250 == 0 or i == len(cases):
                print(f"{i}/{len(cases)}, {i-failed-intentional} exact, "
                      f"{intentional} intentional, {failed} unexpected", flush=True)
    if failed or (config.strict and intentional):
        raise SystemExit(f"See {config.report} and rerun with --case ID")


if __name__ == "__main__":
    main()
