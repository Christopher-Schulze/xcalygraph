#!/usr/bin/env bash
# Measure edge precision and recall against compiler indexes (SCIP) for Go, Rust, Python and
# TypeScript/JavaScript corpora; development evidence only, the product gains no dependency.
# Usage: scripts/benchmarks/measure-edge-oracle.sh [--sites] CORPUS...
#   --sites: Python only, verified pinned sources. Also count individual AST calls
#   before and after reduction and those visible in a 600-token JSON show response.
#   CORPUS is silphscope, graphify (the pinned upstream clone) or a pinned public corpus under
#   research/corpora/. The language comes from scripts/benchmarks/corpora.tsv (silphscope: rust,
#   graphify: python). A TypeScript corpus without a root tsconfig.json is a monorepo: one
#   compiler project per nested tsconfig.json.
#   Indexers (development tools, on PATH or in SCIP_TOOLS, default ~/.local/share/scip-tools):
#   scip, scip-go, rust-analyzer, scip-python, scip-typescript.
#   The index of a corpus is taken once and kept in .cache/references/compiler/; delete it there
#   after an update of an indexer.
#   Output: .cache/edge-oracle/run.*/ with per-corpus edges, oracle references and verdicts, plus
#   summary.tsv: corpus, language, kind, confidence, edges, correct, incorrect, unknown, precision,
#   target (the compiler names the target on that line, the caller's ownership stays unproven),
#   agreement (share of correct plus target among correct, incorrect and target),
#   and recall rows (recall-calls / recall-types / recall-variants: distinct source-file/target pairs the compiler
#   references, and how many have an edge; edges are deduplicated per source symbol and target,
#   so recall is measured per file and target rather than per line), and site rows (site-calls,
#   site-types, Rust variant-types, import-* (Rust, Python, TypeScript, JavaScript), member-*: each compiler reference on its own
#   line; columns total, found, missing, unknown, share found, repeats of a caller's kept value
#   reference, share with repeats). *.missed-sites.tsv lists group, file, line, target, compiler
#   symbol and count of every missing one except member rows.
# Missed-pair rows retain group, source, target, compiler symbol and sorted one-based reference
# lines (comma-separated), so source classification remains possible after raw SCIP compaction.
# Verdict per edge: unknown when the compiler has no symbol for the target; correct when the
# compiler resolves a reference owned by the declared caller on the edge line to the edge
# target (same file, name and definition line, identifying one physical definition) or to a method
# the target implements; ambiguous locations and unsupported name-only dispatch stay unknown;
# for inherits/implements, when the source type declared there has that relationship; incorrect
# when the compiler resolves in-repo references (or relationships) there but none is the target;
# unknown when caller ranges or unambiguous targets are unavailable. The native edge dump
# appends caller declaration line, name and node kind after its seven-column depth prefix.
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && /bin/pwd -P)"
readonly REPO_ROOT
if [[ "${GOMAXPROCS:-}" != 1 ]]; then export GOMAXPROCS=2; fi
if [[ "${RAYON_NUM_THREADS:-}" != 1 ]]; then export RAYON_NUM_THREADS=2; fi
readonly TOOLS="${SCIP_TOOLS:-${HOME}/.local/share/scip-tools}"
(( $# > 0 )) || { echo "usage: measure-edge-oracle.sh [--sites] CORPUS..." >&2; exit 2; }
PATH="${TOOLS}:${PATH}"
for tool in cargo git python3 scip; do
  command -v "${tool}" >/dev/null || { echo "measure-edge-oracle.sh: ${tool} is required" >&2; exit 1; }
done
# A caller that built the test program passes it on; without it the guard builds one.
dumper=""
if [[ -x "${SILPHSCOPE_EDGE_DUMPER:-}" && "$1" != --sites ]]; then
  dumper="${SILPHSCOPE_EDGE_DUMPER}"
elif ! bash "${REPO_ROOT}/scripts/utils/verification-lock.sh"; then
  exec bash "${REPO_ROOT}/scripts/utils/guard-benchmark.sh" \
    bash "${REPO_ROOT}/scripts/benchmarks/measure-edge-oracle.sh" "$@"
fi

language_of() {
  [[ "$1" == silphscope ]] && { echo rust; return; }
  [[ "$1" == graphify ]] && { echo python; return; }
  awk -F'\t' -v name="$1" '$1 == name { split($4, parts, ","); print parts[1] }' \
    "${REPO_ROOT}/scripts/benchmarks/corpora.tsv"
}

index_corpus() {
  local language="$1" root="$2" output="$3"
  case "${language}" in
    go) ( cd "${root}" && scip-go --output "${output}" ) ;;
    rust) bash "${REPO_ROOT}/scripts/utils/check-build-space.sh"
      ( cd "${root}" && rustup run "$(sed -n 's/^channel = "\(.*\)"/\1/p' "${REPO_ROOT}/rust-toolchain.toml")" \
              rust-analyzer scip . --output "${output}" ) ;;
    python)
      if [[ -n "${site_binary}" ]]; then
        ( cd "${root}" && scip-python index . --project-version "${revision}" --output "${output}" )
      else
        ( cd "${root}" && scip-python index . --output "${output}" )
      fi ;;
    typescript|javascript)
      # Keep the pinned configuration. Resolve its development dependencies without running
      # lifecycle scripts or changing package.json/lockfiles; never disable a tsconfig.
      command -v bun >/dev/null || { echo "measure-edge-oracle.sh: bun is required for TypeScript dependencies" >&2; return 1; }
      # The indexer's inference scans node_modules and then disables JavaScript when it finds
      # a dependency's .d.ts. A JS corpus without a config needs its own explicit default.
      if [[ "${language}" == javascript && ! -e "${root}/tsconfig.json" && ! -L "${root}/tsconfig.json" ]]; then
        ( set -o noclobber; printf '%s\n' '{"compilerOptions":{"allowJs":true}}' > "${root}/tsconfig.json" )
      fi
      # A monorepo without a root config: one compiler project per app, each with its own
      # dependencies and aliases, under one index with repository-relative paths.
      if [[ "${language}" == typescript && ! -e "${root}/tsconfig.json" ]]; then
        local projects=() project
        while IFS= read -r project; do
          projects+=("${project%/tsconfig.json}")
          ( cd "${root}/${project%/tsconfig.json}" && bun install --no-save --ignore-scripts )
        done < <(cd "${root}" && find . -mindepth 2 -maxdepth 3 -name tsconfig.json -not -path '*/node_modules/*' | sed 's|^\./||' | LC_ALL=C sort)
        (( ${#projects[@]} > 0 )) || { echo "measure-edge-oracle.sh: no TypeScript project" >&2; return 1; }
        printf '%s\n' "${projects[@]}" > "${output%.scip}.projects"
        ( cd "${root}" && scip-typescript index "${projects[@]}" --output "${output}" ) || return
        for project in "${projects[@]}"; do rm -rf "${root:?}/${project}/node_modules"; done
        return
      fi
      ( cd "${root}" && bun install --no-save --ignore-scripts &&
          scip-typescript index --infer-tsconfig --output "${output}" ) || return
      rm -rf "${root:?}/node_modules" ;;
    *) echo "measure-edge-oracle.sh: no indexer for ${language}" >&2; return 1 ;;
  esac
}

if [[ "${1:-}" == --sites ]]; then
  shift
  (( $# > 0 )) || { echo "measure-edge-oracle.sh: --sites needs Python corpora" >&2; exit 2; }
  for corpus in "$@"; do
    [[ "$(language_of "${corpus}")" == python ]] || {
      echo "measure-edge-oracle.sh: no site reference for ${corpus}" >&2
      exit 2
    }
  done
  bash "${REPO_ROOT}/scripts/utils/check-build-space.sh" --profile debug
  ( cd "${REPO_ROOT}" && cargo build --locked --bin silphscope )
  site_binary="${CARGO_TARGET_DIR}/debug/silphscope"
else
  site_binary=""
fi

mkdir -p "${REPO_ROOT}/.cache/edge-oracle"
WORK="$(mktemp -d "${REPO_ROOT}/.cache/edge-oracle/run.XXXXXXXX")"
readonly WORK
echo "evidence: ${WORK}" >&2
printf 'corpus\tlanguage\tkind\tconfidence\tedges\tcorrect\tincorrect\tunknown\tprecision\ttarget\tagreement\n' > "${WORK}/summary.tsv"
copy_index=(cp)
if [[ "${OSTYPE}" == darwin* ]]; then copy_index+=(-c); fi
for corpus in "$@"; do
  language="$(language_of "${corpus}")"
  [[ -n "${language}" ]] || { echo "measure-edge-oracle.sh: unknown corpus ${corpus}" >&2; exit 1; }
  source_root="${REPO_ROOT}/research/corpora/${corpus}"
  [[ "${corpus}" != silphscope ]] || source_root="${REPO_ROOT}"
  [[ "${corpus}" != graphify ]] || source_root="${REPO_ROOT}/research/upstream/graphify"
  [[ -d "${source_root}" ]] || { echo "measure-edge-oracle.sh: missing ${source_root}" >&2; exit 1; }
  # Only the first corpus needs Cargo. Still check the evidence filesystem on every iteration.
  if [[ -z "${dumper}" ]]; then
    dumper="$(bash "${REPO_ROOT}/scripts/utils/build-edge-dumper.sh")"
  fi
  df -Pk "${WORK}" | awk 'NR == 2 { enough = $4 >= 5 * 1024 * 1024 } END { exit !enough }' || {
    echo "measure-edge-oracle.sh: insufficient space for ${corpus} evidence" >&2
    exit 1
  }
  # Both tools read the same committed tree.
  copy="${WORK}/${corpus}"
  mkdir "${copy}"
  revision="$(git -C "${source_root}" rev-parse --verify HEAD)"
  git -C "${source_root}" archive --format=tar "${revision}" | tar -x -C "${copy}"
  printf '%s\n' "${revision}" > "${WORK}/${corpus}.revision"
  # Dump before installing compiler dependencies, so dependency directories never enter our graph.
  (
    cd "${REPO_ROOT}"
    if [[ -n "${site_binary}" ]]; then
      export SILPHSCOPE_DUMP_INVENTORY="${WORK}/${corpus}.files.tsv"
    fi
    export SILPHSCOPE_DUMP_RESOLVED="${WORK}/${corpus}.resolved.tsv"
    SILPHSCOPE_DUMP_ROOT="${copy}" SILPHSCOPE_DUMP_FILE="${WORK}/${corpus}.edges.tsv" \
      "${dumper}" --ignored --exact resolve::tests::precision_tools::dump_edges >/dev/null
  )
  # The compiler index depends on the revision and the rules of index_corpus alone.
  kept="${REPO_ROOT}/.cache/references/compiler/${corpus}"
  key="$({ printf '%s %s\n' "${revision}" "${site_binary:+sites}"
    sed -n '/^index_corpus() {/,/^}/p' "${BASH_SOURCE[0]}"; } | shasum -a 256 | cut -d' ' -f1)"
  if [[ "$(cat "${kept}.key" 2>/dev/null)" == "${key}" ]]; then
    "${copy_index[@]}" "${kept}.scip" "${WORK}/"
    [[ ! -f "${kept}.projects" ]] || cp "${kept}.projects" "${WORK}/"
  else
    index_corpus "${language}" "${copy}" "${WORK}/${corpus}.scip" > "${WORK}/${corpus}.index.log" 2>&1 || {
      echo "measure-edge-oracle.sh: ${corpus}: indexer failed; see ${WORK}/${corpus}.index.log" >&2
      exit 1
    }
    mkdir -p "${kept%/*}"
    cp "${WORK}/${corpus}.scip" "${kept%/*}/"
    [[ ! -f "${WORK}/${corpus}.projects" ]] || cp "${WORK}/${corpus}.projects" "${kept%/*}/"
    printf '%s\n' "${key}" > "${kept}.key"
  fi
  git --no-optional-locks -C "${source_root}" --work-tree="${copy}" diff --exit-code "${revision}" -- . \
    > "${WORK}/${corpus}.source.diff" || { echo "measure-edge-oracle.sh: ${corpus}: indexer changed pinned source" >&2; exit 1; }
  python3 -I - "${corpus}" "${language}" "${WORK}/${corpus}.scip" "${WORK}/${corpus}.edges.tsv" \
    "${WORK}/${corpus}.verdicts.tsv" "${site_binary}" "${REPO_ROOT}" >> "${WORK}/summary.tsv" <<'PYTHON'
import ast
import collections
import functools
import hashlib
import json
import os
import re
import subprocess
import sys

corpus, language, scip_path, edges_path, verdicts_path = sys.argv[1:6]
site_binary, repo_root = sys.argv[6:] or ("", "")
# Keep the raw index as evidence. Read its rendering once, or the recorded JSON of a fixture.
if scip_path.endswith(".scip"):
    rendered = subprocess.check_output(["scip", "print", "--json", scip_path])
else:
    with open(scip_path, "rb") as stream:
        rendered = stream.read()
if site_binary:
    scip_sha256 = hashlib.sha256(rendered).hexdigest()
text = rendered.decode("utf-8")
del rendered
# In this single-corpus process the JSON and lookup tables are acyclic.
# Reference counting releases each document without rescanning all previous ones.
if not site_binary:
    import gc
    gc.disable()
index = json.loads(text)
del text
# Several compiler projects may share a package name, so one symbol string would name a definition
# per app. A symbol belongs to the project of its document: no reference crosses projects unnoticed.
projects_path = scip_path.removesuffix(".json").removesuffix(".scip") + ".projects"
if scip_path.endswith((".scip", ".scip.json")) and os.path.exists(projects_path):
    projects = open(projects_path, encoding="utf-8").read().split()
    for document in index["documents"]:
        project = next((p for p in projects if document["relative_path"].startswith(p + "/")), "")
        def scoped(symbol):
            return symbol if symbol.startswith("local ") else f"{project}|{symbol}"
        for occurrence in document.get("occurrences") or []:
            occurrence["symbol"] = scoped(occurrence["symbol"])
        for information in document.get("symbols") or []:
            information["symbol"] = scoped(information["symbol"])
            for relation in information.get("relationships") or []:
                relation["symbol"] = scoped(relation["symbol"])
DEFINITION = 1

def start_line(occurrence):
    # 0-based start line from either the legacy `range` array or the typed range.
    if occurrence.get("range"):
        return occurrence["range"][0]
    for value in (occurrence.get("TypedRange") or {}).values():
        if value:
            return value.get("line", value.get("start_line", 0))
    return 0

# Read the optional terminator and call suffix from the right. Searching from the
# left retries long package and version prefixes at every character.
REVERSED_DESCRIPTOR = re.compile(r"[.#/:!]?(?:\)[^()]*\()?(`[^`]*`|[^\s#/.:`\[\]()!]+)")

@functools.cache
def descriptor_name(symbol):
    # Last descriptor of a SCIP symbol: `pkg`/Type#method(). -> method
    # rust-analyzer: crate/impl#[`Index<'a>`]method(). ; scip-go: `pkg`/Type#Method().
    match = REVERSED_DESCRIPTOR.match(symbol.removesuffix("\n")[::-1])
    # TypeScript keeps the quotes of a method named by a string: `"~request"`().
    return match.group(1)[::-1].strip("`").strip("\"'") if match else ""

# Generated files outside the corpus (Go build cache test mains) are not corpus source.
index["documents"] = [d for d in index["documents"] if not d["relative_path"].startswith("..")]
def python_declarations(path):
    root = os.path.realpath(edges_path.replace(".edges.tsv", ""))
    try:
        with open(os.path.join(root, path), "rb") as source:
            tree = ast.parse(source.read())
    except (OSError, SyntaxError, ValueError):
        return {}, set(), set()
    functions, aliases, imports = {}, set(), set()
    # Functions and imports can only occur in statement lists. Stay out
    # of expressions, annotations, patterns and decorator arguments.
    statements = list(tree.body)
    for node in statements:
        for field in ("body", "handlers", "orelse", "finalbody", "cases"):
            statements.extend(getattr(node, field, ()))
        if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)):
            functions[node.lineno - 1, node.name] = node
        elif isinstance(node, (ast.Import, ast.ImportFrom)):
            imports.update(range(node.lineno, node.end_lineno + 1))
            aliases.update(name.asname for name in node.names)
    return functions, aliases, imports

