#!/usr/bin/env bash
# Measure precision and recall of OCaml values against the typed trees of the compiler.
# Usage: scripts/benchmarks/measure-ocaml-oracle.sh CORPUS_OR_DIRECTORY...
#   CORPUS: a name in .cache/edge-baseline/roots.tsv (ocaml-uri), or the directory of a dune
#   project. Its opam dependencies are installed into a switch of the run; what does not build
#   counts as unknown. `ocaml-calls.ml` reads the definition of every used value.
#   Output: .cache/ocaml-oracle/run.*/ with calls.tsv, methods.tsv, edges.tsv, incorrect.tsv and
#   missed.tsv per corpus; the summary goes to stdout.
# Requires: OCaml 5, dune, opam, network access for the dependencies, python3 and Cargo for the
#   edge dumper.
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && /bin/pwd -P)"
readonly REPO_ROOT
if [[ "${OPAMJOBS:-}" != 1 ]]; then export OPAMJOBS=2; fi
if [[ "${OPAMDOWNLOADJOBS:-}" != 1 ]]; then export OPAMDOWNLOADJOBS=2; fi
if [[ "${DUNE_JOBS:-}" != 1 ]]; then export DUNE_JOBS=2; fi
(( $# > 0 )) || { echo "usage: measure-ocaml-oracle.sh CORPUS_OR_DIRECTORY..." >&2; exit 2; }
[[ -n "$(command -v opam)" && -n "$(command -v dune)" ]] || { echo "measure-ocaml-oracle.sh: opam and dune are required" >&2; exit 1; }
cd "${REPO_ROOT}"
bash scripts/utils/check-build-space.sh

dumper="$(cargo test --locked --bins --no-run --message-format=json 2>/dev/null | python3 -I -c '
import json, sys
found = [item["executable"] for item in map(json.loads, sys.stdin)
         if item.get("executable") and item["target"]["name"] == "silphscope" and item["profile"]["test"]]
print(found[0] if len(found) == 1 else "")')"
[[ -x "${dumper}" ]] || { echo "measure-ocaml-oracle.sh: Cargo reported no test binary" >&2; exit 1; }

mkdir -p .cache/ocaml-oracle
WORK="$(mktemp -d "${REPO_ROOT}/.cache/ocaml-oracle/run.XXXXXXXX")"
readonly WORK
echo "evidence: ${WORK}" >&2
export OPAMROOT="${WORK}/opam" OPAMYES=1 OPAMNOENVNOTICE=1
opam init --bare --disable-sandboxing --no-setup > "${WORK}/opam.log" 2>&1
opam switch create oracle --packages=ocaml-system >> "${WORK}/opam.log" 2>&1

for corpus in "$@"; do
  root="${corpus}"
  if [[ ! -d "${root}" ]]; then
    root="$(awk -F '\t' -v name="${corpus}" '$1 == name { print $4; exit }' .cache/edge-baseline/roots.tsv)"
  fi
  [[ -n "${root}" && -f "${root}/dune-project" ]] || { echo "measure-ocaml-oracle.sh: no dune project ${corpus}" >&2; exit 1; }
  name="$(basename "${corpus}")"
  copy="${WORK}/${name}"
  cp -R "${root}" "${copy}"
  opam install --switch=oracle --deps-only --with-test "${copy}" > "${WORK}/${name}.log" 2>&1 \
    || echo "measure-ocaml-oracle.sh: some dependencies of ${corpus} are missing, see ${WORK}/${name}.log" >&2
  (cd "${copy}" && opam exec --switch=oracle -- dune build @check --profile release) >> "${WORK}/${name}.log" 2>&1 || true
  opam exec --switch=oracle -- ocaml -I +compiler-libs ocamlcommon.cma scripts/benchmarks/ocaml-calls.ml \
    "${copy}" "${copy}/_build/default" "${WORK}/${name}.calls.tsv" "${WORK}/${name}.methods.tsv" "${WORK}/${name}.compiled.tsv"
  [[ -s "${WORK}/${name}.calls.tsv" ]] || { echo "measure-ocaml-oracle.sh: nothing of ${corpus} builds, see ${WORK}/${name}.log" >&2; exit 1; }
  SILPHSCOPE_DUMP_ROOT="${root}" SILPHSCOPE_DUMP_FILE="${WORK}/${name}.edges.tsv" \
    "${dumper}" resolve::tests::precision_tools::dump_edges --ignored --exact >/dev/null
  python3 -I scripts/benchmarks/score-call-oracle.py "${WORK}" "${name}" .ml .mli
done
