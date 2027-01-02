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
  local extra_kib="$1" profile
  local profiles=(debug)
  if [[ "${2-}" == finished ]]; then profiles+=(tuning); fi
  gate_has_space "${extra_kib}" && return 0
  [[ ! -L "${CARGO_TARGET_DIR}" && -f "${CARGO_TARGET_DIR}/.silphscope-verification-owner" ]] || exit 1
  for profile in "${profiles[@]}"; do
    profile="${CARGO_TARGET_DIR}/${profile}"
    [[ -d "${profile}/incremental" && ! -L "${profile}" && ! -L "${profile}/incremental" ]] || continue
    # Keep compiled objects as long as possible. An object can also be linked
    # from deps/, so only actual free space tells us when to stop.
    python3 -I - "${profile}/incremental" "$((GATE_RESERVE_GIB * 1024 * 1024 + extra_kib))" <<'PYTHON' || exit 1
from pathlib import Path
import shutil
import sys

cache = Path(sys.argv[1])
needed = int(sys.argv[2]) * 1024
units = []
for unit in cache.iterdir():
    if unit.is_symlink() or not unit.is_dir():
        continue
    sessions = (path for path in unit.iterdir() if not path.is_symlink() and path.is_dir())
    compiled = any(item.suffix in (".o", ".obj") for session in sessions for item in session.iterdir())
    units.append((compiled, unit.stat().st_mtime_ns, unit))
for _, _, unit in sorted(units):
    if shutil.disk_usage(cache).free >= needed:
        break
    print(f"gate: reclaiming {unit}", file=sys.stderr)
    shutil.rmtree(unit)
if not any(cache.iterdir()):
    cache.rmdir()
PYTHON
    gate_has_space "${extra_kib}" && return 0
  done
  # Never discard the tuning inputs used by the estimate. The live gate can
  # spend the cleanup margin, but never the 5 GiB stop reserve.
  if [[ "${2-}" == finished ]]; then return 1; fi
  gate_has_space "${extra_kib}" 5 && return 0
  echo "gate: insufficient space for 5 GiB reserve plus ${extra_kib} KiB" >&2
  return 1
}
