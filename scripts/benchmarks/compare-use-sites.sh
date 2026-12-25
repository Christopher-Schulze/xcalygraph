#!/usr/bin/env bash
# Compare which use sites of a function SilphScope and upstream Graphify know, per language. The
# reference is the source text, read by neither tool: for a callable whose name one declaration of
# the corpus has, every other code line that calls it is a use (every line with the word where calls
# need no brackets). Reported per language: sites, the
# share that each tool knows with the exact line, lines a tool names that do not hold the word
# (false), bytes and covered sites of the default answer (`show` against `explain`), and the time
# of a full build and of refreshes after a changed body and after a new declaration.
# Usage: scripts/benchmarks/compare-use-sites.sh --binary PATH [--names N] [--misses LANGUAGE] [CORPUS...]
#   Corpora: .cache/edge-baseline/roots.tsv; default all. Each is copied to a temporary directory
#   inside .cache/, which is removed at the end. --names: callables per corpus and language (40).
#   --misses LANGUAGE lists the sites that SilphScope lacks instead of the table.
# Requires: graphify 0.9.97, python3.
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && /bin/pwd -P)"
readonly REPO_ROOT
binary="" names=40 misses=""
while (( $# )); do
  case "$1" in
    --binary) binary="${2:?--binary needs a path}"; shift 2 ;;
    --names) names="${2:?--names needs a number}"; shift 2 ;;
    --misses) misses="${2:?--misses needs a language}"; shift 2 ;;
    -*) echo "usage: compare-use-sites.sh --binary PATH [--names N] [--misses LANGUAGE] [CORPUS...]" >&2; exit 2 ;;
    *) break ;;
  esac
done
[[ -x "${binary}" ]] || { echo "compare-use-sites.sh: --binary PATH is required" >&2; exit 2; }
[[ -f "${REPO_ROOT}/.cache/edge-baseline/roots.tsv" ]] || { echo "compare-use-sites.sh: no local corpora" >&2; exit 1; }
version="$(graphify --version 2>/dev/null || true)"
[[ $'\n'"${version}"$'\n' == *$'\ngraphify 0.9.97\n'* ]] || { echo "compare-use-sites.sh: graphify 0.9.97 is required" >&2; exit 1; }
work="$(mktemp -d "${REPO_ROOT}/.cache/use-sites.XXXXXXXX")"
readonly work
trap 'rm -rf -- "${work}"' EXIT
python3 -I - "${REPO_ROOT}" "${work}" "$(cd "$(dirname "${binary}")" && /bin/pwd -P)/$(basename "${binary}")" "${names}" "${misses}" "$@" <<'PYTHON'
import collections
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import time

repo, work, binary, limit, misses = Path(sys.argv[1]), Path(sys.argv[2]), sys.argv[3], int(sys.argv[4]), sys.argv[5]
chosen = set(sys.argv[6:])
ENVIRONMENT = {"PATH": os.environ["PATH"], "HOME": str(work), "TMPDIR": str(work), "PYTHONHASHSEED": "0",
               "PYTHONSAFEPATH": "1", "PYTHONDONTWRITEBYTECODE": "1", "SILPHSCOPE_INDEX_DIR": str(work / "index")}
CALLABLE = {"fn", "method", "macro", "task"}
SLASH = {"go", "rust", "typescript", "javascript", "java", "kotlin", "scala", "groovy", "csharp", "c", "cpp",
         "objc", "swift", "dart", "zig", "solidity", "php", "apex", "vue", "svelte", "astro", "pascal"}
HASH = {"python", "ruby", "bash", "julia", "r", "elixir", "powershell", "robot", "php", "terraform"}
OTHER = {"lua": "--", "sql": "--", "lisp": ";", "erlang": "%", "fortran": "!", "vbnet": "'"}
WORD = re.compile(r"[A-Za-z_][A-Za-z_0-9]*")
# A declaration without a body and one of the same name inside of a function are no uses.
DECLARED = re.compile(r"\b(?:fun|func|function|fn|def|procedure|property|sub|-type|-spec)\s", re.I)
# Where a call has brackets a word without them may be a field or a local of the same name.
CALLED = re.compile(r"(?<![#\w])([A-Za-z_][A-Za-z_0-9]*)!?(?:::)?(?:<[^()]*>)?\(")
BRACKETS = {"go", "rust", "typescript", "javascript", "java", "kotlin", "scala", "groovy", "csharp", "vbnet", "c",
            "cpp", "swift", "dart", "zig", "solidity", "php", "apex", "python", "julia", "r", "erlang", "vue",
            "svelte", "astro"}
IMPORT = re.compile(r"^\s*(import|from|use|using|require|include|#\s*include|#\s*import|export\s*\{|export\s+\*|"
                    r"-?export|open|alias|package|namespace)\b")


def run(command, cwd):
    started = time.monotonic()
    result = subprocess.run(command, cwd=cwd, env=ENVIRONMENT, capture_output=True, text=True, errors="replace")
    return round(time.monotonic() - started, 3), result


