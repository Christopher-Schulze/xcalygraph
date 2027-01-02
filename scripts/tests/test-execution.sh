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
# shellcheck source=/dev/null
source "${REPO_ROOT}/scripts/utils/gate-space.sh"
# Under pressure compile the unit harness separately so its incremental state
# can be freed before linking the application and the integration tests.
tuning_gib=0
if [[ -f "${REPO_ROOT}/.cache/instruction-baseline.tsv" ]] && /usr/bin/time -l true 2>&1 | grep 'instructions retired' >/dev/null; then
  tuning_gib=3
  if [[ -x "${CARGO_TARGET_DIR}/tuning/silphscope" && -d "${CARGO_TARGET_DIR}/tuning/incremental" ]]; then
    tuning_gib=1
  fi
fi
if [[ -z "${CI-}" ]] && ! gate_has_space 0 8; then
  echo "gate: insufficient space to start, need 5 GiB plus 3 GiB for the first builds" >&2
  exit 1
fi
# Keep the caller's normal priority. Never raise a stricter one-worker limit.
if [[ "${CARGO_BUILD_JOBS:-}" != 1 ]]; then export CARGO_BUILD_JOBS=2; fi
if [[ "${RUST_TEST_THREADS:-}" != 1 ]]; then export RUST_TEST_THREADS=2; fi
# Every step reports its processor and wall seconds: load that creeps in shows in the next run.
report="${work}/steps"
readonly report
step() {
  local name="$1" wall=${SECONDS}
  shift
  # The second line counts the finished children of this shell; a subshell would report its own.
  times > "${work}/before"
  "$@"
  times > "${work}/after"
  awk -v name="${name}" -v wall="$((SECONDS - wall))" '
    function seconds(text, part) { split(text, part, "m"); return part[1] * 60 + part[2] }
    FNR == 2 { used[NR == FNR] = seconds($1) + seconds($2) }
    END { printf "%-16s %5.0f CPU-s %5d s\n", name, used[0] - used[1], wall }
  ' "${work}/before" "${work}/after" >> "${report}"
}
trap '[[ ! -s "${report}" ]] || { echo "gate steps:"; cat "${report}"; }' EXIT
# CI and the check before a release leave out nothing that an earlier run proved or that another
# machine proves.
complete=0
[[ "${mode}" != all && -z "${CI-}" ]] || complete=1
readonly complete
(( ! complete )) || export SILPHSCOPE_PROVE_ALL=1
step format cargo fmt --all --check
check_feature_subset() {
  bash "${REPO_ROOT}/scripts/utils/check-build-space.sh" --profile debug
  cargo check --locked "$@" --bin silphscope
}
# Without any language every missing switch shows. Each further subset is one more reading of the
# whole crate; every push checks them in CI.
step "no languages" check_feature_subset --no-default-features
if (( complete )); then
  for language in bash javascript typescript; do
    step "only ${language}" check_feature_subset --no-default-features --features "lang-${language}"
  done
fi
bash "${REPO_ROOT}/scripts/utils/check-build-space.sh" --profile debug
step clippy cargo clippy --all-targets --locked --jobs 1 -- -D warnings
if [[ -z "${CI-}" ]] && ! gate_has_space 0; then
  reserve_gate_space "$((3 * 1024 * 1024))"
  bash "${REPO_ROOT}/scripts/utils/check-build-space.sh" --profile debug
  step "unit harness" cargo test --locked --bin silphscope --no-run --jobs 1
  reserve_gate_space "$((2 * 1024 * 1024))"
fi
bash "${REPO_ROOT}/scripts/utils/check-build-space.sh" --profile debug
# Two large test links at once can exceed the compiler job budget on macOS.
# Serialize preparation only. The test harness keeps its own thread count.
step "build tests" cargo test --locked --no-run --jobs 1
if [[ -z "${CI-}" ]]; then reserve_gate_space 0; fi
# Limit nested work only for correctness checks. Explicit worker-count tests
# configure their own pools and the performance commands keep their own controls.
export RAYON_NUM_THREADS=1
# A walk that never ends in one test must not take the machine down.
limited() { TMPDIR="${work}/temporary" bash "${REPO_ROOT}/scripts/utils/run-limited.sh" 4096 2400 "$@"; }
SILPHSCOPE_REUSE_STRESS="$((1 - complete))" step tests limited cargo test --locked --no-fail-fast
if [[ -d "${REPO_ROOT}/.cache/corpus-snapshots" ]]; then
  step "corpus samples" limited cargo test --locked --bin silphscope corpus_sample_matches_engine -- --ignored
