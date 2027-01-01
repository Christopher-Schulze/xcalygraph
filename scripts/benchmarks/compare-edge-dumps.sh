#!/usr/bin/env bash
# Dump every resolved edge of the frozen corpora with the current source and report the difference
# to a baseline dump; the recall guard for extraction and resolver changes.
# Usage: scripts/benchmarks/compare-edge-dumps.sh ROOTS_TSV BASELINE_DIR OUTPUT_DIR
#   ROOTS_TSV: corpus, revision, source digest, root per line. OUTPUT_DIR must not exist; it receives
#   CORPUS.edges.tsv per corpus, delta.tsv (corpus, change, edge columns) and a summary on stdout.
#   An empty delta proves equal edge multisets. The exit code is 0 for any delta: the caller reviews.
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && /bin/pwd -P)"
readonly REPO_ROOT
if ! (( $# == 3 )) || ! [[ -f "$1" && -d "$2" && ! -e "$3" ]]; then
  echo "usage: compare-edge-dumps.sh ROOTS_TSV BASELINE_DIR NEW_OUTPUT_DIR" >&2
  exit 2
fi
readonly ROOTS="$1" BASELINE="$2" OUTPUT="$3"

cd "${REPO_ROOT}"
bash scripts/utils/check-build-space.sh
# Facts do not depend on the profile, so the test build of everyday work serves.
producer="$(cargo test --locked --no-run --bin silphscope --message-format=json 2>/dev/null |
  jq -r 'select(.reason == "compiler-artifact" and .target.name == "silphscope" and .executable != null
    and (.target.kind | index("bin")) and .profile.test) | .executable' | tail -n 1)"
[[ -x "${producer}" ]] || { echo "compare-edge-dumps.sh: no test binary" >&2; exit 1; }

mkdir -p "${OUTPUT}"
export producer OUTPUT
# A dump that never ends is stopped and fails the comparison.
# Two independent one-worker dumps share the local development budget.
workers=2
if [[ "${CARGO_BUILD_JOBS:-}" == 1 || "${RUST_TEST_THREADS:-}" == 1 ]]; then workers=1; fi
export RAYON_NUM_THREADS=1
# shellcheck disable=SC2016  # the inner shell expands its own arguments
cut -f1,4 "${ROOTS}" | xargs -P "${workers}" -L 1 bash -c '
  SILPHSCOPE_DUMP_ROOT="$1" SILPHSCOPE_DUMP_FILE="${OUTPUT}/$0.edges.tsv" \
    bash scripts/utils/run-limited.sh 4096 900 "${producer}" --ignored --exact resolve::tests::precision_tools::dump_edges >/dev/null 2>&1 ||
    { echo "compare-edge-dumps.sh: dump failed for $0" >&2; exit 255; }'

python3 -I - "${ROOTS}" "${BASELINE}" "${OUTPUT}" <<'PY'
import collections
import pathlib
import sys

roots, baseline, output = sys.argv[1], pathlib.Path(sys.argv[2]), pathlib.Path(sys.argv[3])
rows = []
identical = 0
corpora = [line.split("\t")[0] for line in open(roots, encoding="utf-8").read().splitlines()]


for corpus in corpora:
    filename = f"{corpus}.edges.tsv"
    original = (baseline / filename).read_text(encoding="utf-8")
    current = (output / filename).read_text(encoding="utf-8")
    if original == current:
        identical += 1
        continue
    before = collections.Counter(original.splitlines())
    after = collections.Counter(current.splitlines())
    removed, added = before - after, after - before
    if not removed and not added:
        identical += 1
        continue
    print(corpus, "removed", removed.total(), "added", added.total())
    for change, lines in (("removed", removed), ("added", added)):
        rows.extend([corpus, change, line] for line in sorted(lines.elements()))
with (output / "delta.tsv").open("x", encoding="utf-8", newline="") as handle:
    for corpus, change, line in rows:
        handle.write(f"{corpus}\t{change}\t{line}\n")
print(f"{identical} of {len(corpora)} corpora identical, {len(rows)} changed edges")
PY
