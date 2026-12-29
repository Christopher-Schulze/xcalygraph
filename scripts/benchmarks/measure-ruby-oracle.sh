#!/usr/bin/env bash
# Measure call precision and recall for Ruby against the methods that really run.
# Usage: scripts/benchmarks/measure-ruby-oracle.sh CORPUS_OR_DIRECTORY...
#   CORPUS: a name in .cache/edge-baseline/roots.tsv (rack), or a directory. The project gets its
#   gems with bundler, then its Minitest or RSpec files run with a tracer (`ruby-calls.rb`). Only
#   lines that run are judged; the others count as unknown.
#   Output: .cache/ruby-oracle/run.*/ with calls.tsv, methods.tsv, compiled.tsv, edges.tsv,
#   incorrect.tsv and missed.tsv per corpus; the summary goes to stdout.
# Requires: Ruby 3.2 or newer (RUBY_BIN names its directory), network access for gems, python3 and
#   Cargo for the edge dumper.
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && /bin/pwd -P)"
readonly REPO_ROOT
(( $# > 0 )) || { echo "usage: measure-ruby-oracle.sh CORPUS_OR_DIRECTORY..." >&2; exit 2; }
PATH="${RUBY_BIN:-/opt/homebrew/opt/ruby/bin}:${PATH}"
ruby -e 'exit RUBY_VERSION.to_f >= 3.2' || { echo "measure-ruby-oracle.sh: Ruby 3.2 or newer is required" >&2; exit 1; }
cd "${REPO_ROOT}"
bash scripts/utils/check-build-space.sh

dumper="$(cargo test --locked --bins --no-run --message-format=json 2>/dev/null | python3 -I -c '
import json, sys
found = [item["executable"] for item in map(json.loads, sys.stdin)
         if item.get("executable") and item["target"]["name"] == "silphscope" and item["profile"]["test"]]
print(found[0] if len(found) == 1 else "")')"
[[ -x "${dumper}" ]] || { echo "measure-ruby-oracle.sh: Cargo reported no test binary" >&2; exit 1; }

mkdir -p .cache/ruby-oracle
WORK="$(mktemp -d "${REPO_ROOT}/.cache/ruby-oracle/run.XXXXXXXX")"
readonly WORK
echo "evidence: ${WORK}" >&2
export GEM_HOME="${WORK}/gems" BUNDLE_PATH="${WORK}/gems" BUNDLE_APP_CONFIG="${WORK}/bundle"

for corpus in "$@"; do
  root="${corpus}"
  if [[ ! -d "${root}" ]]; then
    root="$(awk -F '\t' -v name="${corpus}" '$1 == name { print $4; exit }' .cache/edge-baseline/roots.tsv)"
  fi
  [[ -n "${root}" && -d "${root}" ]] || { echo "measure-ruby-oracle.sh: unknown corpus ${corpus}" >&2; exit 1; }
  name="$(basename "${corpus}")"
  cp -R "${root}" "${WORK}/${name}"
  if [[ ! -f "${WORK}/${name}/Gemfile" ]]; then
    printf 'source "https://rubygems.org"\ngem "minitest", "~> 5"\ngem "rexml"\n' > "${WORK}/${name}/Gemfile"
    [[ -z "$(find "${WORK}/${name}" -maxdepth 1 -name '*.gemspec')" ]] || echo gemspec >> "${WORK}/${name}/Gemfile"
  fi
  (cd "${WORK}/${name}" && bundle install) > "${WORK}/${name}.log" 2>&1 ||
    { echo "measure-ruby-oracle.sh: no gems for ${corpus}, see ${WORK}/${name}.log" >&2; exit 1; }
  tests=()
  while IFS= read -r file; do tests+=("${file}"); done < <(cd "${WORK}/${name}" &&
    find test spec \( -name '*_test.rb' -o -name 'test_*.rb' -o -name 'spec_*.rb' \) -not -name '*_helper.rb' 2>/dev/null | sort)
  runner=(ruby -Ilib -Itest -e 'ARGV.each { |file| require File.expand_path(file) }' "${tests[@]}")
  [[ -d "${WORK}/${name}/spec" && ${#tests[@]} -eq 0 ]] && runner=(rspec --exclude-pattern 'spec/integration/**/*_spec.rb')
  # Failing tests do not matter, their calls are real.
  (cd "${WORK}/${name}" && CALL_ROOT="${WORK}/${name}" CALLS="${WORK}/${name}.calls.tsv" METHODS="${WORK}/${name}.methods.tsv" \
    COMPILED="${WORK}/${name}.compiled.tsv" \
    RUBYOPT="-r${REPO_ROOT}/scripts/benchmarks/ruby-calls.rb" bundle exec "${runner[@]}") >> "${WORK}/${name}.log" 2>&1 || true
  [[ -s "${WORK}/${name}.calls.tsv" ]] || { echo "measure-ruby-oracle.sh: no calls in ${corpus}, see ${WORK}/${name}.log" >&2; exit 1; }
  SILPHSCOPE_DUMP_ROOT="${root}" SILPHSCOPE_DUMP_FILE="${WORK}/${name}.edges.tsv" \
    "${dumper}" resolve::tests::precision_tools::dump_edges --ignored --exact >/dev/null
  python3 -I scripts/benchmarks/score-call-oracle.py "${WORK}" "${name}" .rb
done
