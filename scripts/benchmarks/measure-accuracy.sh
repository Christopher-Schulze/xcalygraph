#!/usr/bin/env bash
# Measure found and right relations per language and compare them with the recorded values.
# Usage: scripts/benchmarks/measure-accuracy.sh [--record] [--compare-edges BASELINE_DIR NEW_OUTPUT_DIR] [LANGUAGE...]
#   With --compare-edges, compare all frozen roots first. Omit languages to score them all.
#   What a compiler or interpreter binds depends on the corpus and the reference scripts alone. It
#   is taken once by measure-*-oracle.sh and kept in .cache/references/ under a hash of both; every
#   later run reads the edges of the current source and scores them. The main languages compare
#   calls and types with a compiler index (measure-edge-oracle.sh), which is kept the same way.
#   Values: scripts/benchmarks/accuracy.tsv. A lower share or a new wrong relation fails the run;
#   --record updates the table, and its copy in docs/documentation.md, only after comparison. Include counts of unjudged claims and
#   files read across the corpus (the extracted roles of src/domain/role.rs).
# Requires: .cache/edge-baseline/roots.tsv, python3, Cargo, and the tools of a reference that is
#   not kept yet.
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && /bin/pwd -P)"
readonly REPO_ROOT
cd "${REPO_ROOT}"
ROOTS=".cache/edge-baseline/roots.tsv"
# Additional projects: name, address and commit.
readonly UNSEEN="scripts/benchmarks/accuracy-corpora.tsv"
readonly KEPT=".cache/references"
readonly TABLE="scripts/benchmarks/accuracy.tsv"

# language | measurement | its helper | source files that count | corpora
# `text`: the measurement (named by the helper, with its first argument) reads the sources by the
# rules of the format in seconds and prints its counts.
readonly REFERENCES='
java|javac||.java|gson guice
csharp|roslyn||.cs .vb|mediatr eshoponweb serilog
vbnet|roslyn||.cs .vb|compactgui
dart|dart|dart-calls.dart|.dart|shelf http
zig|zig|zig-calls.py|.zig|http.zig zap
erlang|beam|erlang-calls.erl|.erl .ex .exs|cowboy gun
elixir|beam|elixir-calls.exs|.erl .ex .exs|plug ecto
ruby|ruby|ruby-calls.rb|.rb|rack grape
php|php|php-calls.php|.php|slim laravel.io commonmark
lua|lua|lua-calls.lua|.lua|penlight argparse
julia|julia|julia-calls.jl|.jl|datastructures.jl Distances.jl
r|r|r-calls.R|.R .r|glue forcats
fortran|fortran|fortran-calls.py|.F90 .f90 .F .f .f03 .f08 .f95|json-fortran fpm
pascal|pascal|pascal-calls.py|.pas .pp .lpr .dpr .inc|horse HashLib4Pascal
ocaml|ocaml|ocaml-calls.ml|.ml .mli|ocaml-uri ocaml-containers
lisp|lisp|lisp-calls.lisp|.lisp .cl .lsp|hunchentoot cl-ppcre
solidity|solidity|solidity-calls.py|.sol|solmate solidity-erc721
swift|swift|swift-index-calls.py|.swift|swift-argument-parser SwiftFormat
c|clang||.c .h|lua
cpp|clang||.cc .cpp .h|leveldb
objc|clang||.m .mm .h|afnetworking
go|edge|||cobra sqlc
rust|edge|||ripgrep
python|edge|||httpx
typescript|edge|||hono ky
javascript|edge|||express axios
robot|text|robot||robotdemo webdemo
apex|text|apex||apex-recipes apex-mocks
cobol|text|cobol||cobol-programming-course
razor|text|markup razor||eshoponweb razor-pages
xaml|text|markup xaml||windows-appsample-customers-orders-database
blade|text|template blade||laravel.io
ejs|text|template ejs||express ejs-sample
jinja|text|template jinja||ansible-role-nginx ansible-role-mysql
terraform|text|terraform||microservices-demo terraform-null-label
powershell|text|powershell||psslack posh-git
bash|shell|shell-calls.py|*|nvm bats-core acme.sh
'

record=0
if [[ "${1:-}" == --record ]]; then
  record=1
  shift
