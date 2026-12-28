#!/usr/bin/env bash
# Measure the relations of Terraform files against HashiCorp's own HCL parser.
# Usage: scripts/benchmarks/measure-terraform-oracle.sh CORPUS_OR_DIRECTORY
#   CORPUS: a name in .cache/edge-baseline/roots.tsv (microservices-demo). `terraform-uses` reads the
#   sources and applies the scope rules of Terraform, without a plan or a provider;
#   `score-terraform.py` compares the relations.
#   Output: .cache/terraform-oracle/run.*/ with uses.tsv, declarations.tsv, unresolved.tsv,
#   edges.tsv, files.tsv, incorrect.tsv and missed.tsv; the summary goes to stdout.
# Requires: Go (its module cache receives hashicorp/hcl), python3, Cargo for the edge dumper.
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && /bin/pwd -P)"
readonly REPO_ROOT
if [[ "${GOMAXPROCS:-}" != 1 ]]; then export GOMAXPROCS=2; fi
(( $# == 1 )) || { echo "usage: measure-terraform-oracle.sh CORPUS_OR_DIRECTORY" >&2; exit 2; }
root="$1"
if [[ ! -d "${root}" ]]; then
  root="$(awk -F '\t' -v name="$1" '$1 == name { print $4; exit }' "${REPO_ROOT}/.cache/edge-baseline/roots.tsv")"
fi
[[ -n "${root}" && -d "${root}" ]] || { echo "measure-terraform-oracle.sh: unknown corpus $1" >&2; exit 1; }
root="$(cd "${root}" && /bin/pwd -P)"
readonly root
[[ -n "$(command -v go)" ]] || { echo "measure-terraform-oracle.sh: Go is required" >&2; exit 1; }
cd "${REPO_ROOT}"
bash scripts/utils/check-build-space.sh

dumper="$(cargo test --locked --bins --no-run --message-format=json 2>/dev/null | python3 -I -c '
import json, sys
found = [item["executable"] for item in map(json.loads, sys.stdin)
         if item.get("executable") and item["target"]["name"] == "silphscope" and item["profile"]["test"]]
print(found[0] if len(found) == 1 else "")')"
[[ -x "${dumper}" ]] || { echo "measure-terraform-oracle.sh: Cargo reported no test binary" >&2; exit 1; }

mkdir -p .cache/terraform-oracle
WORK="$(mktemp -d "${REPO_ROOT}/.cache/terraform-oracle/run.XXXXXXXX")"
readonly WORK
echo "evidence: ${WORK}" >&2
(cd scripts/benchmarks/terraform-uses && go build -o "${WORK}/terraform-uses" .)
"${WORK}/terraform-uses" "${root}" "${WORK}/uses.tsv" "${WORK}/declarations.tsv" "${WORK}/unresolved.tsv"
[[ -s "${WORK}/uses.tsv" ]] || { echo "measure-terraform-oracle.sh: no references in ${root}" >&2; exit 1; }
SILPHSCOPE_DUMP_ROOT="${root}" SILPHSCOPE_DUMP_FILE="${WORK}/edges.tsv" \
  SILPHSCOPE_DUMP_INVENTORY="${WORK}/files.tsv" \
  "${dumper}" resolve::tests::precision_tools::dump_edges --ignored --exact >/dev/null
python3 -I scripts/benchmarks/score-terraform.py "${root}" "${WORK}/uses.tsv" "${WORK}/edges.tsv" "${WORK}/files.tsv" \
  "${WORK}/incorrect.tsv" "${WORK}/missed.tsv"
rm -f -- "${WORK}/terraform-uses"
