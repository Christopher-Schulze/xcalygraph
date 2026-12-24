#!/usr/bin/env bash
# Measure call precision and recall for Fortran against the procedures that gfortran resolves.
# Usage: scripts/benchmarks/measure-fortran-oracle.sh CORPUS_OR_DIRECTORY...
#   CORPUS: a name in .cache/edge-baseline/roots.tsv (json-fortran), or a directory. Every source is
#   compiled as often as new module files appear; what never compiles (a missing dependency) counts
#   as unknown. `fortran-calls.py` reads the specific procedure of each call from the dumps.
#   Output: .cache/fortran-oracle/run.*/ with calls.tsv, methods.tsv, edges.tsv, incorrect.tsv and
#   missed.tsv per corpus; the summary goes to stdout.
# Requires: gfortran, python3 and Cargo for the edge dumper.
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && /bin/pwd -P)"
readonly REPO_ROOT
(( $# > 0 )) || { echo "usage: measure-fortran-oracle.sh CORPUS_OR_DIRECTORY..." >&2; exit 2; }
[[ -n "$(command -v gfortran)" ]] || { echo "measure-fortran-oracle.sh: gfortran is required" >&2; exit 1; }
cd "${REPO_ROOT}"
bash scripts/utils/check-build-space.sh

dumper="$(cargo test --locked --bins --no-run --message-format=json 2>/dev/null | python3 -I -c '
import json, sys
found = [item["executable"] for item in map(json.loads, sys.stdin)
         if item.get("executable") and item["target"]["name"] == "silphscope" and item["profile"]["test"]]
print(found[0] if len(found) == 1 else "")')"
[[ -x "${dumper}" ]] || { echo "measure-fortran-oracle.sh: Cargo reported no test binary" >&2; exit 1; }

mkdir -p .cache/fortran-oracle
WORK="$(mktemp -d "${REPO_ROOT}/.cache/fortran-oracle/run.XXXXXXXX")"
readonly WORK
echo "evidence: ${WORK}" >&2

# compile SOURCES BUILD: every file with its dump, again while modules of others are missing.
compile() {
  local sources="$1" build="$2" source before
  local -a includes=()
  mkdir -p "${build}"
  while IFS= read -r source; do includes+=("-I${source}"); done < <(find "${sources}" -type f \( -name '*.inc' -o -name '*.h' -o -name '*.fi' -o -name '*.fh' \) -exec dirname {} \; | sort -u)
  find "${sources}" -type f \( -iname '*.f90' -o -iname '*.f' -o -iname '*.f03' -o -iname '*.f08' -o -iname '*.f95' \) | sort > "${build}/open"
  while [[ -s "${build}/open" ]]; do
    before="$(wc -l < "${build}/open")"
    : > "${build}/failed"
    while IFS= read -r source; do
      local name="${source#"${sources}/"}"
      name="${name//\//_}"
      (cd "${build}" && gfortran -c -cpp -O0 -ffree-line-length-none -ffixed-line-length-none -fallow-argument-mismatch \
        -std=legacy -J . -I . "${includes[@]+"${includes[@]}"}" -fdump-tree-original-lineno -dumpbase "${name}" "${source}" -o "${name}.o") \
        > "${build}/${name}.log" 2>&1 || echo "${source}" >> "${build}/failed"
    done < "${build}/open"
    [[ "$(wc -l < "${build}/failed")" -lt "${before}" ]] || break
    cp "${build}/failed" "${build}/open"
  done
}

for corpus in "$@"; do
  root="${corpus}"
  if [[ ! -d "${root}" ]]; then
    root="$(awk -F '\t' -v name="${corpus}" '$1 == name { print $4; exit }' .cache/edge-baseline/roots.tsv)"
  fi
  [[ -n "${root}" && -d "${root}" ]] || { echo "measure-fortran-oracle.sh: unknown corpus ${corpus}" >&2; exit 1; }
  root="$(cd "${root}" && /bin/pwd -P)"
  name="$(basename "${corpus}")"
  compile "${root}" "${WORK}/${name}.build"
  python3 -I scripts/benchmarks/fortran-calls.py "${root}" "${WORK}/${name}.build" "${WORK}/${name}.calls.tsv" "${WORK}/${name}.methods.tsv"
  [[ -s "${WORK}/${name}.calls.tsv" ]] || { echo "measure-fortran-oracle.sh: nothing of ${corpus} compiles, see ${WORK}/${name}.build" >&2; exit 1; }
  SILPHSCOPE_DUMP_ROOT="${root}" SILPHSCOPE_DUMP_FILE="${WORK}/${name}.edges.tsv" \
    "${dumper}" resolve::tests::precision_tools::dump_edges --ignored --exact >/dev/null
  python3 -I scripts/benchmarks/score-call-oracle.py "${WORK}" "${name}" .F90 .f90 .F .f .f03 .f08 .f95
done
