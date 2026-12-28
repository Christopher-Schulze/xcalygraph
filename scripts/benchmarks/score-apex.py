"""Scores emitted relations of Apex sources against apex-uses.mjs.

Usage: score-apex.py PREFIX
  Reads PREFIX.decls.tsv, PREFIX.sites.tsv (apex-uses.mjs ROOT PREFIX) and PREFIX.edges.tsv (dump of
  every resolved relation: kind, confidence 1 exact or 2 inferred, source file, line, target file,
  target line, target name, source line, source name). A pair is (declaring method, constructor, type
  or trigger, target declaration), as relations are stored once per pair.
  Writes PREFIX.pairs.tsv: verdict, group, form or confidence, source, line, owner, text, target.
"""
import collections
import sys

prefix = sys.argv[1]


def rows(name):
    with open(f"{prefix}.{name}.tsv", encoding="utf-8", errors="replace") as lines:
        return [line.rstrip("\n").split("\t") for line in lines]


APEX = (".cls", ".trigger", ".apex")
GROUPS = {
    "call": "calls", "static call": "calls", "super call": "calls", "new": "new", "new overloaded": "new",
    "extends": "supertypes", "implements": "supertypes", "type": "types", "cast": "types", "catch": "types",
    "class literal": "types", "instanceof": "types", "when type": "types", "static receiver": "static receivers",
    "enum value": "enum values and constants", "constant": "enum values and constants", "field": "fields",
    "property": "fields", "object": "objects", "trigger object": "objects", "query object": "objects",
    "query field": "object fields", "record field": "object fields", "job": "jobs", "fires trigger": "DML to trigger",
    "type by name": "types", "dataweave": "dataweave", "label": "labels", "lwc import": "LWC to Apex",
    "lwc mock": "LWC to Apex", "lwc schema": "LWC to Apex", "flow action": "flow and markup",
    "markup controller": "flow and markup", "permission": "permissions", "test suite": "test suites",
    "metadata class": "metadata names class", "metadata record": "metadata record to type",
}
KINDS = {"calls": ("calls", "tests"), "new": ("calls", "tests"), "supertypes": ("inherits", "implements")}
decls = collections.defaultdict(list)
for kind, file, first, line, end, name, flags in rows("decls"):
    decls[file].append((int(first), int(line), int(end), kind, name, flags))
TYPES = ("class", "enum", "interface")


def owner_at(file, line):
    best = None
    for item in decls[file]:
        if item[3] in ("method", "constructor", "trigger", *TYPES) and item[0] <= line <= item[2]:
            if best is None or item[2] - item[0] <= best[2] - best[0]:
                best = item
    return best and best[1]


def target_at(file, line, name):
    """Name line of the declaration a stored line means."""
    fit = [item for item in decls[file] if item[0] <= line <= item[1]]
    named = [item for item in fit if item[4].split(".")[-1].lower() == name.lower()]
    # A constructor starts inside its class; the class line itself lies before it.
    return max(named or fit, default=None)


OWN_TYPE = ("type", "cast", "catch", "class literal", "instanceof", "when type", "static receiver", "type by name")


def within(file, source, path, at):
    """Whether a declaration is the type at a place or a direct member of it."""
    if file != path:
        return False
    own = next((item for item in decls[file] if item[1] == at and item[3] in TYPES), None)
    inner = next((item for item in decls[file] if item[1] == source), None)
    return bool(own and inner) and (own == inner or inner[4].rpartition(".")[0] == own[4])


def itself(file, source, path, at):
    """A method that calls itself, a property that its own accessor reads."""
    if file != path:
        return False
    return source == at or any(item[1] == at and item[3] == "property" and item[0] <= int(line) <= item[2] for item in decls[file])


pairs = {}
allowed = collections.defaultdict(set)
states = collections.Counter()
needed = {}
for form, file, line, first, owner, state, text, targets, dispatch, needs in (row + [""] * (10 - len(row)) for row in rows("sites")):
    group = GROUPS[form]
    states[group, state] += 1
    source = owner_at(file, int(line)) if file.endswith(APEX) else 0
    for index, place in enumerate((targets + ";" + dispatch).split(";")):
        if not place:
            continue
        path, at, name = place.rsplit(":", 2)
        stated = place in targets.split(";")
        allowed[file, source, path, int(at)].add("ambiguous" if stated and state == "ambiguous" else "stated" if stated else "dispatch")
        # A type named inside of itself or by its own method, and a method that names itself, is left
        # out in every language.
        if stated and state == "resolved" and not (form in OWN_TYPE and within(file, source, path, int(at))) and not itself(file, source, path, int(at)):
            pairs.setdefault((group, file, source, path, int(at)), (form, line, owner, text, name))
            needed.setdefault((group, file, source, path, int(at)), needs)
        if group == "new" and stated:  # the type stands for its constructor
            for item in decls[path]:
                if item[3] == "class" and name.startswith(item[4] + ".") and name.count(".") == item[4].count(".") + 1:
                    allowed[file, source, path, item[1]].add("class of constructor")

