#!/usr/bin/env bash
# Fail when extraction or resolution cost grows faster than linearly with the input; the gate runs
# this so a rescan per reference, import or file cannot pass unnoticed (the instruction guard sees
# only its blessed corpus). Per case one generated tree at size N and 4N: linear work retires about
# 4x the instructions, a quadratic pass about 16x; above MAX_RATIO the check fails. Builds run on
# one thread: idle workers spin and would add a load-dependent share.
# Usage: scripts/benchmarks/check-scaling.sh BINARY
# Where /usr/bin/time reports no retired instructions (Linux), it says so and passes.
set -euo pipefail

if ! (( $# == 1 )) || ! [[ -x "$1" ]]; then
  echo "usage: check-scaling.sh BINARY" >&2
  exit 2
fi
readonly binary="$1"
readonly MAX_RATIO=6
# GNU time (Linux) rejects -l; BSD time (macOS) reports retired instructions with it.
if ! /usr/bin/time -l true >/dev/null 2>&1; then
  echo "check-scaling.sh: /usr/bin/time -l is unavailable; scaling unchecked" >&2
  exit 0
fi

work="$(mktemp -d "${TMPDIR:-/tmp}/silphscope-scaling.XXXXXXXX")"
readonly work
trap 'rm -rf -- "${work}"' EXIT

# One file per language with SCALE units of imports, functions, locals and calls.
python3 -I - "${work}" <<'PYTHON'
import pathlib
import sys

work = pathlib.Path(sys.argv[1])

def javascript(n):
    lines = [f"const m{i} = require('./dep{i}');" for i in range(n)]
    lines += [f"function f{i}(a, b) {{ const x = a + b * {i}; if (x > 2) {{ return m{i % n}.run(x); }} return f{max(i - 1, 0)}(x, b); }}" for i in range(n * 10)]
    return "\n".join(lines + ["module.exports = f0;"])

def typescript(n):
    lines = [f"import {{ dep{i} }} from './dep{i}';" for i in range(n)]
    lines += [f"export class C{i} {{ run(x: number): number {{ const y = dep{i % n}(x); return new C{max(i - 1, 0)}().run(y); }} }}" for i in range(n * 10)]
    return "\n".join(lines)

def python(n):
    lines = [f"import dep{i}" for i in range(n)]
    lines += [f"def f{i}(a, b=None):\n    x = dep{i % n}.run(a)\n    return f{max(i - 1, 0)}(x, b)" for i in range(n * 10)]
    return "\n".join(lines)

def rust(n):
    lines = [f"use crate::dep{i}::Item{i};" for i in range(n)]
    lines += [f"pub fn f{i}(a: u32) -> u32 {{ let x = Item{i % n}::run(a); f{max(i - 1, 0)}(x) }}" for i in range(n * 10)]
    return "\n".join(lines)

def go(n):
    lines = ["package app", "import ("] + [f'\tdep{i} "example.com/dep{i}"' for i in range(n)] + [")"]
    lines += [f"func F{i}(a int) int {{ x := dep{i % n}.Run(a); return F{max(i - 1, 0)}(x) }}" for i in range(n * 10)]
    return "\n".join(lines)

def lua(n):
    lines = [f"local m{i} = require('dep{i}')" for i in range(n)]
    lines += [f"local function f{i}(a)\n  local x = m{i % n}.run(a)\n  if x > 2 then x = x - 1 end\n  return f{max(i - 1, 0)}(x)\nend" for i in range(n * 10)]
    return "\n".join(lines + ["return { f0 = f0 }"])

def rust_chains(links):
    lines = ["struct B;", "impl B {", "    fn new() -> B { B }",
             "    fn s(self, x: u32) -> B { let _ = x; B }",
             "    fn done(self) -> u32 { 0 }", "}",
             "struct Decoy;", "impl Decoy { fn done(self) -> u32 { 1 } }",
             "fn run(x: u32) -> u32 {"]
    for c in range(20):
        lines.append("    let y%d = B::new()%s.done();" % (c, ".s(x)" * links))
    return "\n".join(lines + ["    y0", "}"])

def rust_local_types(n):
    lines = ["pub trait Show { fn show(&self) -> u32; }"]
    lines += [f"pub fn f{i}(x: u32) -> u32 {{ struct Local(u32); impl Show for Local {{ fn show(&self) -> u32 {{ let inner: &Local = self; inner.0 }} }} Local(x).show() }}" for i in range(n)]
    return "\n".join(lines)

def rust_crates(root, n):
    for i in range(n):
        crate = root / f"crate{i}"
        (crate / "tool").mkdir(parents=True)
        (crate / "src").mkdir()
        (crate / "Cargo.toml").write_text(f'[package]\nname = "crate{i}"\nversion = "0.1.0"\n[[bin]]\nname = "tool{i}"\npath = "tool/entry.rs"\n')
        (crate / "src/lib.rs").write_text("mod part;\npub use part::run;\n")
        (crate / "src/part.rs").write_text("pub fn run() {}\n")
        (crate / "tool/entry.rs").write_text(f"mod step;\nfn main() {{ step::go(); crate{i}::run(); }}\n")
        (crate / "tool/step.rs").write_text("pub fn go() {}\n")

for scale, size in (("small", 100), ("large", 400)):
    rust_crates(work / f"rust-crates-{scale}", size)
for name, extension, generate in [
    ("javascript", "js", javascript), ("typescript", "ts", typescript), ("python", "py", python),
    ("rust", "rs", rust), ("go", "go", go), ("lua", "lua", lua),
    ("rust-local-types", "rs", rust_local_types),
]:
    for scale, size in (("small", 50), ("large", 200)):
        root = work / f"{name}-{scale}"
        root.mkdir()
        (root / f"main.{extension}").write_text(generate(size) + "\n")
# Verify the endpoint after each timed build, including the long chain.
for scale, links in (("small", 20), ("large", 80)):
    root = work / f"rust-chains-{scale}"
    root.mkdir()
    (root / "main.rs").write_text(rust_chains(links) + "\n")
PYTHON

# Retired instructions of one fresh build, empty when the platform does not report them.
measure() {
  rm -rf -- "${work}/index"
  local count answer
  count="$(RAYON_NUM_THREADS=1 SILPHSCOPE_INDEX_DIR="${work}/index" /usr/bin/time -l "${binary}" index -C "$1" 2>&1 >/dev/null |
    awk '/instructions retired/ { print $1 }')" || return
  if [[ "$1" == "${work}"/rust-chains-* ]]; then
    answer="$(SILPHSCOPE_INDEX_DIR="${work}/index" "${binary}" show run --json --all --read-only -C "$1")" || return
    if [[ "${answer}" != *'"kind":"calls","name":"crate::B::done"'* ]]; then
      echo "check-scaling.sh: missing Rust chain endpoint in $(basename -- "$1")" >&2
      return 1
    fi
  fi
  printf '%s\n' "${count}"
}

failed=0
for language in javascript typescript python rust go lua rust-chains rust-local-types rust-crates; do
  small="$(measure "${work}/${language}-small")"
  large="$(measure "${work}/${language}-large")"
  if [[ -z "${small}" || -z "${large}" ]]; then
    echo "check-scaling.sh: no retired-instruction count on this platform; scaling unchecked" >&2
    exit 0
  fi
  if (( large > small * MAX_RATIO )); then
    # One retry of both sizes: a single run can pay for cold pages.
    small="$(measure "${work}/${language}-small")"
    large="$(measure "${work}/${language}-large")"
  fi
  if (( large > small * MAX_RATIO )); then
    echo "check-scaling.sh: ${language} grows superlinearly: 4x input retires $(( large * 10 / small / 10 )).$(( large * 10 / small % 10 ))x instructions (limit ${MAX_RATIO}x)" >&2
    failed=1
  fi
done
exit "${failed}"
