#!/usr/bin/env bash
# Language scorecard against upstream Graphify: for every language the relations Graphify reports
# inside the pinned corpora, how many of them SilphScope has too, and SilphScope's own totals.
# Graphify output is a candidate list, never evidence of correctness: the misses are listed for a
# check against source (AGENTS.md, Upstream reference).
# Usage: scripts/benchmarks/measure-languages.sh [--binary PATH] [--misses LANGUAGE] [--inventory FILE] [CORPUS...]
#   Corpora: .cache/edge-baseline/roots.tsv (name, commit, snapshot, path); default all.
#   --binary PATH: also time full build and unchanged refresh of this release binary.
#   --misses LANGUAGE: list that language's misses with their source lines instead of the table.
#   --inventory FILE: create a source-bound TSV of every snapshot path and its product classification.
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
binary="" misses="" inventory=""
while (( $# )); do
  case "$1" in
    --binary) binary="${2:?--binary needs a path}"; shift 2 ;;
    --misses) misses="${2:?--misses needs a language}"; shift 2 ;;
    --inventory) inventory="${2:?--inventory needs a new file}"; shift 2 ;;
    -*) echo "usage: measure-languages.sh [--binary PATH] [--misses LANGUAGE] [--inventory FILE] [CORPUS...]" >&2; exit 2 ;;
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
python3 -I - "${REPO_ROOT}" "${work}" "${dumper}" "${binary}" "${misses}" "${inventory}" "$@" <<'PYTHON'
import collections
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import time

repo, work = Path(sys.argv[1]), Path(sys.argv[2])
dumper, binary, misses, inventory = sys.argv[3:7]
chosen = set(sys.argv[7:])
FAMILIES = {"calls": {"calls", "tests", "uses"}, "inherits": {"inherits", "implements"},
            "implements": {"inherits", "implements"}, "imports": {"imports", "uses", "references"}}
C_FAMILY = {"h", "hh", "hpp", "hxx", "c", "cc", "cpp", "cxx", "m", "mm"}

def scan_inventory(root, snapshot, name, revision):
    source = Path(root)
    subprocess.run(["bash", str(repo / "scripts/utils/prepare-corpus.sh"), "--verify", root],
                   check=True, stdout=subprocess.DEVNULL, env=ENVIRONMENT)
    metadata = json.loads((source.parent / "snapshot.json").read_text())
    if metadata["source_sha256"] != snapshot:
        raise SystemExit(f"measure-languages.sh: {name} snapshot mismatch")
    dump = work / "edges.tsv"
    files = work / "files.tsv"
    dump.unlink(missing_ok=True)
    files.unlink(missing_ok=True)
    timed([dumper, "--ignored", "--exact", "resolve::tests::precision_tools::dump_edges"], repo,
          dict(ENVIRONMENT, SILPHSCOPE_DUMP_ROOT=root, SILPHSCOPE_DUMP_FILE=str(dump),
               SILPHSCOPE_DUMP_INVENTORY=str(files)))
    scanned = {}
    for row in files.read_text().splitlines():
        path, language, role = row.split("\t")
        scanned[path] = (language, role)
    if inventory:
        for item in metadata["source"]["files"]:
            path = item["path"]
            language, role = scanned.get(path, ("unscanned", "unscanned"))
            inventory_rows.append((name, revision, snapshot, path, item["sha256"], language, role))
    return dump, scanned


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
listed, times, inventory_rows = [], [], []
roots = [line.split("\t") for line in (repo / ".cache/edge-baseline/roots.tsv").read_text().splitlines()]
if not roots:
    raise SystemExit("measure-languages.sh: no pinned roots")
if inventory and os.path.lexists(inventory):
    raise SystemExit("measure-languages.sh: inventory file already exists")
unknown = chosen - {row[0] for row in roots}
if unknown:
    raise SystemExit("measure-languages.sh: unknown corpus: " + ", ".join(sorted(unknown)))
for name, revision, snapshot, root in roots:
    if chosen and name not in chosen:
        continue
    dump, scanned = scan_inventory(root, snapshot, name, revision)
    theirs = upstream(name, snapshot, root)
    places, names = collections.defaultdict(set), set()
    for row in dump.read_text().splitlines():
        kind, _, source, line, target, _, label = row.split("\t")[:7]
        places[(source, unit(target))].add((kind, int(line)))
        names.add((source, kind, label.lower()))
        own[(scanned[source][0], kind)] += 1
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
        language = scanned[source][0] if source in scanned else "unscanned"
        key = (language, "inherits" if relation == "implements" else relation)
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
if inventory:
    with Path(inventory).open("x", encoding="utf-8") as output:
        print("corpus", "revision", "source_sha256", "path", "file_sha256", "language", "role",
              sep="\t", file=output)
        for row in inventory_rows:
            print(*row, sep="\t", file=output)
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
