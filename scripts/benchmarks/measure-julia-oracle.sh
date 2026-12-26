#!/usr/bin/env bash
# Measure call precision and recall for Julia against the methods of the loaded package.
# Usage: scripts/benchmarks/measure-julia-oracle.sh CORPUS_OR_DIRECTORY...
#   CORPUS: a name in .cache/edge-baseline/roots.tsv (datastructures.jl), or the directory of a
#   package with a Project.toml. `julia-calls.jl` loads the package and lists, per call, every
#   method of the called function that takes the number of arguments.
#   Output: .cache/julia-oracle/run.*/ with calls.tsv, methods.tsv, edges.tsv, incorrect.tsv and
#   missed.tsv per corpus; the summary goes to stdout.
# Requires: Julia 1.12 or newer, network access for the dependencies of the package, python3 and
#   Cargo for the edge dumper.
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && /bin/pwd -P)"
readonly REPO_ROOT
if [[ "${JULIA_NUM_PRECOMPILE_TASKS:-}" != 1 ]]; then export JULIA_NUM_PRECOMPILE_TASKS=2; fi
(( $# > 0 )) || { echo "usage: measure-julia-oracle.sh CORPUS_OR_DIRECTORY..." >&2; exit 2; }
[[ -n "$(command -v julia)" ]] || { echo "measure-julia-oracle.sh: Julia is required" >&2; exit 1; }
cd "${REPO_ROOT}"
bash scripts/utils/check-build-space.sh

dumper="$(cargo test --locked --bins --no-run --message-format=json 2>/dev/null | python3 -I -c '
import json, sys
found = [item["executable"] for item in map(json.loads, sys.stdin)
         if item.get("executable") and item["target"]["name"] == "silphscope" and item["profile"]["test"]]
print(found[0] if len(found) == 1 else "")')"
[[ -x "${dumper}" ]] || { echo "measure-julia-oracle.sh: Cargo reported no test binary" >&2; exit 1; }

mkdir -p .cache/julia-oracle
WORK="$(mktemp -d "${REPO_ROOT}/.cache/julia-oracle/run.XXXXXXXX")"
readonly WORK
echo "evidence: ${WORK}" >&2
export JULIA_DEPOT_PATH="${WORK}/depot"

for corpus in "$@"; do
  root="${corpus}"
  if [[ ! -d "${root}" ]]; then
    root="$(awk -F '\t' -v name="${corpus}" '$1 == name { print $4; exit }' .cache/edge-baseline/roots.tsv)"
  fi
  [[ -n "${root}" && -f "${root}/Project.toml" ]] || { echo "measure-julia-oracle.sh: no Julia package ${corpus}" >&2; exit 1; }
  package="$(sed -n 's/^name *= *"\(.*\)".*/\1/p' "${root}/Project.toml" | head -1)"
  name="$(basename "${corpus}")"
  copy="${WORK}/${name}"
  cp -R "${root}" "${copy}"
  julia --project="${copy}" -e 'using Pkg; Pkg.instantiate()' > "${WORK}/${name}.log" 2>&1
  julia --project="${copy}" scripts/benchmarks/julia-calls.jl "${copy}" "${package}" \
    "${WORK}/${name}.calls.tsv" "${WORK}/${name}.methods.tsv" >> "${WORK}/${name}.log" 2>&1 \
    || { echo "measure-julia-oracle.sh: ${package} does not load, see ${WORK}/${name}.log" >&2; exit 1; }
  [[ "$(wc -l < "${WORK}/${name}.calls.tsv")" -gt 1 ]] || { echo "measure-julia-oracle.sh: no calls in ${corpus}" >&2; exit 1; }
  SILPHSCOPE_DUMP_ROOT="${root}" SILPHSCOPE_DUMP_FILE="${WORK}/${name}.edges.tsv" \
    "${dumper}" resolve::tests::precision_tools::dump_edges --ignored --exact >/dev/null
  python3 -I scripts/benchmarks/score-call-oracle.py "${WORK}" "${name}" .jl
done
