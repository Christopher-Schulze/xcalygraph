"""Score the relations of Razor or XAML files against the references that the compilers' own readers state.
Usage: score-markup.py razor|xaml USES EDGES FIELDS INCORRECT MISSED
  USES comes from markup-uses; EDGES is an edge dump of the same tree, FIELDS the uses of fields
  from score-markup-members.py. A pair is one source (the member
  of a component, "" for the markup) and one declaration. Relations of a C# file count only when they
  enter markup. Style classes of a page are measured elsewhere. Writes the relations that no reference
  states and the pairs without a relation, the summary to stdout."""

import collections
import os
import re
import sys

if len(sys.argv) != 7 or sys.argv[1] not in ("razor", "xaml"):
    sys.exit(__doc__)
LANGUAGE, USES, EDGES, FIELDS, INCORRECT, MISSED = sys.argv[1:]
# Forms whose written name differs from the name of the declaration.
LOOKED_UP = ("action", "pagehandler", "viewcomponent", "taghelper", "section")
ENDINGS = (".razor", ".cshtml") if LANGUAGE == "razor" else (".xaml", ".axaml")


def rows(name):
    with open(name, encoding="utf-8") as lines:
        return [line.rstrip("\n").split("\t") for line in lines]


def markup(path):
    return path.endswith(ENDINGS)


# (source file, member, declarations, name) -> what the reference reader states.
forms, exact, lines, names = {}, {}, collections.defaultdict(set), {}
by_file = collections.defaultdict(set)
for form, certainty, source, line, holder, places, name in rows(USES):
    targets = tuple(tuple(place.rsplit(":", 2)) for place in places.split(";"))
    if not markup(source) and not any(markup(target[0]) for target in targets):
        continue
    # Two declarations can share a line.
    key = (source, holder, targets, "" if form in LOOKED_UP or targets[0][1] == "0" else name)
    forms.setdefault(key, form)
    names.setdefault(key, name)
    exact[key] = exact.get(key, False) or certainty == "exact"
    lines[key].add(int(line))
    for target in targets:
        by_file[source, target[0]].add(key)


def stands(key, target, line, name):
    """The declaration lines of the pair hold the line; a whole file is itself or its component."""
    for path, first, last in key[2]:
        if path == target and int(first) <= line <= int(last):
            whole = name == target or name.split(".")[0] == os.path.basename(target).split(".")[0]
            if whole if first == "0" else key[3] in ("", name):
                return True
    return False


edges = {}
for kind, confidence, source, line, target, target_line, name, _, holder, sort in (row[:10] for row in rows(EDGES) + rows(FIELDS)):
    # The style of a type has the type as its key: `{x:Type Shop.Row}`.
    name = re.sub(r"^\{x:Type (?:.*\.)?(\w+)\}$", r"\1", name)
    if kind in ("contains", "defines") or not (markup(source) or markup(target)) or name.startswith((".", "#")):
        continue
    if not markup(source) and not source.endswith(".cs"):
        continue
    # The address of a page (`@page`) shows its own file.
    if holder.startswith("page /"):
        continue
    # A relation of a symbol is repeated for its file.
    spot = (kind, confidence, source, line, target, target_line, name)
    if sort != "file" or spot not in edges:
        edges[spot] = "" if sort == "file" or (markup(source) and holder == os.path.basename(source).split(".")[0]) else holder

# A call through an interface runs a method of a class that implements it.
implementers = {(row[2], row[4]) for row in rows(EDGES) if row[0] in ("implements", "inherits")}
called = collections.defaultdict(set)
for key, numbers in lines.items():
    for number in numbers:
        called[key[0], number, names[key]].update(target[0] for target in key[2])
counts, found, incorrect = collections.Counter(), set(), []
right = collections.Counter()
for (kind, confidence, source, line, target, target_line, name), holder in sorted(edges.items()):
    label = "exact" if confidence == "1" else "inferred"
    # A page names its code-behind by file; the class there is meant.
    near = {key for key in by_file[source, target]
            if stands(key, target, int(target_line), name) or (name == target and forms[key] == "class")}
    # A call of a name that only stands as a type elsewhere is no call of that type.
    near = {key for key in near if kind != "calls" or forms[key] != "type" or int(line) in lines[key]}
    # A field names every line that uses it.
    match = {key for key in near if int(line) in lines[key] or kind != "field" and key[1] == holder}
    if match:
        counts[label, "correct"] += 1
        found |= match
        for form in {forms[key] for key in match}:
            right[form, label] += 1
    elif any((target, stated) in implementers for stated in called[source, int(line), name]):
        counts[label, "override of the target"] += 1
    else:
        verdict = "wrong source" if near else "wrong"
        counts[label, verdict] += 1
        incorrect.append((verdict, label, kind, source, line, holder, f"{target}:{target_line}", name))
# `ILogger<Create>` in Create.razor, `asp-page="Checkout"` in Checkout.cshtml: no relation to another symbol.
for key in set(forms) - found:
    if forms[key] in ("type", "page") and key[2][0][0] == key[0] and names[key] == os.path.basename(key[0]).split(".")[0]:
        del forms[key]
missed = sorted(set(forms) - found, key=lambda key: (forms[key], key))
with open(INCORRECT, "w", encoding="utf-8") as out:
    out.writelines("\t".join(row) + "\n" for row in incorrect)
with open(MISSED, "w", encoding="utf-8") as out:
    for key in missed:
        target = ";".join(f"{path}:{last}" for path, _, last in key[2])
        out.write(f"{forms[key]}\t{'exact' if exact[key] else 'inferred'}\t{key[0]}\t{min(lines[key])}\t{key[1]}\t{target}\t{names[key]}\n")
print(f"pairs {len(forms)}, found {len(found)} ({len(found) * 100 / max(len(forms), 1):.1f}%), missed {len(missed)}")
for form, total in sorted(collections.Counter(forms.values()).items(), key=lambda one: -one[1]):
    own = [key for key in forms if forms[key] == form]
    print(f"  {form}: {total} ({sum(exact[key] for key in own)} exact), found {sum(key in found for key in own)}")
for label in ("exact", "inferred"):
    print(f"  {label}: " + ", ".join(f"{verdict} {counts[label, verdict]}" for verdict in ("correct", "override of the target", "wrong source", "wrong")))
