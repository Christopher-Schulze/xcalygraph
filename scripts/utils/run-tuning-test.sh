#!/usr/bin/env bash
# Build the single tuning harness under the source lock, then isolate only the measurement.
# Usage: scripts/utils/run-tuning-test.sh EXACT_TEST
set -euo pipefail
(( $# == 1 )) || { echo "usage: run-tuning-test.sh EXACT_TEST" >&2; exit 2; }
cd "$(dirname "${BASH_SOURCE[0]}")/../.."
if ! bash scripts/utils/verification-lock.sh; then
  exec bash scripts/utils/guard-benchmark.sh bash scripts/utils/run-tuning-test.sh "$1"
fi
[[ ! -L .cache ]] || { echo "run-tuning-test.sh: cache must not be a symlink" >&2; exit 1; }
mkdir -p .cache
bash scripts/utils/check-build-space.sh --profile tuning
harness="$(CARGO_BUILD_WARNINGS=deny cargo test --profile tuning --locked --bin silphscope --quiet --no-run --message-format=json \
  | bash scripts/utils/cargo-artifact.sh --test --passthrough 3>&1 1>&2)"
home="$(mktemp -d "$PWD/.cache/tuning-test.XXXXXXXX")"
trap 'rm -r -- "${home:?}"' EXIT
HOME="${home}" bash scripts/utils/run-limited.sh 1500 60 "${harness}" --exact "$1" --quiet --ignored --nocapture
