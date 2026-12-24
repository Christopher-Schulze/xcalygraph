#!/usr/bin/env bash
# Measure call precision and recall for Common Lisp against the cross references of SBCL.
# Usage: scripts/benchmarks/measure-lisp-oracle.sh CORPUS_OR_DIRECTORY...
#   CORPUS: a name in .cache/edge-baseline/roots.tsv (hunchentoot), or the directory of a system
#   named like its folder. Its dependencies come from Quicklisp, installed into the run.
#   `lisp-calls.lisp` compiles the system and lists the forms that call each function,
#   `lisp-calls.py` finds the lines in them.
#   Output: .cache/lisp-oracle/run.*/ with calls.tsv, methods.tsv, edges.tsv, incorrect.tsv and
#   missed.tsv per corpus; the summary goes to stdout.
# Requires: SBCL, curl and network access for Quicklisp, python3 and Cargo for the edge dumper.
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && /bin/pwd -P)"
readonly REPO_ROOT
(( $# > 0 )) || { echo "usage: measure-lisp-oracle.sh CORPUS_OR_DIRECTORY..." >&2; exit 2; }
[[ -n "$(command -v sbcl)" ]] || { echo "measure-lisp-oracle.sh: SBCL is required" >&2; exit 1; }
cd "${REPO_ROOT}"
bash scripts/utils/check-build-space.sh

dumper="$(cargo test --locked --bins --no-run --message-format=json 2>/dev/null | python3 -I -c '
import json, sys
found = [item["executable"] for item in map(json.loads, sys.stdin)
         if item.get("executable") and item["target"]["name"] == "silphscope" and item["profile"]["test"]]
print(found[0] if len(found) == 1 else "")')"
[[ -x "${dumper}" ]] || { echo "measure-lisp-oracle.sh: Cargo reported no test binary" >&2; exit 1; }

mkdir -p .cache/lisp-oracle
WORK="$(mktemp -d "${REPO_ROOT}/.cache/lisp-oracle/run.XXXXXXXX")"
readonly WORK
echo "evidence: ${WORK}" >&2
mkdir -p "${WORK}/home"
curl -fsS -o "${WORK}/quicklisp.lisp" https://beta.quicklisp.org/quicklisp.lisp
# Compiled files go below the home of the run.
lisp() { HOME="${WORK}/home" sbcl --noinform --non-interactive "$@"; }
lisp --load "${WORK}/quicklisp.lisp" --eval "(quicklisp-quickstart:install :path \"${WORK}/quicklisp/\")" > "${WORK}/quicklisp.log" 2>&1

for corpus in "$@"; do
  root="${corpus}"
  if [[ ! -d "${root}" ]]; then
    root="$(awk -F '\t' -v name="${corpus}" '$1 == name { print $4; exit }' .cache/edge-baseline/roots.tsv)"
  fi
  [[ -n "${root}" && -d "${root}" ]] || { echo "measure-lisp-oracle.sh: unknown corpus ${corpus}" >&2; exit 1; }
  name="$(basename "${corpus}")"
  copy="${WORK}/${name}"
  cp -R "${root}" "${copy}"
  lisp --load "${WORK}/quicklisp/setup.lisp" --load scripts/benchmarks/lisp-calls.lisp \
    "${copy}" "${name}" "${WORK}/${name}.callers" > "${WORK}/${name}.log" 2>&1 \
    || { echo "measure-lisp-oracle.sh: ${corpus} does not load, see ${WORK}/${name}.log" >&2; exit 1; }
  python3 -I scripts/benchmarks/lisp-calls.py "${copy}" "${WORK}/${name}.callers" "${WORK}/${name}.calls.tsv" "${WORK}/${name}.methods.tsv"
  [[ -s "${WORK}/${name}.calls.tsv" ]] || { echo "measure-lisp-oracle.sh: no calls in ${corpus}" >&2; exit 1; }
  SILPHSCOPE_DUMP_ROOT="${root}" SILPHSCOPE_DUMP_FILE="${WORK}/${name}.edges.tsv" \
    "${dumper}" resolve::tests::precision_tools::dump_edges --ignored --exact >/dev/null
  python3 -I scripts/benchmarks/score-call-oracle.py "${WORK}" "${name}" .lisp .cl .lsp
done
