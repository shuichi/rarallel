"""Package the native release build, or checksum all four archives in target/dist."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile


DIST = Path("target/dist")
TARGETS = {
    "aarch64-apple-darwin": "macos-arm64.tar.gz",
    "x86_64-unknown-linux-gnu": "linux-x64-gnu.tar.gz",
    "x86_64-pc-windows-msvc": "windows-x64.zip",
    "aarch64-pc-windows-msvc": "windows-arm64.zip",
}
DOCS = (
    "README.md", "LICENSE", "SPEC.md", "man/rarallel.1",
    "docs/architecture.md", "docs/benchmarks.md", "docs/compatibility.md",
    "docs/validation.md", "docs/prompts/linux-wsl.md", "docs/prompts/windows-x64.md",
)


def require_file(path):
    if not path.is_file() or not path.stat().st_size:
        sys.exit(f"Missing or empty file: {path}")


def release_version():
    metadata = subprocess.check_output(
        ["cargo", "metadata", "--locked", "--no-deps", "--format-version", "1"]
    )
    crate, = json.loads(metadata)["packages"]
    version = crate["version"]
    tagged = os.getenv("GITHUB_EVENT_NAME") == "push" or os.getenv("GITHUB_REF_TYPE") == "tag"
    if tagged and os.getenv("GITHUB_REF_NAME") != "v" + version:
        sys.exit(f"Tag must match Cargo.toml: v{version}")
    return version


def package(version):
    rustc = subprocess.check_output(["rustc", "-vV"], text=True)
    host = next(line[6:] for line in rustc.splitlines() if line.startswith("host: "))
    if host not in TARGETS:
        sys.exit(f"Unsupported release target: {host}")
    archive = DIST / f"rarallel-{version}-{TARGETS[host]}"
    windows = archive.suffix == ".zip"
    exe = "rarallel.exe" if windows else "rarallel"
    name = archive.name.removesuffix(".zip" if windows else ".tar.gz")

    with tempfile.TemporaryDirectory(dir=DIST.parent) as tmp:
        stage = Path(tmp) / name
        stage.mkdir()
        for path in (exe, *DOCS):
            source = Path("target/release") / exe if path == exe else Path(path)
            require_file(source)
            dest = stage / path
            dest.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(source, dest)

        fmt = "zip" if windows else "gztar"
        packed = shutil.make_archive(str(stage), fmt, tmp, name)
        unpacked = Path(tmp) / "unpacked"
        shutil.unpack_archive(packed, unpacked)
        binary = unpacked / name / exe
        output = subprocess.check_output([binary, "--plain", "--version"])
        if output.partition(b"\n")[0] != f"rarallel {version}".encode():
            sys.exit(f"Expected rarallel {version}, got {output!r}")
        subprocess.run([sys.executable, "scripts/portable.py", binary], check=True)
        DIST.mkdir(exist_ok=True)
        Path(packed).replace(archive)
        print(archive)


def checksums(version):
    expected = {f"rarallel-{version}-{suffix}" for suffix in TARGETS.values()}
    actual = {file.name for file in DIST.glob("rarallel-*")}
    if actual != expected:
        sys.exit(f"Missing or unexpected archives: {sorted(expected ^ actual)}")
    lines = []
    for name in sorted(expected):
        path = DIST / name
        require_file(path)
        digest = hashlib.sha256(path.read_bytes()).hexdigest()
        lines.append(f"{digest}  {name}\n")
    (DIST / "SHA256SUMS").write_bytes("".join(lines).encode())


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--checksums", action="store_true", help="write SHA256SUMS instead of packaging")
    args = parser.parse_args()
    if args.checksums:
        checksums(release_version())
    else:
        package(release_version())