else
  echo "test-execution.sh: no local corpus snapshots; corpus samples unchecked" >&2
fi
unset RAYON_NUM_THREADS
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
# Do not overlap the debug scaling check with the tuning build.
TMPDIR="${work}/temporary" step scaling bash "${REPO_ROOT}/scripts/benchmarks/check-scaling.sh" "${binary}"
if [[ ! -f "${REPO_ROOT}/.cache/instruction-baseline.tsv" ]]; then
  echo "check-instructions.sh: no local baseline; instructions unchecked" >&2
elif (( tuning_gib == 0 )); then
  echo "check-instructions.sh: no retired-instruction count; instructions unchecked" >&2
else
  if [[ -z "${CI-}" ]]; then
    reserve_gate_space "$((tuning_gib * 1024 * 1024))" tuning
  fi
  bash "${REPO_ROOT}/scripts/utils/check-build-space.sh" --profile tuning
  tuning_build() {
    cargo build --profile tuning --locked --bin silphscope --message-format=json \
      > "${work}/tuning-build.jsonl"
  }
  step "tuning build" tuning_build
  instruction_binary="$(python3 -I - "${work}/tuning-build.jsonl" <<'PYTHON'
import json
import sys

artifacts = [json.loads(line) for line in open(sys.argv[1])]
executables = [item["executable"] for item in artifacts
               if item.get("reason") == "compiler-artifact"
               and item["target"]["name"] == "silphscope"
               and "bin" in item["target"]["kind"] and item.get("executable")]
if len(executables) != 1:
    raise SystemExit("test.sh: Cargo did not report exactly one tuning silphscope binary")
print(executables[0])
PYTHON
)"
  TMPDIR="${work}/temporary" step instructions bash "${REPO_ROOT}/scripts/benchmarks/check-instructions.sh" "${instruction_binary}"
fi
[[ "${mode}" == all ]] || exit 0
export TMPDIR="${work}/temporary"
# One script at a time. Continue after a failure so every regression reports.
regressions="$(cat <<'LIST'
refresh-sequences binary
performance-benchmark-corpora binary
verification-source
compare-binaries binary
evaluation-labels binary
publication-paths
release-provenance
checkout-root
prune-cache
run-limited
instruction-guard
invalidated-build binary
edge-oracle
precision-review
agent-benchmark-safety binary
agent-benchmark-questions
benchmark-inputs
benchmark-input-paths
benchmark-output-writer binary
performance-measurement-paths
performance-source-paths binary
evaluation-relative-corpus
build-space
hyperfine-args
cargo-artifact
verification-target
verification-inputs
guard-benchmark
depth-comparison-provenance
benchmark-checkout-root
publication-scans
publication-blobs
release-licenses
cache-producers binary
corpus-snapshots binary
LIST
)"
if [[ -f "${REPO_ROOT}/.cache/edge-baseline/roots.tsv" ]]; then
  regressions="refresh-corpora binary"$'\n'"${regressions}"
else
  echo "test-execution.sh: no local corpus baseline; corpus refreshes unchecked" >&2
fi
export REPO_ROOT binary work
# shellcheck disable=SC2016  # the inner shell expands its own arguments
xargs -L 1 bash -c '
  log="${work}/$0.log"
  arguments=()
  [[ "${1-}" != binary ]] || arguments+=("${binary}")
  if bash "${REPO_ROOT}/scripts/tests/test-$0.sh" ${arguments[@]+"${arguments[@]}"} > "${log}" 2>&1; then
    echo "test-$0.sh: passed"
  else
    { echo "test-$0.sh: FAILED"; cat "${log}"; } >&2
    exit 1
  fi' <<< "${regressions}"
