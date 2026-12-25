"""Scores the relations of COBOL sources, JCL, BMS and CICS definitions against cobol-uses.py.

Usage: score-cobol.py PREFIX EDGES
  Reads PREFIX.uses.tsv, PREFIX.decls.tsv and an edge dump of the same tree. A pair is (source file,
  owning paragraph, section or program, target file, target line). Uses whose target is outside of
  the tree, dynamic or only a candidate value are counted, not demanded; an ambiguous one accepts
  each of its targets and demands none. Writes
  PREFIX.wrong.tsv   verdict confidence kind source line owner target name
  PREFIX.missed.tsv  group form source line owner target name detail
"""

import collections
import sys

prefix, edges = sys.argv[1:]
GROUPS = {
    "perform": "paragraph", "perform thru": "paragraph", "perform within": "THRU member", "go to": "GO TO, ALTER, HANDLE",
    "alter": "GO TO, ALTER, HANDLE", "alter to": "GO TO, ALTER, HANDLE", "cics handle": "GO TO, ALTER, HANDLE",
    "sort procedure": "paragraph", "sort procedure thru": "paragraph", "sql whenever": "GO TO, ALTER, HANDLE",
    "call": "program", "cancel": "program", "function": "program", "set entry": "program", "cics link": "program", "cics xctl": "program",
    "copy": "copybook", "include": "copybook", "fd": "file", "cursor": "cursor", "redefines": "field redefines", "qualifier": "field read",
    "sql read": "SQL table", "sql write": "SQL table", "map": "BMS map", "mapset": "BMS map", "cics file": "CICS resource",
    "transaction": "CICS resource", "cics transaction": "CICS resource", "cics program": "CICS resource",
    "jcl program": "JCL program", "ims program": "JCL program", "tso program": "JCL program", "jcl proc": "JCL proc", "jcl member": "JCL member",
    "dd file": "JCL dataset",
    "read": "field read", "write": "field write", "update": "field write", "pass": "field passed",
    "read condition": "condition read", "write condition": "condition set", "update condition": "condition set", "pass condition": "field passed",
    "read file": "file", "write file": "file", "update file": "file", "pass file": "file",
}
COBOL = (".cbl", ".cob", ".cobol", ".cpy", ".jcl", ".prc", ".proc", ".bms", ".csd", ".dcl")
DEMANDED = ("exact", "exact near", "proven", "proven near")


def rows(name):
    with open(name, encoding="utf-8", errors="replace") as lines:
        return [line.rstrip("\n").split("\t") for line in lines]


pairs, accepted, places = {}, set(), collections.defaultdict(set)
states, included = collections.Counter(), collections.defaultdict(set)
for form, source, line, owner_line, owner, state, target, target_line, name, detail in rows(prefix + ".uses.tsv"):
    group = GROUPS.get(form, form)
    states[state] += 1
    if not target:
        continue
    pair = source, int(owner_line), target, int(target_line)
    if group == "copybook":
        included[source, int(line)].add(target)
        pair = source, int(owner_line), target, 0
    accepted.add(pair)
    places[source, int(line)].add(pair[2:])
    if state in DEMANDED:
        pairs.setdefault(pair, []).append((group, form, int(line), owner, name, detail))

sources = {source for source, *_ in accepted}
counts, found, wrong = collections.Counter(), set(), []
for edge in rows(edges):
    kind, confidence, source, line, target, target_line, name, owner_line, owner, sort = edge[:10]
    if not source.lower().endswith(COBOL) or kind in ("contains", "defines", "mentions"):
        continue
    label = "exact" if confidence == "1" else "inferred"
    if source not in sources:
        continue
    owner_line = 0 if sort == "file" else int(owner_line)
    if target in included[source, int(line)]:
        kind, target_line = "copy", 0
    elif kind == "references":
        # A path in a text, such as the name of a template: no word of COBOL.
        counts[label, "path in a text"] += 1
        continue
    elif included[source, int(line)] and kind == "uses":
        # `COPY ASSERT REPLACING COND BY ==FAILURE = 0==` names FAILURE; the reference states such a
        # read where the copybook holds the text.
        counts[label, "name in REPLACING"] += 1
        continue
    pair = source, owner_line, target, int(target_line)
    if pair in accepted:
        verdict = "correct"
        found.add(pair)
    elif pair[2:] in places[source, int(line)]:
        verdict = "wrong source"
        found.update(other for other in accepted if other[0] == source and other[2:] == pair[2:]
                     and any(use[2] == int(line) for use in pairs.get(other, [])))
    else:
        verdict = "wrong"
    counts[label, verdict] += 1
    if verdict != "correct":
        wrong.append((verdict, label, kind, source, line, owner, f"{target}:{target_line}", name))
totals, hits = collections.Counter(), collections.Counter()
with open(prefix + ".missed.tsv", "w", encoding="utf-8") as out:
    for pair, uses in sorted(pairs.items()):
        # One pair can be a read and a write of the same field: each group counts once.
        for group in sorted({use[0] for use in uses}):
            totals[group] += 1
            if pair in found:
                hits[group] += 1
            else:
                _, form, line, owner, name, detail = min(use for use in uses if use[0] == group)
                out.write("\t".join(map(str, (group, form, pair[0], line, owner, f"{pair[2]}:{pair[3]}", name, detail))) + "\n")
with open(prefix + ".wrong.tsv", "w", encoding="utf-8") as out:
    out.writelines("\t".join(map(str, row)) + "\n" for row in sorted(wrong))
print("uses by state:", dict(states))
print(f"pairs {sum(totals.values())}, found {sum(hits.values())} ({sum(hits.values()) * 100 / max(sum(totals.values()), 1):.1f}%)")
for group, total in totals.most_common():
    print(f"  {group}: {total}, found {hits[group]}")
for label in ("exact", "inferred"):
    print(f"  {label}: " + ", ".join(f"{verdict} {counts[label, verdict]}" for verdict in ("correct", "wrong source", "wrong", "path in a text", "name in REPLACING")))
kinds = collections.Counter(row[0] for row in rows(prefix + ".decls.tsv"))
print("declarations:", ", ".join(f"{kind} {number}" for kind, number in kinds.most_common()))