# scip-python defines a function at its first `def` only. The name of every further `def` (the
# implementation behind `@overload`, a property setter) stands as a reference to it.
if language == "python":
    python_aliases, python_imports = {}, {}
    for document in index["documents"]:
        path = document["relative_path"]
        functions, python_aliases[path], python_imports[path] = python_declarations(path)
        for occurrence in document["occurrences"] or []:
            symbol, position = occurrence["symbol"], occurrence.get("range")
            if occurrence.get("symbol_roles", 0) & DEFINITION or not position or not symbol.endswith("()."):
                continue
            node = functions.get((position[0], descriptor_name(symbol)))
            prefix = "async def " if isinstance(node, ast.AsyncFunctionDef) else "def "
            if node and position[1] == node.col_offset + len(prefix):
                start = min([node, *node.decorator_list], key=lambda item: item.lineno)
                occurrence["symbol_roles"] = DEFINITION
                occurrence["enclosing_range"] = [start.lineno - 1, node.col_offset,
                                                 node.end_lineno - 1, node.end_col_offset]

# A reused compiler symbol cannot identify which physical target a reference reaches.
definitions, implements = collections.defaultdict(set), collections.defaultdict(set)
for document in index["documents"]:
    for occurrence in document["occurrences"] or []:
        if occurrence.get("symbol_roles", 0) & DEFINITION and not occurrence["symbol"].startswith("local "):
            definitions[occurrence["symbol"]].add((document["relative_path"], start_line(occurrence) + 1))
    for information in document.get("symbols") or []:
        for relation in information.get("relationships") or []:
            if relation.get("is_implementation"):
                implements[information["symbol"]].add(relation["symbol"])

