#!/usr/bin/env bash
# Measure found and right relations per language and compare them with the recorded values.
# Usage: scripts/benchmarks/measure-accuracy.sh [--record] [LANGUAGE...]   (default: all languages)
#   What a compiler or interpreter binds depends on the corpus and the reference scripts alone. It
#   is taken once by measure-*-oracle.sh and kept in .cache/references/ under a hash of both; every
#   later run reads the edges of the current source and scores them.
#   Values: scripts/benchmarks/accuracy.tsv. A lower share or a new wrong relation fails the run;
#   --record writes the measured values instead.
# Requires: .cache/edge-baseline/roots.tsv, python3, Cargo, and the tools of a reference that is
#   not kept yet.
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && /bin/pwd -P)"
readonly REPO_ROOT
cd "${REPO_ROOT}"
readonly ROOTS=".cache/edge-baseline/roots.tsv"
readonly KEPT=".cache/references"
readonly TABLE="scripts/benchmarks/accuracy.tsv"

# language | measurement | its helper | source files that count | corpora
readonly REFERENCES='
java|javac||.java|gson
csharp|roslyn||.cs .vb|mediatr eshoponweb
vbnet|roslyn||.cs .vb|compactgui
dart|dart|dart-calls.dart|.dart|shelf
zig|zig|zig-calls.py|.zig|http.zig
erlang|beam|erlang-calls.erl|.erl .ex .exs|cowboy
elixir|beam|elixir-calls.exs|.erl .ex .exs|plug
ruby|ruby|ruby-calls.rb|.rb|rack
php|php|php-calls.php|.php|slim laravel.io
lua|lua|lua-calls.lua|.lua|penlight
julia|julia|julia-calls.jl|.jl|datastructures.jl
r|r|r-calls.R|.R .r|glue
fortran|fortran|fortran-calls.py|.F90 .f90 .F .f .f03 .f08 .f95|json-fortran
pascal|pascal|pascal-calls.py|.pas .pp .lpr .dpr .inc|horse
ocaml|ocaml|ocaml-calls.ml|.ml .mli|ocaml-uri
lisp|lisp|lisp-calls.lisp|.lisp .cl .lsp|hunchentoot
solidity|solidity|solidity-calls.py|.sol|solmate
swift|swift|swift-index-calls.py|.swift|swift-argument-parser
c|clang||.c .h|lua
cpp|clang||.cc .cpp .h|leveldb
objc|clang||.m .mm .h|afnetworking
'

record=0
if [[ "${1:-}" == --record ]]; then
  record=1
  shift
fi
known=" $(awk -F'|' 'NF { printf "%s ", $1 }' <<<"${REFERENCES}")"
for language in "$@"; do
  [[ "${known}" == *" ${language} "* ]] || { echo "measure-accuracy.sh: unknown language ${language}; known:${known}" >&2; exit 2; }
done
wanted=" ${*:-${known}} "

dumper="$(cargo test --locked --bins --no-run --message-format=json 2>/dev/null | python3 -I -c '
import json, sys
found = [item["executable"] for item in map(json.loads, sys.stdin)
         if item.get("executable") and item["target"]["name"] == "silphscope" and item["profile"]["test"]]
print(found[0] if len(found) == 1 else "")')"
[[ -x "${dumper}" ]] || { echo "measure-accuracy.sh: Cargo reported no test binary" >&2; exit 1; }

work="$(mktemp -d "${TMPDIR:-/tmp}/silphscope-accuracy.XXXXXXXX")"
trap 'rm -rf -- "${work}"' EXIT

# Leaves the tables of a corpus in .cache/references/LANGUAGE/, taken anew only for new input.
take_reference() {
  local language="$1" measurement="$2" helper="$3" corpus="$4" kept="${KEPT}/$1" key evidence
  local script="scripts/benchmarks/measure-${measurement}-oracle.sh"
  key="$({ awk -F '\t' -v name="${corpus}" '$1 == name { print $1, $3 }' "${ROOTS}"
    cat "${script}" ${helper:+"scripts/benchmarks/${helper}"}; } | shasum -a 256 | cut -d' ' -f1)"
  [[ "$(cat "${kept}/${corpus}.key" 2>/dev/null)" == "${key}" ]] && return 0
  echo "measure-accuracy.sh: taking the reference of ${language} ${corpus}" >&2
  bash "${script}" "${corpus}" > "${work}/reference.out" 2> "${work}/reference.err" ||
    { tail -5 "${work}/reference.err" >&2; return 1; }
  evidence="$(sed -n 's/^evidence: //p' "${work}/reference.err" | tail -1)"
  mkdir -p "${kept}"
  cp "${evidence}/${corpus}".{calls,methods}.tsv "${kept}/"
  [[ ! -f "${evidence}/${corpus}.compiled.tsv" ]] || cp "${evidence}/${corpus}.compiled.tsv" "${kept}/"
  printf '%s\n' "${key}" > "${kept}/${corpus}.key"
}

