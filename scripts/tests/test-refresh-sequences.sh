#!/usr/bin/env bash
# Randomized edit sequences: after every step, answers from the incrementally refreshed
# index must equal answers from a fresh build. Usage: test-refresh-sequences.sh [BINARY]
# REFRESH_SEQ_INJECT=1 expects divergence from a deliberately stale index instead.
set -euo pipefail
REPO_ROOT="$(cd "$(dirname "$0")/../.." && printf '%s.' "$PWD")"
REPO_ROOT="${REPO_ROOT%.}"
(( $# <= 1 )) || { echo "usage: test-refresh-sequences.sh [BINARY]" >&2; exit 2; }
[[ ! -L "${REPO_ROOT}/.cache" ]] || { echo "test cache must not be a symlink" >&2; exit 1; }
mkdir -p "${REPO_ROOT}/.cache"
python3 -I - "$REPO_ROOT" "${1:-}" <<'PYTHON'
import json
import os
import random
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

repo = Path(sys.argv[1])
target = Path(os.environ.get("CARGO_TARGET_DIR", repo / "target"))
if not target.is_absolute():
    target = repo / target
binary = Path(sys.argv[2]).resolve(strict=True) if sys.argv[2] else (target / "debug/silphscope").resolve(strict=True)
inject = os.environ.get("REFRESH_SEQ_INJECT") == "1"
SEEDS = [1, 7]
STEPS = 20

FIXTURE = {
    "go.mod": "module example.com/fixture\n\ngo 1.22\n",
    "app/main.go": 'package main\n\nimport "example.com/fixture/gopkg"\n\nfunc main() {\n\t_ = gopkg.Load()\n}\n',
    "gopkg/store.go": 'package gopkg\n\ntype Store struct {\n\tname string\n}\n\nfunc NewStore() *Store {\n\treturn &Store{name: "x"}\n}\n\nfunc (s *Store) Get() string {\n\treturn s.name\n}\n',
    "gopkg/load.go": 'package gopkg\n\nfunc Load() string {\n\ts := NewStore()\n\tmissingFn()\n\treturn s.Get()\n}\n',
    "gopkg/store_test.go": 'package gopkg\n\nimport "testing"\n\nfunc TestGet(t *testing.T) {\n\tif NewStore().Get() == "" {\n\t\tt.Fatal("empty")\n\t}\n}\n',
    "src/lib.rs": 'pub mod helper;\n\npub fn fetch(id: u32) -> String {\n    format!("id-{id}")\n}\n\npub struct Client;\n\nimpl Client {\n    pub fn get(&self, id: u32) -> String {\n        fetch(id)\n    }\n}\n',
    "src/helper.rs": 'pub fn wrap() -> String {\n    crate::fetch(1)\n}\n',
    "src/web/a.ts": 'export function render(): string {\n  return "r";\n}\n\nexport class View {\n  mount(): string {\n    return render();\n  }\n}\n',
    "src/web/b.ts": 'import { render, View } from "./a";\n\nexport function show(): string {\n  const v = new View();\n  return v.mount() + render();\n}\n',
    "py/helper.py": 'def build() -> str:\n    return "built"\n\n\nclass Builder:\n    def make(self) -> str:\n        return build()\n',
    "py/app.py": 'from helper import build\n\n\ndef run() -> str:\n    return build()\n',
    "docs/notes.md": '# Notes\n\nNewStore, fetch, render and run are the entry points.\n',
}

NAMES = ["NewStore", "Store", "Get", "Load", "main", "TestGet", "fetch", "fetchAll", "Client",
         "wrap", "helper", "render", "View", "mount", "show", "build", "Builder",
         "make", "run", "missingFn"]
SHOW_NAMES = ["NewStore", "fetch", "fetchAll", "render", "build", "Load", "Client"]
IMPACT_NAMES = ["NewStore", "fetch", "fetchAll", "render", "build", "Get", "View"]


def queries():
    result = [["find", name] for name in NAMES]
    result += [["show", name] for name in SHOW_NAMES]
    result += [["impact", name] for name in IMPACT_NAMES]
    result += [["map"], ["audit"]]
    return result


class Edit:
    """One corpus mutation against the in-memory file map; apply() returns a description."""

    def __init__(self, name, guard, apply):
        self.name = name
        self.guard = guard
        self.apply = apply


def replace_once(files, path, old, new):
    assert old in files[path], f"{old!r} missing in {path}"
    files[path] = files[path].replace(old, new, 1)


def toggle(files, path, variant_a, variant_b):
    # The longer variant may contain the shorter (add-call-go); test it first.
    ordered = [(variant_a, variant_b, "a->b"), (variant_b, variant_a, "b->a")]
    ordered.sort(key=lambda item: -len(item[0]))
    for old, new, label in ordered:
        if old in files[path]:
            files[path] = files[path].replace(old, new, 1)
            return label
    raise AssertionError(f"neither variant in {path}")


def add_or_remove(files, path, content):
    if path in files:
        del files[path]
        return f"remove {path}"
    files[path] = content
    return f"add {path}"


EDITS = [
    Edit("body-go", lambda f: "gopkg/store.go" in f,
         lambda f: "body-go " + toggle(f, "gopkg/store.go", "return s.name\n", 'return s.name + "!"\n')),
    Edit("body-rust", lambda f: "src/lib.rs" in f,
         lambda f: "body-rust " + toggle(f, "src/lib.rs", 'format!("id-{id}")', 'format!("fetch:{id}")')),
    Edit("comment-py", lambda f: "py/app.py" in f,
         lambda f: "comment-py " + toggle(f, "py/app.py", "def run() -> str:\n", "# entry\ndef run() -> str:\n")),
    Edit("sig-go", lambda f: "gopkg/store.go" in f,
         lambda f: "sig-go " + toggle(f, "gopkg/store.go", "func (s *Store) Get() string {",
                                       "func (s *Store) Get(prefix string) string {")),
    Edit("define-missing", lambda f: True,
         lambda f: add_or_remove(f, "gopkg/missing.go",
                                 'package gopkg\n\nfunc missingFn() string {\n\treturn "m"\n}\n')),
    Edit("ambiguity-py", lambda f: True,
         lambda f: add_or_remove(f, "py/helper2.py", 'def build() -> str:\n    return "second"\n')),
    Edit("rename-rust", lambda f: "src/lib.rs" in f,
         lambda f: "rename-rust " + toggle(f, "src/lib.rs", "pub fn fetch(", "pub fn fetchAll(")),
    Edit("doc-mention", lambda f: "docs/notes.md" in f,
         lambda f: "doc " + toggle(f, "docs/notes.md", "fetch", "fetchAll")),
    Edit("import-ts", lambda f: "src/web/b.ts" in f or "src/web/view.ts" in f,
         lambda f: "import-ts " + toggle(f, "src/web/b.ts" if "src/web/b.ts" in f else "src/web/view.ts",
                                          'import { render, View } from "./a";', 'import { View } from "./a";')),
    Edit("delete-restore-py", lambda f: True,
         lambda f: add_or_remove(f, "py/app.py", FIXTURE["py/app.py"])),
    Edit("add-rust-file", lambda f: "src/lib.rs" in f and "src/extra.rs" not in f,
         lambda f: (f.__setitem__("src/extra.rs", 'pub fn extra() -> String {\n    crate::fetch(9)\n}\n'),
                    replace_once(f, "src/lib.rs", "pub mod helper;", "pub mod extra;\npub mod helper;"),
                    "add src/extra.rs + mod")[2]),
]


def rename_file(files):
    src, dst = "src/web/b.ts", "src/web/view.ts"
    if src in files:
        files[dst] = files.pop(src)
        return f"rename {src} -> {dst}"
    files[src] = files.pop(dst)
    return f"rename {dst} -> {src}"


EDITS.append(Edit("rename-file", lambda f: "src/web/b.ts" in f or "src/web/view.ts" in f,
                 lambda f: rename_file(f)))
EDITS.append(Edit("add-call-go", lambda f: "gopkg/load.go" in f,
                  lambda f: "add-call-go " + toggle(f, "gopkg/load.go", "\tmissingFn()\n",
                                                     "\tmissingFn()\n\t_ = NewStore().Get()\n")))


def sync_corpus(corpus, files, previous):
    """Write only deletions and changes. The restored-mtime case saves its own timestamp."""
    for path in previous.keys() - files.keys():
        (corpus / path).unlink(missing_ok=True)
    for path, content in files.items():
        if previous.get(path) != content:
            dest = corpus / path
            dest.parent.mkdir(parents=True, exist_ok=True)
            dest.write_text(content)


def run_queries(binary, corpus, index_dir, environment, read_only, *, stale=False):
    answers = []
    for args in queries():
        command = [str(binary), *args, "-C", str(corpus), "--index-dir", str(index_dir)]
        if read_only:
            command.append("--read-only")
        result = subprocess.run(command, env=environment, capture_output=True, text=True)
        if result.returncode not in (0, 3, 4) and not (stale and result.returncode == 5):
            sys.exit(f"FAIL {args} on {index_dir}: rc={result.returncode} {result.stderr[-800:]}")
        answers.append((args, result.returncode, result.stdout))
    return answers


def main():
    failures = repo / ".cache" / "refresh-sequence-failures"
    with tempfile.TemporaryDirectory(prefix="refresh-sequences.", dir=repo / ".cache") as temporary:
        work = Path(temporary)
        corpus, home, tmp = work / "corpus", work / "home", work / "tmp"
        for directory in (corpus, home, tmp):
            directory.mkdir()
        environment = {key: value for key, value in os.environ.items()
                       if not key.startswith(("GIT_", "SILPHSCOPE_"))
                       and key not in ("BASH_ENV", "ENV", "CDPATH", "TAR_OPTIONS")}
        environment.update(HOME=str(home), TMPDIR=str(tmp), XDG_CONFIG_HOME=str(home / "config"),
                           GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM="1",
                           CARGO_NET_OFFLINE="true", RAYON_NUM_THREADS="1")
        incremental_dir = work / "index-incremental"
        fresh_dir = work / "index-fresh"
        for seed in SEEDS:
            rng = random.Random(seed)
            files = dict(FIXTURE)
            for child in corpus.iterdir():
                if child.is_dir():
                    shutil.rmtree(child)
                else:
                    child.unlink()
            sync_corpus(corpus, files, {})
            previous = dict(files)
            shutil.rmtree(incremental_dir, ignore_errors=True)
            shutil.rmtree(fresh_dir, ignore_errors=True)
            subprocess.run([str(binary), "index", "-C", str(corpus), "--index-dir",
                            str(incremental_dir)], env=environment, check=True,
                           capture_output=True, text=True)
            for step in range(STEPS):
                restorable = None
                if step == 5 and seed == SEEDS[0]:
                    # Restored-timestamp edit: content changes, mtime is put back;
                    # the changed ctime/identity must still trigger re-extraction.
                    target = "py/helper.py"
                    before = corpus / target
                    restorable = (target, before.stat().st_mtime_ns)
                    toggle(files, target, 'return "built"', 'return "built!"')
                    description = "restored-mtime py/helper.py"
                elif inject and seed == SEEDS[0] and step == 3:
                    # Guaranteed-visible change: renaming the definition rewires
                    # every caller edge, so a stale index cannot match fresh.
                    description = "rename-rust " + toggle(files, "src/lib.rs", "pub fn fetch(", "pub fn fetchAll(")
                else:
                    applicable = [edit for edit in EDITS if edit.guard(files)]
                    edit = rng.choice(applicable)
                    description = edit.apply(files)
                sync_corpus(corpus, files, previous)
                previous = dict(files)
                if restorable is not None:
                    path, mtime_ns = restorable
                    os.utime(corpus / path, ns=(mtime_ns, mtime_ns))
                label = f"seed {seed} step {step}: {description}"
                if inject and seed == SEEDS[0] and step == 3:
                    stale = run_queries(binary, corpus, incremental_dir, environment, read_only=True, stale=True)
                    shutil.rmtree(fresh_dir, ignore_errors=True)
                    subprocess.run([str(binary), "index", "-C", str(corpus), "--index-dir",
                                    str(fresh_dir)], env=environment, check=True,
                                   capture_output=True, text=True)
                    fresh = run_queries(binary, corpus, fresh_dir, environment, read_only=True)
                    if stale == fresh:
                        print(f"FAIL injected stale index matched fresh build at {label}", file=sys.stderr)
                        return 1
                    print(f"PASS: injected stale index diverged and was detected ({label})")
                    return 0
                incremental = run_queries(binary, corpus, incremental_dir, environment, read_only=False)
                shutil.rmtree(fresh_dir, ignore_errors=True)
                subprocess.run([str(binary), "index", "-C", str(corpus), "--index-dir",
                                str(fresh_dir)], env=environment, check=True,
                               capture_output=True, text=True)
                fresh = run_queries(binary, corpus, fresh_dir, environment, read_only=True)
                if incremental != fresh:
                    failures.mkdir(parents=True, exist_ok=True)
                    kept = failures / f"seed{seed}-step{step}"
                    shutil.rmtree(kept, ignore_errors=True)
                    shutil.copytree(corpus, kept / "corpus")
                    differing = [before[0] for before, after in zip(incremental, fresh) if before != after]
                    (kept / "report.json").write_text(json.dumps(
                        {"label": label, "differing": differing}, indent=2))
                    print(f"FAIL {label}; differing queries: {differing}", file=sys.stderr)
                    print(f"evidence: {kept}", file=sys.stderr)
                    return 1
                print(f"ok {label}")
    print(f"PASS: {len(SEEDS)} seeds x {STEPS} steps, incremental answers equal fresh builds")
    return 0


sys.exit(main())
PYTHON

