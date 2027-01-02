#!/usr/bin/env bash
# Serialize an owned verification target and invalidate stale project artifacts by content.
# Usage: scripts/utils/verification-source.sh [--export-lock] COMMAND [ARG...]
set -euo pipefail
export_lock=0
if [[ "${1:-}" == --export-lock ]]; then export_lock=1; shift; fi
(( $# > 0 )) || { echo "usage: verification-source.sh [--export-lock] COMMAND [ARG...]" >&2; exit 2; }
REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && printf '%s.' "$PWD")"
REPO_ROOT="${REPO_ROOT%.}"
cd "${REPO_ROOT}"
python3 -I - "${REPO_ROOT}" "${export_lock}" "$@" <<'PYTHON'
import fcntl
import hashlib
import json
import os
import shutil
from collections import Counter, defaultdict
from pathlib import Path
import stat
import subprocess
import sys

root = Path(sys.argv[1]).resolve()
export_lock = sys.argv[2] == "1"
identity = hashlib.sha256(os.fsencode(root)).hexdigest()
# Keep source identity and Git-sourced Cargo operations rooted in this checkout.
GIT_CONTEXT_VARIABLES = (
    "GIT_DIR", "GIT_WORK_TREE", "GIT_COMMON_DIR", "GIT_INDEX_FILE", "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES", "GIT_NAMESPACE", "GIT_PREFIX", "GIT_CEILING_DIRECTORIES",
    "GIT_DISCOVERY_ACROSS_FILESYSTEM", "GIT_IMPLICIT_WORK_TREE",
)

def source_environment():
    environment = os.environ.copy()
    for name in GIT_CONTEXT_VARIABLES:
        environment.pop(name, None)
    return environment

target = Path(os.environ["CARGO_TARGET_DIR"])
own = target == root / "target"
if (not target.is_absolute() or target.is_symlink() or target.parent.is_symlink()
        or not own and (target.name != identity or target.parent.name != ".silphscope-verification")
        or Path(os.environ["CARGO_BUILD_BUILD_DIR"]) != target):
    raise SystemExit("verification-source.sh: target ownership or build directory is invalid")
marker = target / ".silphscope-verification-owner"
expected = ("silphscope-verification-v1\n" + identity + "\n").encode()
info = marker.lstat()
if not stat.S_ISREG(info.st_mode) or info.st_nlink != 1 or marker.read_bytes() != expected:
    raise SystemExit("verification-source.sh: target ownership is unverified")

def walk_error(error):
    raise error

def normalized(name):
    return name.replace("-", "_").casefold()

def tree_paths(directory):
    if directory.is_symlink():
        raise ValueError(f"source directory is a symlink: {directory}")
    if not directory.exists():
        return set()
    paths = set()
    for parent, directories, files in os.walk(directory, followlinks=False, onerror=walk_error):
        for entry in directories[:]:
            child = Path(parent) / entry
            if child.is_symlink():
                raise ValueError(f"source directory is a symlink: {child}")
            if entry == ".git" or child == target:
                directories.remove(entry)
        paths.update((Path(parent) / entry).relative_to(root) for entry in files)
    return paths

def hash_paths(paths):
    digest = hashlib.sha256()
    for relative in sorted(paths, key=os.fsencode):
        path = root / relative
        try:
            before = path.lstat()
        except FileNotFoundError:
            continue
        if not stat.S_ISREG(before.st_mode):
            raise ValueError(f"verification input is not a regular file: {relative}")
        content = path.read_bytes()
        after = path.lstat()
        if (before.st_dev, before.st_ino, before.st_size, before.st_mtime_ns, before.st_ctime_ns) != (
                after.st_dev, after.st_ino, after.st_size, after.st_mtime_ns, after.st_ctime_ns):
            raise ValueError(f"verification input changed while hashing: {relative}")
        name = os.fsencode(relative)
        digest.update(len(name).to_bytes(8, "big"))
        digest.update(name)
        digest.update(stat.S_IMODE(before.st_mode).to_bytes(4, "big"))
        digest.update(len(content).to_bytes(8, "big"))
        digest.update(content)
    return digest.hexdigest()

def snapshot():
    result = subprocess.run(["git", "ls-files", "--cached", "--others", "--exclude-standard", "-z"],
                            cwd=root, env=source_environment(), check=True, stdout=subprocess.PIPE)
    paths = {Path(os.fsdecode(path)) for path in result.stdout.split(b"\0") if path}
    if target.is_relative_to(root):
        relative_target = target.relative_to(root)
        paths = {path for path in paths if not path.is_relative_to(relative_target)}
    for name in ("src", "tests", "skills", ".cargo"):
        paths.update(tree_paths(root / name))
    if (root / "build.rs").exists():
        paths.add(Path("build.rs"))
    metadata = subprocess.run(["cargo", "metadata", "--locked", "--format-version", "1"],
                              cwd=root, env=source_environment(), check=True, stdout=subprocess.PIPE)
    graph = json.loads(metadata.stdout)["packages"]
    counts = Counter(normalized(package["name"]) for package in graph)
    targets = defaultdict(set)
    for package in graph:
        for item in package["targets"]:
            if "custom-build" not in item["kind"]:
                targets[normalized(item["name"])].add(package["id"])
    packages = {}
    root_package = None
    for package in graph:
        if package["source"] is not None:
            continue
        if counts[normalized(package["name"])] != 1:
            raise ValueError(f"ambiguous local Cargo package: {package['name']}")
        for item in package["targets"]:
            if "custom-build" not in item["kind"] and len(targets[normalized(item["name"])]) != 1:
                raise ValueError(f"ambiguous local Cargo target: {item['name']}")
        manifest = Path(package["manifest_path"]).resolve(strict=True)
        if manifest == root / "Cargo.toml":
            root_package = package["name"]
            continue
        if not manifest.is_relative_to(root):
            raise ValueError(f"local Cargo package is outside the repository: {manifest}")
        packages[package["name"]] = hash_paths(tree_paths(manifest.parent))
    if root_package is None:
        raise ValueError("Cargo metadata did not identify the root package")
    build = {Path(name) for name in ("build.rs", "Cargo.toml", "Cargo.lock", "rust-toolchain.toml")}
    return {"source": hash_paths(paths), "root": root_package, "packages": packages, "build": hash_paths(build)}

def fingerprints(package):
    # Cargo's record per built unit of the package. An ordinary build in the shared target leaves
    # other records or later times than the last verified command did.
    found = {}
    for profile in PROFILES:
        for directory in (target / profile / ".fingerprint").glob(package + "-*"):
            found[f"{profile}/{directory.name}"] = sorted(
                [item.name, item.stat().st_mtime_ns] for item in directory.iterdir())
    return found

def verified_fingerprints():
    try:
        recorded = json.loads(artifacts_path.read_bytes())
    except (OSError, ValueError):
        return {}
    return recorded if isinstance(recorded, dict) else {}

def append(stream, record):
    stream.seek(0, os.SEEK_END)
    stream.write(record + b"\n")
    stream.flush()
    os.fsync(stream.fileno())

PROFILES = ("debug", "tuning", "release")
state_path = target / ".silphscope-verification-source"
artifacts_path = target / ".silphscope-verification-artifacts"
flags = os.O_RDWR | getattr(os, "O_NOFOLLOW", 0)
try:
    descriptor = os.open(state_path, flags | os.O_CREAT | os.O_EXCL, 0o600)
    created = True
except FileExistsError:
    try:
        descriptor = os.open(state_path, flags)
    except OSError as error:
        raise SystemExit("verification-source.sh: state ownership is unverified: " + str(error)) from error
    created = False
with os.fdopen(descriptor, "r+b") as state:
    info = os.fstat(state.fileno())
    if not stat.S_ISREG(info.st_mode) or info.st_nlink != 1:
        raise SystemExit("verification-source.sh: state ownership is unverified")
    fcntl.flock(state.fileno(), fcntl.LOCK_EX)
    header = b"silphscope-verification-source-v1\n"
    if created:
        append(state, header.rstrip(b"\n"))
    state.seek(0)
    data = state.read()
    if not data.startswith(header):
        raise SystemExit("verification-source.sh: state ownership is unverified")
    result = None
    try:
        current = snapshot()
        encoded = json.dumps(current, sort_keys=True, separators=(",", ":")).encode()
        lines = data.splitlines() if data.endswith(b"\n") else []
        previous = None
        outcome, _, payload = lines[-1].partition(b" ") if lines else (b"", b"", b"")
        if len(lines) >= 3 and outcome in (b"ok", b"failed") and lines[-2] == b"start " + payload:
            try:
                previous = json.loads(payload)
                if (not isinstance(previous, dict) or set(previous) != {"source", "root", "packages", "build"}
                        or previous["root"] != current["root"] or not isinstance(previous["source"], str)
                        or not isinstance(previous["build"], str)
                        or not isinstance(previous["packages"], dict)
                        or not all(isinstance(key, str) and isinstance(value, str)
                                   for key, value in previous["packages"].items())):
                    previous = None
            except (json.JSONDecodeError, UnicodeDecodeError):
                pass
        # A normal failure can carry forward only the last successful build script proof.
        # Always invalidate application and local dependency units after a failed command.
        keep_build = (previous is not None and previous["build"] == current["build"]
                      and previous["packages"] == current["packages"])
        if outcome == b"failed":
            previous = None
        reusable = previous == current
        if not data.endswith(b"\n"):
            append(state, b"")
        append(state, b"start " + encoded)
        old_packages = previous["packages"] if previous is not None else {}
        changed = [package for package, digest in current["packages"].items()
                   if old_packages.get(package) != digest]
        # Without its fingerprints Cargo compiles the root package again, whatever the file times
        # say; rustc compares contents and reuses the incremental state of what did not change.
        # The build script compiles whole grammars and names every file it reads, so it runs again
        # only for a change of its own source, the dependencies or the toolchain. A unit another
        # build wrote since the last verified command is never trusted.
        verified = verified_fingerprints()
        stale = []
        before = fingerprints(current["root"])
        for name, record in before.items():
            built = any("build-script" in item for item, _ in record)
            if verified.get(name) != record or not (reusable or keep_build and built):
                stale.append(name)
        if stale or not reusable:
            print("verification-source.sh: invalidating project artifacts", file=sys.stderr, flush=True)
        for name in stale:
            profile, directory = name.split("/")
            shutil.rmtree(target / profile / ".fingerprint" / directory)
        if changed:
            arguments = [part for package in changed for part in ("--package", package)]
            subprocess.run(["cargo", "clean", "--locked", *arguments],
                           cwd=root, env=source_environment(), check=True, pass_fds=(state.fileno(),))
        child_env = source_environment()
        child_env.pop("SILPHSCOPE_VERIFICATION_FD", None)
        child_fd = state.fileno()
        if export_lock:
            child_fd = fcntl.fcntl(state.fileno(), fcntl.F_DUPFD, 100)
            child_env["SILPHSCOPE_VERIFICATION_FD"] = str(child_fd)
        try:
            result = subprocess.run(sys.argv[3:], cwd=root, env=child_env, pass_fds=(child_fd,))
        finally:
            if export_lock:
                os.close(child_fd)
        if result.returncode != 0:
            if result.returncode > 0 and keep_build:
                try:
                    append(state, b"failed " + encoded)
                except OSError as error:
                    print("verification-source.sh: could not record failure: " + str(error), file=sys.stderr)
            raise SystemExit(result.returncode if result.returncode > 0 else 128 - result.returncode)
        if snapshot() != current:
            raise ValueError("verification inputs changed during the gate")
        after = fingerprints(current["root"])
        # A guarded benchmark can compile several programs without running the gate.
        # Retire superseded artifacts under the same lock only when Cargo wrote a unit.
        if export_lock and any(record != before.get(name) for name, record in after.items()):
            subprocess.run(["bash", "-euo", "pipefail", "-c", 'source "$1"; reserve_gate_space 0 obsolete',
                            "benchmark", root / "scripts/utils/gate-space.sh"],
                           cwd=root, env=source_environment(), check=True, pass_fds=(state.fileno(),))
        artifacts_path.unlink(missing_ok=True)
        artifacts_path.write_text(json.dumps(after, sort_keys=True))
        append(state, b"ok " + encoded)
    except (OSError, ValueError, subprocess.CalledProcessError) as error:
        print("verification-source.sh: " + str(error), file=sys.stderr)
        raise SystemExit(1) from error
    finally:
        # A compiler daemon may keep a duplicate open long after the writer exits.
        # If interrupted while the writer is running, leave its inherited lock intact.
        if result is not None and result.returncode >= 0:
            fcntl.flock(state.fileno(), fcntl.LOCK_UN)
PYTHON
