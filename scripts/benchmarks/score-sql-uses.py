"""Score emitted `queries` and `writes` edges against the uses that sql-uses.py lists.

Usage: score-sql-uses.py USES UNREAD EDGES WRONG MISSED [PATTERN]
  EDGES: kind confidence file line target target_line target_name source_line source_name source_kind
  PATTERN limits the source files (regular expression on the path).
  A pair is one relation of a scope (CREATE statement, Go constant or file) to one name; it is found
  when an edge reaches any definition the name may mean. Uses without a definition in the project,
  self references and uses of a file's own tables outside a scope are no pairs.
  Verdicts of an edge besides correct: scope (right name, other source symbol), own file (the file itself
  defines the table), target (another definition), schema (defined only in another schema), false (no
  such use), dynamic (text of EXECUTE) and unknown (unread source); the last two are not judged.
"""

import collections
import re
import sys

uses_file, unread_file, edges_file, wrong_file, missed_file = sys.argv[1:6]
pattern = re.compile(sys.argv[6] if len(sys.argv) > 6 else "")
MODES = ("write", "read", "reference", "ddl")


def rows(name):
    with open(name, encoding="utf-8") as lines:
        return [line.rstrip("\n").split("\t") for line in lines]


pairs, named, dynamic, sites = {}, collections.defaultdict(set), set(), {}
extra = collections.Counter()
unknown_schema, own = set(), set()
for mode, file, line, scope, schema, name, targets, others in rows(uses_file):
    if not pattern.search(file):
        continue
    scope = int(scope)
    targets = frozenset(targets.split(";")) - {""}
    if mode in ("call", "fire", "type"):
        if targets:
            extra[mode] += 1
        continue
    if mode == "dynamic":
        dynamic.add((file, scope, name.lower()))
        continue
    named[file, scope].add(name.lower())
    if not targets:
        extra["no definition" if not others else "definition in another schema only"] += 1
        unknown_schema.add((file, scope, name.lower()))
        continue
    if f"{file}:{scope}" in targets:
        extra["self"] += 1
        continue
    if not scope and any(target.rpartition(":")[0] == file for target in targets):
        # A file and its own symbols are no relation.
        extra["own file"] += 1
        own.add((file, name.lower()))
        continue
    key = (file, scope, targets)
    if key not in pairs or MODES.index(mode) < MODES.index(pairs[key]):
        pairs[key] = mode
    sites.setdefault(key, (int(line), schema, name))
    sites[key] = min(sites[key], (int(line), schema, name))

broken = collections.defaultdict(list)
for file, first, last, reason in rows(unread_file):
    broken[file].append((int(first), int(last)))

by_target = collections.defaultdict(set)
for (file, scope, targets) in pairs:
    for target in targets:
        by_target[file, target].add((scope, targets))

counts, found, exact_of_many, wrong = collections.Counter(), set(), collections.Counter(), []
for kind, confidence, file, line, target, target_line, target_name, source_line, source_name, source_kind in rows(edges_file):
    if kind not in ("queries", "writes") or not pattern.search(file):
        continue
    label = "exact" if confidence == "1" else "inferred"
    scope = 0 if source_kind == "file" else int(source_line)
    place = f"{target}:{target_line}"
    hits = by_target[file, place]
    inside = [hit for hit in hits if hit[0] == scope]
    if inside:
        counts[label, "correct"] += 1
        for hit in inside:
            found.add((file, *hit))
            if len(hit[1]) > 1:
                exact_of_many[label] += 1
        continue
    if any(first <= int(line) <= last or first <= scope <= last for first, last in broken[file]):
        verdict = "unknown"
    elif (file, scope, target_name.lower()) in dynamic:
        verdict = "dynamic"
    elif not scope and (file, target_name.lower()) in own and target != file:
        verdict = "own file"
    elif hits:
        verdict = "scope"
    elif f"{file}:{scope}" == place:
        verdict = "self"
    elif target_name.lower() in named[file, scope]:
        verdict = "schema" if (file, scope, target_name.lower()) in unknown_schema else "target"
    else:
        verdict = "false"
    counts[label, verdict] += 1
    if verdict != "unknown":
        wrong.append((verdict, label, file, line, source_name, target_name, place))

missed = sorted((mode, file, *sites[file, scope, targets], scope, ";".join(sorted(targets))) for (file, scope, targets), mode in pairs.items() if (file, scope, targets) not in found)
with open(wrong_file, "w", encoding="utf-8") as out:
    out.writelines("\t".join(map(str, row)) + "\n" for row in sorted(wrong))
with open(missed_file, "w", encoding="utf-8") as out:
    out.writelines("\t".join(map(str, row)) + "\n" for row in missed)

total = len(pairs)
print(f"pairs {total}, found {len(found)} ({len(found) * 100 / max(total, 1):.1f}%), missed {len(missed)}, with several definitions {sum(len(t) > 1 for _, _, t in pairs)}")
for mode in MODES:
    whole = [key for key, value in pairs.items() if value == mode]
    print(f"  {mode}: {len(whole)}, found {sum(key in found for key in whole)}")
for label in ("exact", "inferred"):
    values = {verdict: counts[label, verdict] for verdict in ("correct", "scope", "own file", "target", "schema", "false", "dynamic", "self", "unknown")}
    judged = sum(values.values()) - values["unknown"] - values["dynamic"]
    print(f"  {label}: " + ", ".join(f"{k} {v}" for k, v in values.items()) + f", precision {values['correct'] * 100 / max(judged, 1):.1f}%, correct although several definitions {exact_of_many[label]}")
print("  other uses: " + ", ".join(f"{k} {v}" for k, v in sorted(extra.items())))
