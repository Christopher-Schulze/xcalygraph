#!/usr/bin/env bash
# Measure call precision and recall for Swift packages against the index of the Swift compiler.
# Usage: scripts/benchmarks/measure-swift-oracle.sh CORPUS_OR_DIRECTORY...
#   CORPUS: a name in .cache/edge-baseline/roots.tsv (swift-argument-parser), or the directory of
#   a package. Every target of Package.swift is compiled alone with its sources and the modules of
#   the targets before it, without outside packages; a target that does not compile is listed and
#   left out.
#   Output: .cache/swift-oracle/run.*/ with calls.tsv, methods.tsv, edges.tsv, incorrect.tsv and
#   missed.tsv per corpus; the summary goes to stdout.
# Requires: swiftc with libIndexStore (Command Line Tools; SDKROOT selects the SDK,
#   by default the newest one the compiler can read), python3 and
#   Cargo for the edge dumper.
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && /bin/pwd -P)"
readonly REPO_ROOT
(( $# > 0 )) || { echo "usage: measure-swift-oracle.sh CORPUS_OR_DIRECTORY..." >&2; exit 2; }
swiftc="$(xcrun --find swiftc 2>/dev/null || command -v swiftc || true)"
library="$(dirname "$(dirname "${swiftc}")")/lib/libIndexStore.dylib"
[[ -x "${swiftc}" && -f "${library}" ]] || { echo "measure-swift-oracle.sh: no swiftc with libIndexStore" >&2; exit 1; }
cd "${REPO_ROOT}"
bash scripts/utils/check-build-space.sh

# The newest SDK can be newer than the compiler, which then cannot read its standard library.
if [[ -z "${SDKROOT:-}" ]]; then
  while IFS= read -r sdk; do
    if printf 'print(1)\n' | "${swiftc}" -sdk "${sdk}" -typecheck - >/dev/null 2>&1; then
      export SDKROOT="${sdk}"
      break
    fi
  done < <(find "$(dirname "$(xcrun --show-sdk-path)")" -maxdepth 1 -type d -name 'MacOSX*.sdk' | sort -rV)
  [[ -n "${SDKROOT:-}" ]] || { echo "measure-swift-oracle.sh: no SDK fits ${swiftc}" >&2; exit 1; }
fi

dumper="$(cargo test --locked --bins --no-run --message-format=json 2>/dev/null | python3 -I -c '
import json, sys
found = [item["executable"] for item in map(json.loads, sys.stdin)
         if item.get("executable") and item["target"]["name"] == "silphscope" and item["profile"]["test"]]
print(found[0] if len(found) == 1 else "")')"
[[ -x "${dumper}" ]] || { echo "measure-swift-oracle.sh: Cargo reported no test binary" >&2; exit 1; }

mkdir -p .cache/swift-oracle
WORK="$(mktemp -d "${REPO_ROOT}/.cache/swift-oracle/run.XXXXXXXX")"
readonly WORK
echo "evidence: ${WORK}" >&2

for corpus in "$@"; do
  root="${corpus}"
  if [[ ! -d "${root}" ]]; then
    root="$(awk -F '\t' -v name="${corpus}" '$1 == name { print $4; exit }' .cache/edge-baseline/roots.tsv)"
  fi
  [[ -n "${root}" && -f "${root}/Package.swift" ]] || { echo "measure-swift-oracle.sh: no package ${corpus}" >&2; exit 1; }
  name="$(basename "${corpus}")"
  mkdir -p "${WORK}/${name}"
  python3 -I - "${swiftc}" "${root}" "${WORK}/${name}" <<'PYTHON'
import pathlib
import re
import subprocess
import sys

swiftc, root, work = sys.argv[1], pathlib.Path(sys.argv[2]).resolve(), pathlib.Path(sys.argv[3])
manifest = (root / "Package.swift").read_text(encoding="utf-8")
targets = {}
for match in re.finditer(r"\.(target|executableTarget|testTarget|macro)\(\s*name:\s*\"([^\"]+)\"", manifest):
    kind, target = match.groups()
    # The arguments end where the bracket of the target closes.
    depth, at = 1, match.end()
    while depth and at < len(manifest):
        depth += {"(": 1, ")": -1}.get(manifest[at], 0)
        at += 1
    path = re.search(r"path:\s*\"([^\"]+)\"", manifest[match.end():at])
    folders = [path[1]] if path else [f"Tests/{target}", f"Sources/{target}", f"Source/{target}"]
    folder = next((root / one for one in folders if (root / one).is_dir()), None)
    if folder:
        targets[target.replace("-", "_")] = (kind, sorted(map(str, folder.rglob("*.swift"))))
log = open(work / "build.log", "w", encoding="utf-8")
frameworks = "/Library/Developer/CommandLineTools/Library/Developer/Frameworks"
waiting = dict(targets)
while waiting:
    done = []
    for target, (kind, sources) in waiting.items():
        command = [swiftc, "-j", "2", "-emit-module", "-emit-module-path", str(work / f"{target}.swiftmodule"), "-module-name", target,
                   "-index-store-path", str(work / "store"), "-index-ignore-system-modules", "-enable-testing", "-suppress-warnings",
                   "-I", str(work), "-F", frameworks, "-package-name", root.name, "-parse-as-library", *sources]
        if any(pathlib.Path(source).name == "main.swift" for source in sources):
            command.remove("-parse-as-library")
        built = subprocess.run(command, capture_output=True, text=True)
        if built.returncode == 0:
            done.append(target)
        else:
            print(target, built.stderr[-3000:], file=log)
    if not done:
        break
    for target in done:
        del waiting[target]
print(f"{work.name}: compiled {len(targets) - len(waiting)} of {len(targets)} targets" + (", left out: " + " ".join(sorted(waiting)) if waiting else ""))
PYTHON
  python3 -I scripts/benchmarks/swift-index-calls.py "${library}" "${WORK}/${name}/store" "${root}" \
    "${WORK}/${name}.calls.tsv" "${WORK}/${name}.methods.tsv"
  SILPHSCOPE_DUMP_ROOT="${root}" SILPHSCOPE_DUMP_FILE="${WORK}/${name}.edges.tsv" \
    "${dumper}" resolve::tests::precision_tools::dump_edges --ignored --exact >/dev/null
  python3 -I scripts/benchmarks/score-call-oracle.py "${WORK}" "${name}" .swift
done
