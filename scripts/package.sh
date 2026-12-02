#!/usr/bin/env bash
# Build, package and verify an aed archive from the committed HEAD.
#
#   scripts/package.sh [--snapshot] [--target TRIPLE] [--out DIR]
#
# A release package requires a clean tree, a CHANGELOG section for the
# Cargo version and a v<version> tag at HEAD. --snapshot lifts the last two
# and adds the commit to the name. Nothing is uploaded or published.
set -euo pipefail
cd "$(dirname "$0")/.."

snapshot=0
target=$(rustc -vV | sed -n 's/^host: //p')
out=dist
while [ $# -gt 0 ]; do
  case $1 in
    --snapshot) snapshot=1 ;;
    --target) target=$2; shift ;;
    --out) out=$2; shift ;;
    *) echo "usage: $0 [--snapshot] [--target TRIPLE] [--out DIR]" >&2; exit 2 ;;
  esac
  shift
done

if [ -n "$(git status --porcelain)" ]; then
  echo "package: the working tree has uncommitted changes" >&2
  exit 1
fi
version=$(cargo metadata --no-deps --format-version 1 --locked |
  python3 -c 'import json,sys; print(json.load(sys.stdin)["packages"][0]["version"])')
commit=$(git rev-parse --short=12 HEAD)
if [ $snapshot = 0 ]; then
  grep -q "^## $version\b" CHANGELOG.md ||
    { echo "package: CHANGELOG.md has no section for $version" >&2; exit 1; }
  [ "$(git tag --points-at HEAD)" = "v$version" ] ||
    { echo "package: HEAD is not tagged v$version; use --snapshot" >&2; exit 1; }
  name=aed-$version-$target
else
  name=aed-$version-$commit-$target
fi

# Static musl targets link with Rust's bundled linker, so cross-building
# them needs no system toolchain.
case $target in
  aarch64-unknown-linux-musl) export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER=rust-lld ;;
esac
cargo build --release --locked --target "$target"
exe=aed
case $target in *windows*) exe=aed.exe ;; esac

stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT
mkdir "$stage/$name"
cp "target/$target/release/$exe" README.md LICENSE CHANGELOG.md "$stage/$name/"
# The README links to these documents and recordings.
mkdir -p "$stage/$name/docs/assets"
cp docs/*.md docs/*.gif "$stage/$name/docs/"
cp docs/assets/mark.png "$stage/$name/docs/assets/"
python3 scripts/third-party-licenses.py "$target" > "$stage/$name/THIRD-PARTY-LICENSES.txt"

mkdir -p "$out"
epoch=$(git log -1 --format=%ct)
case $target in
  *windows*)
    archive=$name.zip
    (cd "$stage" && TZ=UTC touch -d "@$epoch" "$name"/* && zip -qrX - "$name") > "$out/$archive" ;;
  *)
    archive=$name.tar.gz
    tar -C "$stage" --sort=name --owner=0 --group=0 --numeric-owner --mtime="@$epoch" \
      -cf - "$name" | gzip -n -9 > "$out/$archive" ;;
esac
(cd "$out" && sha256sum "$archive" > "$archive.sha256")

# Verify the archive as a user would get it, away from the checkout.
check=$(mktemp -d)
trap 'rm -rf "$stage" "$check"' EXIT
(cd "$out" && sha256sum -c --quiet "$archive.sha256")
case $archive in
  *.zip) (cd "$check" && unzip -q "$OLDPWD/$out/$archive") ;;
  *) tar -C "$check" -xzf "$out/$archive" ;;
esac
listed=$(cd "$check/$name" && ls | sort | tr '\n' ' ')
expected=$(printf '%s\n' CHANGELOG.md LICENSE README.md THIRD-PARTY-LICENSES.txt docs "$exe" | sort | tr '\n' ' ')
[ "$listed" = "$expected" ] || { echo "package: unexpected contents: $listed" >&2; exit 1; }
# Every relative link in the packaged documents must resolve inside it.
python3 - "$check/$name" <<'PY'
import re, sys
from pathlib import Path
root = Path(sys.argv[1])
broken = []
for doc in [root / "README.md", root / "CHANGELOG.md", *root.glob("docs/*.md")]:
    text = doc.read_text()
    for target in re.findall(r"\]\(([^)\s]+)\)", text) + re.findall(r'src="([^"]+)"', text):
        path = target.split("#")[0]
        if path and "://" not in path and not (doc.parent / path).exists():
            broken.append(f"{doc.relative_to(root)} -> {target}")
if broken:
    sys.exit("package: broken links: " + ", ".join(broken))
PY
if [ "$target" = "$(rustc -vV | sed -n 's/^host: //p')" ] || [ "$target" = x86_64-unknown-linux-musl ]; then
  bin=$check/$name/$exe
  (cd "$check" && env -i HOME="$check" PATH=/usr/bin:/bin "$bin" --version) | grep -qx "aed $version"
  (cd "$check" && env -i HOME="$check" PATH=/usr/bin:/bin "$bin" --help) | grep -q "aed demo"
  (cd "$check" && env -i HOME="$check" PATH=/usr/bin:/bin "$bin" demo --json) |
    python3 -c 'import json,sys; assert json.load(sys.stdin)["mode"] == "simulation"'
  echo "verified $archive: contents, links, checksum, --version, --help and demo --json outside the checkout"
else
  echo "packaged $archive; cross-built, so its executable was not run here"
fi
echo "$out/$archive  ($commit)"
