"""Scores emitted relations of Robot sources against robot-calls.py and names what each miss needs.

Usage: score-robot.py PREFIX
  Reads PREFIX.sites.tsv, .imports.tsv, .names.tsv and .edges.tsv. A pair is (declaring keyword or
  test, target). An inferred "wrong" is a name that no import of the file reaches in Robot.
  Writes PREFIX.pairs.tsv: verdict, needs, source, line, owner, text, target.
"""
import collections
import re
import sys

prefix = sys.argv[1]


def rows(path):
    with open(path, encoding="utf-8", errors="replace") as lines:
        return [line.rstrip("\n").split("\t") for line in lines]


def key(name):
    return re.sub(r"[ _]", "", name).lower()


ROBOT = (".robot", ".resource")
edges = rows(prefix + ".edges.tsv")
direct = collections.defaultdict(set)
for row in edges:
    if row[0] == "imports":
        direct[row[2]].add(row[4])
stated = collections.defaultdict(set)
for kind, file, _, _, target in rows(prefix + ".imports.tsv"):
    if target not in ("external", "unknown"):
        stated[file].add(target)
owned = collections.defaultdict(set)
for kind, file, line, name in rows(prefix + ".names.tsv"):
    if kind in ("test", "task"):
        owned[file].add(key(name))

def closure(file, graph):
    seen, todo = {file}, [file]
    while todo:
        for target in graph[todo.pop()] - seen:
            seen.add(target)
            todo.append(target)
    return seen


reach, whole = {}, {}
FORMS = {"suite setup": "file setting", "suite teardown": "file setting", "test setup": "file setting",
         "test teardown": "file setting", "test template": "file setting", "setup": "[setup]",
         "teardown": "[setup]", "template": "[setup]", "argument": "keyword argument"}
PREFIXES = re.compile(r"(given|when|then|and|but) ", re.IGNORECASE)

pairs = collections.defaultdict(list)
anywhere = collections.defaultdict(set)
several = set()
states = collections.Counter()
for form, source, line, owner_line, owner, state, text, targets in rows(prefix + ".sites.tsv"):
    states[state] += 1
    places = [tuple(place.split(":", 2)) for place in targets.split(";") if place]
    for path, at, label in places:
        anywhere[source, int(owner_line)].add((path, int(at)))
        if "ambiguous" in state or len(places) > 1:
            several.add((source, int(owner_line), path, int(at)))
        if "ambiguous" in state:
            continue
        needs = set()
        if form in FORMS:
            needs.add(FORMS[form])
        if source not in reach:
            reach[source] = closure(source, direct)
            whole[source] = closure(source, stated)
        if path not in direct[source] | {source}:
            if path in reach[source]:
                needs.add("transitive")
            elif path in whole[source]:
                needs.add("import path")
            else:
                needs.add("names of the suite")
        if key(text) != key(label):
            plain = PREFIXES.sub("", text, count=1) if PREFIXES.match(text) else text
            if plain != text:
                needs.add("given/when/then")
            if key(plain) != key(label):
                needs.add("embedded" if "${" in label else "library.keyword" if key(plain).endswith(key("." + label))
                          else "other name")
        if key(text) in owned[source]:
            needs.add("test of that name")
        if len(places) > 1:
            needs.add("several suites")
        pairs[source, int(owner_line), path, int(at)].append((needs, int(line), owner, text, label, form))

emitted, wrong = {}, []
for row in edges:
    kind, confidence, source, line, target, target_line, name, source_line = row[:8]
    if kind not in ("calls", "tests") or not source.endswith(ROBOT):
        continue
    emitted[source, int(source_line), target, int(target_line)] = (confidence, line, name, row[8])
label = {"1": "exact", "2": "inferred"}
counts = collections.Counter()
out = open(prefix + ".pairs.tsv", "w", encoding="utf-8")
for pair, (confidence, line, name, owner) in sorted(emitted.items()):
    close = [at for file, at in anywhere[pair[:2]] if file == pair[2] and 0 <= at - pair[3] <= 9]
    verdict = "correct" if pair in pairs else "correct" if close else "wrong"
    if pair in several and pair not in pairs:
        verdict = "ambiguous for Robot"
    counts[label[confidence], verdict] += 1
    if verdict != "correct":
        print(verdict, label[confidence], pair[0], line, owner, name, f"{pair[2]}:{pair[3]}", sep="\t", file=out)
missed = {}
for pair, found in pairs.items():
    if pair not in emitted and not any(
            (pair[0], pair[1], pair[2], pair[3] - back) in emitted for back in range(1, 4)):
        missed[pair] = found
        needs, line, owner, text, _, form = min(found, key=lambda item: (len(item[0]), item[1]))
        print("missed", "+".join(sorted(needs)) or "unexplained", pair[0], line, owner, text,
              f"{pair[2]}:{pair[3]}", form, sep="\t", file=out)
total = len(pairs)
print(f"pairs {total}, found {total - len(missed)} ({(total - len(missed)) * 100 / max(total, 1):.1f}%), missed {len(missed)}")
print("emitted:", dict(counts))
print("sites:", dict(states))
every = collections.Counter(need for found in missed.values() for need in
                            min(found, key=lambda item: (len(item[0]), item[1]))[0])
print("needed (a pair can need several):", every.most_common())
print("only this need:", collections.Counter("+".join(sorted(min(found, key=lambda i: (len(i[0]), i[1]))[0]))
                                            for found in missed.values() if min(len(i[0]) for i in found) <= 1).most_common())
enabled, rest = set(), dict(missed)
print("cumulative gain, best first:")
while rest:
    options = {need for found in rest.values() for needs, *_ in found for need in needs} - enabled
    def gain(extra):
        return sum(any(needs <= enabled | extra for needs, *_ in found) for found in rest.values())
    if not options:
        break
    best = max(({option} for option in sorted(options)), key=gain)
    if gain(best) == 0:
        best = max(({a, b} for a in sorted(options) for b in sorted(options)), key=gain)
        if gain(best) == 0:
            break
    enabled |= best
    before = len(rest)
    rest = {pair: found for pair, found in rest.items() if not any(needs <= enabled for needs, *_ in found)}
    print(f"  {' + '.join(sorted(best))}: {before - len(rest)} -> {(total - len(rest)) * 100 / total:.1f}%")
print("unexplained", len(rest))
