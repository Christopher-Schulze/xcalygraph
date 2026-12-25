#!/usr/bin/env bash
# Measure the relations of templates against readers that use the parser of their language.
# Usage: scripts/benchmarks/measure-template-oracle.sh blade CORPUS_OR_DIRECTORY...
#   CORPUS: a name in .cache/edge-baseline/roots.tsv (laravel.io for Blade). `blade-uses.php` reads
#   the views and the PHP around them with nikic/php-parser and the rules of Laravel, nothing of the
#   project runs; `score-templates.py` compares the relations.
#   Output: .cache/template-oracle/run.*/ with NAME.uses.tsv, NAME.edges.tsv, NAME.incorrect.tsv and
#   NAME.missed.tsv; the summary goes to stdout. The parsers stay in .cache/template-oracle/tools.
# Requires: PHP with Composer, python3 and Cargo for the edge dumper.
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && /bin/pwd -P)"
readonly REPO_ROOT
if (( $# < 2 )) || [[ "$1" != blade ]]; then
  echo "usage: measure-template-oracle.sh blade CORPUS_OR_DIRECTORY..." >&2
  exit 2
fi
readonly LANGUAGE="$1"
shift
for tool in php composer; do
  [[ -n "$(command -v "${tool}")" ]] || { echo "measure-template-oracle.sh: ${tool} is required" >&2; exit 1; }
done
cd "${REPO_ROOT}"
bash scripts/utils/check-build-space.sh

dumper="$(cargo test --locked --bins --no-run --message-format=json 2>/dev/null | python3 -I -c '
import json, sys
found = [item["executable"] for item in map(json.loads, sys.stdin)
         if item.get("executable") and item["target"]["name"] == "silphscope" and item["profile"]["test"]]
print(found[0] if len(found) == 1 else "")')"
[[ -x "${dumper}" ]] || { echo "measure-template-oracle.sh: Cargo reported no test binary" >&2; exit 1; }

readonly TOOLS="${REPO_ROOT}/.cache/template-oracle/tools/${LANGUAGE}"
mkdir -p "${TOOLS}"
if [[ ! -f "${TOOLS}/vendor/autoload.php" ]]; then
  composer --working-dir="${TOOLS}" --no-interaction --quiet --no-scripts --no-plugins require \
    nikic/php-parser:5.10.0 illuminate/view:13.49.0 illuminate/database:13.49.0 illuminate/pagination:13.49.0
fi
WORK="$(mktemp -d "${REPO_ROOT}/.cache/template-oracle/run.XXXXXXXX")"
readonly WORK
echo "evidence: ${WORK}" >&2

for corpus in "$@"; do
  root="${corpus}"
  if [[ ! -d "${root}" ]]; then
    root="$(awk -F '\t' -v name="${corpus}" '$1 == name { print $4; exit }' .cache/edge-baseline/roots.tsv)"
  fi
  [[ -n "${root}" && -d "${root}" ]] || { echo "measure-template-oracle.sh: unknown corpus ${corpus}" >&2; exit 1; }
  root="$(cd "${root}" && /bin/pwd -P)"
  name="${WORK}/$(basename "${corpus}")"
  echo "${corpus}"
  php scripts/benchmarks/blade-uses.php "${TOOLS}/vendor/autoload.php" "${root}" "${name}" > "${name}.log"
  SILPHSCOPE_DUMP_ROOT="${root}" SILPHSCOPE_DUMP_FILE="${name}.edges.tsv" \
    "${dumper}" resolve::tests::precision_tools::dump_edges --ignored --exact >/dev/null
  python3 -I scripts/benchmarks/score-templates.py "${name}.uses.tsv" "${name}.edges.tsv" .blade.php \
    "${name}.incorrect.tsv" "${name}.missed.tsv" lang,config
done
