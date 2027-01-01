#!/usr/bin/env bash
# Prove that run-limited.sh ends a command at each limit with its children, and else stays out.
# Usage: scripts/tests/test-run-limited.sh
set -euo pipefail
REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && /bin/pwd -P)"
readonly REPO_ROOT
limited() { bash "${REPO_ROOT}/scripts/utils/run-limited.sh" "$@"; }
work="$(mktemp -d)"
readonly work
trap 'rm -rf -- "${work}"' EXIT
fail() { echo "test-run-limited.sh: $1" >&2; exit 1; }

status=0; limited 100 20 bash -c 'read -r word; echo "${word}"; exit 7' <<< row > "${work}/out" || status=$?
(( status == 7 )) || fail "the status of the command is lost: ${status}"
[[ "$(cat "${work}/out")" == row ]] || fail "input or output is lost"

# Return 127 from a running command after a full sample. It is also wait's no-child status.
status=0
limited 100 5 bash -c 'sleep 0.3; echo finished; exit 127' > "${work}/delayed" || status=$?
(( status == 127 )) && [[ "$(cat "${work}/delayed")" == finished ]] || fail "lost a delayed exit"

# The memory is held by a child of a child.
grow='import os, sys, time
open(sys.argv[1], "w").write(str(os.getpid()))
held = []
while len(held) < 1500:
    held.append(bytes([1]) * (1 << 20))
    time.sleep(0.001)'
status=0; limited 200 60 bash -c 'python3 -I -c "$1" "$2"; true' _ "${grow}" "${work}/pid" 2> "${work}/err" || status=$?
(( status == 99 )) || fail "no end at the memory limit: ${status}"
grep 'MiB' "${work}/err" >/dev/null || fail "the reason is missing"
! kill -0 "$(cat "${work}/pid")" 2>/dev/null || fail "the child that holds the memory lives on"

started=${SECONDS}; status=0
limited 100 1 bash -c 'sleep 30 & echo $! > "$1"; wait' _ "${work}/pid" 2>/dev/null || status=$?
(( status == 99 && SECONDS - started < 15 )) || fail "no end at the time limit: ${status}"
! kill -0 "$(cat "${work}/pid")" 2>/dev/null || fail "a child of the ended command lives on"

status=0; limited 0 1 true 2>/dev/null || status=$?
(( status == 2 )) || fail "a limit of zero is accepted"
echo "test-run-limited.sh: PASS"
