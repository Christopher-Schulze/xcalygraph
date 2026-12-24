#!/usr/bin/env bash
# Measure calls of Zig sources against the definitions that the language server zls finds.
# Usage: scripts/benchmarks/measure-zig-oracle.sh CORPUS_OR_DIRECTORY...
#   CORPUS: a name in .cache/edge-baseline/roots.tsv (http.zig), or a directory.
#   zls follows types like the compiler but runs no compile-time code: its answers are strong
#   evidence, no proof, and calls it cannot follow are left out.
#   Output: .cache/zig-oracle/run.*/ with calls.tsv, methods.tsv, edges.tsv, incorrect.tsv and
#   missed.tsv per corpus; the summary goes to stdout.
# Requires: zls and zig of one version, python3 and Cargo for the edge dumper.
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && /bin/pwd -P)"
readonly REPO_ROOT
(( $# > 0 )) || { echo "usage: measure-zig-oracle.sh CORPUS_OR_DIRECTORY..." >&2; exit 2; }
[[ -n "$(command -v zls)" && -n "$(command -v zig)" ]] || { echo "measure-zig-oracle.sh: zls and zig are required" >&2; exit 1; }
cd "${REPO_ROOT}"
bash scripts/utils/check-build-space.sh

dumper="$(cargo test --locked --bins --no-run --message-format=json 2>/dev/null | python3 -I -c '
import json, sys
found = [item["executable"] for item in map(json.loads, sys.stdin)
         if item.get("executable") and item["target"]["name"] == "silphscope" and item["profile"]["test"]]
print(found[0] if len(found) == 1 else "")')"
[[ -x "${dumper}" ]] || { echo "measure-zig-oracle.sh: Cargo reported no test binary" >&2; exit 1; }

mkdir -p .cache/zig-oracle
WORK="$(mktemp -d "${REPO_ROOT}/.cache/zig-oracle/run.XXXXXXXX")"
readonly WORK
echo "evidence: ${WORK}" >&2

for corpus in "$@"; do
  root="${corpus}"
  if [[ ! -d "${root}" ]]; then
    root="$(awk -F '\t' -v name="${corpus}" '$1 == name { print $4; exit }' .cache/edge-baseline/roots.tsv)"
  fi
  [[ -n "${root}" && -d "${root}" ]] || { echo "measure-zig-oracle.sh: unknown corpus ${corpus}" >&2; exit 1; }
  name="$(basename "${corpus}")"
  # The server writes its caches beside the sources.
  cp -R "${root}" "${WORK}/${name}"
  python3 -I scripts/benchmarks/zig-calls.py "${WORK}/${name}" "${WORK}/${name}.calls.tsv" "${WORK}/${name}.methods.tsv"
  SILPHSCOPE_DUMP_ROOT="${root}" SILPHSCOPE_DUMP_FILE="${WORK}/${name}.edges.tsv" \
    "${dumper}" resolve::tests::precision_tools::dump_edges --ignored --exact >/dev/null
  python3 -I scripts/benchmarks/score-call-oracle.py "${WORK}" "${name}" .zig
done
