"""Exercise the benchmark CLI without requiring GNU Parallel or a Rust build."""
import json
import os
from pathlib import Path
from statistics import median
import subprocess
import sys
import tempfile
import unittest


class BenchmarkTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory(prefix="rarallel-bench-test-")
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        self.report = self.root / "report.json"

    def benchmark(self, version="GNU parallel 20261222", command="echo x"):
        rarallel = "rarallel 1.2.3\n © 2027 Shuichi Kurabayashi"
        for name, banner in (("gnu", version), ("rarallel", rarallel)):
            path = self.root / name
            path.write_text(f"""#!/bin/sh
set -eu
if [ "$*" = "--plain --version" ]; then
    echo '{banner}'
    exit 0
fi
[ "$*" = "--plain -j1 echo ::: x" ]
[ "$LC_ALL" = C ] && [ "$PARALLEL_SHELL" = /bin/sh ] || exit 1
[ -d "$HOME" ] && [ -d "$PARALLEL_HOME" ] || exit 1
[ "$HOME" != /caller ] && [ "$PARALLEL_HOME" != /caller ] || exit 1
echo {name} >> "${{0%/*}}/order"
{command if name == 'rarallel' else 'echo x'}
""", encoding="utf-8")
            path.chmod(0o700)
        return subprocess.run(
            [sys.executable, Path(__file__).with_name("bench.py"), "--case", "startup",
             "--gnu", self.root / "gnu", "--bin", self.root / "rarallel",
             "--warmup", "1", "--repeat", "2", "--report", self.report],
            env=dict(os.environ, HOME="/caller", PARALLEL_HOME="/caller"),
            capture_output=True, timeout=15)

    def test_alternating_pairs_and_measured_samples(self):
        run = self.benchmark()
        self.assertEqual(run.returncode, 0, run.stderr)
        self.assertEqual((self.root / "order").read_text().splitlines(),
                         ["gnu", "rarallel", "rarallel", "gnu", "gnu", "rarallel"])
        report = json.loads(self.report.read_text())
        self.assertEqual(report["tools"]["rarallel"]["version"], "rarallel 1.2.3")
        result, = report["results"]
        self.assertEqual((result["case"], result["jobs"]), ("startup", 1))
        gnu, rarallel = (result[name]["samples_ms"] for name in ("gnu", "rarallel"))
        self.assertEqual((len(gnu), len(rarallel)), (2, 2))
        self.assertAlmostEqual(result["ratio"], median(gnu) / median(rarallel))
        for name in ("gnu", "rarallel"):
            stats = result[name]
            samples = stats["samples_ms"]
            self.assertEqual(stats["median_ms"], median(samples))
            self.assertAlmostEqual(stats["mad_ms"], abs(samples[0] - samples[1]) / 2)
            self.assertAlmostEqual(stats["per_second"], 1000 / median(samples))

    def test_invalid_runs_are_rejected(self):
        for command in ("printf x", "echo x && echo warning >&2", "echo x && exit 1"):
            with self.subTest(command=command):
                self.assertNotEqual(self.benchmark(command=command).returncode, 0)
                self.assertFalse(self.report.exists())

    def test_bad_measured_output_preserves_prior_report(self):
        self.report.write_text("previous result")
        run = self.benchmark(command="""if [ -f "${0%/*}/warmed" ]; then
    echo y
else
    touch "${0%/*}/warmed"
    echo x
fi""")
        self.assertNotEqual(run.returncode, 0)
        self.assertIn(b"stdout mismatch", run.stderr)
        self.assertEqual(self.report.read_text(), "previous result")

    def test_wrong_reference_version(self):
        self.assertNotEqual(self.benchmark(version="GNU parallel 20251122").returncode, 0)
        self.assertFalse((self.root / "order").exists())


if __name__ == "__main__":
    unittest.main()
