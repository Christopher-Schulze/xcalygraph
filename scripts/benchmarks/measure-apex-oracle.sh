#!/usr/bin/env bash
# Measure the relations of Apex sources against the ANTLR grammar of Apex and the rules of the language.
# Usage: scripts/benchmarks/measure-apex-oracle.sh CORPUS_OR_DIRECTORY
#   CORPUS: a name in .cache/edge-baseline/roots.tsv (apex-recipes). `apex-uses` lists declarations and
#   references; `score-apex.py` compares the relations.
#   Output: .cache/apex-oracle/run.*/ with corpus.{decls,sites,errors,edges,pairs}.tsv; the summary goes
#   to stdout.
# Requires: bun (its cache receives @apexdevtools/apex-parser), python3, Cargo for the edge dumper.
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && /bin/pwd -P)"
readonly REPO_ROOT
(( $# == 1 )) || { echo "usage: measure-apex-oracle.sh CORPUS_OR_DIRECTORY" >&2; exit 2; }
root="$1"
if [[ ! -d "${root}" ]]; then
  root="$(awk -F '\t' -v name="$1" '$1 == name { print $4; exit }' "${REPO_ROOT}/.cache/edge-baseline/roots.tsv")"
fi
[[ -n "${root}" && -d "${root}" ]] || { echo "measure-apex-oracle.sh: unknown corpus $1" >&2; exit 1; }
root="$(cd "${root}" && /bin/pwd -P)"
readonly root
[[ -n "$(command -v bun)" ]] || { echo "measure-apex-oracle.sh: bun is required" >&2; exit 1; }
cd "${REPO_ROOT}"
bash scripts/utils/check-build-space.sh

dumper="$(cargo test --locked --bins --no-run --message-format=json 2>/dev/null | python3 -I -c '
import json, sys
found = [item["executable"] for item in map(json.loads, sys.stdin)
         if item.get("executable") and item["target"]["name"] == "silphscope" and item["profile"]["test"]]
print(found[0] if len(found) == 1 else "")')"
[[ -x "${dumper}" ]] || { echo "measure-apex-oracle.sh: Cargo reported no test binary" >&2; exit 1; }

mkdir -p .cache/apex-oracle
WORK="$(mktemp -d "${REPO_ROOT}/.cache/apex-oracle/run.XXXXXXXX")"
readonly WORK
echo "evidence: ${WORK}" >&2
cp scripts/benchmarks/apex-uses/apex-uses.mjs scripts/benchmarks/apex-uses/package.json "${WORK}/"
(cd "${WORK}" && bun install --ignore-scripts --silent)
bun "${WORK}/apex-uses.mjs" "${root}" "${WORK}/corpus"
[[ -s "${WORK}/corpus.sites.tsv" ]] || { echo "measure-apex-oracle.sh: no references in ${root}" >&2; exit 1; }
SILPHSCOPE_DUMP_ROOT="${root}" SILPHSCOPE_DUMP_FILE="${WORK}/corpus.edges.tsv" \
  "${dumper}" resolve::tests::precision_tools::dump_edges --ignored --exact >/dev/null
python3 -I scripts/benchmarks/score-apex.py "${WORK}/corpus"
rm -rf -- "${WORK:?}/node_modules"