def code_lines(text, language):
    """The lines without comments and texts."""
    keep = lambda match: re.sub(r"[^\n]", " ", match.group())
    if language in SLASH | {"css"}:
        text = re.sub(r"/\*.*?\*/", keep, text, flags=re.S)
    if language in {"go", "typescript", "javascript"}:
        text = re.sub(r"`[^`]*`", keep, text)
    if language in {"typescript", "javascript", "vue", "svelte", "astro"}:
        text = re.sub(r"^\s*(?:import|export)\b[^;'\"()=]*\bfrom\b", keep, text, flags=re.M)
    if language == "python":
        text = re.sub(r"\"\"\".*?\"\"\"|'''.*?'''", keep, text, flags=re.S)
    if language == "ocaml" or language == "pascal":
        text = re.sub(r"\(\*.*?\*\)", keep, text, flags=re.S)
    if language == "pascal":
        text = re.sub(r"\{.*?\}", keep, text, flags=re.S)
    lines = []
    for line in text.split("\n"):
        line = re.sub(r"\"(?:[^\"\\]|\\.)*\"|'(?:[^'\\]|\\.)*'|`[^`]*`", " ", line)
        for mark in (["//"] if language in SLASH else []) + (["#"] if language in HASH else []) + \
                ([OTHER[language]] if language in OTHER else []):
            line = line.split(mark)[0]
        lines.append(line)
    return lines


def sites_of(answer, files):
    """`@ caller path:line+byte kind target path:line`: the direct sites of a `show --all`. A caller
    without a path stands in the file of the caller above."""
    found, path = set(), answer.split(":", 1)[0]
    for line in answer.splitlines():
        direct = line.startswith("@ ")
        for place in re.finditer(r":(\d+)(?=[+,\s-]|$)", line):
            words = line[:place.start()].split(" ")
            # A path may hold blanks: the longest one that is a file.
            named = (" ".join(words[at:]) for at in range(len(words)))
            path = next((it for it in named if it in files), path)
            if direct:
                found.add((path, int(place.group(1))))
                break
    return found


def shown(answer, files):
    """Every place with a path that a default answer of either tool names."""
    found, path = set(), ""
    for line in answer.splitlines():
        for place in re.finditer(r":L?(\d+(?:,\d+)*)", line):
            words = line[:place.start()].split(" ")
            path = next((it for it in (" ".join(words[at:]) for at in range(len(words))) if it in files), path)
            found |= {(path, int(number)) for number in place.group(1).split(",")}
    return found


