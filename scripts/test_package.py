"""Check release naming and validation without creating a GitHub release."""
import hashlib
import os
from pathlib import Path
import re
import tempfile
import unittest
from unittest.mock import patch

import package


class PackageTests(unittest.TestCase):
    def test_downloads_match_release_targets(self):
        page = Path("docs/index.html").read_text(encoding="utf-8")
        self.assertCountEqual(re.findall(r'data-asset="([^"]+)"', page), package.TARGETS.values())

    def test_tag_must_match_cargo_version(self):
        with patch.dict(os.environ, GITHUB_EVENT_NAME="workflow_dispatch", GITHUB_REF_TYPE="branch"):
            version = package.release_version()
            os.environ.update(GITHUB_EVENT_NAME="push", GITHUB_REF_TYPE="tag", GITHUB_REF_NAME="v" + version)
            self.assertEqual(package.release_version(), version)
            os.environ["GITHUB_REF_NAME"] += "-wrong"
            with self.assertRaisesRegex(SystemExit, "Tag must match"):
                package.release_version()

    def test_checksums_require_one_complete_version(self):
        with tempfile.TemporaryDirectory() as tmp, patch.object(package, "DIST", Path(tmp)):
            archives = sorted(Path(tmp) / f"rarallel-1.2.3-{suffix}" for suffix in package.TARGETS.values())
            for path in archives:
                path.write_bytes(path.name.encode())
            package.checksums("1.2.3")
            expected = [f"{hashlib.sha256(p.read_bytes()).hexdigest()}  {p.name}" for p in archives]
            self.assertEqual((Path(tmp) / "SHA256SUMS").read_text().splitlines(), expected)

            extra = Path(tmp) / "rarallel-1.2.2-windows-x64.zip"
            extra.write_bytes(b"old build")
            with self.assertRaisesRegex(SystemExit, "unexpected archives"):
                package.checksums("1.2.3")
            extra.unlink()
            archives[0].write_bytes(b"")
            with self.assertRaisesRegex(SystemExit, "empty file"):
                package.checksums("1.2.3")
            archives[0].unlink()
            with self.assertRaisesRegex(SystemExit, "Missing"):
                package.checksums("1.2.3")


if __name__ == "__main__":
    unittest.main()