# scip-python binds every name of `from .m import *` to the first name of `__all__`: it calls
# `httpx.MockTransport` an `ASGITransport`. The written name decides where one module declares it;
# `import a as b` writes another name on purpose.
if language == "python":
    declared = re.compile(r"/[^#/.()]+(?:#|\(\)\.|\.)$")
    by_name = collections.defaultdict(set)
    for symbol in definitions:
        if declared.search(symbol):
            by_name[descriptor_name(symbol)].add(symbol)
    for document in index["documents"]:
        path = document["relative_path"]
        aliases = python_aliases[path]
        with open(os.path.join(edges_path.replace(".edges.tsv", ""), path), encoding="utf-8") as source:
            written_lines = source.read().split("\n")
        for occurrence in document["occurrences"] or []:
            symbol, position = occurrence["symbol"], occurrence.get("range") or []
            if occurrence.get("symbol_roles", 0) & DEFINITION or symbol not in definitions or len(position) != 3 or not declared.search(symbol):
                continue
            written = written_lines[position[0]][position[1]:position[2]]
            if written.isidentifier() and written != descriptor_name(symbol) and written not in aliases:
                named = by_name[written]
                occurrence["symbol"] = next(iter(named)) if len(named) == 1 else "local unresolved"

CONSTRUCTOR = re.compile(r"^(.*#)`?(?:<constructor>|__init__)`?\(\)\.$")
ACCESSOR = re.compile(r"`<[gs]et>")

def owner(symbol):
    # `new T()` / `T()` name the class in silphscope; the compiler names its constructor.
    match = CONSTRUCTOR.match(symbol)
    return match.group(1) if match and match.group(1) in definitions else symbol

kinds = {information["symbol"]: information.get("kind")
         for document in index["documents"] for information in document.get("symbols") or []}
references = collections.defaultdict(set)
opaque_references = set()
for document in index["documents"]:
    local_definitions = {o["symbol"] for o in document["occurrences"] or []
                         if o.get("symbol_roles", 0) & DEFINITION}
    for occurrence in document["occurrences"] or []:
        symbol = occurrence["symbol"]
        if symbol.startswith("local ") and symbol not in local_definitions:
            # An unresolved import alias has occurrences but no definition or global identity.
            # Other resolved names on that line cannot establish which target it means.
            opaque_references.add((document["relative_path"], start_line(occurrence) + 1))
        if occurrence.get("symbol_roles", 0) & DEFINITION or symbol not in definitions:
            continue
        references[(document["relative_path"], start_line(occurrence) + 1)].update({symbol, owner(symbol)})

by_location = {}
for symbol, locations in definitions.items():
    # Overloads may share a symbol within one file. Two symbols at one location are ambiguous.
    single = len(locations) == 1 or symbol.endswith("().") and len({file for file, _ in locations}) == 1
    for path, line in locations:
        key = path, descriptor_name(symbol), line
        by_location[key] = {symbol} if single and key not in by_location else set()

def targets_of(path, name, line):
    return by_location.get((path, name, line), set())

