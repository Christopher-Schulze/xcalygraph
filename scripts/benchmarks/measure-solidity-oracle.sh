#!/usr/bin/env bash
# Measure call precision and recall for Solidity against the declarations that solc resolves.
# Usage: scripts/benchmarks/measure-solidity-oracle.sh CORPUS_OR_DIRECTORY...
#   CORPUS: a name in .cache/edge-baseline/roots.tsv (solmate), or a directory; its
#   `remappings.txt` is passed on. `solidity-calls.py` compiles every source and lists the calls.
#   Output: .cache/solidity-oracle/run.*/ with calls.tsv, methods.tsv, edges.tsv, incorrect.tsv and
#   missed.tsv per corpus; the summary goes to stdout.
# Requires: solc (another one through SOLC=PATH), Python 3.14 and Cargo for the edge dumper.
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && /bin/pwd -P)"
readonly REPO_ROOT
(( $# > 0 )) || { echo "usage: measure-solidity-oracle.sh CORPUS_OR_DIRECTORY..." >&2; exit 2; }
[[ -n "$(command -v "${SOLC:-solc}")" ]] || { echo "measure-solidity-oracle.sh: solc is required" >&2; exit 1; }
cd "${REPO_ROOT}"
bash scripts/utils/check-build-space.sh

dumper="$(cargo test --locked --bins --no-run --message-format=json 2>/dev/null | python3 -I -c '
import json, sys
found = [item["executable"] for item in map(json.loads, sys.stdin)
         if item.get("executable") and item["target"]["name"] == "silphscope" and item["profile"]["test"]]
print(found[0] if len(found) == 1 else "")')"
[[ -x "${dumper}" ]] || { echo "measure-solidity-oracle.sh: Cargo reported no test binary" >&2; exit 1; }

mkdir -p .cache/solidity-oracle
WORK="$(mktemp -d "${REPO_ROOT}/.cache/solidity-oracle/run.XXXXXXXX")"
readonly WORK
echo "evidence: ${WORK}" >&2

for corpus in "$@"; do
  root="${corpus}"
  if [[ ! -d "${root}" ]]; then
    root="$(awk -F '\t' -v name="${corpus}" '$1 == name { print $4; exit }' .cache/edge-baseline/roots.tsv)"
  fi
  [[ -n "${root}" && -d "${root}" ]] || { echo "measure-solidity-oracle.sh: unknown corpus ${corpus}" >&2; exit 1; }
  name="$(basename "${corpus}")"
  remappings=()
  if [[ -f "${root}/remappings.txt" ]]; then
    while IFS= read -r remapping; do
      [[ -z "${remapping}" ]] || remappings+=("${remapping}")
    done < "${root}/remappings.txt"
  fi
  python3 -I scripts/benchmarks/solidity-calls.py "${root}" "${WORK}/${name}.calls.tsv" "${WORK}/${name}.methods.tsv" \
    ${remappings[@]+"${remappings[@]}"}
  [[ -s "${WORK}/${name}.calls.tsv" ]] || { echo "measure-solidity-oracle.sh: no calls in ${corpus}" >&2; exit 1; }
  SILPHSCOPE_DUMP_ROOT="${root}" SILPHSCOPE_DUMP_FILE="${WORK}/${name}.edges.tsv" \
    "${dumper}" resolve::tests::precision_tools::dump_edges --ignored --exact >/dev/null
  python3 -I scripts/benchmarks/score-call-oracle.py "${WORK}" "${name}" .sol
done
