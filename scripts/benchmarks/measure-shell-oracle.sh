#!/usr/bin/env bash
# Measure call precision and recall for shell scripts against the parser of shfmt.
# Usage: scripts/benchmarks/measure-shell-oracle.sh CORPUS_OR_DIRECTORY...
#   CORPUS: a name in .cache/edge-baseline/roots.tsv (nvm, bats-core), or a directory. No script
#   runs: `shell-calls.py` reads the syntax trees and follows what each process has loaded.
#   Output: .cache/shell-oracle/run.*/ with calls.tsv, methods.tsv, loads.tsv, edges.tsv,
#   incorrect.tsv and missed.tsv per corpus; the summary goes to stdout.
# Requires: shfmt 3.13 or newer (Bats and zsh), python3 and Cargo for the edge dumper.
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && /bin/pwd -P)"
readonly REPO_ROOT
(( $# > 0 )) || { echo "usage: measure-shell-oracle.sh CORPUS_OR_DIRECTORY..." >&2; exit 2; }
[[ -n "$(command -v shfmt)" ]] || { echo "measure-shell-oracle.sh: shfmt is required" >&2; exit 1; }
cd "${REPO_ROOT}"
bash scripts/utils/check-build-space.sh

dumper="$(cargo test --locked --bins --no-run --message-format=json 2>/dev/null | python3 -I -c '
import json, sys
found = [item["executable"] for item in map(json.loads, sys.stdin)
         if item.get("executable") and item["target"]["name"] == "silphscope" and item["profile"]["test"]]
print(found[0] if len(found) == 1 else "")')"
[[ -x "${dumper}" ]] || { echo "measure-shell-oracle.sh: Cargo reported no test binary" >&2; exit 1; }

mkdir -p .cache/shell-oracle
WORK="$(mktemp -d "${REPO_ROOT}/.cache/shell-oracle/run.XXXXXXXX")"
readonly WORK
echo "evidence: ${WORK}" >&2

for corpus in "$@"; do
  root="${corpus}"
  if [[ ! -d "${root}" ]]; then
    root="$(awk -F '\t' -v name="${corpus}" '$1 == name { print $4; exit }' .cache/edge-baseline/roots.tsv)"
  fi
  [[ -n "${root}" && -d "${root}" ]] || { echo "measure-shell-oracle.sh: unknown corpus ${corpus}" >&2; exit 1; }
  name="$(basename "${corpus}")"
  python3 -I scripts/benchmarks/shell-calls.py "${root}" "${WORK}/${name}.calls.tsv" "${WORK}/${name}.methods.tsv" "${WORK}/${name}.loads.tsv"
  [[ -s "${WORK}/${name}.calls.tsv" ]] || { echo "measure-shell-oracle.sh: no calls in ${corpus}" >&2; exit 1; }
  SILPHSCOPE_DUMP_ROOT="${root}" SILPHSCOPE_DUMP_FILE="${WORK}/${name}.edges.tsv" SILPHSCOPE_DUMP_BODIES="${WORK}/${name}.bodies.tsv" \
    "${dumper}" resolve::tests::precision_tools::dump_edges --ignored --exact >/dev/null
  python3 -I scripts/benchmarks/score-call-oracle.py "${WORK}" "${name}" '*'
done