fi
edges=""
if [[ "${1:-}" == --compare-edges ]]; then
  if ! (( $# >= 3 )) || [[ ! -d "$2" || -z "$3" || -e "$3" || -L "$3" ]]; then
    echo "measure-accuracy.sh: --compare-edges needs BASELINE_DIR NEW_OUTPUT_DIR" >&2
    exit 2
  fi
  baseline="$2"
  edges="$3"
  shift 3
fi
known=" $(awk -F'|' 'NF { printf "%s ", $1 }' <<<"${REFERENCES}")"
for language in "$@"; do
  [[ "${known}" == *" ${language} "* ]] || { echo "measure-accuracy.sh: unknown language ${language}; known:${known}" >&2; exit 2; }
done
wanted=" ${*:-${known}} "

dumper="$(bash scripts/utils/build-edge-dumper.sh)"
work="$(mktemp -d "${TMPDIR:-/tmp}/silphscope-accuracy.XXXXXXXX")"
trap 'rm -rf -- "${work}"' EXIT

if [[ -n "${edges}" ]]; then
  # Freeze the mapping for both passes. Only direct compiler comparisons read the
  # same tree with the same dump options. SCIP archives and text readers run separately.
  cp "${ROOTS}" "${work}/roots.tsv"
  ROOTS="${work}/roots.tsv"
  selected=" $(awk -F'|' -v wanted="${wanted}" '
    NF && $2 != "edge" && $2 != "text" && index(wanted, " " $1 " ") { printf "%s ", $5 }
  ' <<<"${REFERENCES}")"
  bash -c 'producer=$1; tables=$2; selected=$3; shift 3; source "$@"' measure-accuracy \
    "${dumper}" "${work}" "${selected}" scripts/benchmarks/compare-edge-dumps.sh "${ROOTS}" "${baseline}" "${edges}"
  edges="$(cd "${edges}" && /bin/pwd -P)"
fi
readonly ROOTS

# Names the directory of a corpus in `root` and its revision in `revision`; fetches an unseen one.
find_corpus() {
  local name="$1" url entry
  entry="$(awk -F '\t' -v name="${name}" '$1 == name { print $1, $3 "\t" $4; exit }' "${ROOTS}")"
  revision="${entry%%$'\t'*}"
  root="${entry#*$'\t'}"
  if [[ -z "${root}" ]]; then
    IFS=$'\t' read -r _ url revision < <(awk -F '\t' -v name="${name}" '$1 == name' "${UNSEEN}")
    root="${REPO_ROOT}/research/corpora/${name}"
    if [[ ! -d "${root}" ]]; then
      git init -q "${root}"
      git -C "${root}" fetch -q --depth 1 "${url}" "${revision}"
      git -C "${root}" checkout -q FETCH_HEAD
    fi
    [[ "$(git -C "${root}" rev-parse HEAD)" == "${revision}" ]] ||
      { echo "measure-accuracy.sh: ${root} is not at ${revision}" >&2; return 1; }
  fi
  [[ -d "${root}" ]] || { echo "measure-accuracy.sh: no corpus ${name}" >&2; return 1; }
}

# Runs a measurement and names its directory in `evidence`.
measure() {
  # Package managers and test suites of these languages leave files behind. The sockets of .NET need
  # a shorter path than this one.
  local temporary="${TMPDIR:-/tmp}"
  case "$1" in
    *-lua-*|*-ocaml-*|*-ruby-*|*-swift-*) temporary="${work}/temporary"; mkdir -p "${temporary}" ;;
  esac
  local script="$1"
  # Text readers run in a fresh shell with our selected dumper. Invoked
  # directly, each reader asks Cargo and ignores inherited paths.
  if [[ "${measurement}" == text ]]; then
    set -- bash -c 'dumper=$1; shift; source "$@"' measure-accuracy "${dumper}" "$@"
  else
    set -- bash "$@"
  fi
  TMPDIR="${temporary}" "$@" > "${work}/reference.out" 2> "${work}/reference.err" ||
    { tail -5 "${work}/reference.err" >&2; return 1; }
  evidence="$(sed -n 's/^evidence: //p' "${work}/reference.err" | tail -1)"
  [[ "${evidence}" == "${REPO_ROOT}"/.cache/*-oracle/run.* && -d "${evidence}" ]] ||
    { echo "measure-accuracy.sh: ${script} names no evidence" >&2; return 1; }
}

# Counts and lists of the comparison with a compiler index.
measure_index() {
  local language="$1" corpus="$2"
  mkdir -p "${KEPT}/${language}"
  SILPHSCOPE_EDGE_DUMPER="${dumper}" SILPHSCOPE_DUMP_INVENTORY="${inventory}" measure scripts/benchmarks/measure-edge-oracle.sh "${corpus}"
  grep '^incorrect' "${evidence}/${corpus}.verdicts.tsv" > "${KEPT}/${language}/${corpus}.incorrect.tsv" || true
  # A type inside its own declaration and a recursive call are left out on purpose: the list of
  # single places does not have them.
  awk -F '\t' 'NR == FNR { open[$2, $5] = 1; next } ($2, $4) in open' \
    "${evidence}/${corpus}.missed-sites.tsv" "${evidence}/${corpus}.missed.tsv" > "${KEPT}/${language}/${corpus}.missed.tsv"
  # `target`: the compiler names the target on the line, not who calls it.
  awk -F '\t' -v OFS='\t' -v language="${language}" -v corpus="${corpus}" \
    -v missed="$(wc -l < "${KEPT}/${language}/${corpus}.missed.tsv")" '
    $1 != corpus || $3 ~ /^(site|import|member|variant)-/ { next }
    $3 ~ /^recall-/ { found += $6; next }
    { right[$4] += $6 + $10; wrong[$4] += $7; unknown += $8 }
    END { print language, corpus, found + missed, found + 0, right["exact"] + 0, wrong["exact"] + 0, right["inferred"] + 0, wrong["inferred"] + 0, unknown + 0 }
  ' "${evidence}/summary.tsv" >> "${work}/measured.tsv"
  rm -rf -- "${evidence}"
}

# Counts of a measurement that prints them.
measure_text() {
  local language="$1" name="$2" corpus="$3" options=()
  read -ra options <<<"${name#* }"
  [[ "${name}" == *" "* ]] || options=()
  SILPHSCOPE_DUMP_INVENTORY="${inventory}" measure "scripts/benchmarks/measure-${name%% *}-oracle.sh" ${options[@]+"${options[@]}"} "${root}"
  if [[ "${language}" == terraform ]]; then cp "${evidence}/files.tsv" "${inventory}"; fi
  python3 -I - "${language}" "${corpus}" "${work}/reference.out" >> "${work}/measured.tsv" <<'PYTHON'
import re
import sys

language, corpus, path = sys.argv[1:]
text = open(path, encoding="utf-8").read()
right, wrong = {"exact": 0, "inferred": 0}, {"exact": 0, "inferred": 0}
counts = []
unknown = 0
if language == "apex":
    groups = re.findall(r"^\S.*? +(\d+) +(\d+) +(\d+) +\d+ +[\d.]+%$", text, re.M)
    pairs = sum(int(group[0]) for group in groups)
    found = sum(int(group[1]) + int(group[2]) for group in groups)
    counts = re.findall(r"^\s+\w+\t(exact|inferred)\t([^\t]+)\t(\d+)$", text, re.M)
elif language == "powershell":
    forms, edges = text.split("\nedges ")
    groups = [list(map(int, row)) for row in re.findall(r"^\w+ +\w+ +(\d+) +(\d+) +(\d+) +(\d+)$", forms, re.M)]
    pairs, found = sum(row[0] for row in groups), sum(row[1] + row[2] for row in groups)
    for label, sure, maybe, override, unproven, error in re.findall(r"^\w+ +(exact|inferred) +(\d+) +(\d+) +(\d+) +(\d+) +(\d+)$", edges, re.M):
        unknown += int(unproven)
        counts += [(label, "correct", int(sure) + int(maybe) + int(override)), (label, "wrong", error)]
else:
    pairs, found = map(int, re.search(r"pairs (\d+), found (\d+)", text).groups())
    counts = re.findall(r"\('(exact|inferred)', '([^']+)'\): (\d+)", text)
    for omitted in re.findall(r"^  not judged: (.*)$", text, re.M):
        unknown += sum(map(int, re.findall(r": (\d+)", omitted)))
    for label, line in re.findall(r"^  (exact|inferred): (.*)$", text, re.M):
        counts += [(label, verdict, count) for verdict, count in re.findall(r"([a-zA-Z ]+?) (\d+)(?:,|$)", line)]
for label, verdict, count in counts:
    if verdict.strip() in ("other relation", "one of several"):
        unknown += int(count)
        continue
    kind = right if verdict.strip() in ("correct", "override of the target") else wrong
    kind[label] += int(count)
print(language, corpus, pairs, found, right["exact"], wrong["exact"], right["inferred"], wrong["inferred"], unknown, sep="\t")
PYTHON
  mkdir -p "${KEPT}/${language}"
  local list suffix
  for list in "${evidence}"/*missed.tsv "${evidence}"/*incorrect.tsv "${evidence}"/*wrong.tsv; do
    [[ -f "${list}" ]] || continue
    suffix="${list%.tsv}"
    suffix="${suffix##*/}"
    cp "${list}" "${KEPT}/${language}/${corpus}.${suffix##*.}.tsv"
  done
  rm -rf -- "${evidence}"
}

# Leaves the tables of a corpus in .cache/references/LANGUAGE/, taken anew only for new input.
take_reference() {
  local language="$1" measurement="$2" helper="$3" corpus="$4" kept="${KEPT}/$1" key
  local script="scripts/benchmarks/measure-${measurement}-oracle.sh"
  local digest=(shasum -a 256)
  if [[ -x /usr/bin/openssl ]]; then
    digest=(/usr/bin/openssl dgst -sha256 -r)
  elif command -v sha256sum >/dev/null; then
    digest=(sha256sum)
  fi
  key="$({ printf '%s\n' "${revision}"
    cat "${script}" ${helper:+"scripts/benchmarks/${helper}"}; } | "${digest[@]}")"
  key="${key%% *}"
  [[ "${key}" =~ ^[0-9a-f]{64}$ ]] || { echo "measure-accuracy.sh: invalid reference digest" >&2; return 1; }
  [[ -f "${kept}/${corpus}.key" && "$(<"${kept}/${corpus}.key")" == "${key}" ]] && return 0
  echo "measure-accuracy.sh: taking the reference of ${language} ${corpus}" >&2
  # A pinned name or the directory of an unseen project.
  if grep -q "^${corpus}"$'\t' "${UNSEEN}"; then measure "${script}" "${root}"; else measure "${script}" "${corpus}"; fi
  mkdir -p "${kept}"
  cp "${evidence}/${corpus}".{calls,methods}.tsv "${kept}/"
  [[ ! -f "${evidence}/${corpus}.compiled.tsv" ]] || cp "${evidence}/${corpus}.compiled.tsv" "${kept}/"
  printf '%s\n' "${key}" > "${kept}/${corpus}.key"
  # Copies of the corpus and its packages take up to 1.4 GB.
  chmod -R u+w "${evidence}"
  rm -rf -- "${evidence}"
}

