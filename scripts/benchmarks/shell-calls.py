"""Prints which function each command of shell scripts runs, for score-call-oracle.py.

Usage: shell-calls.py ROOT CALLS METHODS LOADS
  `shfmt` parses every script (named .sh, .bash, .bats, .ksh, .zsh or by its first line); no script
  runs. A command whose name is written out runs a function of that name which the same process has
  loaded: one of the file, of a file it loads with `source`, `.` or the `load` of Bats, or of a file
  loaded beside it in most
  of the processes that have this file. Several such functions all count, for the last one loaded runs.
  Forms of CALLS: `loaded`; `alone` for a name like `nvm_ls` that the project defines in one
  file (a person or a path that only the run knows loads it; one in plain lower case may as well be
  a program); `skipped` for a name defined elsewhere that nothing proves;
  `external` for a name that the process has no function for.
  LOADS lists file, line, what is loaded and the file it means (`?` for one only the run knows).
Used by measure-shell-oracle.sh."""

import collections
import json
import os
import posixpath
import re
import subprocess
import sys

root, calls_path, methods_path, loads_path = sys.argv[1:5]
DIALECTS = {".sh": "bash", ".bash": "bash", ".bats": "bats", ".ksh": "mksh", ".zsh": "zsh"}
FIRST_LINE = re.compile(rb"^#!\s*\S*?(?:/|\benv\s+(?:-\S+\s+)*)(bash|sh|dash|ash|ksh|mksh|zsh|bats)\b")
# Scripts below `fixtures` are input of tests, which the graph leaves out on purpose.
SKIP = {".git", "node_modules", "fixtures", "fixture"}
TEST = re.compile(r"(^|/)(tests?|spec)/|\.bats$")
OWN_FOLDER = re.compile(r"BASH_SOURCE|BATS_TEST_DIRNAME|BATS_TEST_FILENAME|\$0|dirname|PWD|pwd|%/\*|%x")


def scripts():
    for folder, folders, files in os.walk(root):
        folders[:] = sorted(name for name in folders if name not in SKIP)
        for name in sorted(files):
            path = os.path.join(folder, name)
            if os.path.islink(path):
                continue
            suffix = os.path.splitext(name)[1].lower()
            dialect = DIALECTS.get(suffix)
            if dialect is None:
                if suffix and suffix not in (".in", ".command"):
                    continue
                with open(path, "rb") as source:
                    found = FIRST_LINE.match(source.readline(200))
                if not found:
                    continue
                shell = found[1].decode()
                dialect = {"bats": "bats", "zsh": "zsh", "ksh": "mksh", "mksh": "mksh"}.get(shell, "bash")
            yield os.path.relpath(path, root).replace(os.sep, "/"), path, dialect


def parse(path, dialect):
    with open(path, "rb") as source:
        text = source.read()
    for language in dict.fromkeys((dialect, "bash", "zsh")):
        done = subprocess.run(["shfmt", "-ln", language, "-tojson"], input=text, capture_output=True, check=False)
        if done.returncode == 0:
            return json.loads(done.stdout), text
    return None, text


def literal(word):
    """The text of a word without expansions, else None."""
    out = []
    for part in word.get("Parts", ()):
        kind = part["Type"]
        if kind == "Lit":
            out.append(re.sub(r"\\(.)", r"\1", part.get("Value", "")))
        elif kind == "SglQuoted":
            out.append(part.get("Value", ""))
        elif kind == "DblQuoted":
            inner = literal(part)
            if inner is None:
                return None
            out.append(inner)
        else:
            return None
    return "".join(out)


def pieces(word, text):
    """Literal parts as text, expansions as ("source text",)."""
    out = []
    for part in word.get("Parts", ()):
        kind = part["Type"]
        if kind == "Lit":
            out.append(re.sub(r"\\(.)", r"\1", part.get("Value", "")))
        elif kind == "SglQuoted":
            out.append(part.get("Value", ""))
        elif kind == "DblQuoted":
            out += pieces(part, text)
        else:
            out.append((text[part["Pos"]["Offset"]:part["End"]["Offset"]].decode("utf-8", "replace"),))
    return out


