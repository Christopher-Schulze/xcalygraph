"""Scores emitted relations of templates against the references that their parsers read.

Usage: score-templates.py USES EDGES SUFFIXES INCORRECT MISSED [FORM,FORM...]
  USES comes from blade-uses.php, ejs-uses.mjs or jinja-uses.py; EDGES is an edge dump of the same
  tree. SUFFIXES name the templates (`.blade.php`, `.html,.j2`). A pair is one source file, one
  target file and one target name; relations of host code to templates count as well. FORMs are left
  out of the total. Links to static files, calls inside an inline script and names that no reference
  states on that line (the parser does not know the type of `$user`) are not judged. Writes the
  relations that contradict a reference and the pairs without a relation.
"""
import collections
import sys

USES, EDGES, SUFFIXES, INCORRECT, MISSED = sys.argv[1:6]
LEFT_OUT = set(sys.argv[6].split(",")) if len(sys.argv) > 6 else set()
SUFFIXES = tuple(SUFFIXES.split(","))
ORDER = ["extends", "include", "component", "render"]


def rows(name):
    with open(name, encoding="utf-8", errors="replace") as lines:
        return [line.rstrip("\n").split("\t") for line in lines]


def resource(route, name):
    """`photos.show` stands for `Route::resource('photos')`."""
    return (route,) if route.rpartition(".")[0] == name else ()


# (source, target, name) -> forms, first line of the reference, place of the declaration.
forms, first_line, places, lines, held = {}, {}, collections.defaultdict(set), collections.defaultdict(set), {}
for form, source, line, holder, _, target, first, last, name in rows(USES):
    if form in LEFT_OUT or source == target and name == target:
        continue
    key = (source, target, name)
    forms.setdefault(key, form)
    first_line[key] = min(int(line), first_line.get(key, 1 << 30))
    places[key].add((int(first), int(last)))
    lines[key].add(int(line))
    held.setdefault(key, holder)

at_place, stated = collections.defaultdict(set), collections.defaultdict(set)
for key, numbers in lines.items():
    for number in numbers:
        stated[key[0], number].add(key[2])
for key in forms:
    at_place[key[0], key[1]].add(key)
templates = {path for source, target, _ in forms for path in (source, target) if path.endswith(SUFFIXES)}
# Express renders with any engine: `res.render('users')` shows `users.html`.
templates |= {target for (_, target, _), form in forms.items() if form == "render"}
names = {name for *_, name in forms}
found, incorrect, counts, seen = set(), [], collections.Counter(), collections.Counter()
for edge in rows(EDGES):
    kind, confidence, source, line, target, target_line, name = edge[:7]
    # `@money` is the directive `money`, `route home` the route `home`.
    name = name.removeprefix("route ") if not name.startswith("@") else name[1:]
    if kind in ("contains", "defines") or source not in templates and target not in templates or source.endswith(".md"):
        continue
    # Static files and inline scripts of a page are relations of HTML, not of the template language.
    if target not in templates and kind == "references" or target.endswith((".css", ".scss", ".less")) \
            or source == target and name not in names:
        counts["not judged", kind] += 1
        continue
    label = "exact" if confidence == "1" else "inferred"
    match = {key for key in at_place[source, target]
             if key[2] in (name, target, *resource(key[2], name)) and (key[2] == target or any(a <= int(target_line) <= b for a, b in places[key]))
             or name == target and key[2] != target}
    if match:
        whole = {key for key in match if key[2] == name or resource(key[2], name)}
        found |= whole or match
        counts[label, "correct"] += 1
        if not any(int(line) in lines[key] for key in match):
            seen["other line"] += 1
    elif name not in stated[source, int(line)]:
        counts["not judged", kind] += 1
    else:
        counts[label, "wrong"] += 1
        incorrect.append((label, kind, source, line, f"{target}:{target_line}", name))
missed = sorted(set(forms) - found)
with open(INCORRECT, "w", encoding="utf-8") as out:
    out.writelines("\t".join(row) + "\n" for row in incorrect)
with open(MISSED, "w", encoding="utf-8") as out:
    for key in missed:
        out.write(f"{forms[key]}\t{key[0]}\t{first_line[key]}\t{held[key]}\t{key[1]}:{min(places[key])[0]}\t{key[2]}\n")
total = len(forms)
print(f"pairs {total}, found {len(found)} ({len(found) * 100 / max(total, 1):.1f}%), missed {len(missed)}, {dict(seen)}")
by_form = collections.Counter(forms.values())
for form in sorted(by_form, key=lambda form: (ORDER.index(form) if form in ORDER else 9, form)):
    print(f"  {form}: {by_form[form]}, found {sum(forms[key] == form for key in found)}")
for label in ("exact", "inferred"):
    print(f"  {label}: correct {counts[label, 'correct']}, wrong {counts[label, 'wrong']}")
print("  not judged:", {kind: count for (label, kind), count in counts.items() if label == "not judged"})
