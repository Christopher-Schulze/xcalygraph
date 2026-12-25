#!/usr/bin/env bash
# Measure the relations of templates against readers that use the parser of their language.
# Usage: scripts/benchmarks/measure-template-oracle.sh blade|ejs|jinja CORPUS_OR_DIRECTORY...
#   CORPUS: a name in .cache/edge-baseline/roots.tsv (laravel.io for Blade, ansible-role-nginx for
#   Jinja). `blade-uses.php` reads
#   the views and the PHP around them with nikic/php-parser and the rules of Laravel, `ejs-uses.mjs`
#   the templates with the tokenizer of EJS and the scripts with Babel, `jinja-uses.py` templates,
#   Python and playbooks with the parsers of Jinja, `ast` and PyYAML; nothing of the project runs.
#   `score-templates.py` compares the relations.
#   Output: .cache/template-oracle/run.*/ with NAME.uses.tsv, NAME.edges.tsv, NAME.incorrect.tsv and
#   NAME.missed.tsv; the summary goes to stdout. The parsers stay in .cache/template-oracle/tools.
# Requires: python3, Cargo for the edge dumper, PHP with Composer for Blade, Bun for EJS, pip for Jinja.
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && /bin/pwd -P)"
readonly REPO_ROOT
if (( $# < 2 )) || [[ "$1" != blade && "$1" != ejs && "$1" != jinja ]]; then
  echo "usage: measure-template-oracle.sh blade|ejs|jinja CORPUS_OR_DIRECTORY..." >&2
  exit 2
fi
readonly LANGUAGE="$1"
shift
needed=(php composer)
[[ "${LANGUAGE}" == ejs ]] && needed=(bun)
[[ "${LANGUAGE}" == jinja ]] && needed=(python3)
for tool in "${needed[@]}"; do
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
if [[ "${LANGUAGE}" == ejs ]]; then
  if [[ ! -d "${TOOLS}/node_modules/@babel/parser" ]]; then
    (cd "${TOOLS}" && bun add --exact --ignore-scripts --silent ejs@7.0.2 @babel/parser@8.1.9)
  fi
elif [[ "${LANGUAGE}" == jinja ]]; then
  if [[ ! -x "${TOOLS}/bin/python3" ]]; then
    python3 -m venv "${TOOLS}"
    "${TOOLS}/bin/python3" -m pip install --quiet --disable-pip-version-check jinja2==3.1.6 pyyaml==6.0.5
  fi
elif [[ ! -f "${TOOLS}/vendor/autoload.php" ]]; then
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
  if [[ "${LANGUAGE}" == ejs ]]; then
    suffix=.ejs
    bun scripts/benchmarks/ejs-uses.mjs "${TOOLS}/node_modules" "${root}" "${name}" > "${name}.log"
  elif [[ "${LANGUAGE}" == jinja ]]; then
    suffix=.j2,.jinja,.jinja2,.html,.xml,.txt
    "${TOOLS}/bin/python3" -I scripts/benchmarks/jinja-uses.py "${root}" "${name}" > "${name}.log"
  else
    suffix=.blade.php
    php scripts/benchmarks/blade-uses.php "${TOOLS}/vendor/autoload.php" "${root}" "${name}" > "${name}.log"
  fi
  SILPHSCOPE_DUMP_ROOT="${root}" SILPHSCOPE_DUMP_FILE="${name}.edges.tsv" \
    "${dumper}" resolve::tests::precision_tools::dump_edges --ignored --exact >/dev/null
  python3 -I scripts/benchmarks/score-templates.py "${name}.uses.tsv" "${name}.edges.tsv" "${suffix}" \
    "${name}.incorrect.tsv" "${name}.missed.tsv" lang,config
done
