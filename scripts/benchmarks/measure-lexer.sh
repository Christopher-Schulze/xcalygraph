#!/usr/bin/env bash
# Shared fast-lexer throughput over the sqlc Go corpus (TASK 227 development evidence).
# Usage: scripts/benchmarks/measure-lexer.sh
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && /bin/pwd -P)"
readonly REPO_ROOT

cd "${REPO_ROOT}"
cargo test --release --locked --quiet lexer_throughput -- --ignored --nocapture 2>&1 |
    grep -e '^lexer:'
