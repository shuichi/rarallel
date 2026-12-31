"""Unix PTY checks. Set PARALLEL_TMUX to a tmux executable to test private sessions."""
import errno
import fcntl
import struct
import termios
import os
import pty
import re
import select
import signal
import subprocess
import tempfile
import time
import unittest
from pathlib import Path

BIN = Path(os.environ.get("RARALLEL_BIN", "target/debug/rarallel")).resolve()
TMUX = os.environ.get("PARALLEL_TMUX")


class TerminalTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory(prefix="rarallel-pty-")
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        self.env = dict(os.environ, HOME=directory.name, PARALLEL_HOME=directory.name,
                        XDG_CONFIG_HOME=directory.name, XDG_CONFIG_DIRS="",
                        PARALLEL_SHELL="/bin/sh", SHELL="/bin/sh", TERM="xterm-256color")
        for key in ("TMUX", "TMUX_PANE", "PARALLEL", "NO_COLOR"):
            self.env.pop(key, None)

    def tty(self, args, replies=(), data=None):
        """Give the child a controlling terminal, optionally replacing its stdin."""
        if data is not None:
            (self.root / "data").write_bytes(data)
        pid, master = pty.fork()
        if not pid:
            fcntl.ioctl(1, termios.TIOCSWINSZ, struct.pack("HHHH", 32, 100, 0, 0))
            os.chdir(self.root)
            if data is not None:
                with open("data", "rb") as src:
                    os.dup2(src.fileno(), 0)
            os.execve(BIN, [str(BIN), "--plain", *args], self.env)
        received = b""
        sent = 0
        deadline = time.monotonic() + 8
        try:
            while time.monotonic() < deadline:
                if not select.select([master], [], [], 0.1)[0]:
                    continue
                try:
                    part = os.read(master, 65536)
                except OSError as exc:
                    if exc.errno != errno.EIO:
                        raise
                    break
                if not part:
                    break
                received += part
                if sent < len(replies):
                    prompt, answer = replies[sent]
                    if received.count(prompt) > sum(p == prompt for p, _ in replies[:sent]):
                        os.write(master, answer)
                        sent += 1
            else:
                os.kill(pid, signal.SIGKILL)
                self.fail(f"terminal job hung: {args} {received!r}")
        finally:
            os.close(master)
            _, status = os.waitpid(pid, 0)
        self.assertEqual(sent, len(replies), received)
        return os.waitstatus_to_exitcode(status), received.replace(b"\r", b"")

    def startup(self, *args, command=None, stdin_tty=True, stdout_tty=True, **env):
        """Use the exact argv, keeping stderr separate from the terminal."""
        master, slave = pty.openpty()
        self.addCleanup(os.close, master)
        self.addCleanup(os.close, slave)
        if stdin_tty and command is not None:
            attrs = termios.tcgetattr(slave)
            attrs[3] &= ~termios.ECHO
            termios.tcsetattr(slave, termios.TCSANOW, attrs)
            os.write(master, command + b"\x04")  # EOF after the command line
        result = subprocess.run(
            [BIN, *args], cwd=self.root, env=dict(self.env, **env), timeout=5,
            stdin=slave if stdin_tty else None, input=None if stdin_tty else command,
            stdout=slave if stdout_tty else subprocess.PIPE, stderr=subprocess.PIPE)
        self.assertEqual(result.returncode, 0, result)
        self.assertEqual(result.stderr, b"")
        if not stdout_tty:
            return result.stdout
        self.assertTrue(select.select([master], [], [], 1)[0], "no terminal output")
        output = b""
        while select.select([master], [], [], 0)[0]:
            output += os.read(master, 4096)
        return output.replace(b"\r", b"")

    def test_startup_banner(self):
        title, _, details = self.startup("--version").partition(b"\n")
        self.assertRegex(title, rb"^rarallel \S+\Z")
        self.assertEqual(details.decode(),
                         " © 2027 Shuichi Kurabayashi\n"
                         " License GPLv3+: GNU GPL version 3 or later https://gnu.org/licenses/gpl.html\n"
                         " Web site: https://shuichi.github.io/rarallel/\n")
        colored = b"\x1b[1;38;2;253;80;27m///\x1b[0m"
        banner = self.startup()
        self.assertEqual(banner, b"\n  " + colored + b"  " + title + b"\n\n"
                         b"  Local parallel command runner written in Rust.\n"
                         b"  GNU Parallel 20261222 almost compatible\n\n"
                         b"  Run 'rarallel --help' for usage.\n\n")
        (self.root / "config").write_text("--invalid-option\n")
        self.assertEqual(self.startup(NO_COLOR="", PARALLEL="--invalid-option"), banner)
        plain = banner.replace(colored, b"///")
        self.assertNotIn(b"\x1b", plain)
        self.assertEqual(self.startup(NO_COLOR="1"), plain)
        self.assertEqual(self.startup(TERM="dumb"), plain)

    def test_startup_reads_commands_with_redirection_or_options(self):
        command = b"echo ready\n"
        self.assertEqual(self.startup(command=command, stdin_tty=False), b"ready\n")
        self.assertEqual(self.startup(command=command, stdout_tty=False), b"ready\n")
        self.assertEqual(self.startup("-j1", command=command), b"ready\n")

    def test_tui_updates_in_place_between_job_outputs(self):
        code, text = self.tty(
            ["--tui", "-j1", "sleep {}; echo done-$PARALLEL_SEQ", ":::", "1.2", "0.5"])
        self.assertEqual(code, 0, text)
        # The elapsed time changes during the first job, but its command stays put.
        self.assertEqual(text.count(b"sleep 1.2"), 1)
        self.assertEqual(re.findall(rb"done-\d+\n", text), [b"done-1\n", b"done-2\n"])
        self.assertNotIn(b"done-1\n\n", text)
        self.assertIn(b"2 succeeded, 0 failed", text)

    def test_tui_headers_follow_exec_and_resource_pool(self):
        for options, header in [
            ([], b"JOB SLOT ELAPSED COMMAND"),
            (["--exec"], b"JOB SLOT ELAPSED COMMAND ARGS"),
            (["--pool", "gpu=0"], b"JOB SLOT ELAPSED RESOURCES COMMAND"),
            (["--pool", "gpu=0", "--exec"], b"JOB SLOT ELAPSED RESOURCES COMMAND ARGS"),
        ]:
            with self.subTest(options=options):
                code, text = self.tty(["--tui", "-j1", *options, "sleep", "{}", ":::", "0.3"])
                self.assertEqual(code, 0, text)
                self.assertIn(b"\x1b[1mJOB", text)
                self.assertIn(b"\x1b[22m", text)
                # Ratatui can position adjacent columns with spaces or cursor movement.
                text = re.sub(rb"\x1b\[[\d;]*[A-Za-z]", b" ", text)
                self.assertEqual(re.findall(rb"[A-Z]{2,}", text), header.split())
                self.assertEqual(b"gpu=0" in text, "--pool" in options)
                self.assertRegex(text, rb"sleep\s+0\.3")

    def test_tui_keeps_partial_lines_and_does_not_add_blank_lines(self):
        for command in ("printf result-{}", "printf result-{} >&2",
                        "printf result-{}; printf '\\n' >&2"):
            with self.subTest(command=command):
                code, text = self.tty(["--tui", command, ":::", "end"])
                self.assertEqual(code, 0, text)
                self.assertIn(b"result-end\n", text)
                self.assertNotIn(b"result-end\n\n", text)
                self.assertIn(b"rarallel: 1 succeeded", text)

    def test_tty_defaults_and_open_tty(self):
        command = "for i in 0 1 2; do if [ -t $i ]; then echo yes; else echo no; fi; done; : {}"
        for option, expected in [
            (["--tty"], b"yes\nyes\nyes\n"),
            (["--open-tty"], b"yes\nno\nno\n"),
            (["--tty", "--group"], b"yes\nno\nno\n"),
        ]:
            self.assertEqual(self.tty([*option, command, ":::", "x"]), (0, expected))

    def test_terminal_input_is_independent_of_arguments(self):
        code, text = self.tty(
            ["-o", "-u", "-j1", "echo ready; read value; echo {}:$value"],
            [(b"ready", b"red\n"), (b"ready", b"blue\n")], b"one\ntwo\n")
        self.assertEqual(code, 0, text)
        self.assertIn(b"one:red\n", text)
        self.assertIn(b"two:blue\n", text)

    def test_interactive_decline_and_accept(self):
        code, text = self.tty(
            ["-p", "-j1", "--joblog", "log", "echo {}", ":::", "first", "second"],
            [(b"?...", b"n\n"), (b"?...", b"  YES\n")])
        self.assertEqual(code, 1, text)
        self.assertIn(b"echo first ?...", text)
        self.assertNotIn(b"\nfirst\n", text)
        self.assertIn(b"\nsecond\n", text)
        rows = (self.root / "log").read_bytes().splitlines()[1:]
        self.assertEqual([row.split(b"\t")[6] for row in rows], [b"-2", b"0"])

    def test_decline_does_not_publish_individual_results(self):
        source = self.root / "args"
        source.write_bytes(b"args\n")
        args = ["-p", "--results", "{}", "echo", "::::", "args"]
        # GNU 20261222 replaces the argument file even when declined.
        # A refusal must leave the file and the completion marker untouched.
        for reply, expected in [(b"n\n", 1), (b"y\n", 255)]:
            code, text = self.tty(args, [(b"?...", reply)])
            self.assertEqual(code, expected, text)
            self.assertEqual(source.read_bytes(), b"args\n")
            self.assertFalse((self.root / "args.seq").exists())
            self.assertFalse((self.root / "args.err").exists())
        code, text = self.tty(["-p", "--results", "out", "echo", ":::", "one"],
                              [(b"?...", b"n\n")])
        self.assertEqual(code, 1, text)
        self.assertFalse((self.root / "out").exists())
        scratch = self.root / "scratch"
        scratch.mkdir()
        code, text = self.tty(["-p", "--files", "--tmpdir", "scratch", "echo", ":::", "one"],
                              [(b"?...", b"n\n")])
        self.assertEqual(code, 1, text)
        self.assertEqual(list(scratch.iterdir()), [])
        code, text = self.tty(["-p", "--results", "out.tsv", "echo", ":::", "one"],
                              [(b"?...", b"n\n")])
        self.assertEqual(code, 1, text)
        row = (self.root / "out.tsv").read_bytes().splitlines()[1]
        self.assertEqual(row.split(b"\t")[6], b"-2")

    def test_fast_confirms_each_command(self):
        code, text = self.tty(
            ["--fast", "-p", "-j1", "touch {}", ":::", "one", "two"],
            [(b"?...", b"y\n"), (b"?...", b"n\n")])
        self.assertEqual(code, 0, text)
        self.assertIn(b"touch one ?...", text)
        self.assertIn(b"touch two ?...", text)
        self.assertTrue((self.root / "one").is_file())
        self.assertFalse((self.root / "two").exists())

    def test_semaphore_confirmation_releases_declined_slot(self):
        flags = ["--semaphore", "--id", "answer", "-p", "--semaphore-timeout", "-2"]
        code, text = self.tty([*flags, "--bg", "touch unexpected"])
        self.assertEqual(code, 255, text)
        self.assertIn(b"background cannot be interactive", text)
        code, text = self.tty([*flags, "--fg", "touch unexpected"], [(b"?...", b"n\n")])
        self.assertEqual(code, 1, text)
        self.assertFalse((self.root / "unexpected").exists())
        code, text = self.tty([*flags, "--fg", "touch accepted"], [(b"?...", b"Y\n")])
        self.assertEqual(code, 0, text)
        self.assertTrue((self.root / "accepted").exists())

    def test_interrupt_cancels_a_pending_confirmation(self):
        code, text = self.tty(["-p", "touch {}", ":::", "unexpected"], [(b"?...", b"\x03")])
        self.assertEqual(code, 255, text)
        self.assertFalse((self.root / "unexpected").exists())

    def test_interactive_without_terminal_never_launches(self):
        result = subprocess.run(
            [BIN, "--plain", "--interactive", "touch {}", ":::", "unexpected"],
            cwd=self.root, env=self.env, start_new_session=True, stdin=subprocess.DEVNULL,
            capture_output=True, timeout=5)
        self.assertEqual(result.returncode, 255)
        self.assertIn(b"parallel: Error: Cannot open `/dev/tty'", result.stderr)
        self.assertFalse((self.root / "unexpected").exists())

    @unittest.skipUnless(TMUX, "set PARALLEL_TMUX to test the external tmux binary")
    def test_tmux_foreground_attaches_to_the_private_terminal(self):
        args = ["--tmux", "--fg", "echo marker-{}; sleep 0.35", ":::", "sample"]
        code, text = self.tty(args)
        self.assertEqual(code, 0, text)
        self.assertIn(b"marker-sample", text)

    @unittest.skipUnless(TMUX, "set PARALLEL_TMUX to test the external tmux binary")
    def test_tmux_in_private_session(self):
        for option in ("--tmux", "--tmux-pane"):
            # The CLI isolates its server with -S and ignores user tmux.conf.
            # Only jobs within this test write these markers.
            task = ('test -n "$TMUX_PANE" && test -t 1 || exit 91; '
                    'echo "$PARALLEL_SEQ:$TMUX_PANE" > marker-{#}; echo hidden; exit {}')
            result = subprocess.run(
                [BIN, "--plain", option, "-j2", "--joblog", "log", task, ":::", "0", "7"],
                cwd=self.root, env=self.env, stdin=subprocess.DEVNULL, capture_output=True, timeout=10)
            self.assertEqual(result.returncode, 1, result)
            self.assertEqual(result.stdout, b"")
            notice = re.search(rb"See output with: .* -S (\S+) attach", result.stderr)
            self.assertIsNotNone(notice, result.stderr)
            self.assertFalse(Path(os.fsdecode(notice[1])).exists())
            for n in (1, 2):
                marker = self.root / f"marker-{n}"
                self.assertRegex(marker.read_text(), rf"^{n}:%[0-9]+")
                marker.unlink()
            rows = (self.root / "log").read_bytes().splitlines()[1:]
            self.assertEqual(sorted(row.split(b"\t")[6] for row in rows), [b"0", b"7"])


if __name__ == "__main__":
    unittest.main()
