"""Calls of Pascal sources as Free Pascal resolves them, from its assembler listing with lines.

Usage: pascal-calls.py ROOT LISTINGS CALLS METHODS
  LISTINGS holds the `*.s` files of `fpc -s -al`. A call instruction names the routine with its
  class and the types of its parameters, so every overload is told apart. Calls through the table
  of a class or an interface have no name in the listing and are left out.
Used by measure-pascal-oracle.sh.
"""

import collections
import os
import re
import sys

ROOT = os.path.realpath(sys.argv[1])
CALL = re.compile(r"^\s+(?:bl|b|call|jmp)\s+(\S+)$")
SUFFIXES = (".pas", ".pp", ".inc", ".lpr", ".dpr")


def main():
    sources = collections.defaultdict(list)
    for folder, _, names in os.walk(ROOT):
        for name in names:
            if name.lower().endswith(SUFFIXES):
                sources[name.lower()].append(os.path.relpath(os.path.join(folder, name), ROOT))
    lines = {}

    def text(file):
        if file not in lines:
            lines[file] = open(os.path.join(ROOT, file), errors="replace").read().split("\n")
        return lines[file]

    def header(file, begin, symbol):
        """The line that starts the routine whose `begin` the listing names."""
        for number in range(min(begin, len(text(file))), 0, -1):
            match = re.match(
                r"\s*(?:class\s+)?(?:procedure|function|constructor|destructor|operator)\s+"
                r"(?:\w+(?:<[^>]*>)?\s*\.\s*)*(\w+)", text(file)[number - 1], re.I)
            if match and match[1].upper() in symbol.upper():
                return number, match[1]
        return None

    def named(file, line, name):
        """The line that writes the call: a call in a chain counts for the line after it, the last
        one for the line that starts the statement."""
        word = re.compile(rf"\b{re.escape(name)}\b", re.I)
        rows = text(file)
        for number in range(line, len(rows) + 1):
            if word.search(rows[number - 1]):
                return number
            if number >= line + 3 and rows[number - 1].rstrip().endswith(";"):
                break
        for number in range(line - 1, 0, -1):
            if word.search(rows[number - 1]):
                return number
            if rows[number - 1].rstrip().endswith(";"):
                return None
        return None

    defined, found = {}, []
    for folder, _, names in os.walk(sys.argv[2]):
        for name in sorted(names):
            if not name.endswith(".s"):
                continue
            file = line = pending = None
            for row in open(os.path.join(folder, name), errors="replace"):
                row = row.rstrip("\n")
                if row.startswith("# ["):
                    label = row[3:row.index("]")]
                    if label.isdigit():
                        line = int(label)
                        if pending and file:
                            place = header(file, line, pending)
                            if place:
                                defined[pending] = (file, *place)
                        pending = None
                    else:
                        places = sources.get(os.path.basename(label).lower(), [])
                        file = places[0] if len(places) == 1 else None
                elif re.match(r"^_?[A-Z][\w$.]*:$", row) and "$$_" in row:
                    pending, line = row[:-1], None
                else:
                    match = CALL.match(row)
                    if match and file and line:
                        found.append((file, line, match[1]))
    rows = set()
    for file, line, symbol in found:
        if symbol in defined:
            target, start, name = defined[symbol]
            # The way into a method through an interface stands on the head of the method, and an
            # expanded routine brings its calls to a line that does not name them.
            if (file, line) == (target, start):
                continue
            line = named(file, line, name)
            if line is None:
                continue
            rows.add(f"call\t{file}\t{line}\t{target}\t{start}\t{start}\t{name}")
    with open(sys.argv[3], "w") as out:
        out.write("".join(row + "\n" for row in sorted(rows)))
    open(sys.argv[4], "w").close()


main()
