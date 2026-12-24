"""Calls of Fortran sources as gfortran resolves them, from its dumps with line numbers.

Usage: fortran-calls.py ROOT DUMPS CALLS METHODS
  DUMPS holds the `*.original` files of `-fdump-tree-original-lineno`. The dump names the specific
  procedure behind a generic interface or a type-bound name. Calls through the table of a
  polymorphic object are left out: the type is known at run time only.
Used by measure-fortran-oracle.sh.
"""

import collections
import os
import re
import sys

ROOT = os.path.realpath(sys.argv[1])
PLACE = re.compile(r"\[(/[^\[\]:]+):(\d+):\d+\]")
CALL = re.compile(r"(?<![\w>.$])([a-z]\w*) \(")
HEAD = re.compile(r"^(?:[\w* ()=]+ )?\*?([a-z]\w*) \((.*)\)$")
KEYWORDS = {"if", "while", "switch", "sizeof", "return", "logical", "integer", "real", "complex",
            "character", "struct", "void", "bitsizetype", "sizetype"}


def inside(path):
    path = os.path.realpath(path)
    return os.path.relpath(path, ROOT) if path.startswith(ROOT + "/") else None


def main():
    defined = collections.defaultdict(set)
    found = []
    for folder, _, names in os.walk(sys.argv[2]):
        for name in sorted(names):
            if not name.endswith(".original"):
                continue
            head = current = None
            for line in open(os.path.join(folder, name), errors="replace"):
                line = line.rstrip("\n")
                places = [(match.start(), match[1], int(match[2])) for match in PLACE.finditer(line)]
                if line and not line[0].isspace() and not line.startswith(("[", "{", "}")):
                    match = HEAD.match(line)
                    if match:
                        head = current = match[1]
                    continue
                if head and line.startswith("[") and line.endswith("{"):
                    file = inside(places[0][1])
                    if file:
                        defined[head].add((file, places[0][2]))
                    head = None
                    continue
                # The C function `main` starts the program.
                for match in CALL.finditer(line) if current != "main" else ():
                    if match[1] in KEYWORDS or match[1].startswith(("_gfortran", "__builtin")):
                        continue
                    before = [place for place in places if place[0] < match.start()]
                    behind = [place for place in places if place[0] > match.start()]
                    if before or behind:
                        _, path, number = before[-1] if before else behind[0]
                        file = inside(path)
                        if file:
                            found.append((file, number, match[1]))
    rows = set()
    for file, line, name in found:
        # The dump does not say which module a name of several modules comes from.
        places = defined.get(name, ())
        if len(places) == 1:
            target, start = next(iter(places))
            rows.add(f"call\t{file}\t{line}\t{target}\t{start}\t{start}\t{name}")
    with open(sys.argv[3], "w") as out:
        out.write("".join(row + "\n" for row in sorted(rows)))
    open(sys.argv[4], "w").close()


main()
