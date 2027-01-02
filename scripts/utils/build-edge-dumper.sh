#!/usr/bin/env bash
# Print the Cargo-selected test executable used by the relation oracles.
# Usage: bash scripts/utils/build-edge-dumper.sh
set -euo pipefail
(( $# == 0 )) || { echo "usage: build-edge-dumper.sh" >&2; exit 2; }
cd "$(dirname "${BASH_SOURCE[0]}")/../.."
bash scripts/utils/check-build-space.sh --profile debug
dumper="$(cargo test --locked --bins --no-run --message-format=json --quiet \
  | bash scripts/utils/cargo-artifact.sh --test --passthrough 3>&1 1>&2)"
[[ -x "${dumper}" ]] || { echo "build-edge-dumper.sh: test program is not executable" >&2; exit 1; }
printf '%s\n' "${dumper}"
