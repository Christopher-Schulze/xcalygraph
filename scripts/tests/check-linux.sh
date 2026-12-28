#!/usr/bin/env bash
# Lint the code for Linux from another host: platform code that only Linux compiles fails here
# instead of in CI. Tests and the builds of single languages run there; they do not depend on this.
# Usage: scripts/tests/check-linux.sh
#   Needs cargo-zigbuild, zig and the Rust target x86_64-unknown-linux-gnu.
set -euo pipefail

(( $# == 0 )) || { echo "usage: check-linux.sh" >&2; exit 2; }
cd "$(dirname "${BASH_SOURCE[0]}")/../.."
for tool in cargo-zigbuild zig; do
  command -v "${tool}" >/dev/null || { echo "check-linux.sh: ${tool} is required" >&2; exit 1; }
done
readonly TARGET="x86_64-unknown-linux-gnu"
export CARGO_BUILD_WARNINGS=deny
bash scripts/utils/check-build-space.sh --profile debug
cargo-zigbuild clippy --locked --all-targets --jobs 1 --target "${TARGET}" -- -D warnings
echo "PASS: Linux lint"
