#!/usr/bin/env bash
# Measure call precision and recall for PHP against the types of PHPStan.
# Usage: scripts/benchmarks/measure-php-oracle.sh CORPUS_OR_DIRECTORY...
#   CORPUS: a name in .cache/edge-baseline/roots.tsv (slim, laravel.io), or a directory with a
#   composer.json. The sources are copied, get their dependencies from Composer without running
#   any of their scripts, and are analyzed by a rule that writes the calls (`php-calls.php`).
#   Output: .cache/php-oracle/run.*/ with calls.tsv, methods.tsv, edges.tsv, incorrect.tsv and
#   missed.tsv per corpus; the summary goes to stdout.
# Requires: PHP with Composer, network access for packages, python3 and Cargo for the edge dumper.
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && /bin/pwd -P)"
readonly REPO_ROOT
(( $# > 0 )) || { echo "usage: measure-php-oracle.sh CORPUS_OR_DIRECTORY..." >&2; exit 2; }
command -v composer >/dev/null || { echo "measure-php-oracle.sh: no Composer" >&2; exit 1; }
cd "${REPO_ROOT}"
bash scripts/utils/check-build-space.sh

dumper="$(cargo test --locked --bins --no-run --message-format=json 2>/dev/null | python3 -I -c '
import json, sys
found = [item["executable"] for item in map(json.loads, sys.stdin)
         if item.get("executable") and item["target"]["name"] == "silphscope" and item["profile"]["test"]]
print(found[0] if len(found) == 1 else "")')"
[[ -x "${dumper}" ]] || { echo "measure-php-oracle.sh: Cargo reported no test binary" >&2; exit 1; }

mkdir -p .cache/php-oracle
WORK="$(mktemp -d "${REPO_ROOT}/.cache/php-oracle/run.XXXXXXXX")"
readonly WORK
echo "evidence: ${WORK}" >&2
export COMPOSER_HOME="${WORK}/composer"
mkdir -p "${WORK}/phpstan"
(cd "${WORK}/phpstan" && composer require --no-interaction --no-scripts --no-plugins phpstan/phpstan:^2) > "${WORK}/phpstan.log" 2>&1 ||
  { echo "measure-php-oracle.sh: PHPStan is not available, see ${WORK}/phpstan.log" >&2; exit 1; }

for corpus in "$@"; do
  root="${corpus}"
  if [[ ! -d "${root}" ]]; then
    root="$(awk -F '\t' -v name="${corpus}" '$1 == name { print $4; exit }' .cache/edge-baseline/roots.tsv)"
  fi
  [[ -n "${root}" && -d "${root}" ]] || { echo "measure-php-oracle.sh: unknown corpus ${corpus}" >&2; exit 1; }
  name="$(basename "${corpus}")"
  cp -R "${root}" "${WORK}/${name}"
  (cd "${WORK}/${name}" && composer install --no-interaction --no-scripts --no-plugins --ignore-platform-reqs --no-security-blocking) > "${WORK}/${name}.log" 2>&1 ||
    { echo "measure-php-oracle.sh: no packages for ${corpus}, see ${WORK}/${name}.log" >&2; exit 1; }
  cat > "${WORK}/${name}.neon" <<NEON
parameters:
  customRulesetUsed: true
  paths: [${WORK}/${name}]
  excludePaths:
    analyse: [${WORK}/${name}/vendor]
  bootstrapFiles: [${WORK}/${name}/vendor/autoload.php]
  tmpDir: ${WORK}/${name}.tmp
services:
  - class: CallTable
    tags: [phpstan.rules.rule]
NEON
  : > "${WORK}/${name}.calls.tsv"
  : > "${WORK}/${name}.methods.tsv"
  # One process and no result cache: every file passes the rule once.
  CALL_ROOT="${WORK}/${name}" CALLS="${WORK}/${name}.calls.tsv" METHODS="${WORK}/${name}.methods.tsv" \
    php -d memory_limit=3G "${WORK}/phpstan/vendor/bin/phpstan" analyse --debug --no-progress \
      -a "${REPO_ROOT}/scripts/benchmarks/php-calls.php" -c "${WORK}/${name}.neon" >> "${WORK}/${name}.log" 2>&1 || true
  [[ -s "${WORK}/${name}.calls.tsv" ]] || { echo "measure-php-oracle.sh: no calls in ${corpus}, see ${WORK}/${name}.log" >&2; exit 1; }
  sort -u -o "${WORK}/${name}.calls.tsv" "${WORK}/${name}.calls.tsv"
  sort -u -o "${WORK}/${name}.methods.tsv" "${WORK}/${name}.methods.tsv"
  SILPHSCOPE_DUMP_ROOT="${root}" SILPHSCOPE_DUMP_FILE="${WORK}/${name}.edges.tsv" \
    "${dumper}" resolve::tests::precision_tools::dump_edges --ignored --exact >/dev/null
  python3 -I scripts/benchmarks/score-call-oracle.py "${WORK}" "${name}" .php
done