: > "${work}/measured.tsv"
while IFS='|' read -r language measurement helper suffixes corpora; do
  [[ -n "${language}" && "${wanted}" == *" ${language} "* ]] || continue
  read -ra suffix_list <<<"${suffixes}"
  read -ra corpus_list <<<"${corpora}"
  for corpus in "${corpus_list[@]}"; do
    inventory="${work}/${language}.${corpus}.files.tsv"
    if [[ "${measurement}" == edge ]]; then
      measure_index "${language}" "${corpus}"
      continue
    elif [[ "${measurement}" == text ]]; then
      find_corpus "${corpus}"
      measure_text "${language}" "${helper}" "${corpus}"
      continue
    fi
    find_corpus "${corpus}"
    take_reference "${language}" "${measurement}" "${helper}" "${corpus}"
    if [[ -n "${edges}" && -f "${work}/${corpus}.files.tsv" ]]; then
      # Use only this invocation's dump. The scorer needs all three tables together.
      [[ -f "${work}/${corpus}.bodies.tsv" ]] || { echo "measure-accuracy.sh: missing bodies for ${corpus}" >&2; exit 1; }
      mv "${work}/${corpus}.files.tsv" "${inventory}"
      ln -s "${edges}/${corpus}.edges.tsv" "${work}/${corpus}.edges.tsv"
    else
      SILPHSCOPE_DUMP_INVENTORY="${inventory}" SILPHSCOPE_DUMP_ROOT="${root}" SILPHSCOPE_DUMP_FILE="${work}/${corpus}.edges.tsv" \
        SILPHSCOPE_DUMP_BODIES="${work}/${corpus}.bodies.tsv" \
        "${dumper}" resolve::tests::precision_tools::dump_edges --ignored --exact >/dev/null
    fi
    python3 -I scripts/benchmarks/score-call-oracle.py "${work}" "${corpus}" \
      --accuracy "${language}" "${KEPT}" "${suffix_list[@]}" >> "${work}/measured.tsv"
    cp "${work}/${corpus}.incorrect.tsv" "${work}/${corpus}.missed.tsv" "${KEPT}/${language}/"
    rm -- "${work}/${corpus}".{edges,bodies,incorrect,missed}.tsv
  done
