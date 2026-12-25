#!/usr/bin/env bash
# Measure the relations of COBOL, JCL and CICS sources against a reader of their rules.
# Usage: scripts/benchmarks/measure-cobol-oracle.sh CORPUS_OR_DIRECTORY [OPTION...]
#   CORPUS: a name in .cache/edge-baseline/roots.tsv (cobol-programming-course). OPTION goes to
#   `cobol-uses.py`, which reads the sources by the rules of the language (`--copy DIR` orders
#   copybook folders, `--skip GLOB` leaves files out); `score-cobol.py` compares the relations.
#   Output: .cache/cobol-oracle/run.*/ with the tables of both; the summary goes to stdout.
# Requires: python3 and Cargo for the edge dumper.
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && /bin/pwd -P)"
readonly REPO_ROOT
if (( $# < 1 )); then
  echo "usage: measure-cobol-oracle.sh CORPUS_OR_DIRECTORY [OPTION...]" >&2
  exit 2
fi
cd "${REPO_ROOT}"
bash scripts/utils/check-build-space.sh

root="$1"
shift
if [[ ! -d "${root}" ]]; then
  root="$(awk -F '\t' -v name="${root}" '$1 == name { print $4; exit }' .cache/edge-baseline/roots.tsv)"
fi
[[ -n "${root}" && -d "${root}" ]] || { echo "measure-cobol-oracle.sh: unknown corpus" >&2; exit 1; }
root="$(cd "${root}" && /bin/pwd -P)"

dumper="$(cargo test --locked --bins --no-run --message-format=json 2>/dev/null | python3 -I -c '
import json, sys
found = [item["executable"] for item in map(json.loads, sys.stdin)
         if item.get("executable") and item["target"]["name"] == "silphscope" and item["profile"]["test"]]
print(found[0] if len(found) == 1 else "")')"
[[ -x "${dumper}" ]] || { echo "measure-cobol-oracle.sh: Cargo reported no test binary" >&2; exit 1; }

mkdir -p .cache/cobol-oracle
WORK="$(mktemp -d "${REPO_ROOT}/.cache/cobol-oracle/run.XXXXXXXX")"
readonly WORK
echo "evidence: ${WORK}" >&2
python3 -I scripts/benchmarks/cobol-uses.py "${root}" "${WORK}/sources" "$@" > "${WORK}/sources.log"
SILPHSCOPE_DUMP_ROOT="${root}" SILPHSCOPE_DUMP_FILE="${WORK}/edges.tsv" \
  "${dumper}" resolve::tests::precision_tools::dump_edges --ignored --exact >/dev/null
python3 -I scripts/benchmarks/score-cobol.py "${WORK}/sources" "${WORK}/edges.tsv"
