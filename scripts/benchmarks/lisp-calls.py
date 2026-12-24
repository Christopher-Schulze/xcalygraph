"""Lines of the calls that SBCL records per top-level form.

Usage: lisp-calls.py ROOT CALLERS CALLS METHODS
  CALLERS holds `name<TAB>file<TAB>offset` lines (`lisp-calls.lisp`). Every `(name ..`, `#'name`
  and `'name` in the form counts. Functions without a definition in ROOT and forms that do not
  write the name, because a macro does, are left out.
Used by measure-lisp-oracle.sh.
"""

import collections
import os
import re
import sys

ROOT = sys.argv[1]
WORD = r"[^\s()'\"`,;|]+"


def plain(text):
    """The text with comments, strings and characters blanked, at the same offsets."""
    out, at = list(text), 0
    while at < len(text):
        end = at + 1
        if text[at] == ";":
            end = text.find("\n", at)
            end = len(text) if end < 0 else end
        elif text.startswith("#|", at):
            close = text.find("|#", at)
            end = len(text) if close < 0 else close + 2
        elif text.startswith("#\\", at):
            end = at + 3
            while end < len(text) and text[end].isalnum():
                end += 1
        elif text[at] == '"':
            while end < len(text) and text[end] != '"':
                end += 2 if text[end] == "\\" else 1
            end += 1
        else:
            at = end
            continue
        for place in range(at, min(end, len(text))):
            if out[place] != "\n":
                out[place] = " "
        at = end
    return "".join(out)


def form_end(text, start):
    depth = 0
    for at in range(start, len(text)):
        if text[at] == "(":
            depth += 1
        elif text[at] == ")":
            depth -= 1
            if depth <= 0:
                return at + 1
    return len(text)


def main():
    texts, defined = {}, collections.defaultdict(set)
    for folder, _, names in os.walk(ROOT):
        for name in names:
            if name.endswith((".lisp", ".cl", ".lsp")):
                path = os.path.join(folder, name)
                file = os.path.relpath(path, ROOT)
                texts[file] = plain(open(path, encoding="utf-8", errors="replace").read())
                for match in re.finditer(r"\((?:\w+:)?(?:def[\w*-]*|define-[\w-]*)\s+\(?(?:setf\s+)?(" + WORD + ")", texts[file], re.I):
                    line = texts[file].count("\n", 0, match.start()) + 1
                    defined[match[1].lower()].add((file, line))
                # `(name :accessor row-name)` defines `row-name` where the slot starts.
                for match in re.finditer(r":(?:accessor|reader)\s+(" + WORD + ")", texts[file], re.I):
                    start, depth = match.start(), 0
                    while start > 0 and depth <= 0:
                        start -= 1
                        depth += {"(": 1, ")": -1}.get(texts[file][start], 0)
                    line = texts[file].count("\n", 0, start) + 1
                    defined[match[1].lower()].add((file, line))
    rows = set()
    for row in open(sys.argv[2]):
        name, file, offset = row.rstrip("\n").split("\t")
        text = texts.get(file)
        if text is None or name not in defined:
            continue
        # The offset counts characters from one in some versions.
        start = text.find("(", max(int(offset) - 1, 0))
        body = text[start:form_end(text, start)]
        pattern = r"(?:\(|#'|')(?:[\w.-]+::?)?" + re.escape(name) + r"(?=[\s()]|$)"
        for match in re.finditer(pattern, body, re.I):
            line = text.count("\n", 0, start + match.start()) + 1
            for target, place in defined[name]:
                if (target, place) != (file, line):
                    rows.add(f"call\t{file}\t{line}\t{target}\t{place}\t{place}\t{name}")
    with open(sys.argv[3], "w") as out:
        out.write("".join(row + "\n" for row in sorted(rows)))
    open(sys.argv[4], "w").close()


main()
