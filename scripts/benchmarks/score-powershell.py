"""Score emitted PowerShell edges against the relations of powershell-calls.py, by form and proof.

Usage: score-powershell.py WORK CORPUS ROOT
  Reads CORPUS.calls.tsv, .methods.tsv, .sites.tsv, .names.tsv and .edges.tsv in WORK. Writes
  CORPUS.wrong.tsv (every edge that is not right, with the reason) and CORPUS.missed.tsv.
  The reference states no variables: a relation to one, by its `$` in the line below ROOT, is unproven.
  Found and missed count pairs of source file and declaration; right and wrong count edges.
"""

import collections
import functools
import os
import re
import sys

work, corpus, root = sys.argv[1:4]
KINDS = {"calls": "call", "tests": "call", "uses": "type", "references": "type", "inherits": "inherit", "imports": "import"}
GROUP = {"command": "call", "method": "call", "new": "call", "type": "type", "inherit": "inherit", "import": "import",
         "property": "property", "mock": "mock", "export": "export"}
ENDINGS = (".ps1", ".psm1", ".psd1")
ORDER = ["scope", "file", "dot", "module", "import", "type", "package", "unique"]


def rows(kind):
    with open(f"{work}/{corpus}.{kind}.tsv", encoding="utf-8") as lines:
        return [line.rstrip("\n").split("\t") for line in lines]


@functools.cache
def text(source):
    with open(os.path.join(root, source), encoding="utf-8", errors="replace") as lines:
        return lines.read().split("\n")


def variable(source, line, name):
    return re.search(rf"\$(?:\{{)?(?:\w+:)?{re.escape(name)}\b", text(source)[line - 1], re.I) is not None


stated, by_line = collections.defaultdict(list), collections.defaultdict(list)
choices = collections.defaultdict(set)
for form, source, line, target, first, last, name, proof in rows("calls"):
    place = (target, int(first), int(last), name.casefold())
    stated[GROUP[form], source, int(line)].append((place, form, proof))
    choices[form, source, int(line), target, place[3], proof].add(place)
pairs = {}
# Overloads that the text does not tell apart are one relation: any of them counts.
for (form, source, line, _, _, proof), places in choices.items():
    sites = pairs.setdefault((form, source, tuple(sorted(places))), [proof, []])
    sites[0] = min(sites[0], proof, key=ORDER.index)
    sites[1].append(line)
over = collections.defaultdict(set)
for target, first, last, name, parents in rows("methods"):
    for parent in filter(None, parents.split(";")):
        path, start, end = parent.rsplit(":", 2)
        over[target, int(first), int(last)].add((path, int(start), int(end)))
reasons = {(source, int(line), name.casefold()): reason for _, source, line, name, reason in rows("sites")}
nested = collections.defaultdict(list)
for kind, path, first, last, name in rows("names"):
    nested[path, int(first)].append((kind, int(last), name.casefold()))


def at(place, target, line):
    return place[0] == target and place[1] <= line <= place[2]


counts, wrong = collections.Counter(), []
reached = collections.defaultdict(lambda: collections.defaultdict(int))
for kind, confidence, source, line, target, target_line, name, source_line, source_name, _ in rows("edges"):
    if kind not in KINDS or not source.lower().endswith(ENDINGS) or not target.lower().endswith(ENDINGS):
        continue
    line, target_line, group = int(line), int(target_line), KINDS[kind]
    if group != "import" and name == target:
        continue  # A path in the text, not a name.
    label = "exact" if confidence == "1" else "inferred"
    reached[source, target][target_line, name.casefold()] = max(reached[source, target][target_line, name.casefold()], 2 if label == "exact" else 1)
    if group == "import":
        right = [entry for (g, s, _), entries in stated.items() if g == "import" and s == source for entry in entries if entry[0][0] == target]
    else:
        entries = [entry for g in ("call", "type", "inherit", "mock", "property", "export") for entry in stated.get((g, source, line), [])]
        right = [entry for entry in entries if at(entry[0], target, target_line)]
    if right:
        proof = min((entry[2] for entry in right), key=ORDER.index)
        counts[group, label, "right" if ORDER.index(proof) < 6 else "right, inferred proof"] += 1
        continue
    same = [entry for entry in ([] if group == "import" else entries) if entry[0][3] == name.casefold()]
    if any((entry[0][0], entry[0][1], entry[0][2]) in parents for entry in same
           for (path, first, last), parents in over.items() if at((path, first, last), target, target_line)):
        counts[group, label, "override"] += 1
        continue
    reason = f"other declaration ({same[0][1]}: {same[0][0][0]}:{same[0][0][1]})" if same else reasons.get((source, line, name.casefold()), "no such relation")
    if reason == "no such relation" and kind == "uses" and variable(source, line, name):
        reason = "a variable"
    verdict = "wrong" if same or reason in ("no such relation", "command of PowerShell or Pester", "declared only in another function, block or test", "not exported", "member of an outer type") else "unproven"
    counts[group, label, verdict] += 1
    wrong.append((verdict, label, group, source, line, name, f"{target}:{target_line}", reason))
found = collections.Counter()
missed = []
for (form, source, places), (proof, lines) in pairs.items():
    place = places[0]
    hits = [value for place in places for (line, name), value in reached[source, place[0]].items()
            if (form == "import" and name == place[0].casefold()) or (form != "import" and place[1] <= line <= place[2] and name == place[3])]
    tier = "proven" if ORDER.index(proof) < 6 else "inferred"
    found[form, tier, "all"] += 1
    if hits:
        found[form, tier, "exact" if max(hits) == 2 else "inferred"] += 1
    else:
        missed.append((form, proof, source, ",".join(map(str, sorted(set(lines))[:5])), f"{place[0]}:{place[1]}", place[3]))
for name, table in (("wrong", wrong), ("missed", missed)):
    with open(f"{work}/{corpus}.{name}.tsv", "w", encoding="utf-8") as out:
        out.writelines("\t".join(map(str, row)) + "\n" for row in sorted(table))
print(f"== {corpus}\nform       proof     pairs  found exact  found inferred  missed")
for form in GROUP:
    for tier in ("proven", "inferred"):
        total = found[form, tier, "all"]
        if total:
            exact, inferred = found[form, tier, "exact"], found[form, tier, "inferred"]
            print(f"{form:10} {tier:8} {total:6} {exact:12} {inferred:15} {total - exact - inferred:7}")
print("edges      label     right  right(inferred proof)  override  unproven  wrong")
for group in ("call", "type", "inherit", "import"):
    for label in ("exact", "inferred"):
        values = [counts[group, label, key] for key in ("right", "right, inferred proof", "override", "unproven", "wrong")]
        if any(values):
            print(f"{group:10} {label:8} {values[0]:6} {values[1]:22} {values[2]:9} {values[3]:9} {values[4]:6}")
