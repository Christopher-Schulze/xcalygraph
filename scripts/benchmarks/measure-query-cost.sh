#!/usr/bin/env bash
# Report grammar parse, query compile and query match time per language pack of a source tree,
# single-threaded in a release test build; development evidence only.
# Usage: scripts/benchmarks/measure-query-cost.sh [--patterns] ROOT
#   --patterns adds, per pattern, the match time saved by disabling it and its match count.
#   --extract TEST_BINARY LANGUAGE PASSES ROOT times complete extraction after preload.
#   Use the test executable from cargo test --release --locked --bin silphscope --no-run.
#   Subtract a zero-pass control from the macOS retired-instruction count.
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && /bin/pwd -P)"
readonly REPO_ROOT
if [[ "${1:-}" == "--extract" ]]; then
  if ! (( $# == 5 )) || ! [[ -x "$2" && "$4" =~ ^[0-9]+$ && -d "$5" ]]; then
    echo "usage: measure-query-cost.sh --extract TEST_BINARY LANGUAGE PASSES ROOT" >&2
    exit 2
  fi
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
    "${timer[@]}" "$2" --ignored --exact "${test_name}" --nocapture
  exit
fi
patterns=()
if [[ "${1:-}" == "--patterns" ]]; then
  patterns=(SILPHSCOPE_COST_PATTERNS=1)
  shift
fi
if ! (( $# == 1 )) || ! [[ -d "$1" ]]; then
  echo "usage: measure-query-cost.sh [--patterns] ROOT" >&2
  exit 2
fi

cd "${REPO_ROOT}"
env "${patterns[@]}" SILPHSCOPE_COST_ROOT="$1" \
  cargo test --release --locked --quiet --bin silphscope extract::query_cost::query_cost -- --exact --ignored --nocapture |
  grep -v -e '^$' -e '^running ' -e '^test result' -e '^\.$'