done <<<"${REFERENCES}"

python3 -I - "${work}/measured.tsv" "${TABLE}" "${record}" "${UNSEEN}" <<'PYTHON'
import datetime
import pathlib
import re
import sys

HEAD = "language\tcorpus\tpairs\tfound\texact_right\texact_wrong\tinferred_right\tinferred_wrong\tunjudged\tfiles_read"
measured, table, record = sys.argv[1], pathlib.Path(sys.argv[2]), sys.argv[3] == "1"


def read(lines):
    return {tuple(row[:2]): list(map(int, row[2:])) for row in (line.split("\t") for line in lines if line)}


def share(right, wrong):
    return f"{right * 100 / (right + wrong):.1f}" if right + wrong else "-"


now = read(open(measured, encoding="utf-8").read().split("\n"))
before = read(table.read_text(encoding="utf-8").split("\n")[1:]) if table.exists() else {}
worse = []
print(f"{'language':12}{'corpus':24}{'found %':>8}{'exact %':>9}{'wrong':>6}{'inferred %':>12}{'wrong':>6}{'unjudged':>10}{'files':>8}")
for key, row in now.items():
    pairs, found, right, wrong, maybe, astray, unknown = row
    inventory = pathlib.Path(measured).with_name(f"{key[0]}.{key[1]}.files.tsv")
    with inventory.open(encoding="utf-8") as lines:
        files = sum(line.rstrip("\n").rsplit("\t", 1)[-1] in {"src", "test", "gen", "manifest", "config", "doc", "asset"} for line in lines)
    row.append(files)
    print(f"{key[0]:12}{key[1]:24}{share(found, pairs - found):>8}{share(right, wrong):>9}{wrong:>6}{share(maybe, astray):>12}{astray:>6}{unknown:>10}{files:>8}")
    if not pairs or not files:
        sys.exit(f"measure-accuracy.sh: no reference pairs or files for {key}")
    if key in before:
        old = before[key]
        # Compare unrounded precision too. Dropping correct claims can leave error counts unchanged.
        lower_exact = right * old[3] < old[2] * wrong
        # A right guess that became exact is no loss.
        lower_inferred = maybe * old[5] < old[4] * astray and right + maybe < old[2] + old[4]
        if (found * old[0] < old[1] * pairs or wrong > old[3] or astray > old[5]
                or lower_exact or lower_inferred or (old[2] and not right + wrong)
                or (old[4] and not maybe + astray)):
            worse.append(f"{key[0]} {key[1]}: before {old}, now {row}")
