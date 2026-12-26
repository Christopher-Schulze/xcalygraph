"""Calls of Solidity sources by the declarations that solc resolves in its syntax tree.

Usage: solidity-calls.py ROOT CALLS METHODS [PREFIX=PATH...]
  Every source is compiled on its own, in a copy without version pragmas; what does not compile
  counts as unknown. The declaration of a call is one overload. Calls through an address or a
  function in a variable have none, and a function that calls itself is no relation.
Used by measure-solidity-oracle.sh.
"""

import concurrent.futures
import json
import os
import re
import subprocess
import sys
import tempfile

ROOT = os.path.realpath(sys.argv[1])
COMPILER = os.environ.get("SOLC", "solc")
VERSION = re.compile(rb"^[ \t]*pragma\s+solidity[^;]*;", re.MULTILINE)
NAMED = ("FunctionDefinition", "ModifierDefinition", "EventDefinition", "ErrorDefinition")
# These count where they are called only: `Row(1)`, `new Child()`, `token.balances(owner)`.
MADE = ("ContractDefinition", "StructDefinition", "VariableDeclaration")


def main(copy):
    sources = []
    for folder, _, names in os.walk(ROOT):
        sources += [os.path.relpath(os.path.join(folder, name), ROOT)
                    for name in names if name.endswith(".sol")]
    contents = {}
    for name in sources:
        with open(os.path.join(ROOT, name), "rb") as source:
            text = VERSION.sub(lambda found: re.sub(rb"[^\n]", b" ", found[0]), source.read())
        contents[name] = text
        os.makedirs(os.path.dirname(os.path.join(copy, name)), exist_ok=True)
        with open(os.path.join(copy, name), "wb") as target:
            target.write(text)

    def line(name, offset):
        return contents[name].count(b"\n", 0, offset) + 1

    def compiled(start):
        request = {
            "language": "Solidity",
            "sources": {start: {"content": contents[start].decode(errors="replace")}},
            "settings": {"outputSelection": {"*": {"": ["ast"]}}, "remappings": sys.argv[4:]},
        }
        run = subprocess.run([COMPILER, "--standard-json", "--allow-paths", copy, "--base-path", copy],
                             input=json.dumps(request), capture_output=True, text=True, check=False)
        return run.stdout or "{}"

    rows, failed = set(), 0
    sources.sort()
    workers = 1 if "1" in (os.getenv("CARGO_BUILD_JOBS"), os.getenv("RUST_TEST_THREADS")) else 2
    with concurrent.futures.ThreadPoolExecutor(workers) as pool:
        answers = pool.map(compiled, sources, buffersize=workers)
        for start, answer in zip(sources, answers):
            failed += not collect(start, json.loads(answer), contents, line, rows)
    with open(sys.argv[2], "w") as out:
        out.writelines(row + "\n" for row in sorted(rows))
    open(sys.argv[3], "w").close()
    print(f"sources {len(sources)}, not compiled {failed}", file=sys.stderr)


def collect(start, answer, contents, line, rows):
    """Adds the calls of one source to the rows; False if it does not compile."""
    trees = {name: source["ast"] for name, source in answer.get("sources", {}).items() if "ast" in source}
    if start not in trees or any(error["severity"] == "error" for error in answer.get("errors", [])):
        return False
    declared, by_number = {}, {source["id"]: name for name, source in answer["sources"].items()}

    def visit(node, act):
        if isinstance(node, dict):
            if "nodeType" in node:
                act(node)
            for value in node.values():
                visit(value, act)
        elif isinstance(node, list):
            for value in node:
                visit(value, act)

    def place(node):
        offset, length, number = map(int, node["src"].split(":"))
        name = os.path.normpath(by_number.get(number, ""))
        return (name, offset, offset + length) if name in contents else None

    def declare(node):
        if node["nodeType"] in NAMED + MADE and node.get("stateVariable", True) and (location := place(node)):
            name, first, last = location
            head = node.get("nameLocation", node["src"]).split(":")[0]
            declared[node["id"]] = (name, line(name, max(int(head), first)), node["name"],
                                    node["nodeType"], range(first, last))

    def call(node):
        callee = node.get("expression") if node["nodeType"] == "FunctionCall" else None
        while callee and callee["nodeType"] in ("FunctionCallOptions", "NewExpression"):
            callee = callee.get("expression") or callee.get("typeName")
        if callee:
            called.add(callee["id"])
            called.add(callee.get("pathNode", {}).get("id"))

    def use(node):
        target = declared.get(node.get("referencedDeclaration"))
        if node["nodeType"] not in ("Identifier", "MemberAccess", "IdentifierPath") or not target:
            return
        if target[3] in MADE and node["id"] not in called:
            return
        location = place(node)
        if not location:
            return
        name, _, last = location
        if name != os.path.normpath(start) or name == target[0] and last - 1 in target[4]:
            return
        at = line(name, last - 1)
        if (name, at) != target[:2]:
            rows.add(f"call\t{name}\t{at}\t{target[0]}\t{target[1]}\t{target[1]}\t{target[2]}")

    called = set()
    for tree in trees.values():
        visit(tree, declare)
    visit(trees[start], call)
    visit(trees[start], use)
    return True


with tempfile.TemporaryDirectory() as folder:
    main(os.path.realpath(folder))
