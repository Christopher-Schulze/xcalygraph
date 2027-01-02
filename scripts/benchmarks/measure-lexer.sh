#!/usr/bin/env bash
# Shared fast-lexer throughput over the sqlc Go corpus (TASK 227 development evidence).
# Usage: scripts/benchmarks/measure-lexer.sh
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && /bin/pwd -P)"
readonly REPO_ROOT

cd "${REPO_ROOT}"
if ! bash scripts/utils/verification-lock.sh; then
  exec bash scripts/utils/guard-benchmark.sh bash scripts/benchmarks/measure-lexer.sh
fi
bash scripts/utils/check-build-space.sh --profile release
harness="$(cargo test --release --locked --bins --quiet --no-run --message-format=json \
  | bash scripts/utils/cargo-artifact.sh --test --passthrough 3>&1 1>&2)"
[[ ! -L .cache ]] || { echo "measure-lexer.sh: cache must not be a symlink" >&2; exit 1; }
mkdir -p .cache
home="$(mktemp -d "${REPO_ROOT}/.cache/lexer.XXXXXXXX")"
trap 'rm -r -- "${home:?}"' EXIT
if ! output="$(HOME="${home}" "${harness}" lexer_throughput --quiet --ignored --nocapture 2>&1)" || ! grep '^lexer:' <<<"${output}"; then
  printf '%s\n' "${output}" >&2
  exit 1
fi