class Script:
    def __init__(self, path, tree, text, dialect):
        self.path, self.text, self.dialect = path, text, dialect
        self.functions, self.commands, self.loads = [], [], []
        self.values = collections.defaultdict(list)
        self.walk(tree)

    def walk(self, node):
        todo = [node]
        while todo:
            node = todo.pop()
            if isinstance(node, list):
                todo += node
                continue
            if not isinstance(node, dict):
                continue
            kind = node.get("Type")
            if kind == "FuncDecl":
                names = [node["Name"]] if node.get("Name") else node.get("Names") or []
                for name in names:
                    self.functions.append((name["Value"], node["Pos"]["Line"], node["End"]["Line"]))
            elif kind == "CallExpr":
                self.command(node)
            for assign in node.get("Assigns") or node.get("Args") or ():
                if isinstance(assign, dict) and assign.get("Name") and assign.get("Value"):
                    self.values[assign["Name"]["Value"]].append(assign["Value"])
            todo += [value for value in node.values() if isinstance(value, (dict, list))]

    def command(self, node):
        words = node.get("Args") or []
        if not words:
            return
        texts = [literal(word) for word in words]
        name, line = texts[0], words[0]["Pos"]["Line"]
        if name is None:
            return
        bats = self.dialect == "bats"
        if name in ("source", ".") or bats and name in ("load", "bats_load_library"):
            at = 2 if len(words) > 2 and texts[1] == "--" else 1
            if len(words) > at:
                self.loads.append((name, words[at], line))
        elif name == "trap":
            action = next((text for text in texts[1:] if text is None or not text.startswith("-") or text == "-"), None)
            found = re.match(r"\s*([\w:.+@%-]+)\s*(?:$|[\s;&|])", action or "")
            if found:
                self.commands.append((found[1], line))
        elif name == "run" and (bats or self.path.endswith(".bash")):
            for word, text in zip(words[1:], texts[1:]):
                if text is None:
                    break
                if re.fullmatch(r"--separate-stderr|--keep-empty-lines|--|!|-\d+", text):
                    continue
                self.commands.append((text, word["Pos"]["Line"]))
                break
        self.commands.append((name, line))


found = {}
unread = []
# Functions of scripts that `shfmt` does not read.
elsewhere = set()
HEADER = re.compile(r"^\s*(?:function\s+)?([\w:.+@%-]+)\s*(?:\(\s*\)|(?<=\w)\s*\{)", re.MULTILINE)
for relative, path, dialect in scripts():
    tree, text = parse(path, dialect)
    if tree is None:
        unread.append(relative)
        elsewhere |= set(HEADER.findall(text.decode("utf-8", "replace")))
    else:
        found[relative] = Script(relative, tree, text, dialect)
by_tail = collections.defaultdict(set)
for path in found:
    parts = path.split("/")
    for start in range(len(parts)):
        by_tail["/".join(parts[start:])].add(path)


def written(script, word, depth=0):
    """The word with the variables that the file sets once."""
    out = []
    for piece in pieces(word, script.text):
        name = isinstance(piece, tuple) and re.fullmatch(r"\$\{?(\w+)\}?", piece[0])
        values = script.values.get(name[1], ()) if name else ()
        if len(values) == 1 and depth < 5:
            out += written(script, values[0], depth + 1)
        else:
            out.append(piece)
    return out


def linked(path):
    """The script behind a path, through a link inside of the project."""
    full = os.path.join(root, path)
    if path not in found and os.path.islink(full):
        path = os.path.relpath(os.path.realpath(full), os.path.realpath(root)).replace(os.sep, "/")
    return path