by_source = collections.defaultdict(list)
for key, why in allowed.items():
    if "stated" in why:
        by_source[key[:2]].append(key)
found = {}
verdicts = collections.Counter()
out = open(f"{prefix}.pairs.tsv", "w", encoding="utf-8")
wrong_owner = 0
for row in rows("edges"):
    kind, confidence, file, line, path, at, name, start, source_name = row[:9]
    label = {"1": "exact", "2": "inferred"}[confidence]
    apex = file.endswith(APEX) and path.endswith(APEX)
    if not apex:
        source = owner_at(file, int(line)) if file.endswith(APEX) else 0
        found[kind, file, source, path, int(at)] = label
        continue
    source = owner_at(file, int(line))
    if kind in ("calls", "tests", "uses") and owner_at(file, int(start)) not in (source, None):
        wrong_owner += 1
    target = target_at(path, int(at), name)
    key = (file, source, path, target and target[1])
    found[(kind, *key)] = label
    why = allowed.get(key, set())
    if "stated" in why or "class of constructor" in why:
        verdict = "correct"
    elif "dispatch" in why:
        verdict = "override of the target"
    elif "ambiguous" in why:
        verdict = "one of several"
    elif kind in ("calls", "tests") and any(path == other and name.lower() == item[4].split(".")[-1].lower() for a, b, other, line_ in [key_ for key_ in by_source[file, source]] for item in decls[other] if item[1] == line_):
        verdict = "another overload"
    elif kind in ("runs", "references", "mentions", "imports") or "/" in source_name:
        # `GET /services/apexrest/rows` leads to its method; the reference knows no addresses.
        verdict = "other relation"
    else:
        verdict = "wrong"
    verdicts[kind, label, verdict] += 1
    if verdict != "correct":
        print(verdict, kind, label, file, line, source_name, name, f"{path}:{at}", sep="\t", file=out)

total, hit, ways = collections.Counter(), collections.Counter(), collections.defaultdict(collections.Counter)
for (group, file, source, path, at), (form, line, owner, text, name) in sorted(pairs.items(), key=lambda item: tuple(map(str, item[0]))):
    total[group] += 1
    kinds = KINDS.get(group, ("calls", "tests", "uses", "references", "queries", "runs", "imports", "mentions", "embeds", "writes"))
    places = [at]
    if group == "new":
        places += [item[1] for item in decls[path] if item[3] == "class" and name.startswith(item[4] + ".") and name.count(".") == item[4].count(".") + 1]
    label = next((found[kind, file, source, path, one] for kind in kinds for one in places if (kind, file, source, path, one) in found), None)
    if label is None and not file.endswith(APEX):
        label = next((value for (kind, a, _, b, _), value in found.items() if a == file and b == path), None)
    if needed[group, file, source, path, at]:
        ways[needed[group, file, source, path, at]][label or "missed"] += 1
    if label:
        hit[group, label] += 1
    else:
        print("missed", group, form, file, line, owner, text, f"{path}:{at}:{name}", sep="\t", file=out)
print(f"{'group':<28}{'pairs':>7}{'exact':>7}{'infer.':>7}{'missed':>7}{'recall':>8}")
for group, count in total.most_common():
    exact, inferred = hit[group, "exact"], hit[group, "inferred"]
    print(f"{group:<28}{count:>7}{exact:>7}{inferred:>7}{count - exact - inferred:>7}{(exact + inferred) * 100 / count:>7.1f}%")
print("calls and constructors by what the choice needs (pairs, exact, inferred, missed):")
for needs, count in sorted(ways.items(), key=lambda item: -sum(item[1].values())):
    print(f"  {needs:<40}{sum(count.values()):>6}{count['exact']:>7}{count['inferred']:>7}{count['missed']:>7}")
print("emitted between Apex files (kind, confidence, verdict):")
for key, count in sorted(verdicts.items()):
    print("  ", *key, count, sep="\t")
print("relations whose stored owner is not the declaration around their line:", wrong_owner)
print("sites not judged:", {f"{group}, {state}": count for (group, state), count in sorted(states.items()) if state in ("ambiguous", "unknown")})
