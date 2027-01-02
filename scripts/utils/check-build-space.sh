#!/usr/bin/env bash
# Check the root, Cargo target and intermediate filesystems before a build.
# Usage: scripts/utils/check-build-space.sh [--profile debug|tuning|release] [MIN_BUILD_KIB]
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && printf '%s.' "$PWD")"
REPO_ROOT="${REPO_ROOT%.}"
readonly REPO_ROOT
readonly MIN_FREE_KIB=$((2 * 1024 * 1024))
readonly REBUILD_KIB=$((1024 * 1024))

usage() {
  echo "usage: check-build-space.sh [--profile debug|tuning|release] [MIN_BUILD_KIB]" >&2
  exit 2
}

profile=""
clean_args=(--locked --package silphscope)
if [[ "${1:-}" == --profile ]]; then
  case "${2:-}" in
    debug) clean_args+=(--profile dev) ;;
    tuning | release) clean_args+=(--profile "$2") ;;
    *) usage ;;
  esac
  profile="$2"
  shift 2
fi
estimate=0
if (( $# )); then
  if (( $# > 1 )) || [[ ! "$1" =~ ^[0-9]{1,12}$ ]] || (( 10#$1 == 0 )); then
    usage
  fi
  estimate=$((10#$1))
fi

available_kib() {
  local value
  value="$(df -Pk "$1" | awk 'NR == 2 { print $4 }')" || {
    echo "check-build-space.sh: cannot measure free space: $1" >&2
    return 1
  }
  [[ "${value}" =~ ^[0-9]+$ ]] || { echo "check-build-space.sh: cannot measure free space: $1" >&2; return 1; }
  printf '%s\n' "${value}"
}

target_parent() {
  local parent
  target_probe="$1"
  while [[ ! -e "${target_probe}" ]]; do
    parent="${target_probe%/*}"
    [[ -n "${parent}" ]] || parent=/
    [[ "${parent}" != "${target_probe}" ]] || return 1
    target_probe="${parent}"
  done
  [[ -d "${target_probe}" ]] || { echo "check-build-space.sh: directory ancestor is not a directory: ${target_probe}" >&2; return 1; }
}

directory_size() {
  local path="$1" label="$2" size=0
  if [[ -e "${path}" && ! -d "${path}" ]]; then
    echo "check-build-space.sh: ${label} is not a directory: ${path}" >&2
    return 1
  fi
  if [[ -d "${path}" ]]; then
    size="$(du -sk "${path}" | awk 'NR == 1 { print $1 }')" || {
      echo "check-build-space.sh: cannot measure ${label}: ${path}" >&2
      return 1
    }
    [[ "${size}" =~ ^[0-9]+$ ]] || { echo "check-build-space.sh: cannot measure ${label}: ${path}" >&2; return 1; }
  fi
  printf '%s\n' "${size}"
}

check_filesystems() {
  root_free="$(available_kib /)"
  target_parent "${target_artifacts}"
  target_free="$(available_kib "${target_probe}")"
  if [[ "${build_artifacts}" == "${target_artifacts}" ]]; then
    build_free="${target_free}"
  else
    target_parent "${build_artifacts}"
    build_free="$(available_kib "${target_probe}")"
  fi
}

cd "${REPO_ROOT}"
df -h / >&2
cargo_metadata="$(cargo metadata --locked --no-deps --format-version 1)"
# Read both resolved paths from one metadata document. NUL preserves
# embedded whitespace and trailing newlines, even on Bash 3.
{
  IFS= read -r -d '' target
  IFS= read -r -d '' build
} < <(python3 -I -S -c '
import json, os, sys
from pathlib import Path

metadata = json.load(sys.stdin)
target = Path(metadata["target_directory"]).resolve()
build = Path(metadata["build_directory"]).resolve()
sys.stdout.buffer.write(os.fsencode(target) + b"\0" + os.fsencode(build) + b"\0")
' <<< "${cargo_metadata}")
target_artifacts="${target}${profile:+/${profile}}"
build_artifacts="${build}${profile:+/${profile}}"
measure_artifacts() {
  local target_size build_size combined_size
  target_size="$(directory_size "${target_artifacts}" target)"
  if [[ "${build_artifacts}" == "${target_artifacts}" ]]; then
    build_size="${target_size}"
  else
    build_size="$(directory_size "${build_artifacts}" 'build directory')"
  fi
  if [[ "${target_artifacts}" == / || "${build_artifacts}" == / || "${target_artifacts}" == "${build_artifacts}" \
        || "${target_artifacts}" == "${build_artifacts}/"* || "${build_artifacts}" == "${target_artifacts}/"* ]]; then
    if (( target_size >= build_size )); then
      combined_size="${target_size}"
    else
      combined_size="${build_size}"
    fi
  else
    combined_size=$((target_size + build_size))
  fi
  if [[ -n "${profile}" && ! -d "${target_artifacts}" && ! -d "${build_artifacts}" ]]; then
    combined_size="$(directory_size "${REPO_ROOT}/target/${profile}" 'reference build profile')"
  elif (( combined_size > REBUILD_KIB )); then
    # A rebuild replaces most of what stands there; only the new copies need space.
    combined_size="${REBUILD_KIB}"
  fi
  (( combined_size <= estimate )) || estimate="${combined_size}"
}
minimum="${estimate}"
measure_artifacts
check_filesystems
if (( root_free < MIN_FREE_KIB || target_free < MIN_FREE_KIB + estimate || build_free < MIN_FREE_KIB + estimate )); then
  echo "check-build-space.sh: insufficient space for ${target}; cleaning this package's build artifacts (intermediates: ${build})" >&2
  if ! cargo clean "${clean_args[@]}" --target-dir "${target}"; then
    echo "check-build-space.sh: build aborted; Cargo could not safely clean ${target}" >&2
    exit 1
  fi
  df -h / >&2
  # Only an explicit cold-build estimate can replace the pre-clean high-water mark.
  if (( minimum )); then
    estimate="${minimum}"
    measure_artifacts
  fi
  check_filesystems
  if (( root_free < MIN_FREE_KIB || target_free < MIN_FREE_KIB + estimate || build_free < MIN_FREE_KIB + estimate )); then
    echo "check-build-space.sh: build aborted; free at least 2 GiB plus ${estimate} KiB estimated for ${target_artifacts} and ${build_artifacts}" >&2
    exit 1
  fi
fi
