#!/usr/bin/env bash
# Measure call precision and recall for Lua against the functions that really run.
# Usage: scripts/benchmarks/measure-lua-oracle.sh CORPUS_OR_DIRECTORY...
#   CORPUS: a name in .cache/edge-baseline/roots.tsv (penlight), or a directory. Every program in
#   `test` and `tests` runs with a tracer (`lua-calls.lua`), files of `spec` through busted. Only
#   lines that run are judged; the others count as unknown.
#   Output: .cache/lua-oracle/run.*/ with calls.tsv, methods.tsv, edges.tsv, incorrect.tsv and
#   missed.tsv per corpus; the summary goes to stdout.
# Requires: Lua, luarocks and network access for LuaFileSystem and busted, python3 and Cargo for the
#   edge dumper.
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && /bin/pwd -P)"
readonly REPO_ROOT
(( $# > 0 )) || { echo "usage: measure-lua-oracle.sh CORPUS_OR_DIRECTORY..." >&2; exit 2; }
[[ -n "$(command -v lua)" && -n "$(command -v luarocks)" ]] || { echo "measure-lua-oracle.sh: Lua and luarocks are required" >&2; exit 1; }
cd "${REPO_ROOT}"
bash scripts/utils/check-build-space.sh

dumper="$(cargo test --locked --bins --no-run --message-format=json 2>/dev/null | python3 -I -c '
import json, sys
found = [item["executable"] for item in map(json.loads, sys.stdin)
         if item.get("executable") and item["target"]["name"] == "silphscope" and item["profile"]["test"]]
print(found[0] if len(found) == 1 else "")')"
[[ -x "${dumper}" ]] || { echo "measure-lua-oracle.sh: Cargo reported no test binary" >&2; exit 1; }

mkdir -p .cache/lua-oracle
WORK="$(mktemp -d "${REPO_ROOT}/.cache/lua-oracle/run.XXXXXXXX")"
readonly WORK
echo "evidence: ${WORK}" >&2
for rock in luafilesystem busted; do
  luarocks --tree "${WORK}/rocks" install "${rock}" >> "${WORK}/rocks.log" 2>&1 || echo "measure-lua-oracle.sh: no ${rock}, see ${WORK}/rocks.log" >&2
done
eval "$(luarocks --tree "${WORK}/rocks" path)"
readonly ROCKS_PATH="${LUA_PATH}"

for corpus in "$@"; do
  root="${corpus}"
  if [[ ! -d "${root}" ]]; then
    root="$(awk -F '\t' -v name="${corpus}" '$1 == name { print $4; exit }' .cache/edge-baseline/roots.tsv)"
  fi
  [[ -n "${root}" && -d "${root}" ]] || { echo "measure-lua-oracle.sh: unknown corpus ${corpus}" >&2; exit 1; }
  name="$(basename "${corpus}")"
  copy="${WORK}/${name}"
  cp -R "${root}" "${copy}"
  : > "${WORK}/${name}.calls.tsv"
  : > "${WORK}/${name}.methods.tsv"
  export CALL_ROOT="${copy}" CALLS="${WORK}/${name}.calls.tsv"
  export LUA_PATH="${copy}/?.lua;${copy}/?/init.lua;${copy}/lua/?.lua;${copy}/lua/?/init.lua;${copy}/src/?.lua;${copy}/src/?/init.lua;${copy}/tests/?.lua;${ROCKS_PATH}"
  trace="dofile('${REPO_ROOT}/scripts/benchmarks/lua-calls.lua')"
  # Failing tests do not matter, their calls are real.
  while IFS= read -r program; do
    (cd "${copy}" && lua -e "${trace}" "${program}") >> "${WORK}/${name}.log" 2>&1 < /dev/null || true
  done < <(cd "${copy}" && find test tests -maxdepth 1 -name '*.lua' 2>/dev/null | sort)
  if [[ -d "${copy}/spec" && -x "${WORK}/rocks/bin/busted" ]]; then
    while IFS= read -r program; do
      (cd "${copy}" && lua -e "${trace}" -e 'require("busted.runner")({ standalone = false })' "${program}") >> "${WORK}/${name}.log" 2>&1 < /dev/null || true
    done < <(cd "${copy}" && find spec -name '*_spec.lua' | sort)
  fi
  sort -u -o "${CALLS}" "${CALLS}"
  [[ -s "${CALLS}" ]] || { echo "measure-lua-oracle.sh: no calls in ${corpus}, see ${WORK}/${name}.log" >&2; exit 1; }
  SILPHSCOPE_DUMP_ROOT="${root}" SILPHSCOPE_DUMP_FILE="${WORK}/${name}.edges.tsv" \
    "${dumper}" resolve::tests::precision_tools::dump_edges --ignored --exact >/dev/null
  python3 -I scripts/benchmarks/score-call-oracle.py "${WORK}" "${name}" .lua
done
