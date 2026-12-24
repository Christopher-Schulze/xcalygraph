#!/usr/bin/env bash
# Measure call precision and recall for Pascal against the routines that Free Pascal resolves.
# Usage: scripts/benchmarks/measure-pascal-oracle.sh CORPUS_OR_DIRECTORY...
#   CORPUS: a name in .cache/edge-baseline/roots.tsv (horse), or a directory. Every unit is compiled
#   in Delphi mode; what does not compile (Windows or Delphi units) counts as unknown.
#   `pascal-calls.py` reads the routine of each call from the assembler listing.
#   Output: .cache/pascal-oracle/run.*/ with calls.tsv, methods.tsv, edges.tsv, incorrect.tsv and
#   missed.tsv per corpus; the summary goes to stdout.
# Requires: Free Pascal (fpc), python3 and Cargo for the edge dumper.
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && /bin/pwd -P)"
readonly REPO_ROOT
(( $# > 0 )) || { echo "usage: measure-pascal-oracle.sh CORPUS_OR_DIRECTORY..." >&2; exit 2; }
[[ -n "$(command -v fpc)" ]] || { echo "measure-pascal-oracle.sh: Free Pascal is required" >&2; exit 1; }
cd "${REPO_ROOT}"
bash scripts/utils/check-build-space.sh

dumper="$(cargo test --locked --bins --no-run --message-format=json 2>/dev/null | python3 -I -c '
import json, sys
found = [item["executable"] for item in map(json.loads, sys.stdin)
         if item.get("executable") and item["target"]["name"] == "silphscope" and item["profile"]["test"]]
print(found[0] if len(found) == 1 else "")')"
[[ -x "${dumper}" ]] || { echo "measure-pascal-oracle.sh: Cargo reported no test binary" >&2; exit 1; }

mkdir -p .cache/pascal-oracle
WORK="$(mktemp -d "${REPO_ROOT}/.cache/pascal-oracle/run.XXXXXXXX")"
readonly WORK
echo "evidence: ${WORK}" >&2

# compile SOURCES BUILD: every unit with its assembler listing.
compile() {
  local sources="$1" build="$2" folder source unit
  local -a paths=()
  mkdir -p "${build}"
  while IFS= read -r folder; do paths+=("-Fu${folder}" "-Fi${folder}"); done < <(find "${sources}" -type f \( -iname '*.pas' -o -iname '*.pp' -o -iname '*.inc' \) -exec dirname {} \; | sort -u)
  while IFS= read -r source; do
    unit="$(basename "${source}")"
    unit="${unit%.*}"
    [[ -f "${build}/${unit}.s" ]] && continue
    (cd "${build}" && fpc -Mdelphi -O- -al -s -Cn "${paths[@]}" "-FU${build}" "-FE${build}" "${source}") > "${build}/${unit}.log" 2>&1 || true
  done < <(find "${sources}" -type f \( -iname '*.pas' -o -iname '*.pp' -o -iname '*.lpr' -o -iname '*.dpr' \) | sort)
}

for corpus in "$@"; do
  root="${corpus}"
  if [[ ! -d "${root}" ]]; then
    root="$(awk -F '\t' -v name="${corpus}" '$1 == name { print $4; exit }' .cache/edge-baseline/roots.tsv)"
  fi
  [[ -n "${root}" && -d "${root}" ]] || { echo "measure-pascal-oracle.sh: unknown corpus ${corpus}" >&2; exit 1; }
  root="$(cd "${root}" && /bin/pwd -P)"
  name="$(basename "${corpus}")"
  compile "${root}" "${WORK}/${name}.build"
  python3 -I scripts/benchmarks/pascal-calls.py "${root}" "${WORK}/${name}.build" "${WORK}/${name}.calls.tsv" "${WORK}/${name}.methods.tsv"
  [[ -s "${WORK}/${name}.calls.tsv" ]] || { echo "measure-pascal-oracle.sh: nothing of ${corpus} compiles, see ${WORK}/${name}.build" >&2; exit 1; }
  SILPHSCOPE_DUMP_ROOT="${root}" SILPHSCOPE_DUMP_FILE="${WORK}/${name}.edges.tsv" \
    "${dumper}" resolve::tests::precision_tools::dump_edges --ignored --exact >/dev/null
  python3 -I scripts/benchmarks/score-call-oracle.py "${WORK}" "${name}" .pas .pp .lpr .dpr .inc
done