rows = collections.defaultdict(collections.Counter)
times = []
for line in (repo / ".cache/edge-baseline/roots.tsv").read_text().splitlines():
    name, _, _, root = line.split("\t")
    if chosen and name not in chosen:
        continue
    ours, theirs = work / "ours", work / "theirs"
    for copy in (ours, theirs):
        shutil.copytree(root, copy, symlinks=True, ignore=shutil.ignore_patterns("graphify-out", ".git"))
    build = [run([binary, "index", "-C", str(ours)], work)[0], run(["graphify", "update", "."], theirs)[0]]
    graph = json.loads((theirs / "graphify-out/graph.json").read_text())
    nodes = {node["id"]: node for node in graph["nodes"]}
    their_lines = collections.defaultdict(set)
    for node in graph["nodes"]:
        place = str(node.get("source_location") or "L0")[1:].split("-")[0]
        if place.isdigit():
            their_lines[(node.get("source_file"), int(place))].add(node["id"])
    their_uses = collections.defaultdict(set)
    for link in graph["links"]:
        place = str(link.get("source_location") or "L0")[1:].split("-")[0]
        if link.get("relation") not in {"contains", "method"} and place.isdigit():
            their_uses[link["target"]].add((link.get("source_file"), int(place)))
    languages, declared = {}, collections.defaultdict(list)
    for folder, _, files in os.walk(ours):
        for file in files:
            path = str((Path(folder) / file).relative_to(ours))
            asked = [path]
            while asked:
                card = run([binary, "show", asked.pop(), "--all", "-b", "60000", "--json", "-C", str(ours)], work)[1].stdout
                for at, row in enumerate(json.loads(text) for text in card.splitlines() if text.startswith("{")):
                    if row.get("t") == "file" and row["path"] == path:
                        languages[path] = row["kind"]
                    elif row.get("path") == path and (row.get("t") == "sym" or row.get("rel") == "member"):
                        row.setdefault("kind", "method")
                        row.setdefault("end", row["line"] + 40)
                        if row["kind"] in {"class", "struct", "enum", "iface", "trait"} and row.get("t") == "sym":
                            if at:
                                asked.append(f"{path}:{row['line']}")
                            continue
                        known = declared[re.split(r"[.:]+", row["name"])[-1]]
                        if all((it["path"], it["line"]) != (path, row["line"]) for it in known):
                            known.append(row)
    words, texts = collections.defaultdict(set), {}
    for path, language in languages.items():
        try:
            texts[path] = (ours / path).read_text(errors="replace").split("\n")
        except OSError:
            continue
        for number, text in enumerate(code_lines("\n".join(texts[path]), language), 1):
            if not IMPORT.match(text) and not DECLARED.search(text):
                for word in (CALLED if language in BRACKETS else WORD).findall(text):
                    words[word].add((path, number))
    candidates = collections.defaultdict(list)
    for word, own in declared.items():
        if len(own) != 1 or own[0]["kind"] not in CALLABLE or len(word) < 8 or not WORD.fullmatch(word):
            continue
        language, place = languages.get(own[0]["path"]), (own[0]["path"], own[0]["line"])
        # A line may hold the decorator above; the declaration itself and recursion are no use.
        uses = {it for it in words[word] if languages.get(it[0]) == language
                and not (it[0] == place[0] and place[1] - 3 <= it[1] <= max(place[1] + 3, own[0]["end"]))}
        known = [node for near in range(-3, 4) for node in their_lines.get((place[0], place[1] + near), ())
                 if word.lower() in str(nodes[node].get("label", "")).lower()]
        if uses:
            candidates[language].append((word, own[0], uses, known))
    for language, items in candidates.items():
        items.sort(key=lambda item: hashlib.sha256((name + item[0]).encode()).hexdigest())
        # A name of two declarations has no card without a path; the constructor is the class.
        unique = lambda item: run([binary, "show", item[0], "-C", str(ours)], work)[1].returncode == 0
        items = [item for item in items[:3 * limit] if item[1]["name"].count(item[0]) == 1 and unique(item)]
        for place, (word, symbol, uses, known) in enumerate(items[:limit]):
            row = rows[language]
            card = run([binary, "show", f"{symbol['path']}:{symbol['line']}", "--all", "-b", "60000", "-C", str(ours)], work)[1].stdout
            own_sites = {it for it in sites_of(card, texts) if it != (symbol["path"], symbol["line"])}
            near = lambda found: {it for it in uses if it in found}
            row["sites"] += len(uses)
            row["names"] += 1
            row["ours"] += len(near(own_sites))
            other = set().union(*(their_uses[node] for node in known)) if known else set()
            row["theirs"] += len(near(other))
            row["their nodes"] += bool(known)
            holds = lambda it: word.lower() in "".join(texts.get(it[0], [""])[max(0, it[1] - 1):it[1]]).lower()
            incoming = {it for it in own_sites if it[0] in texts}
            row["our claims"] += len(incoming & words[word])
            for it in sorted(uses - own_sites):
                if misses == language:
                    print(f"{name} {word} {it[0]}:{it[1]} {texts[it[0]][it[1] - 1].strip()[:120]}")
            row["their claims"] += len(other)
            row["their false"] += sum(not holds(it) for it in other if it[0] in texts)
            if place < 8:
                answers = [run([binary, "show", f"{symbol['path']}:{symbol['line']}", "-C", str(ours)], work)[1].stdout,
                           run(["graphify", "explain", known[0]], theirs)[1].stdout if known else ""]
                for tool, answer in zip(("our", "their"), answers):
                    row[f"{tool} bytes"] += len(answer.encode())
                    row[f"{tool} shown"] += len(uses & shown(answer, texts))
                row["asked"] += len(uses)
    # The same edit for both: a body, then a declaration of its own.
    largest = max((path for path in texts if languages[path] not in {None, "markdown", "json", "yaml"}
                   and len(texts[path]) < 3000), key=lambda path: len(texts[path]), default=None)
    refresh = []
    for change in range(2):
        for copy in (ours, theirs):
            target = copy / largest
            lines = target.read_text(errors="replace").split("\n")
            target.write_text("\n".join(lines[:-1] + ([""] if change == 0 else [lines[0], ""]) + lines[-1:]))
        refresh += [run([binary, "index", "-C", str(ours)], work)[0], run(["graphify", "update", "."], theirs)[0]]
    times.append((name, *build, *refresh))
    for path in (ours, theirs, work / "index"):
        shutil.rmtree(path, ignore_errors=True)
if misses:
    raise SystemExit
print("language\tnames\tsites\tours\ttheirs\tour share\ttheir share\ttheir nodes\ttheir claims\ttheir false"
      "\tasked\tour shown\tour bytes\ttheir shown\ttheir bytes")
for language, row in sorted(rows.items(), key=lambda item: str(item[0])):
    share = lambda tool: f"{100 * row[tool] / row['sites']:.1f}"
    print(language, row["names"], row["sites"], row["ours"], row["theirs"], share("ours"), share("theirs"),
          row["their nodes"], row["their claims"], row["their false"], row["asked"], row["our shown"],
          row["our bytes"], row["their shown"], row["their bytes"], sep="\t")
print("\ncorpus\tbuild s\tGraphify\tchanged body s\tGraphify\tadded line s\tGraphify")
for row in times:
    print(*row, sep="\t")
PYTHON
