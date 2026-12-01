#!/usr/bin/env python3
"""Write the licence notices for the crates linked into aed for one target.

usage: third-party-licenses.py TARGET > THIRD-PARTY-LICENSES.txt

Every crate must ship a licence file; a crate without one stops packaging.
"""
import json
import re
import subprocess
import sys
from pathlib import Path

LICENCE_FILE = re.compile(r"(?i)^(licen[cs]e|copying|notice|unlicense)")


def main(target):
    tree = subprocess.run(
        ["cargo", "tree", "--locked", "-e", "normal", "--prefix", "none",
         "--format", "{p}", "--target", target],
        check=True, capture_output=True, text=True).stdout
    linked = set()
    for line in tree.splitlines():
        name, _, rest = line.partition(" v")
        version = rest.split(" ")[0]
        if name and version and name != "agent-effort-deck":
            linked.add((name, version))
    metadata = json.loads(subprocess.run(
        ["cargo", "metadata", "--locked", "--format-version", "1"],
        check=True, capture_output=True, text=True).stdout)
    packages = {(p["name"], p["version"]): p for p in metadata["packages"]}
    missing = []
    out = ["Third-party software used to build aed for " + target, ""]
    for key in sorted(linked):
        package = packages[key]
        root = Path(package["manifest_path"]).parent
        files = sorted(path for path in root.iterdir()
                       if path.is_file() and LICENCE_FILE.match(path.name))
        if not files:
            missing.append(f"{key[0]} {key[1]}")
            continue
        out += ["=" * 78, f"{key[0]} {key[1]}",
                f"License: {package.get('license') or 'see below'}",
                f"Source: {package.get('repository') or 'crates.io'}", ""]
        for path in files:
            out += [f"--- {path.name} ---", path.read_text(errors="replace").rstrip(), ""]
    if missing:
        sys.exit("no licence file for: " + ", ".join(missing))
    sys.stdout.write("\n".join(out) + "\n")


if __name__ == "__main__":
    if len(sys.argv) != 2:
        sys.exit(__doc__)
    main(sys.argv[1])
