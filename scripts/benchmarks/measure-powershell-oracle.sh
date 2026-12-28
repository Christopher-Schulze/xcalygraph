#!/usr/bin/env bash
# Measure the relations of PowerShell sources against PowerShell's own parser.
# Usage: scripts/benchmarks/measure-powershell-oracle.sh CORPUS_OR_DIRECTORY
#   CORPUS: a name in .cache/edge-baseline/roots.tsv (psslack). No source runs: `powershell-syntax.ps1`
#   prints the syntax trees, `powershell-calls.py` applies the rules of scopes, modules and classes,
#   `score-powershell.py` compares the relations.
#   Output: .cache/powershell-oracle/run.*/ with calls, methods, sites, names, edges, wrong and
#   missed; the summary goes to stdout.
# Requires: PowerShell 7 as `pwsh` or in $PWSH, python3, Cargo for the edge dumper.
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && /bin/pwd -P)"
readonly REPO_ROOT
if [[ "${DOTNET_PROCESSOR_COUNT:-}" != 1 ]]; then export DOTNET_PROCESSOR_COUNT=2; fi
(( $# == 1 )) || { echo "usage: measure-powershell-oracle.sh CORPUS_OR_DIRECTORY" >&2; exit 2; }
root="$1"
if [[ ! -d "${root}" ]]; then
  root="$(awk -F '\t' -v name="$1" '$1 == name { print $4; exit }' "${REPO_ROOT}/.cache/edge-baseline/roots.tsv")"
fi
[[ -n "${root}" && -d "${root}" ]] || { echo "measure-powershell-oracle.sh: unknown corpus $1" >&2; exit 1; }
root="$(cd "${root}" && /bin/pwd -P)"
readonly root
export PWSH="${PWSH:-pwsh}"
[[ -n "$(command -v "${PWSH}")" ]] || { echo "measure-powershell-oracle.sh: PowerShell 7 is required" >&2; exit 1; }
cd "${REPO_ROOT}"
bash scripts/utils/check-build-space.sh

dumper="$(cargo test --locked --bins --no-run --message-format=json 2>/dev/null | python3 -I -c '
import json, sys
found = [item["executable"] for item in map(json.loads, sys.stdin)
         if item.get("executable") and item["target"]["name"] == "silphscope" and item["profile"]["test"]]
print(found[0] if len(found) == 1 else "")')"
[[ -x "${dumper}" ]] || { echo "measure-powershell-oracle.sh: Cargo reported no test binary" >&2; exit 1; }

mkdir -p .cache/powershell-oracle
WORK="$(mktemp -d "${REPO_ROOT}/.cache/powershell-oracle/run.XXXXXXXX")"
readonly WORK
echo "evidence: ${WORK}" >&2
python3 -I scripts/benchmarks/powershell-calls.py "${root}" \
  "${WORK}/corpus.calls.tsv" "${WORK}/corpus.methods.tsv" "${WORK}/corpus.sites.tsv" "${WORK}/corpus.names.tsv"
[[ -s "${WORK}/corpus.calls.tsv" ]] || { echo "measure-powershell-oracle.sh: no relations in ${root}" >&2; exit 1; }
SILPHSCOPE_DUMP_ROOT="${root}" SILPHSCOPE_DUMP_FILE="${WORK}/corpus.edges.tsv" \
  "${dumper}" resolve::tests::precision_tools::dump_edges --ignored --exact >/dev/null
python3 -I scripts/benchmarks/score-powershell.py "${WORK}" corpus "${root}"
