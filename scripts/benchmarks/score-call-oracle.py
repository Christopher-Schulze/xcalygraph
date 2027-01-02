"""Score emitted call edges against the calls a compiler binds.
Usage: score-call-oracle.py WORK CORPUS [--accuracy LANGUAGE REFERENCES] SUFFIX...
  With --accuracy read compiler tables from REFERENCES/LANGUAGE and print one accuracy TSV row.
  Reads CORPUS.calls.tsv, CORPUS.methods.tsv and CORPUS.edges.tsv in WORK; SUFFIX names the source
  files that count. A target that CORPUS.compiled.tsv, if there is one, does not name belongs to
  another variant of the build and stays unknown, as does a call of the form `skipped`, which has no
  target; at one of the form `external` every claim is wrong. SUFFIX `*` takes the files that
  CORPUS.calls.tsv names. The form `also` names a second right target of a call: the constructor beside its class.
  A recursive call and one that makes the type around it are no relations of the graph on purpose:
  CORPUS.bodies.tsv, if there is one, names the first line, the last line and the kind of every
  function and type. Writes CORPUS.incorrect.tsv and CORPUS.missed.tsv, the summary to stdout.
Used by measure-accuracy.sh and the measure-*-oracle.sh of single languages."""

import collections
import os
import sys

work, corpus = sys.argv[1:3]
references = work
language = None
if sys.argv[3:4] == ["--accuracy"]:
    language, root = sys.argv[4:6]
    references = os.path.join(root, language)
suffixes = tuple(sys.argv[6:] if language is not None else sys.argv[3:])


def rows(kind, directory=work):
    with open(f"{directory}/{corpus}.{kind}.tsv", encoding="utf-8") as lines:
        for line in lines:
            yield line.rstrip("\n").split("\t")


# (file, line, name) of a call -> targets (file, first line, last line).
calls = collections.defaultdict(set)
skipped = set()
outside = set()
also = collections.defaultdict(set)
source_files = set() if suffixes == ("*",) else None
for form, source, line, target, first, last, name in rows("calls", references):
    if source_files is not None:
        source_files.add(source)
    # `this(...)` and `super(...)` are the relation of a class to itself and its parent.
    if form == "chain":
        continue
    if form == "skipped":
        skipped.add((source, int(line), name))
        continue
    if form == "external":
        outside.add((source, int(line), name))
        continue
    named = also if form == "also" else calls
    named[(source, int(line), name)].add((target, int(first), int(last)))
if source_files is not None:
    suffixes = tuple(source_files)
overridden = collections.defaultdict(list)
for target, first, last, name, over in rows("methods", references):
    for place in filter(None, over.split(";")):
        path, start, end = place.rsplit(":", 2)
        overridden[target, name].append((int(first), int(last), (path, int(start), int(end))))


def names(place, target, line):
    return place[0] == target and place[1] <= line <= place[2]


compiled = None
if os.path.exists(f"{references}/{corpus}.compiled.tsv"):
    compiled = {(path, int(line)) for path, line in rows("compiled", references)}
counts = collections.Counter()
incorrect = []
reached = collections.defaultdict(set)
for edge in rows("edges"):
    kind, confidence, source, line, target, target_line, name = edge[:7]
    if kind not in ("calls", "tests", "uses"):
        continue
    line, target_line = int(line), int(target_line)
    reached[(source, name)].add((target, target_line))
    if kind == "uses" or not source.endswith(suffixes):
        continue
    label = "exact" if confidence == "1" else "inferred"
    stated = calls.get((source, line, name))
    if not stated and (source, line, name) in outside:
        counts[label, "incorrect"] += 1
        incorrect.append(("wrong", label, source, line, name, f"{target}:{target_line}", "external"))
    elif not stated or (compiled is not None and not any(
            (target, target_line + step) in compiled for step in (-1, 0, 1))):
        counts[label, "unknown"] += 1
    elif any(names(place, target, target_line) for place in stated):
        counts[label, "correct"] += 1
    elif any(names(place, target, target_line) for place in also.get((source, line, name), ())):
        counts[label, "correct"] += 1
        # What the call means is found with it.
        reached[(source, name)].update((path, first) for path, first, _ in stated)
    elif (source, line, name) in skipped:
        counts[label, "unknown"] += 1
    else:
        # A method that overrides the stated one may run.
        dispatch = any(
            first <= target_line <= last and base in stated
            for first, last, base in overridden.get((target, name), ()))
        # Another method of that name in the same file: the overload was not told apart.
        overload = not dispatch and any(place[0] == target for place in stated)
        counts[label, "dispatch" if dispatch else "overload" if overload else "incorrect"] += 1
        if not dispatch:
            incorrect.append(("overload" if overload else "wrong", label, source, line, name, f"{target}:{target_line}", sorted(stated)[0]))
bodies = collections.defaultdict(list)
if os.path.exists(f"{work}/{corpus}.bodies.tsv"):
    for path, first, last, kind in rows("bodies"):
        bodies[path].append((int(first), int(last), kind))


def recursive(source, line, places):
    around = [body for body in bodies[source] if body[0] <= line <= body[1]]
    own = [first for first, _, kind in around if kind == "type"]
    own += [first for first, _, kind in around if kind == "function"][-1:]
    return any(names(place, source, first) for place in places for first in own)


# A partial class has several declarations: any of them counts.
# Reachability is shared by all sites of a pair. Only a miss needs a per-line recursion check.
pairs = {}
for (source, line, name), places in calls.items():
    key = source, name, tuple(sorted(places))
    if key not in pairs:
        found = any(names(place, *it) for it in reached.get((source, name), ()) for place in places)
        pairs[key] = None if found else []
    sites = pairs[key]
    if sites is not None and not (source in bodies and recursive(source, line, places)):
        sites.append(line)
missed = sorted(key for key, sites in pairs.items() if sites)
with open(f"{work}/{corpus}.incorrect.tsv", "w", encoding="utf-8") as out:
    out.writelines("\t".join(map(str, row)) + "\n" for row in incorrect)
with open(f"{work}/{corpus}.missed.tsv", "w", encoding="utf-8") as out:
    out.writelines(f"{s}\t{n}\t{p[0][0]}:{p[0][1]}\t{','.join(map(str, sorted(pairs[s, n, p])[:6]))}\n" for s, n, p in missed)
total = sum(sites is None for sites in pairs.values()) + len(missed)
if language is not None:
    row = [language, corpus, total, total - len(missed)]
    for label in ("exact", "inferred"):
        row.extend((counts[label, "correct"] + counts[label, "dispatch"],
                    counts[label, "overload"] + counts[label, "incorrect"]))
    print(*row, counts["exact", "unknown"] + counts["inferred", "unknown"], sep="\t")
    sys.exit(0)

print(f"{corpus}: pairs {total}, found {total - len(missed)} ({(total - len(missed)) * 100 / max(total, 1):.1f}%), missed {len(missed)}")
for label in ("exact", "inferred"):
    values = {verdict: counts[label, verdict] for verdict in ("correct", "dispatch", "overload", "incorrect", "unknown")}
    judged = values["correct"] + values["dispatch"] + values["overload"] + values["incorrect"]
    share = (values["correct"] + values["dispatch"]) * 100 / max(judged, 1)
    print(f"  {label}: " + ", ".join(f"{key} {value}" for key, value in values.items()) + f", precision {share:.1f}%")
