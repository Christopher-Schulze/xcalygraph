#!/usr/bin/env bash
# Measure the relations of Razor and XAML files against the Razor compiler, Roslyn and the XAML rules.
# Usage: scripts/benchmarks/measure-markup-oracle.sh razor|xaml CORPUS_OR_DIRECTORY...
#   CORPUS: a name in .cache/edge-baseline/roots.tsv (eshoponweb for Razor,
#   windows-appsample-customers-orders-database for XAML). `markup-uses` compiles every project in
#   memory without packages and lists what its markup means; `score-markup.py` compares the relations.
#   Output: .cache/markup-oracle/run.*/ with NAME.uses.tsv, NAME.declarations.tsv, NAME.edges.tsv,
#   NAME.incorrect.tsv, NAME.missed.tsv and NAME.members.txt; the summary goes to stdout.
# Requires: a .NET SDK (DOTNET_ROOT, or Homebrew dotnet), python3 and Cargo for the edge dumper.
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && /bin/pwd -P)"
readonly REPO_ROOT
if (( $# < 2 )) || [[ "$1" != razor && "$1" != xaml ]]; then
  echo "usage: measure-markup-oracle.sh razor|xaml CORPUS_OR_DIRECTORY..." >&2
  exit 2
fi
readonly LANGUAGE="$1"
if [[ "${DOTNET_PROCESSOR_COUNT:-}" != 1 ]]; then export DOTNET_PROCESSOR_COUNT=2; fi
shift
sdk="${DOTNET_ROOT:-/opt/homebrew/opt/dotnet/libexec}"
[[ -x "${sdk}/dotnet" ]] || { echo "measure-markup-oracle.sh: no .NET SDK (set DOTNET_ROOT)" >&2; exit 1; }
framework="$("${sdk}/dotnet" --version | cut -d. -f1).0"
packs="$(find -L "${sdk}/packs" -type d -path "*.Ref/*/ref/net${framework}" | paste -sd: -)"
export DOTNET_ROOT="${sdk}" DOTNET_CLI_TELEMETRY_OPTOUT=1 DOTNET_NOLOGO=1 DOTNET_CLI_HOME="${REPO_ROOT}/.cache/markup-oracle/home"
cd "${REPO_ROOT}"
bash scripts/utils/check-build-space.sh

dumper="$(cargo test --locked --bins --no-run --message-format=json 2>/dev/null | python3 -I -c '
import json, sys
found = [item["executable"] for item in map(json.loads, sys.stdin)
         if item.get("executable") and item["target"]["name"] == "silphscope" and item["profile"]["test"]]
print(found[0] if len(found) == 1 else "")')"
[[ -x "${dumper}" ]] || { echo "measure-markup-oracle.sh: Cargo reported no test binary" >&2; exit 1; }

cargo build --locked --quiet
mkdir -p .cache/markup-oracle
WORK="$(mktemp -d "${REPO_ROOT}/.cache/markup-oracle/run.XXXXXXXX")"
readonly WORK
echo "evidence: ${WORK}" >&2
cp -R scripts/benchmarks/markup-uses "${WORK}/reader"
if ! "${sdk}/dotnet" build "${WORK}/reader" -c Release -o "${WORK}/reader/out" -nodeReuse:false -p:UseSharedCompilation=false > "${WORK}/build.log" 2>&1; then
  echo "measure-markup-oracle.sh: the reader does not build, see ${WORK}/build.log" >&2
  exit 1
fi

for corpus in "$@"; do
  root="${corpus}"
  if [[ ! -d "${root}" ]]; then
    root="$(awk -F '\t' -v name="${corpus}" '$1 == name { print $4; exit }' .cache/edge-baseline/roots.tsv)"
  fi
  [[ -n "${root}" && -d "${root}" ]] || { echo "measure-markup-oracle.sh: unknown corpus ${corpus}" >&2; exit 1; }
  root="$(cd "${root}" && /bin/pwd -P)"
  name="${WORK}/$(basename "${corpus}")"
  echo "${corpus}"
  "${sdk}/dotnet" "${WORK}/reader/out/markup-uses.dll" "${root}" "${name}.uses.tsv" "${name}.declarations.tsv" "${packs}"
  SILPHSCOPE_DUMP_ROOT="${root}" SILPHSCOPE_DUMP_FILE="${name}.edges.tsv" \
    "${dumper}" resolve::tests::precision_tools::dump_edges --ignored --exact >/dev/null
  python3 -I scripts/benchmarks/score-markup.py "${LANGUAGE}" "${name}.uses.tsv" "${name}.edges.tsv" "${name}.incorrect.tsv" "${name}.missed.tsv"
  SILPHSCOPE_INDEX_DIR="${WORK}/index" python3 -I scripts/benchmarks/score-markup-members.py target/debug/silphscope \
    "${root}" "${name}.uses.tsv" "${LANGUAGE}" > "${name}.members.txt"
  grep '^members' "${name}.members.txt"
done
rm -rf -- "${WORK}/reader" "${WORK}/index"
