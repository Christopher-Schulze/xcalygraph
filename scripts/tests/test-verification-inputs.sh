#!/usr/bin/env bash
# Verify that the gate runs a changed build script again and an unchanged one never.
# Usage: scripts/tests/test-verification-inputs.sh
set -euo pipefail
(( $# == 0 )) || { echo "usage: test-verification-inputs.sh" >&2; exit 2; }
REPO_ROOT="$(cd "$(dirname "$0")/../.." && printf '%s.' "$PWD")"
REPO_ROOT="${REPO_ROOT%.}"
[[ ! -L "${REPO_ROOT}/.cache" ]] || { echo "test cache must not be a symlink" >&2; exit 1; }
mkdir -p "${REPO_ROOT}/.cache"
python3 -I - "${REPO_ROOT}" <<'PYTHON'
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile

repo = Path(sys.argv[1])
with tempfile.TemporaryDirectory(prefix="verification-inputs.", dir=repo / ".cache") as temporary:
    work = Path(temporary)
    root, home, targets = (work / name for name in ("project", "home", "targets"))
    for directory in (root / "src", root / "scripts/utils", home, targets):
        directory.mkdir(parents=True)
    (root / "Cargo.toml").write_text('[package]\nname="silphscope"\nversion="0.0.0"\nedition="2024"\n')
    (root / "Cargo.lock").write_text('version = 4\n\n[[package]]\nname = "silphscope"\nversion = "0.0.0"\n')
    script = root / "build.rs"
    first = (
        'use std::{env, error::Error, fs, path::PathBuf};\n'
        'fn main() -> Result<(), Box<dyn Error>> {\n'
        '    fs::write(PathBuf::from(env::var("OUT_DIR")?).join("value.txt"), "FIRST")?;\n'
        '    println!("cargo:rerun-if-changed=build.rs");\n'
        '    Ok(())\n}\n')
    script.write_text(first)
    (root / "src/main.rs").write_text(
        'fn main() { print!("{}", include_str!(concat!(env!("OUT_DIR"), "/value.txt"))); }\n')
    for name in ("verification-target.sh", "verification-source.sh"):
        shutil.copyfile(repo / "scripts/utils" / name, root / "scripts/utils" / name)
    environment = {key: value for key, value in os.environ.items()
                   if not key.startswith(("GIT_", "SILPHSCOPE_", "BASH_FUNC_", "CARGO_", "RUSTUP_"))
                   and key not in ("BASH_ENV", "ENV", "CDPATH", "TAR_OPTIONS", "RUSTC_WRAPPER", "RUSTC_WORKSPACE_WRAPPER")}
    environment.update(HOME=str(home), TMPDIR=str(work), XDG_CONFIG_HOME=str(home / "config"),
                       RUSTUP_HOME=os.environ.get("RUSTUP_HOME", str(Path.home() / ".rustup")),
                       CARGO_HOME=os.environ.get("CARGO_HOME", str(Path.home() / ".cargo")),
                       CARGO_TARGET_DIR=str(targets), CARGO_NET_OFFLINE="true", CARGO_BUILD_JOBS="2",
                       GIT_CONFIG_GLOBAL="/dev/null", GIT_CONFIG_NOSYSTEM="1")
    subprocess.run(["git", "init", "-q", str(root)], env=environment, check=True)
    selected = subprocess.run(["bash", str(root / "scripts/utils/verification-target.sh")], cwd=root,
                              env=environment, capture_output=True, text=True, check=True)
    target = Path(selected.stdout.strip())
    environment.update(CARGO_TARGET_DIR=str(target), CARGO_BUILD_BUILD_DIR=str(target))
    helper = root / "scripts/utils/verification-source.sh"

    def build(guarded=True, fail=False):
        subprocess.run(["df", "-h", "/"], check=True, stdout=subprocess.DEVNULL)
        assert shutil.disk_usage(root).free > 2 * 1024**3 + 128 * 1024**2
        command = ["cargo", "build", "--locked", "-v"]
        if fail:
            command.extend(["--bin", "missing"])
        if guarded:
            command = ["bash", str(helper), *command]
        result = subprocess.run(command, cwd=root, env=environment, capture_output=True, text=True)
        if fail:
            assert result.returncode != 0 and "missing" in result.stderr, result.stderr
        else:
            assert result.returncode == 0, result.stderr
        return result

    def output():
        return subprocess.run([str(target / "debug/silphscope")], cwd=root, env=environment,
                              capture_output=True, text=True, check=True).stdout

    def replace_preserving_mtime(path, content):
        before = path.stat()
        assert len(path.read_bytes()) == len(content.encode())
        path.write_text(content)
        os.utime(path, ns=(before.st_atime_ns, before.st_mtime_ns))

    def script_runs():
        return {path: path.stat().st_mtime_ns for path in (target / "debug/build").glob("silphscope-*/output")}

    build()
    assert output() == "FIRST"
    replace_preserving_mtime(script, first.replace("FIRST", "OTHER"))
    stale = build(guarded=False)
    assert output() == "FIRST", stale.stderr
    build()
    assert output() == "OTHER"
    runs = script_runs()
    assert runs
    main = root / "src/main.rs"
    replace_preserving_mtime(main, main.read_text().replace("{}", "<{}", 1).replace("; }", ";}"))
    build()
    assert output() == "<OTHER" and script_runs() == runs
    # A failed check invalidates the application but carries forward verified grammar units.
    build(fail=True)
    recovered = build()
    assert "Compiling silphscope" in recovered.stderr and output() == "<OTHER" and script_runs() == runs

    # A build outside the guard must not inherit that proof after inputs are restored.
    build(fail=True)
    stamp = script.stat().st_mtime_ns
    script.write_text(first)
    build(guarded=False)
    assert output() == "<FIRST"
    script.write_text(first.replace("FIRST", "OTHER"))
    os.utime(script, ns=(stamp, stamp))
    build()
    assert output() == "<OTHER" and script_runs() != runs

    runs = script_runs()
    with (target / ".silphscope-verification-source").open("ab") as state:
        state.write(b"incomplete")
    build()
    assert output() == "<OTHER" and script_runs() != runs
    build(fail=True)
    replace_preserving_mtime(script, first)
    build()
    assert output() == "<FIRST"
    print("PASS: build script inputs, failure recovery, foreign builds and interrupted records")
PYTHON
