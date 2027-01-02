#!/usr/bin/env bash
# Shared fast-lexer throughput over the sqlc Go corpus (TASK 227 development evidence).
# Usage: scripts/benchmarks/measure-lexer.sh
set -euo pipefail

cd "$(dirname "${BASH_SOURCE[0]}")/../.."
if ! output="$(bash scripts/utils/run-tuning-test.sh extract::fast::lexer::tests::lexer_throughput 2>&1)" ||
   ! grep '^lexer:' <<<"${output}"; then
  printf '%s\n' "${output}" >&2
  exit 1
fi
