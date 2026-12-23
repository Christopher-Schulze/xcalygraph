#!/usr/bin/env bash
# Run the gate checks inside the owned, content-guarded verification target.
# Usage: scripts/tests/test-execution.sh WORK_DIRECTORY product|all
set -euo pipefail
if ! (( $# == 2 )) || ! [[ "$2" == product || "$2" == all ]]; then
  echo "usage: test-execution.sh WORK_DIRECTORY product|all" >&2
  exit 2
fi
readonly work="$1" mode="$2"
REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && printf '%s.' "$PWD")"
REPO_ROOT="${REPO_ROOT%.}"
readonly REPO_ROOT
cd "${REPO_ROOT}"
# Debug steps compile only what changed since the last gate.
export CARGO_INCREMENTAL=1
cargo fmt --all --check
check_feature_subset() {
  bash "${REPO_ROOT}/scripts/utils/check-build-space.sh" --profile debug
  RUSTFLAGS="-Dwarnings" cargo check --locked "$@" --bin silphscope
}
check_feature_subset --no-default-features
check_feature_subset --no-default-features --features lang-bash
check_feature_subset --no-default-features --features lang-javascript
check_feature_subset --no-default-features --features lang-typescript
bash "${REPO_ROOT}/scripts/utils/check-build-space.sh" --profile debug
cargo clippy --all-targets --locked -- -D warnings
bash "${REPO_ROOT}/scripts/utils/check-build-space.sh" --profile debug
cargo test --locked --no-fail-fast
if [[ -d "${REPO_ROOT}/.cache/corpus-snapshots" ]]; then
  cargo test --locked --bin silphscope corpus_sample_matches_engine -- --ignored
else
  echo "test-execution.sh: no local corpus snapshots; corpus samples unchecked" >&2
fi
bash "${REPO_ROOT}/scripts/utils/check-build-space.sh" --profile debug
cargo build --locked --bin silphscope --message-format=json > "${work}/build.jsonl"
binary="$(python3 -I - "${work}/build.jsonl" <<'PYTHON'
import json
import sys

artifacts = [json.loads(line) for line in open(sys.argv[1])]
executables = [item["executable"] for item in artifacts
               if item.get("reason") == "compiler-artifact"
               and item["target"]["name"] == "silphscope"
               and "bin" in item["target"]["kind"] and item.get("executable")]
if len(executables) != 1:
    raise SystemExit("test.sh: Cargo did not report exactly one silphscope binary")
print(executables[0])
PYTHON
)"
if [[ ! -f "${REPO_ROOT}/.cache/instruction-baseline.tsv" ]]; then
  echo "check-instructions.sh: no local baseline; instructions unchecked" >&2
elif ! /usr/bin/time -l true 2>&1 | grep 'instructions retired' >/dev/null; then
  echo "check-instructions.sh: no retired-instruction count; instructions unchecked" >&2
else
  bash "${REPO_ROOT}/scripts/utils/check-build-space.sh" --profile release
  CARGO_INCREMENTAL=0 CARGO_PROFILE_RELEASE_LTO=off CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16 \
    RUSTFLAGS="-Dwarnings" cargo build --release --locked --bin silphscope --message-format=json \
    > "${work}/release-build.jsonl"
  instruction_binary="$(python3 -I - "${work}/release-build.jsonl" <<'PYTHON'
import json
import sys

artifacts = [json.loads(line) for line in open(sys.argv[1])]
executables = [item["executable"] for item in artifacts
               if item.get("reason") == "compiler-artifact"
               and item["target"]["name"] == "silphscope"
               and "bin" in item["target"]["kind"] and item.get("executable")]
if len(executables) != 1:
    raise SystemExit("test.sh: Cargo did not report exactly one release silphscope binary")
print(executables[0])
PYTHON
)"
  bash "${REPO_ROOT}/scripts/benchmarks/check-instructions.sh" "${instruction_binary}"
fi
bash "${REPO_ROOT}/scripts/benchmarks/check-scaling.sh" "${binary}"
[[ "${mode}" == all ]] || exit 0
bash "${REPO_ROOT}/scripts/tests/test-prune-cache.sh"
bash "${REPO_ROOT}/scripts/tests/test-instruction-guard.sh"
bash "${REPO_ROOT}/scripts/tests/test-compare-binaries.sh" "${binary}"
bash "${REPO_ROOT}/scripts/tests/test-invalidated-build.sh" "${binary}"
bash "${REPO_ROOT}/scripts/tests/test-edge-oracle.sh"
bash "${REPO_ROOT}/scripts/tests/test-precision-review.sh"
bash "${REPO_ROOT}/scripts/tests/test-agent-benchmark-safety.sh" "${binary}"
bash "${REPO_ROOT}/scripts/tests/test-agent-benchmark-questions.sh"
bash "${REPO_ROOT}/scripts/tests/test-benchmark-inputs.sh"
bash "${REPO_ROOT}/scripts/tests/test-benchmark-input-paths.sh"
bash "${REPO_ROOT}/scripts/tests/test-performance-benchmark-corpora.sh" "${binary}"
bash "${REPO_ROOT}/scripts/tests/test-benchmark-output-writer.sh" "${binary}"
bash "${REPO_ROOT}/scripts/tests/test-performance-measurement-paths.sh"
bash "${REPO_ROOT}/scripts/tests/test-performance-source-paths.sh" "${binary}"
bash "${REPO_ROOT}/scripts/tests/test-evaluation-relative-corpus.sh"
bash "${REPO_ROOT}/scripts/tests/test-build-space.sh"
bash "${REPO_ROOT}/scripts/tests/test-hyperfine-args.sh"
bash "${REPO_ROOT}/scripts/tests/test-cargo-artifact.sh"
bash "${REPO_ROOT}/scripts/tests/test-verification-target.sh"
bash "${REPO_ROOT}/scripts/tests/test-verification-source.sh"
bash "${REPO_ROOT}/scripts/tests/test-verification-inputs.sh"
bash "${REPO_ROOT}/scripts/tests/test-guard-benchmark.sh"
bash "${REPO_ROOT}/scripts/tests/test-depth-comparison-provenance.sh"
bash "${REPO_ROOT}/scripts/tests/test-checkout-root.sh"
bash "${REPO_ROOT}/scripts/tests/test-benchmark-checkout-root.sh"
bash "${REPO_ROOT}/scripts/tests/test-publication-paths.sh"
bash "${REPO_ROOT}/scripts/tests/test-publication-scans.sh"
bash "${REPO_ROOT}/scripts/tests/test-publication-blobs.sh"
bash "${REPO_ROOT}/scripts/tests/test-release-provenance.sh"
bash "${REPO_ROOT}/scripts/tests/test-release-licenses.sh"
bash "${REPO_ROOT}/scripts/tests/test-cache-producers.sh" "${binary}"
bash "${REPO_ROOT}/scripts/tests/test-refresh-sequences.sh" "${binary}"
if [[ -f "${REPO_ROOT}/.cache/edge-baseline/roots.tsv" ]]; then
  bash "${REPO_ROOT}/scripts/tests/test-refresh-corpora.sh" "${binary}"
else
  echo "test-execution.sh: no local corpus baseline; corpus refreshes unchecked" >&2
fi
bash "${REPO_ROOT}/scripts/tests/test-corpus-snapshots.sh" "${binary}"
bash "${REPO_ROOT}/scripts/tests/test-evaluation-labels.sh" "${binary}"
