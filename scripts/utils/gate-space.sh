#!/usr/bin/env bash
# Sourced by the gate only after target selection. Never remove the live lock or follow a profile link.
readonly GATE_RESERVE_GIB=10
gate_has_space() {
  local extra_kib="$1" reserve_gib="${2:-${GATE_RESERVE_GIB}}" free_kib
  free_kib="$(df -Pk "${CARGO_TARGET_DIR:?}" | awk 'NR == 2 { print $4 }')" || exit 1
  [[ "${free_kib}" =~ ^[0-9]+$ ]] || exit 1
  (( free_kib >= reserve_gib * 1024 * 1024 + extra_kib ))
}

reserve_gate_space() {
  local extra_kib="$1"
  gate_has_space "${extra_kib}" && return 0
  [[ ! -L "${CARGO_TARGET_DIR}" && -f "${CARGO_TARGET_DIR}/.silphscope-verification-owner" ]] || exit 1
  # rustc keeps the previous session alongside the current one. Reclaim it
  # before losing any current cache, including a cheap metadata-only check.
  python3 -I - "${CARGO_TARGET_DIR}" "$((GATE_RESERVE_GIB * 1024 * 1024 + extra_kib))" "${2-}" <<'PYTHON' || exit 1
import fcntl
import os
from pathlib import Path
import shutil
import sys

target = Path(sys.argv[1])
needed = int(sys.argv[2]) * 1024
finished = sys.argv[3] == "finished"
candidates = []
for profile in ("debug", "tuning"):
    cache = target / profile / "incremental"
    if cache.parent.is_symlink() or cache.is_symlink() or not cache.is_dir():
        continue
    for unit in cache.iterdir():
        if unit.is_symlink() or not unit.is_dir():
            continue
        sessions = []
        for session in unit.glob("s-*-*-*"):
            if session.is_symlink() or not session.is_dir() or session.name.endswith("-working"):
                continue
            graph = session / "dep-graph.bin"
            if not graph.is_symlink() and graph.is_file():
                sessions.append((graph.stat().st_mtime_ns, session))
        for index, (stamp, session) in enumerate(sorted(sessions, reverse=True)):
            if index:
                rank = 0
            elif profile == "tuning" and not finished:
                continue
            else:
                compiled = any(item.suffix in (".o", ".obj") for item in session.iterdir())
                rank = 1 + compiled + 2 * (profile == "tuning")
            candidates.append((rank, stamp, session))

for rank, _, session in sorted(candidates):
    # Object files can be hard-linked. Only actual free space counts.
    if shutil.disk_usage(target).free >= needed:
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
        shutil.rmtree(session)
        lock.unlink()
        if rank == 0:
            print(f"gate: removed previous session {session}", file=sys.stderr)
        else:
            print(f"gate: reclaiming {unit}", file=sys.stderr)
        if not any(unit.iterdir()):
            unit.rmdir()
            if not any(unit.parent.iterdir()):
                unit.parent.rmdir()
PYTHON
  gate_has_space "${extra_kib}" && return 0
  # Never discard the tuning inputs used by the estimate. The live gate can
  # spend the cleanup margin, but never the 5 GiB stop reserve.
  if [[ "${2-}" == finished ]]; then return 1; fi
  gate_has_space "${extra_kib}" 5 && return 0
  echo "gate: insufficient space for 5 GiB reserve plus ${extra_kib} KiB" >&2
  return 1
}
