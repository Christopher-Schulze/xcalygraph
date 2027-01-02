#!/bin/sh
# Cargo and cc pass the real compiler as the first argument. The filename stem
# lets cc recognize sccache for the grammar builds too.
set -eu
if ! command -v sccache >/dev/null 2>&1; then
  exec "$@"
fi
# Nested Cargo fixtures inherit this wrapper. A shared server would keep
# their cache and temporary paths even after the fixtures disappear.
root="${0%/scripts/utils/sccache.sh}"
for directory in "${TMPDIR-}" "${SCCACHE_DIR:-${XDG_CACHE_HOME:-${HOME-}}}"; do
  case "$directory/" in
    "$root/.cache/"*) exec "$@" ;;
  esac
done
export SCCACHE_CACHE_SIZE="${SCCACHE_CACHE_SIZE:-2G}"
case "${1##*/}" in
  rustc)
    # Linking and incremental units cannot be shared. Keep them in Cargo's jobserver.
    target="$root/target"
    previous=""
    for argument do
      case "$previous:$argument" in
        --crate-type:bin|-C:incremental=*|*:-vV|*:--test) exec "$@" ;;
        --out-dir:"$target"/*)
          # Only the compiler sees these defaults. Never redirect nested Cargo builds.
          export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$target}"
          export CARGO_BUILD_BUILD_DIR="${CARGO_BUILD_BUILD_DIR:-$target}"
          export CARGO_BUILD_WARNINGS="${CARGO_BUILD_WARNINGS:-deny}"
          ;;
      esac
      previous="$argument"
    done
    ;;
  clippy-driver) exec "$@" ;;
esac
exec sccache "$@"