: > "${work}/measured.tsv"
while IFS='|' read -r language measurement helper suffixes corpora; do
  [[ -n "${language}" && "${wanted}" == *" ${language} "* ]] || continue
  read -ra suffix_list <<<"${suffixes}"
  read -ra corpus_list <<<"${corpora}"
  for corpus in "${corpus_list[@]}"; do
    root="$(awk -F '\t' -v name="${corpus}" '$1 == name { print $4; exit }' "${ROOTS}")"
    [[ -d "${root}" ]] || { echo "measure-accuracy.sh: no corpus ${corpus}" >&2; exit 1; }
    take_reference "${language}" "${measurement}" "${helper}" "${corpus}"
    cp "${KEPT}/${language}/${corpus}".{calls,methods}.tsv "${work}/"
    [[ ! -f "${KEPT}/${language}/${corpus}.compiled.tsv" ]] || cp "${KEPT}/${language}/${corpus}.compiled.tsv" "${work}/"
    SILPHSCOPE_DUMP_ROOT="${root}" SILPHSCOPE_DUMP_FILE="${work}/${corpus}.edges.tsv" \
      "${dumper}" resolve::tests::precision_tools::dump_edges --ignored --exact >/dev/null
    python3 -I scripts/benchmarks/score-call-oracle.py "${work}" "${corpus}" "${suffix_list[@]}" > "${work}/score"
    cp "${work}/${corpus}.incorrect.tsv" "${work}/${corpus}.missed.tsv" "${KEPT}/${language}/"
    python3 -I - "${language}" "${corpus}" "${work}/score" >> "${work}/measured.tsv" <<'PYTHON'
import re
import sys

language, corpus, path = sys.argv[1:]
text = open(path, encoding="utf-8").read()
pairs, found = re.search(r"pairs (\d+), found (\d+)", text).groups()
row = [language, corpus, pairs, found]
for label in ("exact", "inferred"):
    line = re.search(rf"  {label}: (.*)", text)[1]
    value = {key: int(count) for key, count in re.findall(r"(\w+) (\d+)(?:,|$)", line)}
    row += [value["correct"] + value["dispatch"], value["overload"] + value["incorrect"]]
print(*row, sep="\t")
PYTHON
  done
done <<<"${REFERENCES}"

python3 -I - "${work}/measured.tsv" "${TABLE}" "${record}" <<'PYTHON'
import pathlib
import sys

HEAD = "language\tcorpus\tpairs\tfound\texact_right\texact_wrong\tinferred_right\tinferred_wrong"
measured, table, record = sys.argv[1], pathlib.Path(sys.argv[2]), sys.argv[3] == "1"


def read(lines):
    return {tuple(row[:2]): list(map(int, row[2:])) for row in (line.split("\t") for line in lines if line)}


def share(right, wrong):
    return f"{right * 100 / (right + wrong):.1f}" if right + wrong else "-"


now = read(open(measured, encoding="utf-8").read().split("\n"))
before = read(table.read_text(encoding="utf-8").split("\n")[1:]) if table.exists() else {}
worse = []
print(f"{'language':10}{'corpus':24}{'found %':>8}{'exact %':>9}{'wrong':>6}{'inferred %':>12}{'wrong':>6}")
for key, row in now.items():
    pairs, found, right, wrong, maybe, astray = row
    print(f"{key[0]:10}{key[1]:24}{share(found, pairs - found):>8}{share(right, wrong):>9}{wrong:>6}{share(maybe, astray):>12}{astray:>6}")
    if key in before:
        old = before[key]
        if found * old[0] < old[1] * pairs or wrong > old[3] or astray > old[5]:
            worse.append(f"{key[0]} {key[1]}: before {old}, now {row}")
if record:
    rows = {**before, **now}
    table.write_text("\n".join([HEAD, *("\t".join([*key, *map(str, rows[key])]) for key in sorted(rows))]) + "\n", encoding="utf-8")
elif worse:
    sys.exit("measure-accuracy.sh: lower than recorded\n" + "\n".join(worse))
PYTHON
