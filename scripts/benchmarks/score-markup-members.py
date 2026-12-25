"""Ask `show FILE::Type.member` for every property and field that Razor files use and compare the lines.
Usage: score-markup-members.py BINARY ROOT USES
  USES comes from markup-uses. Writes the summary, the wrong and the missed lines to stdout.
"""

import collections
import concurrent.futures
import json
import os
import re
import subprocess
import sys

if len(sys.argv) != 4:
    sys.exit(__doc__)
BINARY, ROOT, USES = sys.argv[1], os.path.realpath(sys.argv[2]), sys.argv[3]
MARKUP = (".razor", ".cshtml")
TYPE = re.compile(r"\b(?:class|record(?: struct)?|interface|struct|enum)\s+(\w+)")


def owner(path, line):
    """The last type that starts above a declaration, else the Razor file itself."""
    found = os.path.basename(path).split(".")[0] if path.endswith(MARKUP) else None
    with open(os.path.join(ROOT, path), encoding="utf-8-sig") as text:
        for written in list(text)[:line]:
            named = TYPE.search(written)
            if named and not written.strip().startswith(("//", "*")):
                found = named.group(1)
    return found


def ask(member):
    path, line, name = member
    command = [BINARY, "show", f"{path}::{owner(path, line)}.{name}", "--all", "--json", "--budget", "40000", "-C", ROOT]
    answer = subprocess.run(command, capture_output=True, text=True, check=False).stdout
    found = collections.defaultdict(set)
    for row in map(json.loads, answer.splitlines()):
        if row.get("t") == "edge" and row.get("path", "").endswith(MARKUP):
            lines = [row["line"], *map(int, re.findall(r"\d+", str(row.get("also", ""))))]
            found[row["path"]].update((at, row["conf"]) for at in lines)
    return member, found


# (file, line, name) of the declaration -> (source, holder) -> lines
wanted = collections.defaultdict(lambda: collections.defaultdict(set))
with open(USES, encoding="utf-8") as rows:
    for form, _, source, line, holder, places, name in (row.rstrip("\n").split("\t") for row in rows):
        if form in ("member", "parameter") and source.endswith(MARKUP):
            path, _, at = places.split(";")[0].rsplit(":", 2)
            wanted[path, int(at), name][source, holder].add(int(line))

counts, wrong, missed = collections.Counter(), [], []
with concurrent.futures.ThreadPoolExecutor(3) as pool:
    for member, found in pool.map(ask, sorted(wanted)):
        stated = collections.defaultdict(set)
        for (source, holder), lines in sorted(wanted[member].items()):
            stated[source] |= lines
            counts["pairs"] += 1
            if lines & {at for at, _ in found[source]}:
                counts["found"] += 1
            else:
                missed.append((*member, source, holder, min(lines)))
        for source, lines in found.items():
            for at, confidence in sorted(lines):
                counts[confidence] += 1
                if at not in stated[source]:
                    counts["wrong " + confidence] += 1
                    wrong.append((confidence, *member, source, at))
print(f"members: pairs {counts['pairs']}, found {counts['found']} ({counts['found'] * 100 / max(counts['pairs'], 1):.1f}%); "
      + ", ".join(f"{name} {counts[name]} (wrong {counts['wrong ' + name]})" for name in ("exact", "inferred")))
for label, rows in (("wrong", wrong), ("missed", missed)):
    for row in rows:
        print(label, *row, sep="\t")
