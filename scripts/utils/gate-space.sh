#!/usr/bin/env bash
# Sourced by the gate only after target selection. Never remove the live lock or follow a profile link.
gate_has_space() {
  local extra_kib="$1" reserve_gib="${2:-10}" free_kib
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
    echo "gate: reclaiming ${profile}/incremental" >&2
    rm -rf -- "${profile}/incremental" || exit 1
    gate_has_space "${extra_kib}" && return 0
  done
  # Never discard the tuning inputs used by the estimate. The live gate can
  # spend the cleanup margin, but never the 5 GiB stop reserve.
  if [[ "${2-}" == finished ]]; then return 1; fi
  gate_has_space "${extra_kib}" 5 && return 0
  echo "gate: insufficient space for 5 GiB reserve plus ${extra_kib} KiB" >&2
  return 1
}
