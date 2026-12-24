"""Uses of Go struct fields as `silphscope show Type.field` and as gopls name them.
Usage: field-uses.py ROOT BINARY COUNT
  ROOT: a Go module, COUNT: fields of a fixed random sample. SILPHSCOPE_INDEX_DIR holds the index.
  Prints every wrong place, up to two missed ones per field and the totals.
Used by measure-field-oracle.sh."""

import collections
import concurrent.futures
import json
import pathlib
import random
import re
import subprocess
import sys

root, binary, count = pathlib.Path(sys.argv[1]).resolve(), sys.argv[2], int(sys.argv[3])
fields = []
for path in sorted(root.rglob("*.go")):
    owner = None
    for number, line in enumerate(path.read_text(encoding="utf-8", errors="replace").split("\n"), 1):
        if declared := re.match(r"type (\w+) struct \{", line):
            owner = declared[1]
        elif line.startswith("}"):
            owner = None
        elif owner and (field := re.match(r"\t([A-Za-z_]\w*)\s+[\w*\[(]", line)):
            fields.append((path, number, owner, field[1]))
random.Random(5).shuffle(fields)
fields = fields[:count]


def references(field):
    path, number, _, _ = field
    answer = subprocess.run(["gopls", "references", f"{path}:{number}:2"], capture_output=True, text=True, cwd=root, check=False)
    places = set()
    for line in answer.stdout.split("\n"):
        if place := re.match(r"(.*?):(\d+):", line):
            source = pathlib.Path(place[1]).resolve()
            if source.is_relative_to(root):
                places.add((str(source.relative_to(root)), int(place[2])))
    return places


def text(place):
    return (root / place[0]).read_text(encoding="utf-8", errors="replace").split("\n")[place[1] - 1].strip()[:100]


with concurrent.futures.ThreadPoolExecutor(3) as pool:
    known = list(pool.map(references, fields))
if fields and not any(known):
    sys.exit("field-uses.py: gopls names no reference at all")
verdicts = collections.Counter()
wanted = found = 0
for (_, _, owner, name), places in zip(fields, known):
    answer = subprocess.run([binary, "show", f"{owner}.{name}", "-C", str(root), "--json", "--all", "-b", "100000"], capture_output=True, text=True, check=False)
    shown = {}
    for line in answer.stdout.split("\n"):
        record = json.loads(line) if line.startswith("{") else {}
        if record.get("t") == "edge" and record.get("kind") == "field":
            lines = [record["line"], *map(int, filter(None, str(record.get("also", "")).split(",")))]
            shown.update({(record["path"], number): record["conf"] for number in lines})
    for place, certainty in shown.items():
        verdicts[certainty, place in places] += 1
        if place not in places:
            print(f"wrong {certainty} {owner}.{name} {place[0]}:{place[1]} | {text(place)}")
    missed = sorted(places - set(shown))
    wanted, found = wanted + len(places), found + len(places) - len(missed)
    for place in missed[:2]:
        print(f"missed {owner}.{name} {place[0]}:{place[1]} | {text(place)}")
print(f"{root.name}: fields {len(fields)}, places {wanted}, found {found} ({found * 100 / max(wanted, 1):.1f}%), "
      f"exact right {verdicts['exact', True]} wrong {verdicts['exact', False]}, "
      f"inferred right {verdicts['inferred', True]} wrong {verdicts['inferred', False]}")
