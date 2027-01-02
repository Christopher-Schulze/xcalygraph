#!/usr/bin/env bash
# Report grammar parse, query compile and query match time per language pack of a source tree,
# single-threaded in the tuning test build; development evidence only.
# Usage: scripts/benchmarks/measure-query-cost.sh [--patterns] ROOT
#   --patterns adds, per pattern, the match time saved by disabling it and its match count.
#   --extract TEST_BINARY LANGUAGE PASSES ROOT times complete extraction after preload.
#   Use the test executable from cargo test --release --locked --bin silphscope --no-run.
#   Subtract a zero-pass control from the macOS retired-instruction count.
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && printf '%s.' "$PWD")"
REPO_ROOT="${REPO_ROOT%.}"
readonly REPO_ROOT
if [[ "${1:-}" == "--extract" ]]; then
  if ! (( $# == 5 )) || ! [[ -x "$2" && "$4" =~ ^[0-9]+$ && -d "$5" ]]; then
    echo "usage: measure-query-cost.sh --extract TEST_BINARY LANGUAGE PASSES ROOT" >&2
    exit 2
  fi
  [[ ! -L "${REPO_ROOT}/.cache" ]] || { echo "measure-query-cost.sh: cache must not be a symlink" >&2; exit 1; }
  mkdir -p "${REPO_ROOT}/.cache"
  home="$(mktemp -d "${REPO_ROOT}/.cache/extraction-cost.XXXXXXXX")"
  export HOME="${home}"
  trap 'rm -r -- "${home:?}"' EXIT
  test_name=extract::query_cost::extraction_cost
  if ! "$2" --list --ignored --exact "${test_name}" | grep -Fx "${test_name}: test" >/dev/null; then
    echo "measure-query-cost.sh: missing extraction measurement in $2" >&2
    exit 1
  fi
  timer=(/usr/bin/time -p)
  if [[ "$(uname -s)" == Darwin ]]; then
    timer=(/usr/bin/time -l)
  fi
  SILPHSCOPE_COST_ROOT="$5" SILPHSCOPE_COST_LANGUAGE="$3" SILPHSCOPE_COST_PASSES="$4" \
    bash "${REPO_ROOT}/scripts/utils/run-limited.sh" 1500 60 "${timer[@]}" "$2" --ignored --exact "${test_name}" --nocapture
  exit
fi
if [[ "${1:-}" == "--patterns" ]]; then
  export SILPHSCOPE_COST_PATTERNS=1
  shift
fi
if ! (( $# == 1 )) || ! [[ -d "$1" ]]; then
  echo "usage: measure-query-cost.sh [--patterns] ROOT" >&2
  exit 2
fi

case "$1" in /*) root="$1" ;; *) root="$PWD/$1" ;; esac
SILPHSCOPE_COST_ROOT="${root}" bash "${REPO_ROOT}/scripts/utils/run-tuning-test.sh" extract::query_cost::query_cost |
  grep -v -e '^$' -e '^running ' -e '^test result' -e '^\.$'
