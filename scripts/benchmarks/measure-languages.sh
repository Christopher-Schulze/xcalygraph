#!/usr/bin/env bash
# Language scorecard against upstream Graphify: for every language the relations Graphify reports
# inside the pinned corpora, how many of them SilphScope has too, and SilphScope's own totals.
# Graphify output is a candidate list, never evidence of correctness: the misses are listed for a
# check against source (AGENTS.md, Upstream reference).
# Usage: scripts/benchmarks/measure-languages.sh [--binary PATH] [--misses LANGUAGE] [CORPUS...]
#   Corpora: .cache/edge-baseline/roots.tsv (name, commit, snapshot, path); default all.
#   --binary PATH: also time full build and unchanged refresh of this release binary.
#   --misses LANGUAGE: list that language's misses with their source lines instead of the table.
#   Graphify's relations and times are kept per snapshot and Graphify version in
#   .cache/languages/ (8 MB, regenerable), so later runs only build SilphScope's side.
#   Matching as in compare-depth.sh: source file and target file with the line (+-1), or the same
#   source file naming the same target. Minified lines and calls on the target's own line are not
#   counted: SilphScope leaves the former out on purpose, the latter are Graphify self matches.
# Requires: graphify 0.9.97 for corpora not measured yet, python3, Cargo.
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && printf '%s.' "$PWD")"
REPO_ROOT="${REPO_ROOT%.}"
readonly REPO_ROOT
binary="" misses=""
while (( $# )); do
  case "$1" in
    --binary) binary="${2:?--binary needs a path}"; shift 2 ;;
    --misses) misses="${2:?--misses needs a language}"; shift 2 ;;
    -*) echo "usage: measure-languages.sh [--binary PATH] [--misses LANGUAGE] [CORPUS...]" >&2; exit 2 ;;
    *) break ;;
  esac
done
cd "${REPO_ROOT}"
[[ -f .cache/edge-baseline/roots.tsv ]] || { echo "measure-languages.sh: no local corpora" >&2; exit 1; }
dumper="$(cargo test --locked --bins --no-run --message-format=json | python3 -I -c '
import json, sys
found = [item["executable"] for item in map(json.loads, sys.stdin)
         if item.get("executable") and item["target"]["name"] == "silphscope" and item["profile"]["test"]]
print(found[0] if len(found) == 1 else "")')"
[[ -x "${dumper}" ]] || { echo "measure-languages.sh: Cargo reported no test binary" >&2; exit 1; }
work="$(mktemp -d "${REPO_ROOT}/.cache/languages-run.XXXXXXXX")"
readonly work
trap 'rm -rf -- "${work}"' EXIT
mkdir -p .cache/languages
python3 -I - "${REPO_ROOT}" "${work}" "${dumper}" "${binary}" "${misses}" "$@" <<'PYTHON'
import collections
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import time

repo, work = Path(sys.argv[1]), Path(sys.argv[2])
dumper, binary, misses, chosen = sys.argv[3], sys.argv[4], sys.argv[5], set(sys.argv[6:])
FAMILIES = {"calls": {"calls", "tests", "uses"}, "inherits": {"inherits", "implements"},
            "implements": {"inherits", "implements"}, "imports": {"imports", "uses", "references"}}
C_FAMILY = {"h", "hh", "hpp", "hxx", "c", "cc", "cpp", "cxx", "m", "mm"}
LANGUAGES = {
    "go": "go", "rust": "rs", "typescript": "ts tsx mts cts", "javascript": "js jsx mjs cjs",
    "python": "py", "java": "java", "kotlin": "kt kts", "scala": "scala sc", "groovy": "groovy gradle",
    "csharp": "cs", "vbnet": "vb", "c": "c h", "cpp": "cc cpp hpp hh cxx hxx", "objc": "m mm",
    "swift": "swift", "ruby": "rb", "php": "php", "lua": "lua", "zig": "zig", "elixir": "ex exs",
    "erlang": "erl hrl", "dart": "dart", "julia": "jl", "r": "r", "ocaml": "ml mli",
    "fortran": "f f90", "pascal": "pas dpr", "lisp": "lisp asd", "solidity": "sol",
    "powershell": "ps1 psm1", "bash": "sh bash bats", "sql": "sql", "terraform": "tf", "robot": "robot",
    "apex": "cls trigger", "razor": "razor cshtml", "ejs": "ejs", "jinja": "j2 jinja jinja2",
    "cobol": "cbl cob cobol cpy", "xaml": "xaml", "vue": "vue", "svelte": "svelte",
}
BY_EXTENSION = {extension: name for name, list_ in LANGUAGES.items() for extension in list_.split()}


def language(path):
    if path.endswith(".blade.php"):
        return "blade"
    name = path.rsplit("/", 1)[-1]
    return BY_EXTENSION.get(name.rsplit(".", 1)[-1].lower(), "other") if "." in name else "other"


def unit(path):
    stem, dot, extension = path.rpartition(".")
    return stem if dot and extension in C_FAMILY else path


def plain(label):
    return (label or "").strip().lstrip(".-+").removesuffix("()").lower()


def line_of(location):
    digits = location[1:].split("-")[0] if isinstance(location, str) and location.startswith("L") else ""
    return int(digits) if digits.isdigit() else 0


def timed(command, cwd, environment):
    started = time.monotonic()
    result = subprocess.run(command, cwd=cwd, env=environment, capture_output=True)
    if result.returncode:
        raise SystemExit(f"measure-languages.sh: {command[0]} failed: {result.stderr[-400:]!r}")
    return round(time.monotonic() - started, 3)


