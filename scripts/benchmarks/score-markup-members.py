"""Ask `show FILE::Type.member` for every property and field that Razor or XAML files use.
Usage: score-markup-members.py BINARY ROOT USES razor|xaml FIELDS
  USES comes from markup-uses. A field is no symbol and has no edges: its uses are read on demand.
  Writes every named line to FIELDS in the form of an edge dump, for score-markup.py.
"""

import itertools
import json
import os
import re
import subprocess
import sys

if len(sys.argv) != 6 or sys.argv[4] not in ("razor", "xaml"):
    sys.exit(__doc__)
BINARY, ROOT, USES, LANGUAGE, FIELDS = sys.argv[1], os.path.realpath(sys.argv[2]), *sys.argv[3:]
MARKUP, FORMS = {
    "razor": ((".razor", ".cshtml"), ("member", "parameter")),
    "xaml": ((".xaml", ".axaml"), ("bind", "binding", "static", "attached", "property")),
}[LANGUAGE]
TYPE = re.compile(r"\b(?:class|record(?: struct)?|interface|struct|enum)\s+(\w+)")


def declarations(path, lines):
    """Match requested declaration lines to the innermost type in one pass."""
    found, depth = [(os.path.basename(path).split(".")[0], 0)] if path.endswith(MARKUP) else [], 0
    owners = {}
    with open(os.path.join(ROOT, path), encoding="utf-8-sig") as text:
        for at, written in enumerate(text, 1):
            named = TYPE.search(written)
            if named and not written.strip().startswith(("//", "*")):
                found.append((named.group(1), depth))
            if at in lines:
                owners[at] = found[-1][0] if found else None
                if len(owners) == len(lines):
                    break
            depth += written.count("{") - written.count("}")
            while len(found) > 1 and "}" in written and depth <= found[-1][1]:
                found.pop()
    return owners


def ask(member, owner):
    path, _, name = member
    command = [BINARY, "show", f"{path}::{owner}.{name}", "--all", "--json", "--budget", "40000", "-C", ROOT]
    answer = subprocess.run(command, capture_output=True, text=True, check=False).stdout
    for row in map(json.loads, answer.splitlines()):
        # Relations of a method are edges and stand in the dump.
        if row.get("t") == "edge" and row.get("kind") == "field" and row["path"].endswith(MARKUP):
            for at in (row["line"], *map(int, re.findall(r"\d+", str(row.get("also", ""))))):
                yield row["path"], at, row["conf"], row["name"].rsplit(".", 1)[-1]


# (file, line, name) of the declaration
wanted = set()
with open(USES, encoding="utf-8") as rows:
    for form, _, source, _, _, places, name in (row.rstrip("\n").split("\t") for row in rows):
        if form in FORMS and source.endswith(MARKUP):
            path, _, at = places.split(";")[0].rsplit(":", 2)
            wanted.add((path, int(at), name))

os.environ["RAYON_NUM_THREADS"] = "1"
with open(FIELDS, "w", encoding="utf-8") as out:
    for path, group in itertools.groupby(sorted(wanted), key=lambda member: member[0]):
        members = list(group)
        owners = declarations(path, {line for _, line, _ in members})
        for member in members:
            for source, line, confidence, holder in ask(member, owners.get(member[1])):
                row = ("field", "1" if confidence == "exact" else "2", source, line, path, member[1], member[2], 0, holder, "symbol")
                out.write("\t".join(map(str, row)) + "\n")
