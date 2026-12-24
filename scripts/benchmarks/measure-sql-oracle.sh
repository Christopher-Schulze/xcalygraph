#!/usr/bin/env bash
# Measure the relations of SQL statements to tables and views against the parser of PostgreSQL.
# Usage: scripts/benchmarks/measure-sql-oracle.sh DIRECTORY [SCHEMA]
#   DIRECTORY: `.sql` files of PostgreSQL, or sqlc projects with their generated Go code; test data
#   inside a repository is measured from its own folder. SCHEMA: the search path of the files that
#   set none (default public). `sql-uses.py` lists definitions and uses, `score-sql-uses.py`
#   compares them.
#   Output: .cache/sql-oracle/run.*/ with definitions.tsv, uses.tsv, unread.tsv, edges.tsv, wrong.tsv
#   and missed.tsv; the summary goes to stdout.
# Requires: python3 with network access for pglast and PyYAML, and Cargo for the edge dumper.
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && /bin/pwd -P)"
readonly REPO_ROOT
if ! (( $# == 1 || $# == 2 )) || ! [[ -d "$1" ]]; then
  echo "usage: measure-sql-oracle.sh DIRECTORY [SCHEMA]" >&2
  exit 2
fi
root="$(cd "$1" && /bin/pwd -P)"
readonly root
cd "${REPO_ROOT}"
bash scripts/utils/check-build-space.sh

dumper="$(cargo test --locked --bins --no-run --message-format=json 2>/dev/null | python3 -I -c '
import json, sys
found = [item["executable"] for item in map(json.loads, sys.stdin)
         if item.get("executable") and item["target"]["name"] == "silphscope" and item["profile"]["test"]]
print(found[0] if len(found) == 1 else "")')"
[[ -x "${dumper}" ]] || { echo "measure-sql-oracle.sh: Cargo reported no test binary" >&2; exit 1; }

mkdir -p .cache/sql-oracle
WORK="$(mktemp -d "${REPO_ROOT}/.cache/sql-oracle/run.XXXXXXXX")"
readonly WORK
echo "evidence: ${WORK}" >&2
python3 -m venv "${WORK}/venv"
"${WORK}/venv/bin/pip" install --quiet --disable-pip-version-check pglast PyYAML
"${WORK}/venv/bin/python" -I scripts/benchmarks/sql-uses.py "${root}" "${WORK}/definitions.tsv" \
  "${WORK}/uses.tsv" "${WORK}/unread.tsv" "${2:-public}"
[[ -s "${WORK}/uses.tsv" ]] || { echo "measure-sql-oracle.sh: no uses in $1" >&2; exit 1; }
SILPHSCOPE_DUMP_ROOT="${root}" SILPHSCOPE_DUMP_FILE="${WORK}/edges.tsv" \
  "${dumper}" resolve::tests::precision_tools::dump_edges --ignored --exact >/dev/null
python3 -I scripts/benchmarks/score-sql-uses.py "${WORK}/uses.tsv" "${WORK}/unread.tsv" \
  "${WORK}/edges.tsv" "${WORK}/wrong.tsv" "${WORK}/missed.tsv"
rm -rf -- "${WORK}/venv"
