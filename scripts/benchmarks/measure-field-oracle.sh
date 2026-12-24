#!/usr/bin/env bash
# Measure `show Type.field` for Go against the references that gopls finds.
# Usage: scripts/benchmarks/measure-field-oracle.sh DIRECTORY [COUNT]
#   DIRECTORY: a Go module whose dependencies are in the module cache; it is only read.
#   COUNT: fields of a fixed random sample, 40 by default.
#   Every wrong place, some missed ones and the totals go to stdout.
# Requires: gopls, Go, python3 and Cargo for the binary.
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && /bin/pwd -P)"
readonly REPO_ROOT
(( $# == 1 || $# == 2 )) && [[ -f "$1/go.mod" ]] || { echo "usage: measure-field-oracle.sh DIRECTORY [COUNT]" >&2; exit 2; }
[[ -n "$(command -v gopls)" ]] || { echo "measure-field-oracle.sh: no gopls" >&2; exit 1; }
root="$(cd "$1" && /bin/pwd -P)"
cd "${REPO_ROOT}"
cargo build --locked --quiet
mkdir -p .cache
work="$(mktemp -d "${REPO_ROOT}/.cache/field-oracle.XXXXXXXX")"
readonly work
trap 'rm -rf -- "${work}"' EXIT
SILPHSCOPE_INDEX_DIR="${work}/index" python3 -I scripts/benchmarks/field-uses.py "${root}" "${REPO_ROOT}/target/debug/silphscope" "${2:-40}"
