#!/usr/bin/env bash
# Measure call precision and recall for R against the functions of the evaluated sources.
# Usage: scripts/benchmarks/measure-r-oracle.sh CORPUS_OR_DIRECTORY...
#   CORPUS: a name in .cache/edge-baseline/roots.tsv (glue), or the directory of a package with a
#   DESCRIPTION. `r-calls.R` evaluates its sources and lists, per call, where the function or the
#   method of the R6 class was written. Imported packages are installed as binaries; what still
#   fails to evaluate counts as unknown.
#   Output: .cache/r-oracle/run.*/ with calls.tsv, methods.tsv, edges.tsv, incorrect.tsv and
#   missed.tsv per corpus; the summary goes to stdout.
# Requires: R 4 or newer, network access for the imported packages, python3 and Cargo for the edge
#   dumper.
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && /bin/pwd -P)"
readonly REPO_ROOT
(( $# > 0 )) || { echo "usage: measure-r-oracle.sh CORPUS_OR_DIRECTORY..." >&2; exit 2; }
[[ -n "$(command -v Rscript)" ]] || { echo "measure-r-oracle.sh: R is required" >&2; exit 1; }
cd "${REPO_ROOT}"
bash scripts/utils/check-build-space.sh

dumper="$(cargo test --locked --bins --no-run --message-format=json 2>/dev/null | python3 -I -c '
import json, sys
found = [item["executable"] for item in map(json.loads, sys.stdin)
         if item.get("executable") and item["target"]["name"] == "silphscope" and item["profile"]["test"]]
print(found[0] if len(found) == 1 else "")')"
[[ -x "${dumper}" ]] || { echo "measure-r-oracle.sh: Cargo reported no test binary" >&2; exit 1; }

mkdir -p .cache/r-oracle
WORK="$(mktemp -d "${REPO_ROOT}/.cache/r-oracle/run.XXXXXXXX")"
readonly WORK
echo "evidence: ${WORK}" >&2
export R_LIBS_USER="${WORK}/library"
mkdir -p "${R_LIBS_USER}"

for corpus in "$@"; do
  root="${corpus}"
  if [[ ! -d "${root}" ]]; then
    root="$(awk -F '\t' -v name="${corpus}" '$1 == name { print $4; exit }' .cache/edge-baseline/roots.tsv)"
  fi
  [[ -n "${root}" && -f "${root}/DESCRIPTION" ]] || { echo "measure-r-oracle.sh: no R package ${corpus}" >&2; exit 1; }
  name="$(basename "${corpus}")"
  # shellcheck disable=SC2016 # the dollar signs belong to R
  Rscript -e '
    fields <- read.dcf(commandArgs(TRUE)[[1]], c("Depends", "Imports"))
    names <- setdiff(trimws(sub("[(].*", "", unlist(strsplit(fields, ",")))), c("R", NA))
    missing <- setdiff(names, rownames(installed.packages()))
    if (length(missing)) install.packages(missing, Sys.getenv("R_LIBS_USER"), "https://cloud.r-project.org", type = "binary")
  ' "${root}/DESCRIPTION" > "${WORK}/${name}.log" 2>&1 || echo "measure-r-oracle.sh: some imports of ${corpus} are missing, see ${WORK}/${name}.log" >&2
  Rscript scripts/benchmarks/r-calls.R "${root}" "${WORK}/${name}.calls.tsv" "${WORK}/${name}.methods.tsv" >> "${WORK}/${name}.log" 2>&1
  [[ "$(wc -l < "${WORK}/${name}.calls.tsv")" -gt 1 ]] || { echo "measure-r-oracle.sh: no calls in ${corpus}, see ${WORK}/${name}.log" >&2; exit 1; }
  SILPHSCOPE_DUMP_ROOT="${root}" SILPHSCOPE_DUMP_FILE="${WORK}/${name}.edges.tsv" \
    "${dumper}" resolve::tests::precision_tools::dump_edges --ignored --exact >/dev/null
  python3 -I scripts/benchmarks/score-call-oracle.py "${WORK}" "${name}" .R .r
done
