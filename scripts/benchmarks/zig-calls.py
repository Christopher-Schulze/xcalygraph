"""Calls of Zig sources by the definitions that the language server zls finds.
Usage: zig-calls.py ROOT CALLS METHODS
  Every name in front of a `(` is asked for; an answer inside ROOT that is a function counts. What
  the server cannot tell is left out, so this measures agreement with it, no compiler proof.
Used by measure-zig-oracle.sh."""

import json
import pathlib
import re
import subprocess
import sys

root = pathlib.Path(sys.argv[1]).resolve()
server = subprocess.Popen(["zls"], stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, cwd=root)
number = 0


def send(message):
    body = json.dumps({"jsonrpc": "2.0", **message}).encode()
    server.stdin.write(f"Content-Length: {len(body)}\r\n\r\n".encode() + body)
    server.stdin.flush()


def receive():
    length = 0
    while line := server.stdout.readline().strip():
        if line.lower().startswith(b"content-length:"):
            length = int(line.split(b":")[1])
    if not length:
        raise SystemExit("zig-calls.py: zls ended")
    return json.loads(server.stdout.read(length))


def ask(method, params):
    global number
    number += 1
    send({"id": number, "method": method, "params": params})
    while True:
        answer = receive()
        if answer.get("id") == number and "method" not in answer:
            return answer.get("result")
        # A question of the server: configuration and progress need no value.
        if "method" in answer and "id" in answer:
            items = answer.get("params", {}).get("items") if isinstance(answer.get("params"), dict) else None
            send({"id": answer["id"], "result": [None] * len(items) if items is not None else None})


ask("initialize", {"processId": None, "rootUri": root.as_uri(), "capabilities": {},
                   "workspaceFolders": [{"uri": root.as_uri(), "name": "root"}]})
send({"method": "initialized", "params": {}})
CODE = re.compile(r'//[^\n]*|\\\\[^\n]*|"(?:\\.|[^"\\\n])*"|\'(?:\\.|[^\'\\\n])*\'')
CALL = re.compile(r"(?<![@\w\"])([A-Za-z_]\w*)\s*\(")
texts = {path: path.read_text(encoding="utf-8", errors="replace") for path in sorted(root.rglob("*.zig"))
         if not {".zig-cache", "zig-cache", "zig-out", "zig-pkg"} & set(path.parts)}
rows = set()
for path, text in texts.items():
    uri = path.as_uri()
    send({"method": "textDocument/didOpen", "params": {"textDocument": {"uri": uri, "languageId": "zig", "version": 1, "text": text}}})
    plain = CODE.sub(lambda found: re.sub(r"[^\n]", " ", found[0]), text)
    starts = [0] + [found.end() for found in re.finditer("\n", plain)]
    line = 0
    for call in CALL.finditer(plain):
        name = call[1]
        before = plain[max(0, call.start() - 12):call.start()]
        if re.search(r"\bfn\s+$", before) or name in ("fn", "if", "while", "for", "switch", "return", "and", "or", "catch", "orelse", "try", "align", "callconv", "addrspace", "linksection"):
            continue
        while line + 1 < len(starts) and starts[line + 1] <= call.start():
            line += 1
        found = ask("textDocument/definition", {"textDocument": {"uri": uri}, "position": {
            "line": line, "character": len(plain[starts[line]:call.start()].encode("utf-16-le")) // 2}})
        for place in found if isinstance(found, list) else [found] if found else []:
            target = pathlib.Path(re.sub("^file://", "", place.get("uri") or place["targetUri"]))
            start = (place.get("range") or place["targetSelectionRange"])["start"]
            at = start["line"]
            if target not in texts:
                continue
            declared = texts[target].split("\n")[at]
            written = re.search(r"\bfn\s+([A-Za-z_]\w*)", declared)
            # A parameter on the line of its function is no function.
            if written and len(declared[:written.start(1)].encode("utf-16-le")) // 2 == start["character"]:
                rows.add(f"call\t{path.relative_to(root)}\t{line + 1}\t{target.relative_to(root)}\t{at + 1}\t{at + 1}\t{written[1]}\n")
server.kill()
pathlib.Path(sys.argv[2]).write_text("".join(sorted(rows)), encoding="utf-8")
pathlib.Path(sys.argv[3]).write_text("", encoding="utf-8")
