"""Score the relations of Terraform files against the references that the HCL parser reads.
Usage: score-terraform.py ROOT USES EDGES FILES INCORRECT MISSED
  USES comes from terraform-uses; EDGES is an edge dump of the tree ROOT, FILES its inventory: a file
  that Git ignores is no part of it. A command that names a file is right. A pair is one source block
  (the file for blocks without a symbol) and one address in one directory. Writes the relations
  that no reference states and the pairs without a relation, the summary to stdout."""

import collections
import os
import re
import sys

ROOT, USES, EDGES, FILES, INCORRECT, MISSED = sys.argv[1:]
SUFFIXES = (".tf", ".tfvars", ".hcl")


def rows(name):
    with open(name, encoding="utf-8") as lines:
        return [line.rstrip("\n").split("\t") for line in lines]


def names_file(source, line, target):
    """`sed -i .. ../kustomize/kustomization.yaml` in a command."""
    with open(os.path.join(ROOT, source), encoding="utf-8") as text:
        written = text.read().split("\n")[int(line) - 1]
    folder = os.path.dirname(source)
    return any(os.path.normpath(os.path.join(folder, word)) == target for word in re.findall(r"[\w./-]+", written) if "/" in word)


indexed = {row[0] for row in rows(FILES)}
# (source file, source address, target directory, target address) -> what the parser states.
forms, places, lines, blocks = {}, collections.defaultdict(set), collections.defaultdict(set), {}
for form, source, line, holder, holder_line, target, first, last, name in rows(USES):
    if source not in indexed:
        continue
    key = (source, holder, os.path.dirname(target), name)
    forms.setdefault(key, form)
    if form in ("reference", "depends_on"):
        forms[key] = "reference" if "reference" in (form, forms[key]) else form
    places[key].add((target, int(first), int(last)))
    lines[key].add(int(line))
    blocks[(source, holder)] = int(holder_line)

counts, found, late, incorrect = collections.Counter(), set(), [], []
by_target = collections.defaultdict(set)
for key in forms:
    by_target[(key[0], key[2], key[3])].add(key)
for edge in rows(EDGES):
    kind, confidence, source, line, target, target_line, name, _, holder, sort = edge[:10]
    if not source.endswith(SUFFIXES) or kind in ("contains", "defines"):
        continue
    label = "exact" if confidence == "1" else "inferred"
    if kind == "imports":
        name = target
    stated = by_target[(source, os.path.dirname(target), name)]
    # A block without a symbol speaks for its file; an import is a relation of the file.
    match = {key for key in stated
             if (sort == "file" and (int(line) in lines[key] or kind == "imports")) or key[1] == holder}
    match = {key for key in match
             if any(place == target and first <= int(target_line) <= last for place, first, last in places[key])}
    if match:
        counts[label, "correct"] += 1
        found |= match
        if not any(int(line) in lines[key] for key in match):
            late.append((source, line, name))
    elif kind == "references" and names_file(source, line, target):
        counts[label, "correct"] += 1
    else:
        verdict = "wrong source" if stated else "wrong"
        counts[label, verdict] += 1
        incorrect.append((verdict, label, kind, source, line, holder, f"{target}:{target_line}", name))
missed = sorted(set(forms) - found)
with open(INCORRECT, "w", encoding="utf-8") as out:
    out.writelines("\t".join(row) + "\n" for row in incorrect)
with open(MISSED, "w", encoding="utf-8") as out:
    for key in missed:
        target, first, _ = min(places[key])
        out.write(f"{forms[key]}\t{key[0]}\t{min(lines[key])}\t{key[1]}\t{target}:{first}\t{key[3]}\n")
print(f"pairs {len(forms)}, found {len(found)} ({len(found) * 100 / max(len(forms), 1):.1f}%), missed {len(missed)}, wrong line {len(late)}")
for form, total in sorted(collections.Counter(forms.values()).items()):
    print(f"  {form}: {total}, found {sum(forms[key] == form for key in found)}")
for label in ("exact", "inferred"):
    print(f"  {label}: " + ", ".join(f"{verdict} {counts[label, verdict]}" for verdict in ("correct", "wrong source", "wrong")))
