#!/usr/bin/env bash
# Measure the keyword relations of Robot Framework sources against its own parser.
# Usage: scripts/benchmarks/measure-robot-oracle.sh CORPUS_OR_DIRECTORY [PYTHONPATH_DIR...]
#   CORPUS: a name in .cache/edge-baseline/roots.tsv (robotdemo); PYTHONPATH_DIR are folders below it
#   where resources and libraries are looked up. No suite runs and no library is imported:
#   `robot-calls.py` resolves the names, `score-robot.py` compares them.
#   Output: .cache/robot-oracle/run.*/ with sites, names, imports, edges and pairs; the summary goes
#   to stdout.
# Requires: python3 with network access for the package robotframework, Cargo for the edge dumper.
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && /bin/pwd -P)"
readonly REPO_ROOT
(( $# > 0 )) || { echo "usage: measure-robot-oracle.sh CORPUS_OR_DIRECTORY [PYTHONPATH_DIR...]" >&2; exit 2; }
root="$1"
if [[ ! -d "${root}" ]]; then
  root="$(awk -F '\t' -v name="$1" '$1 == name { print $4; exit }' "${REPO_ROOT}/.cache/edge-baseline/roots.tsv")"
fi
[[ -n "${root}" && -d "${root}" ]] || { echo "measure-robot-oracle.sh: unknown corpus $1" >&2; exit 1; }
root="$(cd "${root}" && /bin/pwd -P)"
readonly root
shift
cd "${REPO_ROOT}"
bash scripts/utils/check-build-space.sh

dumper="$(cargo test --locked --bins --no-run --message-format=json 2>/dev/null | python3 -I -c '
import json, sys
found = [item["executable"] for item in map(json.loads, sys.stdin)
         if item.get("executable") and item["target"]["name"] == "silphscope" and item["profile"]["test"]]
print(found[0] if len(found) == 1 else "")')"
[[ -x "${dumper}" ]] || { echo "measure-robot-oracle.sh: Cargo reported no test binary" >&2; exit 1; }

mkdir -p .cache/robot-oracle
WORK="$(mktemp -d "${REPO_ROOT}/.cache/robot-oracle/run.XXXXXXXX")"
readonly WORK
echo "evidence: ${WORK}" >&2
python3 -m venv "${WORK}/venv"
"${WORK}/venv/bin/pip" install --quiet --disable-pip-version-check robotframework
"${WORK}/venv/bin/python" -I scripts/benchmarks/robot-calls.py "${root}" "${WORK}/robot" "$@"
[[ -s "${WORK}/robot.sites.tsv" ]] || { echo "measure-robot-oracle.sh: no keywords in ${root}" >&2; exit 1; }
SILPHSCOPE_DUMP_ROOT="${root}" SILPHSCOPE_DUMP_FILE="${WORK}/robot.edges.tsv" \
  "${dumper}" resolve::tests::precision_tools::dump_edges --ignored --exact >/dev/null
python3 -I scripts/benchmarks/score-robot.py "${WORK}/robot"
rm -rf -- "${WORK}/venv"
