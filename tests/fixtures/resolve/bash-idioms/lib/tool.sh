#!/usr/bin/env bash
. "$(dirname "${BASH_SOURCE[0]}")/base.sh"

tool_run() {
  base_log "$1"
}

tool_check() {
  base_log "check"
}
