#!/usr/bin/env bash
# Source only after target selection. Never remove the live lock or follow a profile link.
readonly GATE_RESERVE_GIB=10
gate_has_space() {
  local extra_kib="$1" reserve_gib="${2:-${GATE_RESERVE_GIB}}" free_kib
  free_kib="$(df -Pk "${CARGO_TARGET_DIR:?}" | awk 'NR == 2 { print $4 }')" || exit 1
  [[ "${free_kib}" =~ ^[0-9]+$ ]] || exit 1
  (( free_kib >= reserve_gib * 1024 * 1024 + extra_kib ))
}

reserve_gate_space() {
  local growth_kib="$1" extra_kib="$1" stop_gib=5
  if [[ "${2-}" == tuning ]]; then
    # Last build: recover to the larger of the cleanup floor and the stop
    # reserve plus growth. Check its actual footprint again at completion.
    local margin_kib=$(((GATE_RESERVE_GIB - stop_gib) * 1024 * 1024))
    extra_kib=$((growth_kib > margin_kib ? growth_kib - margin_kib : 0))
  fi
  # Retire superseded generations at completion even if space is ample.
  if [[ "${2-}" != finished && "${2-}" != benchmark ]]; then
    gate_has_space "${extra_kib}" && return 0
  fi
  [[ ! -L "${CARGO_TARGET_DIR}" && -f "${CARGO_TARGET_DIR}/.silphscope-verification-owner" ]] || exit 1
  # rustc keeps the previous session alongside the current one. Reclaim it
  # before losing any current cache, including a cheap metadata-only check.
  python3 -I - "${CARGO_TARGET_DIR}" "$((GATE_RESERVE_GIB * 1024 * 1024 + extra_kib))" "${2-}" <<'PYTHON' || exit 1
import fcntl
import mmap
import os
from pathlib import Path
import re
import shutil
import sys
import time

def prune_archived_objects(build):
    # cc links the library. Keep unmatched objects and never follow a thin archive.
    if build.is_symlink() or not build.is_dir():
        return
    removed = 0
    for package in build.glob("tree-sitter-*"):
        out = package / "out"
        package_name = re.fullmatch(r"tree-sitter(-[\w-]+)?-[0-9a-f]{16}", package.name)
        if not package_name or package.is_symlink() or out.is_symlink() or not out.is_dir():
            continue
        names = r"[0-9a-f]{16}-(parser|scanner)\.o" if package_name[1] else r"[0-9a-f]{16}-lib\.o"
        objects = [p for p in out.glob("*.o") if re.fullmatch(names, p.name)
                   and not p.is_symlink() and p.is_file() and p.stat().st_size]
        if not objects:
            continue
        libraries = list(out.glob("lib*.a"))
        if len(libraries) != 1:
            continue
        library = libraries[0]
        if library.is_symlink() or not library.is_file() or library.stat().st_size < 8:
            continue
        with library.open("rb") as stream, mmap.mmap(stream.fileno(), 0, access=mmap.ACCESS_READ) as archive:
            if archive[:8] != b"!<arch>\n":
                continue
            for path in objects:
                with path.open("rb") as source, mmap.mmap(source.fileno(), 0, access=mmap.ACCESS_READ) as data:
                    if archive.find(path.name.encode()) < 0 or archive.find(data) < 0:
                        continue
                path.unlink()
                removed += 1
    if removed:
        print(f"gate: removed {removed} archived grammar objects from {build}", file=sys.stderr)

def tuning_harness(session):
    # Rust's test entry point distinguishes probes from the gate CLI. This
    # hint affects eviction order only. Keep the old priority on a miss.
    for obj in session.iterdir():
        if obj.suffix not in (".o", ".obj") or obj.is_symlink() or not obj.is_file() or not obj.stat().st_size:
            continue
        with obj.open("rb") as stream, mmap.mmap(stream.fileno(), 0, access=mmap.ACCESS_READ) as data:
            if data.find(b"4test16test_main_static") >= 0:
                return True
    return False

def prune_debug_objects(debug):
    deps = debug / "deps"
    if deps.is_symlink() or not deps.is_dir():
        return
    # One random suffix per link. Keep the entire set even if the linker
    # omitted some compilation units from its debug map.
    groups = {}
    for path in deps.glob("*.rcgu.o"):
        match = re.fullmatch(r"([\w-]+-[0-9a-f]{16})\.[a-z0-9]+\.([a-z0-9]{7})\.rcgu\.o", path.name)
        if match and not path.is_symlink() and path.is_file():
            groups.setdefault(match[1], {}).setdefault(match[2], []).append(path)
    for stem, generations in groups.items():
        if len(generations) < 2:
            continue
        # Cargo can leave the top-level executable and deps copy out of sync.
        name = stem.rsplit("-", 1)[0]
        programs = [deps / stem] + [path for path in debug.iterdir() if path.name.replace("-", "_") == name]
        keep = set()
        for program in programs:
            if program.is_symlink() or not program.is_file() or not program.stat().st_size:
                break
            with program.open("rb") as stream, mmap.mmap(stream.fileno(), 0, access=mmap.ACCESS_READ) as data:
                suffixes = {data[m.start() - 7:m.start()] for m in re.finditer(rb"\.rcgu\.o", data)}
            live = {key for key in generations if key.encode() in suffixes}
            if not live and program == programs[0]:
                break
            keep.update(live)
        else:
            for key in generations.keys() - keep:
                for path in generations[key]:
                    path.unlink()
                print(f"gate: removed {len(generations[key])} obsolete debug objects for {stem}", file=sys.stderr)

target = Path(sys.argv[1])
needed = int(sys.argv[2]) * 1024
finished = sys.argv[3] == "finished"
retire = finished or sys.argv[3] == "benchmark"
# Free space can fall again between completion and the next disk check.
# Only metadata-only debug units may pay for this optional margin.
metadata_goal = needed + (256 * 1024**2 if finished else 0)
candidates = []
profile_locks = []
for profile in ("debug", "tuning", "release", "x86_64-unknown-linux-gnu/debug"):
    cache = target / profile / "incremental"
    # check-linux.sh adds a target triple above the profile directory.
    if cache.parent.parent.is_symlink() or cache.parent.is_symlink() or cache.is_symlink():
        continue
    # Retain the Cargo profile lock until the last removal. A standalone
    # build can run outside the verification lock.
    lock = cache.parent / ".cargo-lock"
    if lock.is_symlink() or not lock.is_file():
        continue
    try:
        descriptor = os.open(lock, os.O_RDWR | os.O_NOFOLLOW)
        profile_locks.append(descriptor)
        fcntl.flock(descriptor, fcntl.LOCK_EX | fcntl.LOCK_NB)
    except (BlockingIOError, PermissionError, FileNotFoundError):
        continue
    if profile == "debug" and sys.platform == "darwin":
        prune_debug_objects(cache.parent)
    prune_archived_objects(cache.parent / "build")
    if profile == "release":
        continue
    pressure = shutil.disk_usage(target).free < metadata_goal
    if not cache.is_dir() or not (pressure or retire):
        continue
    for unit in cache.iterdir():
        if unit.is_symlink() or not unit.is_dir():
            continue
        sessions = []
        for session in unit.glob("s-*-*-*"):
            if session.is_symlink() or not session.is_dir():
                continue
            if session.name.endswith("-working"):
                # An interrupted compilation can leave a large partial graph in a
                # rarely rebuilt unit. Never count it as a reusable generation.
                if re.fullmatch(r"s-[a-z0-9]{10}-[a-z0-9]{7}-working", session.name):
                    candidates.append((0, 0, session))
                continue
            graph = session / "dep-graph.bin"
            if not graph.is_symlink() and graph.is_file():
                sessions.append((graph.stat().st_mtime_ns, session))
        newest = max((stamp for stamp, _ in sessions), default=None)
        for stamp, session in sessions:
            if stamp != newest:
                rank = 0
            elif not pressure or (profile == "tuning" and not retire):
                continue
            else:
                compiled = any(item.suffix in (".o", ".obj") for item in session.iterdir())
                if profile != "tuning":
                    rank = 3 if compiled else 1
                elif not compiled:
                    rank = 4
                elif shutil.disk_usage(target).free < needed and tuning_harness(session):
                    rank = 2
                else:
                    rank = 5
            candidates.append((rank, stamp, session))

for rank, _, session in sorted(candidates):
    # Object files can be hard-linked. Only actual free space counts.
    goal = metadata_goal if rank == 1 else needed
    if (rank != 0 or not retire) and shutil.disk_usage(target).free >= goal:
        break
    unit = session.parent
    lock = unit / (session.name.rsplit("-", 1)[0] + ".lock")
    if lock.is_symlink() or not lock.is_file():
        continue
    try:
        descriptor = os.open(lock, os.O_RDWR | os.O_NOFOLLOW)
    except FileNotFoundError:
        continue
    with os.fdopen(descriptor, "r+b") as handle:
        try:
            fcntl.lockf(handle, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except (BlockingIOError, PermissionError):
            continue
        if session.is_symlink() or not session.is_dir():
            continue
        interrupted = session.name.endswith("-working")
        if interrupted:
            partial = session / "dep-graph.part.bin"
            if partial.is_symlink() or not partial.is_file():
                continue
            # Keep recent sessions even when the writer has not taken its lock yet.
            if max(os.fstat(descriptor).st_mtime, session.stat().st_mtime, partial.stat().st_mtime) > time.time() - 60:
                continue
        shutil.rmtree(session)
        lock.unlink()
        if rank == 0:
            kind = "interrupted" if interrupted else "previous"
            print(f"gate: removed {kind} session {session}", file=sys.stderr)
        else:
            print(f"gate: reclaiming {unit}", file=sys.stderr)
        if not any(unit.iterdir()):
            unit.rmdir()
            if not any(unit.parent.iterdir()):
                unit.parent.rmdir()
for descriptor in profile_locks:
    os.close(descriptor)
PYTHON
  # A benchmark may still need its executable. Leave any full cleanup to the caller.
  [[ "${2-}" != benchmark ]] || return 0
  gate_has_space "${extra_kib}" && return 0
  # Never discard the tuning inputs used by the estimate. The live gate can
  # spend the cleanup margin, but never the 5 GiB stop reserve.
  if [[ "${2-}" == finished ]]; then return 1; fi
  gate_has_space "${growth_kib}" "${stop_gib}" && return 0
  echo "gate: insufficient space for ${stop_gib} GiB reserve plus ${growth_kib} KiB" >&2
  return 1
}
