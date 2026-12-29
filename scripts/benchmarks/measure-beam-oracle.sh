#!/usr/bin/env bash
# Measure call precision and recall for Erlang and Elixir against what their compilers bind.
# Usage: scripts/benchmarks/measure-beam-oracle.sh CORPUS_OR_DIRECTORY...
#   CORPUS: a name in .cache/edge-baseline/roots.tsv (cowboy, plug), or a directory. With a mix.exs
#   the project is compiled with its tests and a tracer; without one every `.erl` file is read with
#   the preprocessor and parser of OTP, the dependencies of `rebar.config` are fetched for headers.
#   Output: .cache/beam-oracle/run.*/ with calls.tsv, methods.tsv, compiled.tsv, edges.tsv,
#   incorrect.tsv and missed.tsv per corpus; the summary goes to stdout.
# Requires: Elixir with mix, network access for dependencies, python3 and Cargo for the edge dumper.
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && /bin/pwd -P)"
readonly REPO_ROOT
(( $# > 0 )) || { echo "usage: measure-beam-oracle.sh CORPUS_OR_DIRECTORY..." >&2; exit 2; }
command -v mix >/dev/null || { echo "measure-beam-oracle.sh: no Elixir" >&2; exit 1; }
cd "${REPO_ROOT}"
bash scripts/utils/check-build-space.sh

dumper="$(cargo test --locked --bins --no-run --message-format=json 2>/dev/null | python3 -I -c '
import json, sys
found = [item["executable"] for item in map(json.loads, sys.stdin)
         if item.get("executable") and item["target"]["name"] == "silphscope" and item["profile"]["test"]]
print(found[0] if len(found) == 1 else "")')"
[[ -x "${dumper}" ]] || { echo "measure-beam-oracle.sh: Cargo reported no test binary" >&2; exit 1; }

mkdir -p .cache/beam-oracle
WORK="$(mktemp -d "${REPO_ROOT}/.cache/beam-oracle/run.XXXXXXXX")"
readonly WORK
echo "evidence: ${WORK}" >&2
export MIX_HOME="${WORK}/mix" HEX_HOME="${WORK}/hex" MIX_ENV=test
# Earlier flags set the default without overriding a smaller explicit scheduler count.
export ERL_AFLAGS="+S 2:2 ${ERL_AFLAGS:-}"

for corpus in "$@"; do
  root="${corpus}"
  if [[ ! -d "${root}" ]]; then
    root="$(awk -F '\t' -v name="${corpus}" '$1 == name { print $4; exit }' .cache/edge-baseline/roots.tsv)"
  fi
  [[ -n "${root}" && -d "${root}" ]] || { echo "measure-beam-oracle.sh: unknown corpus ${corpus}" >&2; exit 1; }
  name="$(basename "${corpus}")"
  cp -R "${root}" "${WORK}/${name}"
  if [[ -f "${WORK}/${name}/mix.exs" ]]; then
    (cd "${WORK}/${name}" && mix local.hex --force && mix local.rebar --force && mix deps.get && mix deps.compile) > "${WORK}/${name}.log" 2>&1 ||
      { echo "measure-beam-oracle.sh: no dependencies for ${corpus}, see ${WORK}/${name}.log" >&2; exit 1; }
    # Failing tests do not matter, their files are compiled.
    (cd "${WORK}/${name}" && CALL_ROOT="${WORK}/${name}" CALLS="${WORK}/${name}.calls.tsv" METHODS="${WORK}/${name}.methods.tsv" COMPILED="${WORK}/${name}.compiled.tsv" \
      elixir -r "${REPO_ROOT}/scripts/benchmarks/elixir-calls.exs" -S mix test --force) >> "${WORK}/${name}.log" 2>&1 || true
  else
    mkdir -p "${WORK}/${name}.libs"
    if [[ -f "${WORK}/${name}/rebar.config" ]]; then
      { grep -oE '\{[a-z_]+, *"[^"]*", *\{git, *"https://[^"]+", *\{tag, *"[^"]+"' "${WORK}/${name}/rebar.config" || true; } |
        sed -E 's/^\{([a-z_]+),.*git, *"([^"]+)", *\{tag, *"([^"]+)".*/\1 \2 \3/' |
        while read -r dependency url tag; do
          git clone -q --depth 1 --branch "${tag}" "${url}" "${WORK}/${name}.libs/${dependency}" 2>> "${WORK}/${name}.log" ||
            echo "${name}: no ${dependency}"
        done
    fi
    ERL_LIBS="${WORK}/${name}.libs" escript scripts/benchmarks/erlang-calls.erl "${WORK}/${name}" "${WORK}/${name}.calls.tsv" "${WORK}/${name}.methods.tsv" "${WORK}/${name}.compiled.tsv"
  fi
  [[ -s "${WORK}/${name}.calls.tsv" ]] || { echo "measure-beam-oracle.sh: no calls in ${corpus}, see ${WORK}/${name}.log" >&2; exit 1; }
  SILPHSCOPE_DUMP_ROOT="${root}" SILPHSCOPE_DUMP_FILE="${WORK}/${name}.edges.tsv" \
    "${dumper}" resolve::tests::precision_tools::dump_edges --ignored --exact >/dev/null
  python3 -I scripts/benchmarks/score-call-oracle.py "${WORK}" "${name}" .erl .ex .exs
done