def points(raw, typed=None):
    # SCIP's Go JSON encoding uses typed ranges and omits zero-valued coordinates.
    if not raw and typed:
        for kind, value in typed.items():
            if kind in ("SingleLineRange", "SingleLineEnclosingRange"):
                raw = [value.get("line", 0), value.get("start_character", 0), value.get("end_character", 0)]
            elif kind in ("MultiLineRange", "MultiLineEnclosingRange"):
                raw = [value.get("start_line", 0), value.get("start_character", 0),
                       value.get("end_line", 0), value.get("end_character", 0)]
    if not isinstance(raw, list) or len(raw) not in (3, 4):
        return None
    start = tuple(raw[:2])
    end = (raw[0], raw[2]) if len(raw) == 3 else tuple(raw[2:])
    return (start, end) if start <= end else None

# Definition enclosing ranges describe the source body. On a reference occurrence the
# enclosing range can describe its TARGET instead, so never use that as the caller.
source_scopes = collections.defaultdict(set)
owned_references = collections.defaultdict(set)
unknown_ownership = collections.defaultdict(set)
missing_scopes = set()
reference_owners = collections.defaultdict(list)
# Every definition one written name reaches: declaration merging (`interface X` in two files, a
# value and a type of one name) gives one occurrence per declaration at the same position.
merged_names = collections.defaultdict(set)
reference_positions = collections.defaultdict(list)
# Every place that the compiler says anything about, names of other packages and locals included.
named_columns = collections.defaultdict(list)
symbol_columns = collections.defaultdict(set)
indexed = set()
for document in index["documents"]:
    path = document["relative_path"]
    indexed.add(path)
    scopes = []
    document_kinds = {info["symbol"]: info.get("kind", 0) for info in document.get("symbols") or []}
    for occurrence in document["occurrences"] or []:
        symbol = occurrence["symbol"]
        # SCIP Function/Method/Constructor/Getter/Setter kinds include local symbols whose
        # descriptor contains only an ID. Missing accessor ranges must not bless their parent.
        callable_kind = document_kinds.get(symbol) in {9, 17, 18, 26, 45, 80}
        if not occurrence.get("symbol_roles", 0) & DEFINITION or not (
                callable_kind or symbol.endswith((").", "#", "/", "__init__:"))):
            continue
        body = points(occurrence.get("enclosing_range"), occurrence.get("TypedEnclosingRange"))
        declaration = points(occurrence.get("range"), occurrence.get("TypedRange"))
        if body is None or declaration is None:
            # A package/module declaration is not a callable body. Go and Python omit its
            # range; that does not invalidate the compiler's explicit function/type scopes.
            if callable_kind or symbol.endswith((").", "#")):
                missing_scopes.add(path)
            continue
        identity = (symbol, declaration[0])
        scopes.append((*body, identity))
        source_scopes[(path, descriptor_name(symbol), declaration[0][0] + 1)].add(identity)
    scopes.sort(key=lambda item: item[0])
    active, position = [], 0
    occurrences = [(span[0], span[1], o) for o in document["occurrences"] or []
                   if (span := points(o.get("range"), o.get("TypedRange")))]
    occurrences.sort(key=lambda item: item[0])
    for point, behind, occurrence in occurrences:
        symbol = occurrence["symbol"]
        named_columns[(path, point[0] + 1)].append((point[1], behind[1] if behind[0] == point[0] else sys.maxsize))
        if language in ("typescript", "javascript"):
            symbol_columns[(path, point[0] + 1, symbol)].add((point[1], behind[1]))
        active = [scope for scope in active if point < scope[1]]
        while position < len(scopes) and scopes[position][0] <= point:
            scope = scopes[position]
            if point < scope[1]:
                active.append(scope)
            position += 1
        if occurrence.get("symbol_roles", 0) & DEFINITION or symbol not in definitions:
            continue
        values = {symbol, owner(symbol)}
        location = (path, start_line(occurrence) + 1)
        merged_names[(path, point)].add(symbol)
        if not active:
            if path in missing_scopes:
                unknown_ownership[location].update(values)
            else:
                owned_references[(*location, None)].update(values)
                reference_owners[location].append((values, None))
                reference_positions[location].append(point)
            continue
        start = max(scope[0] for scope in active)
        end = min(scope[1] for scope in active)
        owners = {scope[2] for scope in active if scope[:2] == (start, end)}
        if len(owners) != 1:
            unknown_ownership[location].update(values)
            continue
        enclosing = next(iter(owners))
        # A module declared at the file start is the file; an inline Rust module is a caller.
        if (language != "rust" or enclosing[1] == (0, 0)) and enclosing[0].endswith(("/", "__init__:")):
            enclosing = None
        owned_references[(*location, enclosing)].update(values)
        reference_owners[location].append((values, enclosing))
        reference_positions[location].append(point)
    if not site_binary:
        document.clear()

def generated_owner(path, line, expected):
    owners = [owner for values, owner in reference_owners.get((path, line), ())
              if values & expected]
    return bool(owners) and all(owner is not None and owner[1][0] + 1 == line for owner in owners)

def trait_method_dispatch(expected, oracle):
    for symbol in expected:
        match = re.match(r"^(.*?)([^/#]+)#([^#/]+)\(\)\.$", symbol)
        if not match:
            continue
        trait_symbol = match.group(1) + match.group(2) + "#"
        if kinds.get(trait_symbol) != 53 or trait_symbol not in oracle:
            continue
        method = match.group(3)
        if any(f"][{match.group(2)}]{method}()." in implementation for implementation in oracle):
            return True
    return False

@functools.cache
def source_lines(path):
    root = os.path.realpath(edges_path.replace(".edges.tsv", ""))
    try:
        return open(os.path.join(root, path), encoding="utf-8").read().split("\n")
    except FileNotFoundError:
        return []

def is_silent(path, line, name):
    # The name stands on the line and the compiler says nothing about it: code that this build
    # leaves out (`#[cfg(..)]`), an argument of a macro, a package that was not found.
    lines = source_lines(path)
    if line > len(lines):
        return False
    columns = [match.start() for match in re.finditer(rf"(?<!\w){re.escape(name)}(?!\w)", lines[line - 1])]
    return bool(columns) and not any(start <= column < end for column in columns
                                     for start, end in named_columns.get((path, line), ()))

def is_object_key(path, line, symbol):
    # `{ send: (text) => .. }` and `{ close(code) {` name the member they give a value to and call
    # nothing. SCIP counts characters, so the columns fit the text.
    if language not in ("typescript", "javascript"):
        return False
    lines = source_lines(path)
    places = symbol_columns.get((path, line, symbol))
    if line > len(lines) or not places:
        return False
    text = lines[line - 1]
    defines = r"\s*:|\s*\([^()]*\)\s*(?::[^{]*)?\{\s*$"
    return all(re.match(defines, text[end:]) and re.search(r"(?:^|[{,])\s*$", text[:start]) is not None
               for start, end in places)

def macro_owner(path, line, expected):
    owners = [owner for values, owner in reference_owners.get((path, line), ())
              if values & expected]
    if not owners or any(owner is None for owner in owners):
        return False
    macro_lines = {owner[1][0] + 1 for owner in owners}
    return all(any(symbol.endswith("!") for values, _ in reference_owners.get((path, macro_line), ())
                   for symbol in values)
               for macro_line in macro_lines)