def upstream(name, snapshot, root):
    """Graphify's in-corpus relations and its build and refresh time, once per snapshot."""
    stored = repo / ".cache/languages" / f"{name}.{snapshot[:16]}.graphify-0.9.97.json"
    if stored.exists():
        return json.loads(stored.read_text())
    tool = shutil.which("graphify")
    version = subprocess.run([tool or "false", "--version"], capture_output=True, text=True).stdout
    if "graphify 0.9.97" not in version.splitlines():
        raise SystemExit("measure-languages.sh: graphify 0.9.97 is required for " + name)
    copy = work / "copy"
    shutil.copytree(root, copy, symlinks=True, ignore=shutil.ignore_patterns("graphify-out"))
    environment = dict(ENVIRONMENT, PYTHONHASHSEED="0", PYTHONSAFEPATH="1", PYTHONDONTWRITEBYTECODE="1")
    times = [timed([tool, "update", "."], copy, environment) for _ in range(2)]
    graph = json.loads((copy / "graphify-out/graph.json").read_text())
    shutil.rmtree(copy)
    nodes = {node["id"]: node for node in graph["nodes"]}
    links = graph["links"]
    real = {link["target"] for link in links if link.get("relation") == "contains"}
    real |= {link["source"] for link in links if link.get("relation") == "method"}
    labels = {plain(nodes[node].get("label")) for node in real if node in nodes}
    rows = []
    for link in links:
        relation, target = link.get("relation"), nodes.get(link["target"], {})
        source = link.get("source_file") or nodes.get(link["source"], {}).get("source_file")
        if relation not in FAMILIES or not source or not target.get("source_file"):
            continue
        if relation == "imports" and source == target["source_file"]:
            continue
        # A base type without a definition in the corpus is a stub, no relation.
        if relation in {"inherits", "implements"} and link["target"] not in real \
                and plain(target.get("label")) not in labels:
            continue
        rows.append([relation, source, line_of(link.get("source_location")), target["source_file"],
                     line_of(target.get("source_location")), target.get("label") or ""])
    result = {"times": times, "relations": rows}
    partial = work / "upstream.json"
    partial.write_text(json.dumps(result))
    partial.rename(stored)
    return result


ENVIRONMENT = {"PATH": os.environ["PATH"], "HOME": str(work), "TMPDIR": str(work),
               "GIT_CONFIG_GLOBAL": "/dev/null", "GIT_CONFIG_NOSYSTEM": "1"}
total, found, own = collections.Counter(), collections.Counter(), collections.Counter()
listed, times = [], []
roots = [line.split("\t") for line in (repo / ".cache/edge-baseline/roots.tsv").read_text().splitlines()]
unknown = chosen - {row[0] for row in roots}
if unknown:
    raise SystemExit("measure-languages.sh: unknown corpus: " + ", ".join(sorted(unknown)))
for name, _, snapshot, root in roots:
    if chosen and name not in chosen:
        continue
    theirs = upstream(name, snapshot, root)
    dump = work / "edges.tsv"
    dump.unlink(missing_ok=True)
    timed([dumper, "dump_edges", "--ignored"], repo,
          dict(ENVIRONMENT, SILPHSCOPE_DUMP_ROOT=root, SILPHSCOPE_DUMP_FILE=str(dump)))
    places, names = collections.defaultdict(set), set()
    for row in dump.read_text().splitlines():
        kind, _, source, line, target, _, label = row.split("\t")[:7]
        places[(source, unit(target))].add((kind, int(line)))
        names.add((source, kind, label.lower()))
        own[(language(source), kind)] += 1
    texts = {}
    for relation, source, line, target, target_line, label in theirs["relations"]:
        if source not in texts:
            try:
                texts[source] = (Path(root) / source).read_text(errors="replace").splitlines()
            except OSError:
                texts[source] = []
        text = texts[source][line - 1] if 0 < line <= len(texts[source]) else ""
        if relation == "calls" and (len(text) > 1000 or (source, line) == (target, target_line)):
            continue
        key = (language(source), "inherits" if relation == "implements" else relation)
        total[key] += 1
        if any((source, kind, plain(label)) in names for kind in FAMILIES[relation]) or any(
                kind in FAMILIES[relation] and (relation == "imports" or not line or abs(ours - line) <= 1)
                for kind, ours in places[(source, unit(target))]):
            found[key] += 1
        elif key[0] == misses:
            listed.append(f"{relation} {name} {source}:{line} -> {label} {target}:{target_line}\n    {text.strip()[:160]}")
    if binary:
        command = [str(Path(binary).resolve()), "index", "-C", root, "--index-dir", str(work / "index")]
        times.append((name, *(timed(command, work, ENVIRONMENT) for _ in range(2)), *theirs["times"]))
        shutil.rmtree(work / "index")
if misses:
    print("\n".join(listed) or "no misses")
    raise SystemExit
print("language\tcalls\tfound\tinherits\tfound\timports\tfound\tour calls\tour inherits\tour imports")
for name in sorted({key[0] for key in total} | {key[0] for key in own}):
    ours = [sum(own[(name, kind)] for kind in kinds) for kinds in
            (("calls", "tests", "uses"), ("inherits", "implements"), ("imports",))]
    theirs = [counter[(name, relation)] for relation in ("calls", "inherits", "imports") for counter in (total, found)]
    print(name, *theirs, *ours, sep="\t")
if times:
    print("\ncorpus\tbuild s\trefresh s\tGraphify build s\tGraphify refresh s")
    for row in times:
        print(*row, sep="\t")
PYTHON
