#!/usr/bin/env bash
# Select an owned Cargo target unique to this checkout for verification: the checkout's own target/,
# shared with ordinary builds so nothing compiles twice, or a directory of its own below a target
# that lies elsewhere.
# Usage: scripts/utils/verification-target.sh [--coverage-target|--coverage-build]
set -euo pipefail
if (( $# )) && ! { (( $# == 1 )) && [[ "$1" == --coverage-target || "$1" == --coverage-build ]]; }; then
  echo "usage: verification-target.sh [--coverage-target|--coverage-build]" >&2
  exit 2
fi
REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && printf '%s.' "$PWD")"
REPO_ROOT="${REPO_ROOT%.}"
cd "${REPO_ROOT}"
cargo metadata --locked --no-deps --format-version 1 | python3 -I -c '
import hashlib
import json
import os
from pathlib import Path
import stat
import sys

try:
    root = Path(sys.argv[1]).resolve()
    identity = hashlib.sha256(os.fsencode(root)).hexdigest()
    metadata = json.load(sys.stdin)
    base = metadata["target_directory"]
    category = ".silphscope-verification"
    if sys.argv[2]:
        category = ".silphscope-coverage"
        if "CARGO_LLVM_COV_TARGET_DIR" in os.environ:
            base = os.environ["CARGO_LLVM_COV_TARGET_DIR"]
            if sys.argv[2] == "--coverage-build":
                base = os.environ.get("CARGO_LLVM_COV_BUILD_DIR", base)
        elif sys.argv[2] == "--coverage-build":
            base = metadata["build_directory"]
        if not base:
            raise ValueError("empty coverage directory")
    base = Path(base).resolve()
    own = not sys.argv[2] and base == root / "target"
    if own:
        namespace, target = root, base
    elif base.name == identity and base.parent.name == category:
        namespace, target = base.parent, base
    else:
        namespace, target = base / category, base / category / identity
    if namespace.is_symlink():
        raise ValueError("verification target namespace is a symlink")
    # Cargo tags only a target directory it creates itself and refuses to clean an untagged one.
    if not base.exists():
        base.mkdir(parents=True)
        (base / "CACHEDIR.TAG").write_bytes(b"Signature: 8a477f597d28d172789f06886806bc55\n")
    namespace.mkdir(exist_ok=True)
    try:
        target.mkdir()
        created = True
    except FileExistsError:
        created = False
    if target.is_symlink() or not target.is_dir():
        raise ValueError("verification target ownership is unverified")
    marker = target / (category + "-owner")
    expected = (category[1:] + "-v1\n" + identity + "\n").encode()
    # Ordinary builds and "cargo clean" create and remove the target of the checkout without a marker.
    if own and not os.path.lexists(marker):
        created = True
    if created:
        if not os.path.lexists(target / "CACHEDIR.TAG"):
            (target / "CACHEDIR.TAG").write_bytes(b"Signature: 8a477f597d28d172789f06886806bc55\n")
        with marker.open("xb") as stream:
            stream.write(expected)
    else:
        try:
            info = marker.lstat()
        except FileNotFoundError:
            raise ValueError("verification target ownership is unverified") from None
        if not stat.S_ISREG(info.st_mode) or info.st_nlink != 1 or marker.read_bytes() != expected:
            raise ValueError("verification target ownership is unverified")
    print(target)
except (OSError, ValueError, KeyError, TypeError) as error:
    print("verification-target.sh: " + str(error), file=sys.stderr)
    sys.exit(1)
' "${REPO_ROOT}" "${1-}"