@functools.cache
def rust_headers(path):
    # Lines of `use` items, and the type name for each line of an `impl` header.
    imports, headers, inside, subject = set(), {}, False, None
    root = os.path.realpath(edges_path.replace(".edges.tsv", ""))
    for number, text in enumerate(open(os.path.join(root, path), encoding="utf-8"), 1):
        inside = inside or re.match(r"\s*(?:pub(?:\([^)]*\))?\s+)?use\s", text) is not None
        if inside:
            imports.add(number)
            inside = ";" not in text
        elif match := re.match(r"\s*(?:unsafe\s+)?impl\b(.*)", text):
            implemented = re.sub(r"^<.*?>+\s", "", match.group(1).split(" for ")[-1])
            names = re.findall(r"[A-Za-z_]\w*", implemented.split("<")[0])
            subject = names[-1] if names else ""
        if subject is not None:
            headers[number] = subject
            subject = None if "{" in text else subject
    return imports, headers

@functools.cache
def script_imports(path):
    # Lines of `import ... from "x"` and `export {...}` / `export * from "x"` lists.
    imports, inside = set(), False
    root = os.path.realpath(edges_path.replace(".edges.tsv", ""))
    for number, text in enumerate(open(os.path.join(root, path), encoding="utf-8"), 1):
        inside = inside or re.match(r"\s*(?:import\b(?!\s*[(.])|export\s+(?:type\s+)?[{*])", text) is not None
        if inside:
            imports.add(number)
            closed = re.search(r"""["'][^"']*["']|;|=""", text) or "}" in text and "from" not in text
            inside = not closed
    return imports

# Recall: compiler references from the corpus to in-repo callables and types, against edges on
# the same source file to the same target (any kind, any confidence).
edge_targets = collections.defaultdict(set)
# `const server: Handler = { open() {} }`: a call of `server.open()` reaches the function that runs,
# and the edge from there to the declared member says what it implements.
contracts = collections.defaultdict(set)
with open(edges_path, encoding="utf-8") as edges:
    for row in edges:
        if row.startswith("implements\t"):
            _, _, source, line, target, target_line, name = row.rstrip("\n").split("\t")[:7]
            contracts[(source, line, name)].update(targets_of(target, name, int(target_line)))

stats = collections.Counter()
with open(verdicts_path, "w") as verdicts:
    for row in open(edges_path, encoding="utf-8"):
        fields = row.rstrip("\n").split("\t")
        kind, confidence, source, line, target, target_line, name = fields[:7]
        # Record recall before restricting precision to indexed source files.
        expected = targets_of(target, name, int(target_line))
        reached = edge_targets[source]
        if contracts:
            reached.update(contracts.get((target, target_line, name), ()))
        for symbol in expected:
            reached.add(symbol)
            reached.update(implements.get(symbol, ()))
        # Only edges from files the compiler indexed (the corpus language) can be judged.
        if kind not in ("calls", "uses", "tests", "inherits", "implements") or source not in indexed:
            continue
        confidence = "exact" if confidence == "1" else "inferred"
        caller_known = False
        wrong_owner = False
        caller = None
        if len(fields) == 10:
            caller_line, caller_name, caller_kind = fields[7:]
            if caller_kind == "file":
                caller_known = source not in missing_scopes
            elif caller_kind == "symbol":
                candidates = source_scopes.get((source, caller_name, int(caller_line)), set())
                if len(candidates) == 1:
                    caller = next(iter(candidates))
                    caller_known = source not in missing_scopes
        if kind in ("inherits", "implements"):
            # The relationship belongs to the source type declared at the edge line.
            declared = targets_of(source, fields[8], int(fields[7])) if len(fields) == 10 else set()
            caller_known = bool(declared)
            oracle = ({parent for symbol in declared for parent in implements.get(symbol, ())
                       if parent in definitions} if len(declared) == 1 else set())
            dispatch = set()
        else:
            # Module and namespace symbols (`utils` -> file, scip-python's `pkg/__init__:` for a name
            # re-exported by the package) say nothing about the member called.
            oracle = {symbol for symbol in owned_references.get((source, int(line), caller), set())
                      if not symbol.endswith(("/", "__init__:"))}
            wrong_owner = bool(expected & references.get((source, int(line)), set())
                               and not expected & oracle
                               and not expected & unknown_ownership.get((source, int(line)), set()))
            if (kind in ("calls", "tests") and name not in {descriptor_name(symbol) for symbol in oracle}
                    and not any(symbol.endswith((").", "#")) for symbol in oracle)):
                # The compiler resolved no call on this line (only parameters or variables, e.g.
                # untyped pytest fixtures): it cannot judge the call edge.
                oracle = set()
            dispatch = {parent for symbol in expected for parent in implements.get(symbol, ())}
        names = {descriptor_name(symbol) for symbol in oracle}
        # A name read through a package's re-export reaches the compiler only as `pkg/__init__:`, so
        # the other symbols on that line cannot contradict the edge.
        reexported = any(symbol.endswith("__init__:") for symbol in owned_references.get((source, int(line), caller), set()))
        # Without any in-repo reference there, or without a compiler symbol for the target (local
        # functions, CommonJS export objects), the compiler cannot judge the edge.
        if not expected or not caller_known:
            verdict = "unknown"
        elif oracle & expected or oracle & dispatch or trait_method_dispatch(expected, oracle):
            verdict = "correct"
        elif kind not in ("inherits", "implements") and (source, int(line)) in opaque_references:
            verdict = "unknown"
        elif expected & unknown_ownership.get((source, int(line)), set()):
            verdict = "unknown"
        elif reexported:
            verdict = "unknown"
        elif confidence == "inferred" and name in names and not all(
                kinds.get(symbol[:symbol.rfind("#") + 1]) in (7, 49)
                for symbol in oracle if descriptor_name(symbol) == name):
            # A matching method name alone does not prove a relationship to this candidate. A
            # method the compiler finds in a class or struct is no dispatch: another one is wrong.
            verdict = "unknown"
        elif (kind == "calls" and any(symbol.endswith("!") for symbol in expected)
              and expected & references.get((source, int(line)), set())):
            # A macro invocation generates items or statements; rust-analyzer attributes the
            # reference to the expansion owner instead of the source caller. The compiler names
            # the macro target on this line, while caller ownership stays unproven.
            verdict = "target"
        elif (kind in ("calls", "uses", "tests") and caller_known
              and (caller is None or kinds.get(caller[0]) in (29, 53))
              and expected & references.get((source, int(line)), set())
              and (generated_owner(source, int(line), expected)
                   or macro_owner(source, int(line), expected))):
            # A reference owned by a file, module or trait belongs to an item declared on the same
            # line (`type Item: Bound;`) or on a macro-invocation line (generated tests). The
            # compiler names the target on this line; the generated owner has no source
            # declaration to attribute the reference to.
            verdict = "target"
        elif (language == "rust" and kind == "uses" and wrong_owner and caller is not None
              and (source, int(line), None) in owned_references
              and rust_headers(source)[1].get(int(line)) == caller_name):
            # A bound in an `impl` header: the compiler has no scope for the block, so the type it
            # implements owns the line.
            verdict = "target"
        elif wrong_owner:
            verdict = "incorrect"
        elif not oracle:
            verdict = "unknown"
        elif name in names and any(symbol.endswith(name + ".") and not symbol.endswith(")." )
                                   for symbol in oracle):
            # Field shorthand (`Struct { name }`): the compiler reports only the field.
            verdict = "unknown"
        elif kind not in ("inherits", "implements") and is_silent(source, int(line), name):
            verdict = "unknown"
        else:
            verdict = "incorrect"
        # The compiler names this target on this line but cannot prove the caller's ownership:
        # target agreement, weaker than `correct`, stronger than silence.
        if verdict == "unknown" and expected & references.get((source, int(line)), set()):
            verdict = "target"
        stats[(kind, confidence, verdict)] += 1
        verdicts.write("\t".join([verdict, kind, confidence, source, line, target, target_line, name,
                                  ";".join(sorted(f"{path}:{defined}" for symbol in oracle
                                                  for path, defined in definitions[symbol])),
                                  *fields[7:]]) + "\n")

