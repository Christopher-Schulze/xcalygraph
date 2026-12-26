#!/usr/bin/env bash
# Report line coverage of src/ without test-only code and development tools.
# Usage: scripts/tests/measure-coverage.sh [--missing]
#   --missing also lists uncovered lines per file. Requires cargo-llvm-cov and the llvm-tools component.
set -euo pipefail
(( $# == 0 )) || [[ "$*" == --missing ]] || { echo "usage: measure-coverage.sh [--missing]" >&2; exit 2; }
REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && printf '%s.' "$PWD")"
REPO_ROOT="${REPO_ROOT%.}"
cd "${REPO_ROOT}"
# Select both paths before changing Cargo metadata. Keep coverage cleanup off sibling builds.
target="$(bash scripts/utils/verification-target.sh --coverage-target)"
build="$(bash scripts/utils/verification-target.sh --coverage-build)"
export CARGO_TARGET_DIR="${target}" CARGO_BUILD_BUILD_DIR="${build}"
export CARGO_LLVM_COV_TARGET_DIR="${target}" CARGO_LLVM_COV_BUILD_DIR="${build}"
# Allow for a complete instrumented build, including transient profiles, on a cold target.
bash scripts/utils/check-build-space.sh $((4 * 1024 * 1024))
flags=(--summary-only)
[[ "$*" != --missing ]] || flags+=(--show-missing-lines)
export RAYON_NUM_THREADS=1
exec cargo llvm-cov --locked "${flags[@]}" \
  --ignore-filename-regex '(tests\.rs|/tests/|golden\.rs|testdir\.rs|query/benchmark\.rs)'
