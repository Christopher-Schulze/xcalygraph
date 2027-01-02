#!/usr/bin/env bash
# Report allocations and time per pipeline stage with the tuning profile, development evidence
# only, the product binary has no counting allocator.
# Usage: scripts/benchmarks/measure-allocations.sh [--times] ROOT
#   --times builds without the counting allocator, whose contention distorts parallel stages: the
#   milliseconds are comparable, the other columns are zero.
# Output, one tab-separated line per stage and a total: stage, allocations, megabytes allocated,
# live megabytes at the stage end, peak live megabytes during the stage, milliseconds.
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && printf '%s.' "$PWD")"
REPO_ROOT="${REPO_ROOT%.}"
readonly REPO_ROOT
features=alloc-stats
if [[ "${1:-}" == "--times" ]]; then
  features=stage-stats
  shift
fi
if ! (( $# == 1 )) || ! [[ -d "$1" ]]; then
  echo "usage: measure-allocations.sh [--times] ROOT" >&2
  exit 2
fi

case "$1" in /*) root="$1" ;; *) root="$PWD/$1" ;; esac
cd "${REPO_ROOT}"
if ! bash scripts/utils/verification-lock.sh; then
  set -- "${root}"
  if [[ "${features}" == stage-stats ]]; then set -- --times "${root}"; fi
  exec bash scripts/utils/guard-benchmark.sh bash scripts/benchmarks/measure-allocations.sh "$@"
fi
[[ ! -L .cache ]] || { echo "measure-allocations.sh: cache must not be a symlink" >&2; exit 1; }
mkdir -p .cache
bash scripts/utils/check-build-space.sh --profile tuning
binary="$(CARGO_BUILD_WARNINGS=deny cargo build --profile tuning --locked --bin silphscope \
  --quiet --features "${features}" --message-format=json | bash scripts/utils/cargo-artifact.sh)"
work="$(mktemp -d "${REPO_ROOT}/.cache/alloc-stats.XXXXXXXX")"
trap 'rm -r -- "${work:?}"' EXIT

stages="$(HOME="${work}" SILPHSCOPE_INDEX_DIR="${work}/index" bash scripts/utils/run-limited.sh 1500 60 \
  "${binary}" index -C "${root}" 2>&1 >/dev/null)" || {
    status=$?
    printf '%s\n' "${stages}" >&2
    exit "${status}"
  }
awk -F '\t' -v OFS='\t' '
    $1 == "alloc-stats" {
      stages++
      count += $3; bytes += $4; time += $7; if ($6 > peak) peak = $6
      print $2, $3, int($4 / 1048576), int($5 / 1048576), int($6 / 1048576), $7
    }
    END {
      if (!stages) {
        print "measure-allocations.sh: no stage measurements" > "/dev/stderr"
        exit 1
      }
      print "total", count, int(bytes / 1048576), "", int(peak / 1048576), time
    }' <<< "${stages}"