for kind, confidence in sorted({(k, c) for k, c, _ in stats}):
    correct, incorrect, unknown, target = (stats[(kind, confidence, v)]
                                           for v in ("correct", "incorrect", "unknown", "target"))
    judged = correct + incorrect
    precision = f"{100 * correct / judged:.1f}" if judged else "-"
    agreement = f"{100 * (correct + target) / (judged + target):.1f}" if judged + target else "-"
    print(f"{corpus}\t{language}\t{kind}\t{confidence}\t{correct + incorrect + unknown + target}\t{correct}\t{incorrect}\t{unknown}\t{precision}\t{target}\t{agreement}")

pairs = set()
missed_lines = collections.defaultdict(set)
for (path, line), symbols in references.items():
    for symbol in symbols:
        if ACCESSOR.search(symbol) or owner(symbol) != symbol:
            continue  # property accessors are not calls; constructors count as their class
        group = "recall-calls" if symbol.endswith(").") else "recall-types" if symbol.endswith("#") else None
        # Enum variants (no graph nodes, docs/deferred.md) and associated types share `Type#Member#`;
        # a compiler kind that names something else keeps the symbol among the types.
        kind = kinds.get(symbol)
        if group == "recall-types" and language == "rust" and symbol.count("#") >= 2 and kind in (None, 0, 12, "EnumMember", "UnspecifiedKind"):
            group = "recall-variants"
        if group == "recall-calls" and is_object_key(path, line, symbol):
            continue
        # A member of an inline type `{ toString(): string }` has no declaration of its own to name.
        if language in ("typescript", "javascript") and re.search(r"typeLiteral\d+:", symbol):
            continue
        if group is not None:
            pair = (group, path, symbol)
            pairs.add(pair)
            if symbol not in edge_targets.get(path, ()):
                missed_lines[pair].add(line)
recall = collections.Counter()
with open(verdicts_path.replace(".verdicts.tsv", ".missed.tsv"), "w") as missed, \
     open(verdicts_path.replace(".verdicts.tsv", ".unknown.tsv"), "w") as unknown:
    for group, path, symbol in sorted(pairs):
        recall[(group, "total")] += 1
        locations = definitions[symbol]
        if len(locations) != 1 or not all(targets_of(target, descriptor_name(symbol), line) == {symbol}
                                           for target, line in locations):
            recall[(group, "unknown")] += 1
            unknown.write(f"{group}\t{path}\t{';'.join(f'{target}:{line}' for target, line in sorted(locations))}\t{symbol}\n")
        elif symbol in edge_targets.get(path, ()):
            recall[(group, "found")] += 1
        else:
            location = min(definitions[symbol])
            lines = ",".join(str(line) for line in sorted(missed_lines[(group, path, symbol)]))
            missed.write(f"{group}\t{path}\t{location[0]}:{location[1]}\t{symbol}\t{lines}\n")
for group in ("recall-calls", "recall-types", "recall-variants"):
    total, found, unknown = (recall[(group, value)] for value in ("total", "found", "unknown"))
    if total:
        judged = total - unknown
        share = f"{100 * found / judged:.1f}" if judged else "-"
        print(f"{corpus}\t{language}\t{group}\tall\t{total}\t{found}\t{judged - found}\t{unknown}\t{share}")

# Recall per site: every compiler reference (file, line, target), against the edges resolved
# before one representative per caller and target is kept. A target referenced twice on a line needs
# two resolved edges. Extraction keeps one value reference per caller and name; its repeats have
# the caller's edge on another line and count in the `target` column. Rust enum variants and names
# in `use` items, Python imports or JavaScript import and export lists form own rows; an import counts in the `target` column when its file reaches the
# name elsewhere. References of a type inside its own declaration or methods and recursive calls
# say nothing about users of the target: silphscope leaves them out, so they form their own rows.
resolved_path = edges_path.replace(".edges.tsv", ".resolved.tsv")
if os.path.exists(resolved_path):
    resolved_sites = collections.Counter()
    resolved_callers = set()
    for row in open(resolved_path, encoding="utf-8"):
        kind, _, source, line, target, target_line, name, *caller = row.rstrip("\n").split("\t")
        for symbol in targets_of(target, name, int(target_line)):
            resolved_sites[(source, int(line), symbol)] += 1
            if caller[2:] == ["symbol"]:
                resolved_callers.add((source, int(caller[0]), symbol))
            elif caller[2:] == ["file"]:
                resolved_callers.add((source, None, symbol))
    sites = collections.Counter()
    repeats = collections.Counter()
    seen = set()
    for (path, line), owners in reference_owners.items():
        for (values, enclosing), point in zip(owners, reference_positions[(path, line)]):
            for symbol in values:
                if ACCESSOR.search(symbol) or owner(symbol) != symbol or not symbol.endswith((").", "#")):
                    continue
                # One written name is one site; an edge to any of its merged declarations finds it.
                merged = frozenset(merged_names[(path, point)])
                if len(merged) > 1:
                    if (path, point) in seen:
                        continue
                    seen.add((path, point))
                    symbol = min(value for value in merged if value.endswith((").", "#")))
                caller = enclosing[0] if enclosing else ""
                member = caller == symbol or symbol.endswith("#") and (
                    caller.startswith(symbol) or f"impl#[{descriptor_name(symbol)}]" in caller
                    or f"impl#[`{descriptor_name(symbol)}<" in caller)
                population = "member" if member else "site"
                if language == "rust":
                    imports, headers = rust_headers(path)
                    if line in imports:
                        population = "import"
                    elif headers.get(line) == descriptor_name(symbol):
                        population = "member"
                    elif symbol.count("#") >= 2 and symbol.endswith("#"):
                        population = "variant"
                elif language in ("typescript", "javascript") and line in script_imports(path):
                    population = "import"
                elif language == "python" and line in python_imports[path]:
                    population = "import"
                site = (population, path, line, symbol, merged | {symbol})
                sites[site] += 1
                if population == "import" and merged & edge_targets.get(path, set()):
                    repeats[site] += 1
                elif any((path, enclosing[1][0] + 1 if enclosing else None, value) in resolved_callers
                         for value in merged):
                    repeats[site] += 1
    totals = collections.Counter()
    with open(verdicts_path.replace(".verdicts.tsv", ".missed-sites.tsv"), "w") as missed:
        for site, count in sorted(sites.items(), key=lambda item: (item[0][:3], len(item[0][4]), item[0][3])):
            population, path, line, symbol, merged = site
            group = f"{population}-{'calls' if symbol.endswith(').') else 'types'}"
            totals[(group, "total")] += count
            known = sorted(value for value in merged
                           if all(targets_of(target, descriptor_name(value), number) == {value}
                                  for target, number in definitions[value]))
            if symbol not in known:
                totals[(group, "unknown")] += count
                continue
            found = 0
            for value in known:
                credit = min(count - found, resolved_sites[(path, line, value)])
                resolved_sites[(path, line, value)] -= credit
                found += credit
            totals[(group, "found")] += found
            repeated = min(count - found, repeats[site])
            totals[(group, "repeated")] += repeated
            if found + repeated < count and population != "member":
                # The last overload carries the body.
                target, number = max(definitions[symbol])
                missed.write(f"{group}\t{path}\t{line}\t{target}:{number}\t{symbol}\t{count - found - repeated}\n")
    for group in ("site-calls", "site-types", "variant-types", "import-calls", "import-types",
                  "member-calls", "member-types"):
        total, found, repeated, unknown = (
            totals[(group, value)] for value in ("total", "found", "repeated", "unknown"))
        if total:
            judged = total - unknown
            shares = (f"{100 * count / judged:.1f}" if judged else "-" for count in (found, found + repeated))
            share, covered = shares
            print(f"{corpus}\t{language}\t{group}\tall\t{total}\t{found}\t{judged - found - repeated}\t{unknown}\t{share}\t{repeated}\t{covered}")

