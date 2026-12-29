#!/usr/bin/env bash
# Run a command and end it with all its children as soon as they hold more memory or take longer
# than allowed. A program that allocates without end otherwise takes the whole machine down.
# Usage: scripts/utils/run-limited.sh MAX_MIB SECONDS COMMAND [ARG...]
# Exit status of the command, or 99 after a limit.
set -euo pipefail
if (( $# < 3 )) || ! [[ "$1" =~ ^[1-9][0-9]*$ && "$2" =~ ^[1-9][0-9]*$ ]]; then
  echo "usage: run-limited.sh MAX_MIB SECONDS COMMAND [ARG...]" >&2
  exit 2
fi
readonly max_mib="$1" max_seconds="$2"
shift 2

# "KIB PID..." of the command and everything that it started.
family() {
  ps -axo pid=,ppid=,rss= | awk -v root="$1" '
    { parent[$1] = $2; rss[$1] = $3 }
    END {
      for (pid in parent) {
        at = pid
        for (steps = 0; at != root && at in parent && steps < 64; steps++) at = parent[at]
        if (at == root && root in parent) { sum += rss[pid]; pids = pids " " pid }
      }
      print sum + 0 pids
    }'
}

child=""
# shellcheck disable=SC2329  # the trap calls it
end_family() {
  local kib pids
  [[ -n "${child}" ]] || return 0
  # Again until nothing is left: a child can start another one meanwhile.
  for _ in 1 2 3 4 5; do
    read -r kib pids <<< "$(family "${child}")"
    [[ -n "${pids}" ]] || break
    # shellcheck disable=SC2086
    kill -KILL ${pids} 2>/dev/null || true
    wait "${child}" 2>/dev/null || true
  done
}
trap end_family EXIT
trap 'exit 130' INT TERM HUP

"$@" <&0 &
child=$!
started=${SECONDS}
while kill -0 "${child}" 2>/dev/null; do
  read -r kib _ <<< "$(family "${child}")"
  if (( kib > max_mib * 1024 )); then
    echo "run-limited.sh: ended at $((kib / 1024)) MiB, ${max_mib} are allowed: $1" >&2
    exit 99
  fi
  if (( SECONDS - started > max_seconds )); then
    echo "run-limited.sh: ended after ${max_seconds} s: $1" >&2
    exit 99
  fi
  sleep 0.2
done
status=0
wait "${child}" || status=$?
child=""
exit "${status}"
