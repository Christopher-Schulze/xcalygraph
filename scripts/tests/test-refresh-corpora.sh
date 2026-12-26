#!/usr/bin/env bash
# Refresh-vs-fresh equality on five frozen corpora (TASK 217 prove): a definition rename
# in one file, then its revert; after every step the incrementally refreshed answers must
# equal a fresh build. Usage: test-refresh-corpora.sh [BINARY]
set -euo pipefail
REPO_ROOT="$(cd "$(dirname "$0")/../.." && printf '%s.' "$PWD")"
REPO_ROOT="${REPO_ROOT%.}"
(( $# <= 1 )) || { echo "usage: test-refresh-corpora.sh [BINARY]" >&2; exit 2; }
[[ ! -L "${REPO_ROOT}/.cache" ]] || { echo "test cache must not be a symlink" >&2; exit 1; }
mkdir -p "${REPO_ROOT}/.cache"
python3 -I - "$REPO_ROOT" "${1:-}" <<'PYTHON'
import os
import re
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

CORPORA = ["ripgrep", "hono", "httpx", "cobra", "silphscope"]
BLACKLIST = {"main", "test", "new", "run", "get", "set", "init", "load", "parse", "build", "create", "setup"}
PATTERNS = {
    ".rs": re.compile(r"\bfn\s+([A-Za-z_][A-Za-z0-9_]*)\s*\("),
    ".py": re.compile(r"^\s*(?:async\s+)?def\s+([A-Za-z_][A-Za-z0-9_]*)\s*\(", re.M),
    ".go": re.compile(r"^\s*func\s+(?:\([^)]*\)\s*)?([A-Za-z_][A-Za-z0-9_]*)\s*\(", re.M),
    ".ts": re.compile(r"\bfunction\s+([A-Za-z_][A-Za-z0-9_]*)\s*\(|^\s*(?:export\s+)?(?:const|let|var)\s+([A-Za-z_][A-Za-z0-9_]*)\s*=\s*(?:async\s*)?\(", re.M),
    ".js": re.compile(r"\bfunction\s+([A-Za-z_][A-Za-z0-9_]*)\s*\(|^\s*(?:export\s+)?(?:const|let|var)\s+([A-Za-z_][A-Za-z0-9_]*)\s*=\s*(?:async\s*)?\(", re.M),
}


def snapshot_roots():
    roots = {}
    for line in (repo / ".cache/edge-baseline/roots.tsv").read_text().splitlines():
        parts = line.split("\t")
        if len(parts) >= 4:
            roots[parts[0]] = Path(parts[3])
    return roots


def find_target(corpus):
    for path in sorted(corpus.rglob("*")):
        if not path.is_file() or path.suffix not in PATTERNS:
            continue
        if any(part in (".git", "node_modules", "target") for part in path.parts):
            continue
        try:
            text = path.read_text(errors="ignore")
        except OSError:
            continue
        for match in PATTERNS[path.suffix].finditer(text):
            name = next(group for group in match.groups() if group)
            if len(name) >= 5 and name not in BLACKLIST:
                return path, name
    raise SystemExit(f"no renameable definition found under {corpus}")


def queries(old, new):
    return [["find", old], ["find", new], ["show", old], ["show", new],
            ["impact", new], ["map"], ["audit"]]


def run_queries(corpus, index_dir, environment, read_only, old, new):
    answers = []
    for args in queries(old, new):
        command = [str(binary), *args, "-C", str(corpus), "--index-dir", str(index_dir)]
        if read_only:
            command.append("--read-only")
        result = subprocess.run(command, env=environment, capture_output=True, text=True)
        if result.returncode not in (0, 3, 4):
            sys.exit(f"FAIL {args} on {index_dir}: rc={result.returncode} {result.stderr[-800:]}")
        answers.append((args, result.returncode, result.stdout))
    return answers


def main():
    roots = snapshot_roots()
    failures = repo / ".cache" / "refresh-corpora-failures"
    with tempfile.TemporaryDirectory(prefix="refresh-corpora.", dir=repo / ".cache") as temporary:
        work = Path(temporary)
        home, tmp = work / "home", work / "tmp"
        home.mkdir()
        tmp.mkdir()
        environment = {key: value for key, value in os.environ.items()
                       if not key.startswith(("GIT_", "SILPHSCOPE_"))
                       and key not in ("BASH_ENV", "ENV", "CDPATH", "TAR_OPTIONS")}
        environment.update(HOME=str(home), TMPDIR=str(tmp), XDG_CONFIG_HOME=str(home / "config"),
                           GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM="1",
                           CARGO_NET_OFFLINE="true", RAYON_NUM_THREADS="1")
        for name in CORPORA:
            snapshot = roots.get(name)
            if snapshot is None or not snapshot.is_dir():
                print(f"FAIL corpus {name}: frozen snapshot missing ({snapshot})", file=sys.stderr)
                return 1
            corpus = work / f"corpus-{name}"
            shutil.copytree(snapshot, corpus, ignore=shutil.ignore_patterns(".git", "node_modules", "target"))
            incremental_dir = work / f"index-{name}-incremental"
            fresh_dir = work / f"index-{name}-fresh"
            result = subprocess.run([str(binary), "index", "-C", str(corpus), "--index-dir", str(incremental_dir)],
                                    env=environment, capture_output=True, text=True)
            if result.returncode != 0:
                print(f"FAIL corpus {name}: initial build rc={result.returncode}: {result.stderr[-800:]}", file=sys.stderr)
                return 1
            target_path, old_name = find_target(corpus)
            new_name = old_name + "Zz9"
            original = target_path.read_text(errors="ignore")
            word = re.compile(r"\b" + re.escape(old_name) + r"\b")
            renamed = word.sub(new_name, original)
            if renamed == original:
                print(f"FAIL corpus {name}: rename of {old_name} in {target_path} changed nothing", file=sys.stderr)
                return 1
            for step, content in (("rename", renamed), ("revert", original)):
                target_path.write_text(content)
                incremental = run_queries(corpus, incremental_dir, environment, False, old_name, new_name)
                shutil.rmtree(fresh_dir, ignore_errors=True)
                result = subprocess.run([str(binary), "index", "-C", str(corpus), "--index-dir", str(fresh_dir)],
                                        env=environment, capture_output=True, text=True)
                if result.returncode != 0:
                    print(f"FAIL corpus {name} step {step}: fresh build rc={result.returncode}", file=sys.stderr)
                    return 1
                fresh = run_queries(corpus, fresh_dir, environment, True, old_name, new_name)
                if incremental != fresh:
                    failures.mkdir(parents=True, exist_ok=True)
                    kept = failures / f"{name}-{step}"
                    shutil.rmtree(kept, ignore_errors=True)
                    shutil.copytree(corpus, kept / "corpus", ignore=shutil.ignore_patterns(".git", "node_modules", "target"))
                    differing = [before[0] for before, after in zip(incremental, fresh) if before != after]
                    (kept / "report.json").write_text(str({"corpus": name, "step": step, "file": str(target_path.relative_to(corpus)), "differing": differing}))
                    print(f"FAIL corpus {name} step {step}: differing queries {differing}; evidence: {kept}", file=sys.stderr)
                    return 1
                print(f"ok corpus {name} step {step}: rename {old_name} in {target_path.relative_to(corpus)}")
    print(f"PASS: {len(CORPORA)} corpora, rename+revert incremental answers equal fresh builds")
    return 0


sys.exit(main())
PYTHON
