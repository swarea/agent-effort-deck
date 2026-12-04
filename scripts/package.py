#!/usr/bin/env python3
"""Build and verify a local AED archive from a clean, committed checkout."""

import argparse
import gzip
import hashlib
import io
import json
import os
import re
import subprocess
import sys
import tarfile
import tempfile
import time
import zipfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]


def output(*command):
    return subprocess.check_output(command, cwd=ROOT, encoding="utf-8").strip()


def contents(executable, target):
    paths = [Path("README.md"), Path("LICENSE"), Path("CHANGELOG.md"),
             Path("docs/assets/mark.png")]
    paths += [path.relative_to(ROOT) for pattern in ("*.md", "*.gif", "*.png")
              for path in (ROOT / "docs").glob(pattern)]
    paths += [path.relative_to(ROOT) for path in (ROOT / "docs/assets/instruments").glob("*.png")]
    files = {path.as_posix(): (ROOT / path).read_bytes() for path in paths}
    files[executable.name] = executable.read_bytes()
    files["THIRD-PARTY-LICENSES.txt"] = subprocess.check_output(
        [sys.executable, "-X", "utf8", "scripts/third-party-licenses.py", target], cwd=ROOT)
    return files


def pack(archive, name, files, executable, epoch):
    if archive.suffix == ".zip":
        stamp = time.gmtime(max(epoch, 315532800))[:6]
        with zipfile.ZipFile(archive, "w") as bundle:
            for path, data in sorted(files.items()):
                entry = zipfile.ZipInfo(f"{name}/{path}", stamp)
                entry.create_system = 3
                entry.external_attr = (0o100755 if path == executable else 0o100644) << 16
                bundle.writestr(entry, data, compress_type=zipfile.ZIP_DEFLATED, compresslevel=9)
    else:
        with archive.open("wb") as target, gzip.GzipFile(
            fileobj=target, mode="wb", mtime=0, filename=""
        ) as zipped:
            with tarfile.open(fileobj=zipped, mode="w", format=tarfile.USTAR_FORMAT) as bundle:
                for path, data in sorted(files.items()):
                    entry = tarfile.TarInfo(f"{name}/{path}")
                    entry.size = len(data)
                    entry.mtime = epoch
                    entry.mode = 0o755 if path == executable else 0o644
                    bundle.addfile(entry, io.BytesIO(data))


def verify(archive, name, checksum, files, executable, version, runnable):
    with tempfile.TemporaryDirectory(prefix="aed-package-") as scratch:
        scratch = Path(scratch)
        assert hashlib.sha256(archive.read_bytes()).hexdigest() == checksum
        if archive.suffix == ".zip":
            with zipfile.ZipFile(archive) as bundle:
                bundle.extractall(scratch)
        else:
            with tarfile.open(archive) as bundle:
                bundle.extractall(scratch, filter="data")
        root = scratch / name
        actual = {p.relative_to(root).as_posix() for p in root.rglob("*") if p.is_file()}
        if actual != set(files):
            sys.exit(f"package: unexpected contents: {sorted(actual ^ set(files))}")
        for doc in [root / "README.md", root / "CHANGELOG.md", *(root / "docs").glob("*.md")]:
            text = doc.read_text(encoding="utf-8")
            links = re.findall(r"\]\(([^)\s]+)\)", text)
            links += re.findall(r'(?:href|src)="([^"]+)"', text)
            for link in links:
                path = link.split("#")[0]
                if path and "://" not in path and not (doc.parent / path).exists():
                    sys.exit(f"package: broken link {doc.relative_to(root)} -> {link}")
        if runnable:
            env = {"HOME": str(scratch), "PATH": "/usr/bin:/bin"}
            if os.name == "nt":
                env = {key: os.environ[key] for key in ("SystemRoot", "PATH")}
                env.update({key: str(scratch) for key in ("USERPROFILE", "APPDATA", "LOCALAPPDATA")})

            def smoke(*args):
                return subprocess.check_output([root / executable, *args], cwd=scratch,
                                               env=env, encoding="utf-8", timeout=15)

            assert smoke("--version").strip() == f"aed {version}"
            assert "aed demo" in smoke("--help")
            assert json.loads(smoke("demo", "--json"))["mode"] == "simulation"
            print("Verified contents, links, checksum and native CLI outside the checkout.")
        else:
            print("Verified archive contents, links and checksum. The cross-built executable was not run.")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--snapshot", action="store_true")
    parser.add_argument("--target")
    parser.add_argument("--out", type=Path, default=Path("dist"))
    args = parser.parse_args()
    if output("git", "status", "--porcelain"):
        sys.exit("package: the working tree has uncommitted changes")
    host = next(line[6:] for line in output("rustc", "-vV").splitlines() if line.startswith("host: "))
    target = args.target or host
    meta = json.loads(output("cargo", "metadata", "--no-deps", "--format-version", "1", "--locked"))
    version = meta["packages"][0]["version"]
    commit = output("git", "rev-parse", "--short=12", "HEAD")
    if args.snapshot:
        name = f"aed-{version}-{commit}-{target}"
    else:
        if not re.search(rf"^## {re.escape(version)}\b",
                         (ROOT / "CHANGELOG.md").read_text(encoding="utf-8"), re.MULTILINE):
            sys.exit(f"package: CHANGELOG.md has no section for {version}")
        if output("git", "tag", "--points-at", "HEAD") != f"v{version}":
            sys.exit(f"package: HEAD is not tagged v{version}; use --snapshot")
        name = f"aed-{version}-{target}"

    env = os.environ.copy()
    if target == "aarch64-unknown-linux-musl":
        env.setdefault("CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER", "rust-lld")
    subprocess.run(["cargo", "build", "--release", "--locked", "--target", target],
                   cwd=ROOT, env=env, check=True)
    windows = "windows" in target
    executable = "aed.exe" if windows else "aed"
    files = contents(Path(meta["target_directory"]) / target / "release" / executable, target)
    out = ROOT / args.out
    out.mkdir(parents=True, exist_ok=True)
    archive = out / (name + (".zip" if windows else ".tar.gz"))
    epoch = int(output("git", "log", "-1", "--format=%ct"))
    pack(archive, name, files, executable, epoch)
    checksum = hashlib.sha256(archive.read_bytes()).hexdigest()
    archive.with_name(archive.name + ".sha256").write_text(f"{checksum}  {archive.name}\n",
                                                           encoding="ascii", newline="\n")
    runnable = target == host or (target, host) == (
        "x86_64-unknown-linux-musl", "x86_64-unknown-linux-gnu")
    verify(archive, name, checksum, files, executable, version, runnable)
    print(f"{archive}  ({commit})")


if __name__ == "__main__":
    main()