if worse:
    sys.exit("measure-accuracy.sh: lower than recorded\n" + "\n".join(worse))
if record:
    rows = {**before, **now}
    if any(len(row) != 8 for row in rows.values()):
        sys.exit("measure-accuracy.sh: run all languages to populate the new columns")
    table.write_text("\n".join([HEAD, *("\t".join([*key, *map(str, rows[key])]) for key in sorted(rows))]) + "\n", encoding="utf-8")
    # The documentation shows the same table.
    unseen = {line.split("\t")[0] for line in open(sys.argv[4], encoding="utf-8")}
    shown = [f"| {language} | {corpus}{' †' if corpus in unseen else ''} | {found}/{pairs} | {right}/{wrong} | {maybe}/{astray} | {unknown} | {files} |"
             for (language, corpus), (pairs, found, right, wrong, maybe, astray, unknown, files) in sorted(rows.items())]
    version = {name: re.search(rf"{name}_VERSION: u32 = (\d+)", pathlib.Path(path).read_text(encoding="utf-8"))[1]
               for name, path in (("EXTRACTION", "src/extract/mod.rs"), ("RESOLVE", "src/resolve/mod.rs"))}
    page = pathlib.Path("docs/documentation.md")
    text = page.read_text(encoding="utf-8")
    text, tables = re.subn(r"(?<=\| Language \| Project \| Found/total \| Exact \| Inferred \| Unjudged \| Files \|\n\|---\|---\|---:\|---:\|---:\|---:\|---:\|\n)(?:\|.*\n)+",
                           lambda _: "\n".join(shown) + "\n", text)
    text, stamps = re.subn(r"(?m)^Measured [\d-]+ with extraction \d+ and resolution \d+\.",
                           f"Measured {datetime.date.today()} with extraction {version['EXTRACTION']} and resolution {version['RESOLVE']}.", text)
    if (tables, stamps) != (1, 1):
        sys.exit("measure-accuracy.sh: no accuracy table in docs/documentation.md")
    page.write_text(text, encoding="utf-8")
PYTHON