def meant(script, how, word):
    """Files a load names; None for what only the run knows."""
    parts = written(script, word)
    known = [at for at, piece in enumerate(parts) if isinstance(piece, tuple)]
    tail = "".join(parts[known[-1] + 1:] if known else parts)
    before = "".join(piece[0] if isinstance(piece, tuple) else piece for piece in parts[:known[-1] + 1]) if known else ""
    if known and not tail.startswith("/") or not tail.strip("/") or any(sign in tail for sign in "*?[~"):
        return None
    if not known and tail.startswith("/"):
        return set()
    tail = tail.lstrip("/")
    names = [tail, tail + ".bash", tail + ".sh"] if how != "source" and how != "." else [tail]
    folder = posixpath.dirname(script.path)
    up = len(re.findall(r"\bdirname\b", before)) - 1 if "BATS_TEST_DIRNAME" not in before else len(re.findall(r"\bdirname\b", before))
    folders = [folder]
    for _ in range(max(up, 0)):
        folders.insert(0, posixpath.dirname(folders[0]))
    if not known or OWN_FOLDER.search(before):
        for base in folders:
            for name in names:
                path = linked(posixpath.normpath(posixpath.join(base, name)))
                if path in found:
                    return {path}
    for name in names:
        name = posixpath.normpath(name)
        if name in found:
            return {name}
        while name.startswith("../"):
            name = name[3:]
        if by_tail.get(name):
            return by_tail[name] if len(by_tail[name]) == 1 else None
    return None if known else set()


loads = collections.defaultdict(set)
loaded_by = collections.defaultdict(set)
open_load = False
with open(loads_path, "w", encoding="utf-8") as out:
    for path, script in found.items():
        for how, word, line in script.loads:
            targets = meant(script, how, word)
            text = script.text[word["Pos"]["Offset"]:word["End"]["Offset"]].decode("utf-8", "replace")
            open_load |= targets is None
            for target in targets or ():
                loads[path].add(target)
                loaded_by[target].add(path)
            shown = "?" if targets is None else ";".join(sorted(targets)) or "outside"
            print(path, line, text.replace("\t", " ").replace("\n", " "), shown, sep="\t", file=out)


def closure(starts, graph):
    seen, todo = set(starts), list(starts)
    while todo:
        for target in graph[todo.pop()] - seen:
            seen.add(target)
            todo.append(target)
    return seen


everywhere = collections.defaultdict(set)
for path, script in found.items():
    for name, first, last in script.functions:
        everywhere[name].add((path, first, last))
forms = collections.Counter()
rows = set()
reached = {path: closure({path}, loads) for path in found}
for path, script in found.items():
    own = reached[path]
    # Every script that starts a process with this file in it.
    around = closure({path}, loaded_by)
    starts = [start for start in around if not loaded_by[start]] or list(around)
    for name, line in script.commands:
        places = everywhere.get(name)
        # A command of the file itself runs before the functions below it exist.
        inside = any(first <= line <= last for _, first, last in script.functions)
        if not places:
            continue
        near = {place for place in places if place[0] in own}
        early = near and not inside and all(place[0] == path and place[1] > line for place in near)
        if early:
            near = set()
        # What only a script around this one brings has to be there for most of them.
        holding = [start for start in starts if any(place[0] in reached[start] for place in places)]
        if len(holding) * 2 > len(starts):
            near |= {place for start in holding for place in places if place[0] in reached[start]}
        form = "loaded"
        if not near:
            own_word = re.search(r"[_:.A-Z]", name) and name not in elsewhere
            # A script does not call what only the tests bring.
            open_to = places if TEST.search(path) else {it for it in places if not TEST.search(it[0])}
            lone = own_word and not early and len({place[0] for place in open_to}) == 1
            form = "alone" if lone else "skipped" if open_load or holding or early else "external"
            near = open_to if lone else {("-", 0, 0)}
        forms[form] += 1
        rows |= {(form, path, line, *place, name) for place in near}
with open(calls_path, "w", encoding="utf-8") as out:
    out.writelines("\t".join(map(str, row)) + "\n" for row in sorted(rows))
with open(methods_path, "w", encoding="utf-8"):
    pass
print(f"shell-calls.py: {len(found)} scripts, {len(unread)} not read {unread[:5]}, places {dict(forms)}", file=sys.stderr)