# Python call sites. SCIP references alone also include imports, passing a function as
# a value and annotations. Enumerate invocations from the AST independently of the dump.
def python_sites(binary, repo):
    import ast
    import csv
    from pathlib import Path
    import tempfile

    def file_sha256(path):
        digest = hashlib.sha256()
        with open(path, "rb") as stream:
            for chunk in iter(lambda: stream.read(1024 * 1024), b""):
                digest.update(chunk)
        return digest.hexdigest()

    work = Path(edges_path).parent
    root = work / corpus
    def artifact(suffix):
        return work / f"{corpus}.{suffix}"

    rows = (repo / ".cache/edge-baseline/roots.tsv").read_text().splitlines()
    [identity] = [row.split("\t") for row in rows if row.split("\t")[0] == corpus]
    _, revision, digest, snapshot = identity
    subprocess.run(["bash", repo / "scripts/utils/prepare-corpus.sh", "--verify", snapshot],
                   stdout=subprocess.DEVNULL, check=True)
    metadata = json.loads((Path(snapshot).parent / "snapshot.json").read_text())
    if revision != artifact("revision").read_text().strip() or digest != metadata["source_sha256"]:
        raise SystemExit(f"{corpus}: stale revision or snapshot")
    files = {item["path"]: item for item in metadata["source"]["files"]}
    actual = set()
    for path in root.rglob("*"):
        if path.is_symlink():
            raise SystemExit(f"{corpus}: linked archive entry")
        if path.is_file():
            name = path.relative_to(root).as_posix()
            item = files.get(name)
            if (not item or file_sha256(path) != item["sha256"]
                    or bool(path.stat().st_mode & 0o111) != item["executable"]):
                raise SystemExit(f"{corpus}: source mismatch at {name}")
            actual.add(name)
    if actual != files.keys():
        raise SystemExit(f"{corpus}: incomplete archive")

    # Bind a callee token to its physical compiler declaration. A class call may
    # refer to the class or its constructor. Never treat a free name as proof.
    refs = collections.defaultdict(set)
    for document in index["documents"]:
        path = document["relative_path"]
        for occurrence in document.get("occurrences") or []:
            if occurrence.get("symbol_roles", 0) & DEFINITION:
                continue
            span = points(occurrence.get("range"), occurrence.get("TypedRange"))
            if span:
                refs[(path, *span)].add(occurrence["symbol"])

    def targets(path, call, lines):
        func = call.func
        if not isinstance(func, (ast.Name, ast.Attribute)):
            return (), "expression"
        name = func.id if isinstance(func, ast.Name) else func.attr
        # AST columns count UTF-8 bytes. For an unspecified SCIP encoding a
        # non-ASCII prefix cannot certify the column.
        line = func.end_lineno - 1
        end = func.end_col_offset
        prefix = lines[line][:end]
        if not prefix.isascii() or not prefix.endswith(name.encode()):
            return (), "encoding"
        symbols = refs[path, (line, end - len(name)), (line, end)]
        if len(symbols) != 1:
            return (), "unresolved" if path in indexed else "unindexed"
        symbol, = symbols
        if symbol not in definitions:
            return (), "outside_index" if not symbol.startswith("local ") else "local"
        if not symbol.endswith((").", "#")) or ACCESSOR.search(symbol):
            return (), "indirect"
        choices = set()
        alternatives = {symbol} if name == "__init__" else {symbol, owner(symbol)}
        for candidate in alternatives:
            if len(definitions[candidate]) != 1:
                return (), "ambiguous"
            dest, number = next(iter(definitions[candidate]))
            label = descriptor_name(candidate)
            if targets_of(dest, label, number) != {candidate}:
                return (), "ambiguous"
            choices.add((dest, number, label))
        # A re-export can point at a different item from the same wildcard
        # import in scip-python. An alias needs its own independent proof.
        if name not in {label for _, _, label in choices}:
            return tuple(sorted(choices)), "unverified_binding"
        return tuple(sorted(choices)), "known"

    # Defaults, decorators and class bodies do not belong to the called function.
    # Lambdas and comprehensions do not prove a named caller.
    def caller(path, call, parents):
        child = call
        while child in parents:
            node = parents[child]
            if isinstance(node, ast.Module):
                break
            if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)):
                if child in node.body:
                    return node.lineno, node.name, "symbol"
                return None
            if isinstance(node, (ast.ClassDef, ast.Lambda, ast.ListComp, ast.SetComp,
                                 ast.GeneratorExp, ast.DictComp)):
                return None
            child = node
        if isinstance(child, ast.Assign) and len(child.targets) == 1 and isinstance(child.targets[0], ast.Name):
            return child.lineno, child.targets[0].id, "symbol"
        if isinstance(child, ast.AnnAssign) and isinstance(child.target, ast.Name):
            return child.lineno, child.target.id, "symbol"
        return 1, path, "file"

    sites = []
    source_lines = collections.defaultdict(list)
    for path in sorted(files):
        if not path.endswith(".py"):
            continue
        data = (root / path).read_bytes()
        tree = ast.parse(data, filename=path)
        # Insert children in breadth-first order, the same order as ast.walk.
        # The parent map then also enumerates every call in that order.
        parents = {}
        pending = collections.deque([tree])
        while pending:
            node = pending.popleft()
            for child in ast.iter_child_nodes(node):
                parents[child] = node
                pending.append(child)
        lines = data.split(b"\n")
        test = ("tests" in Path(path).parts or Path(path).name.startswith("test_")
                or path.endswith("_test.py"))
        kind = "tests" if test else "calls"
        for call in parents:
            if not isinstance(call, ast.Call):
                continue
            line = call.func.end_lineno
            source = caller(path, call, parents)
            choices, reason = targets(path, call, lines)
            if reason == "known" and source is None:
                reason = "unknown_owner"
            site = (path, line, call.func.end_col_offset, kind, source, choices, reason)
            source_lines[path, line].append(site)
            sites.append(site)
    if not sites or not any(site[-1] == "known" for site in sites):
        raise SystemExit(f"{corpus}: no independently resolved Python calls")

    # Forbid second credit, even for an equivalent constructor target. Two
    # identical calls on a line have no distinguishing column in the edge dump.
    candidates = collections.defaultdict(list)
    for i, (path, line, _, kind, source, choices, reason) in enumerate(sites):
        if reason == "known":
            for dest in choices:
                candidates[path, line, kind, source, dest].append(i)

    groups = set()
    def match(stage, stream, report):
        matches = {}
        totals = collections.Counter()
        for row in stream:
            kind, conf, path, line, dst, number, name, decl, label, node = row
            if kind not in ("calls", "tests") or not path.endswith(".py"):
                continue
            confidence = {"1": "exact", "2": "inferred"}[conf]
            source = (int(decl), label, node)
            target = (dst, int(number), name)
            if stage == "retained":
                groups.add((path, kind, source, target))
            ids = candidates.get((path, int(line), kind, source, target), ())
            nearby = source_lines[path, int(line)]
            if len(ids) == 1 and ids[0] not in matches:
                matches[ids[0]] = (confidence, target)
                verdict = "matched"
            elif ids:
                verdict = "same_line" if len(ids) > 1 else "repeat"
            elif any(target in site[5] and (site[-1] == "unknown_owner" or not label) for site in nearby):
                verdict = "target_only"
            elif nearby and all(site[-1] == "known" for site in nearby):
                # Possible runtime implementations do not prove the declared target.
                symbols = targets_of(dst, name, int(number))
                parents = {parent for symbol in symbols for parent in implements.get(symbol, ())}
                declared = {symbol for site in nearby if site[4] == source for file, pos, member in site[5]
                            for symbol in targets_of(file, member, pos)}
                verdict = "dispatch" if conf == "2" and parents & declared else "conflict"
            else:
                verdict = "unknown"
            report.writerow([stage, verdict, confidence, *row])
            totals[kind, confidence, verdict] += 1
        for kind, conf in sorted({key[:2] for key in totals}):
            counts = {v: totals[kind, conf, v] for v in
                      ("matched", "conflict", "dispatch", "repeat", "same_line", "target_only", "unknown")}
            print(corpus, stage, kind, conf, counts, file=sys.stderr)
        return matches

    with artifact("site-claims.tsv").open("x", newline="") as output:
        report = csv.writer(output, delimiter="\t", lineterminator="\n")
        report.writerow(["stage", "verdict", "confidence", "kind", "code", "file", "line",
                         "target_file", "target_line", "target", "owner_line", "owner", "node"])
        with artifact("resolved.tsv").open() as raw, Path(edges_path).open() as kept:
            resolved = match("resolved", csv.reader(raw, delimiter="\t"), report)
            retained = match("retained", csv.reader(kept, delimiter="\t"), report)
    if not retained.keys() <= resolved.keys():
        raise SystemExit(f"{corpus}: inconsistent resolution and retained dump")

    # Ask once per declaration. Only a card with the right physical header
    # and direct site, caller, relation and confidence can supply a witness.
    visible = set()
    grouped = collections.defaultdict(list)
    for i, (_, target) in retained.items():
        grouped[target].append(i)
    with tempfile.TemporaryDirectory(dir=work) as temporary:
        env = dict(os.environ, HOME=temporary, TMPDIR=temporary, SILPHSCOPE_INDEX_DIR=temporary)
        subprocess.run([binary, "index", "-C", root], env=env, check=True, stdout=subprocess.DEVNULL)
        for (dst, number, name), ids in sorted(grouped.items()):
            result = subprocess.run([binary, "show", f"{dst}:{number}", "-C", root, "--read-only",
                                     "--json", "-b", "600"], env=env, stdout=subprocess.PIPE)
            if result.returncode in (3, 4):
                continue
            result.check_returncode()
            records = [json.loads(line) for line in result.stdout.splitlines()]
            if not records or records[0].get("t") != "sym":
                continue
            header = records[0]
            if (header["path"], header["line"], header["name"].split(".")[-1]) != (dst, number, name):
                continue
            for i in ids:
                path, line, _, kind, source, _, _ = sites[i]
                rel = "test" if kind == "tests" else "in"
                for record in records[1:]:
                    if record.get("rel") != rel or record.get("kind") != kind or record.get("n") != 1:
                        continue
                    label = record["name"] if source[2] == "file" else record["name"].split(".")[-1]
                    if (record["path"], record["line"], label, record["conf"]) == (
                            path, line, source[1], retained[i][0]):
                        visible.add(i)
                        break

    summary = collections.Counter()
    roles = {}
    for row in artifact("files.tsv").read_text().splitlines():
        file, _, role = row.split("\t")
        roles[file] = role
    with artifact("sites.tsv").open("x", newline="") as output:
        writer = csv.writer(output, delimiter="\t", lineterminator="\n")
        writer.writerow(["path", "file_sha256", "role", "line", "end_byte", "kind", "owner_line", "owner", "node",
                         "targets", "reference", "resolved", "retained", "outcome"])
        for i, (path, line, column, kind, source, choices, reason) in enumerate(sites):
            raw, target = resolved.get(i, ("", None))
            kept = retained.get(i, ("", None))[0]
            if reason != "known":
                outcome = reason
            elif any(len(candidates[path, line, kind, source, dest]) > 1 for dest in choices):
                outcome = "same_line"
            elif i in visible:
                outcome = "shown"
            elif kept:
                outcome = "hidden"
            elif raw:
                outcome = "collapsed" if (path, kind, source, target) in groups else "lost"
            else:
                outcome = "absent"
            writer.writerow([path, files[path]["sha256"], roles.get(path, "unscanned"), line, column,
                             kind, *(source or ("", "", "")), json.dumps(choices), reason, raw, kept, outcome])
            summary[kind, outcome] += 1
    provenance = {"revision": revision, "source_sha256": digest, "corpus": corpus,
                  "compiler": index["metadata"]["tool_info"], "python": sys.version.split()[0],
                  "scip_sha256": scip_sha256,
                  "scorer_sha256": hashlib.sha256((repo / "scripts/benchmarks/measure-edge-oracle.sh").read_bytes()).hexdigest(),
                  "binary_sha256": file_sha256(binary),
                  "documents": len(indexed), "queries": len(grouped), "budget": 600}
    with artifact("sites.json").open("x") as output:
        json.dump(provenance, output, sort_keys=True)
    for kind in sorted({s[3] for s in sites}):
        print(corpus, kind, {o: n for (k, o), n in sorted(summary.items()) if k == kind}, file=sys.stderr)


if site_binary:
    from pathlib import Path
    python_sites(site_binary, Path(repo_root))
PYTHON
done
column -t -s $'\t' "${WORK}/summary.tsv"
( set -o noclobber; printf 'silphscope-cache-v1\n' > "${WORK}/.silphscope-disposable" )
