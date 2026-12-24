#!/usr/bin/env bash
# Measure call precision and recall for Dart against the resolved elements of the Dart analyzer.
# Usage: scripts/benchmarks/measure-dart-oracle.sh CORPUS_OR_DIRECTORY...
#   CORPUS: a name in .cache/edge-baseline/roots.tsv (shelf), or a directory with packages.
#   The sources are copied into the run directory, every package there gets its dependencies with
#   `dart pub get`, and all of them are analyzed together.
#   Output: .cache/dart-oracle/run.*/ with calls.tsv, methods.tsv, edges.tsv, incorrect.tsv and
#   missed.tsv per corpus; the summary goes to stdout.
# Requires: a Dart SDK, network access for its packages, python3 and Cargo for the edge dumper.
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && /bin/pwd -P)"
readonly REPO_ROOT
(( $# > 0 )) || { echo "usage: measure-dart-oracle.sh CORPUS_OR_DIRECTORY..." >&2; exit 2; }
command -v dart >/dev/null || { echo "measure-dart-oracle.sh: no Dart SDK" >&2; exit 1; }
cd "${REPO_ROOT}"
bash scripts/utils/check-build-space.sh

dumper="$(cargo test --locked --bins --no-run --message-format=json 2>/dev/null | python3 -I -c '
import json, sys
found = [item["executable"] for item in map(json.loads, sys.stdin)
         if item.get("executable") and item["target"]["name"] == "silphscope" and item["profile"]["test"]]
print(found[0] if len(found) == 1 else "")')"
[[ -x "${dumper}" ]] || { echo "measure-dart-oracle.sh: Cargo reported no test binary" >&2; exit 1; }

mkdir -p .cache/dart-oracle
WORK="$(mktemp -d "${REPO_ROOT}/.cache/dart-oracle/run.XXXXXXXX")"
readonly WORK
echo "evidence: ${WORK}" >&2
mkdir -p "${WORK}/oracle/bin"
printf 'name: oracle\npublish_to: none\nenvironment:\n  sdk: ^3.9.0\ndependencies:\n  analyzer: any\n' > "${WORK}/oracle/pubspec.yaml"
cp scripts/benchmarks/dart-calls.dart "${WORK}/oracle/bin/calls.dart"
(cd "${WORK}/oracle" && dart pub get) > "${WORK}/oracle.log" 2>&1 ||
  { echo "measure-dart-oracle.sh: the analyzer is not available, see ${WORK}/oracle.log" >&2; exit 1; }

for corpus in "$@"; do
  root="${corpus}"
  if [[ ! -d "${root}" ]]; then
    root="$(awk -F '\t' -v name="${corpus}" '$1 == name { print $4; exit }' .cache/edge-baseline/roots.tsv)"
  fi
  [[ -n "${root}" && -d "${root}" ]] || { echo "measure-dart-oracle.sh: unknown corpus ${corpus}" >&2; exit 1; }
  name="$(basename "${corpus}")"
  cp -R "${root}" "${WORK}/${name}"
  while IFS= read -r package; do
    (cd "$(dirname "${package}")" && dart pub get) >> "${WORK}/${name}.log" 2>&1 ||
      echo "${name}: no dependencies for $(dirname "${package#"${WORK}/${name}/"}")"
  done < <(find "${WORK}/${name}" -name pubspec.yaml -not -path '*/.dart_tool/*' | sort)
  (cd "${WORK}/oracle" && dart run bin/calls.dart "${WORK}/${name}" "${WORK}/${name}.calls.tsv" "${WORK}/${name}.methods.tsv")
  SILPHSCOPE_DUMP_ROOT="${root}" SILPHSCOPE_DUMP_FILE="${WORK}/${name}.edges.tsv" \
    "${dumper}" resolve::tests::precision_tools::dump_edges --ignored --exact >/dev/null
  python3 -I scripts/benchmarks/score-call-oracle.py "${WORK}" "${name}" .dart
done
