#!/usr/bin/env bash
# Answer quality and tokens per question against the rg and upstream Graphify baselines
# (docs/documentation.md, Evaluation).
# Usage: scripts/benchmarks/run-evaluation.sh [--no-upstream] [--set NAME] [--phase final|development] [--budget N] [--reuse-graphify RUN] [--validate] [CORPUS...]
#   --set NAME: the question sets of scripts/benchmarks/questions/NAME/ (held-out rounds heldout,
#   heldout2, ...: written before a tuning round, evaluated once at its end).
#   Question sets: scripts/benchmarks/questions/<corpus>.tsv and, for private corpora,
#   scripts/benchmarks/questions/private/<corpus>.tsv; columns question, expected location as
#   path::name (or path). Corpus roots: this repository (silphscope), the upstream clone
#   (graphify), pinned public corpora under research/corpora/ (hono; a subdirectory such as
#   bulletproof-react/apps/react-vite names its question set with dashes) and private corpora
#   from scripts/benchmarks/questions/private/corpora.tsv.
#   Per corpus: hit@5 of find, find_any (the expected file anywhere in the find answer,
#   the criterion gfy_any applies to Graphify's longer answer), mean tokens per answer (bytes / 3),
#   the rg baseline
#   (output of rg for the two longest question words plus a full read of the expected file
#   when rg shows it) and the upstream baseline (graphify query on a graph of a copy below
#   .cache/). Misses are listed with the first result.
# Requires: jq, rg, python3; graphify for the upstream baseline.
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && printf '%s.' "$PWD")"
REPO_ROOT="${REPO_ROOT%.}"
readonly REPO_ROOT
readonly WORK_BASE="${REPO_ROOT}/.cache/evaluation"
readonly SNAPSHOTS="${REPO_ROOT}/.cache/corpus-snapshots"
QUESTIONS="${REPO_ROOT}/scripts/benchmarks/questions"
readonly PRIVATE_LIST="${QUESTIONS}/private/corpora.tsv"
original_args=("$@")
CALLER_DIRECTORY="$(pwd -P && printf '.')"
CALLER_DIRECTORY="${CALLER_DIRECTORY%.}"
CALLER_DIRECTORY="${CALLER_DIRECTORY%$'\n'}"
readonly CALLER_DIRECTORY

upstream=1
phase=final
validate=0
budget_args=()
reuse_args=()
while [[ "${1:-}" == --* ]]; do
  case "$1" in
    --no-upstream) upstream=0 ;;
    --set) QUESTIONS="${QUESTIONS}/$2"; shift ;;
    --phase) phase="$2"; shift ;;
    --budget) budget_args=(--budget "$2"); shift ;;
    --reuse-graphify) reuse_args=(--reuse-graphify "$2"); shift ;;
    --validate) validate=1 ;;
    *) echo "run-evaluation.sh: unknown flag $1" >&2; exit 2 ;;
  esac
  shift
done
readonly QUESTIONS
corpus_root() {
  local private
  case "$1" in
    silphscope) printf '%s' "${REPO_ROOT}" ;;
    graphify) printf '%s' "${REPO_ROOT}/research/upstream/graphify" ;;
    *)
      if [[ -d "${REPO_ROOT}/research/corpora/$1" ]]; then
        printf '%s' "${REPO_ROOT}/research/corpora/$1"
      elif [[ -f "${PRIVATE_LIST}" ]]; then
        private="$(bash "${REPO_ROOT}/scripts/utils/read-private-corpus.sh" get "${PRIVATE_LIST}" "$1" && printf '.')" || return 1
        private="${private%.}"
        if [[ -n "${private}" && "${private}" != /* ]]; then
          printf '%s/%s' "${CALLER_DIRECTORY}" "${private}"
        else
          printf '%s' "${private}"
        fi
      fi
      ;;
  esac
}

question_file() {
  local name="${1//\//-}"
  if [[ -f "${QUESTIONS}/${name}.tsv" ]]; then
    echo "${QUESTIONS}/${name}.tsv"
  elif [[ -f "${QUESTIONS}/private/${name}.tsv" ]]; then
    echo "${QUESTIONS}/private/${name}.tsv"
  fi
}

if [[ ! -f "${QUESTIONS}/manifest.json" ]]; then
  if (( validate || ${#budget_args[@]} || ${#reuse_args[@]} )) || [[ "${phase}" != final ]]; then
    echo "run-evaluation.sh: --phase/--budget/--reuse-graphify/--validate require a manifest-backed question set" >&2
    exit 2
  fi
  corpora=("$@")
  if (( ${#corpora[@]} == 0 )); then
    corpora=(silphscope graphify hono)
    if [[ -f "${PRIVATE_LIST}" ]]; then
      bash "${REPO_ROOT}/scripts/utils/read-private-corpus.sh" validate "${PRIVATE_LIST}"
      while IFS=$'\t' read -r name _ || [[ -n "${name}" ]]; do
        [[ -n "${name}" && "${name}" != \#* ]] && corpora+=("${name}")
      done < "${PRIVATE_LIST}"
    fi
  fi
  for corpus in "${corpora[@]}"; do
    root="$(corpus_root "${corpus}" && printf '.')"
    root="${root%.}"
    questions="$(question_file "${corpus}")"
    [[ -n "${root}" && -d "${root}" && -n "${questions}" ]] || {
      echo "run-evaluation.sh: ${corpus}: missing corpus or questions" >&2
      exit 1
    }
    has_questions=0
    while IFS=$'\t' read -r question expected || [[ -n "${question}${expected}" ]]; do
      [[ "${question}" == "question" || -z "${question}" ]] && continue
      [[ -n "${expected}" ]] || { echo "run-evaluation.sh: ${corpus}: question has no expected location" >&2; exit 1; }
      has_questions=1
    done < "${questions}"
    (( has_questions )) || { echo "run-evaluation.sh: ${corpus}: no questions" >&2; exit 1; }
  done
fi
for tool in jq rg python3; do
  command -v "${tool}" >/dev/null || { echo "run-evaluation.sh: ${tool} missing" >&2; exit 1; }
done
if (( upstream )) && ! command -v graphify >/dev/null; then
  echo "run-evaluation.sh: graphify missing; use --no-upstream for an explicitly one-tool evaluation" >&2
  exit 1
fi
if [[ -f "${QUESTIONS}/manifest.json" ]]; then
  (( upstream )) || { echo "run-evaluation.sh: sealed comparisons require Graphify" >&2; exit 2; }
  if (( ${#budget_args[@]} || ${#reuse_args[@]} )) && { [[ "${phase}" != development ]] || (( validate )); }; then
    echo "run-evaluation.sh: --budget and --reuse-graphify are restricted to development" >&2
    exit 2
  fi
fi
if [[ -L "${REPO_ROOT}/.cache" || -L "${WORK_BASE}" ]]; then
  echo "run-evaluation.sh: evaluation cache must not be a symlink" >&2
  exit 1
fi
if (( ! validate )) && ! bash "${REPO_ROOT}/scripts/utils/verification-lock.sh"; then
  exec bash "${REPO_ROOT}/scripts/utils/guard-benchmark.sh" \
    bash -c 'cd -- "$1"; shift; exec "$@"' evaluation-reentry "${CALLER_DIRECTORY}" \
    bash "${REPO_ROOT}/scripts/benchmarks/run-evaluation.sh" ${original_args[@]+"${original_args[@]}"}
fi

cd "${REPO_ROOT}"
build_binary() {
  bash "${REPO_ROOT}/scripts/utils/check-build-space.sh"
  CARGO_BUILD_WARNINGS=deny cargo build --release --locked --bin silphscope --message-format=json -q \
    | bash "${REPO_ROOT}/scripts/utils/cargo-artifact.sh"
}

if [[ -f "${QUESTIONS}/manifest.json" ]]; then
  if (( validate )); then
    phase=validate
    BINARY=""
  else
    BINARY="$(build_binary)"
  fi
  exec bash "${REPO_ROOT}/scripts/benchmarks/evaluate-sealed.sh" "${QUESTIONS}/manifest.json" "${phase}" "${BINARY}" "${budget_args[@]}" "${reuse_args[@]}" "$@"
fi
BINARY="$(build_binary)"
readonly BINARY
mkdir -p "${WORK_BASE}"
WORK="$(mktemp -d "${WORK_BASE}/run.XXXXXXXX")"
readonly WORK
source "${REPO_ROOT}/scripts/benchmarks/output-writer.sh"
start_output_writer "${WORK}/results.txt"
readonly BENCHMARK_HOME="${WORK}/home"
mkdir -p "${BENCHMARK_HOME}"
sha256_file() {
  python3 -I -c 'import hashlib, pathlib, sys; print(hashlib.sha256(pathlib.Path(sys.argv[1]).read_bytes()).hexdigest())' "$1"
}
sha256_binary="$(sha256_file "${BINARY}")"
printf 'binary_sha256\t%s\n' "${sha256_binary}" > "${WORK}/identity.tsv"

tokens() {
  local bytes
  bytes="$(wc -c)"
  echo $(( (bytes + 2) / 3 ))
}

# Score the recorded answers once per corpus. Retain the miss order for the short diagnostic queries.
score_answers() {
  python3 -I - "$1" "$2" "$3" <<'PYTHON'
import json
from pathlib import Path
import re
import sys

def locations(answer):
    with answer.open("rb") as stream:
        for line in stream:
            if not line.strip():
                continue
            row = json.loads(line)
            if row["t"] in ("sym", "file"):
                yield row["path"], row.get("name") or ""
            elif row["t"] == "hits":
                for text in row["hits"]:
                    match = re.fullmatch(r"(.*?):[0-9]+ (.*)", text)
                    yield match.groups() if match else (text, "")

root = Path(sys.argv[1])
file_hits = symbol_hits = anywhere = find_tokens = graph_hits = graph_tokens = 0
missed = []
for number in range(1, int(sys.argv[2]) + 1):
    directory = root / f"q-{number}"
    expected = (directory / "question.tsv").read_bytes().rstrip(b"\n").split(b"\t", 1)[1]
    path, _, name = expected.decode().partition("::")
    rows = list(locations(directory / "find.jsonl"))
    matches = [symbol for file, symbol in rows[:5] if file == path]
    if not matches:
        missed.append(number)
    file_hits += bool(matches)
    symbol_hits += bool(name) and any(item == name or item.endswith(("." + name, "::" + name))
                                     for item in matches)
    anywhere += any(file == path for file, _ in rows)
    find_tokens += ((directory / "find.txt").stat().st_size + 2) // 3
    if sys.argv[3] == "1":
        # The stored file includes the newline that the legacy token formula excludes.
        answer = (directory / "graphify.txt").read_bytes().removesuffix(b"\n")
        graph_tokens += (len(answer) + 2) // 3
        graph_hits += (directory / "graphify.exit").read_bytes() == b"0\n" and path.encode() in answer
print(file_hits, symbol_hits, anywhere, find_tokens, graph_hits, graph_tokens, *missed)
PYTHON
}

stopword() {
  case "$1" in
    a|an|and|are|as|at|be|by|does|do|for|from|how|in|is|it|of|on|or|the|that|this|to|what|where|which|who|why|with|when|into|than|then|its|their|one|each|every|only|never|without) return 0 ;;
  esac
  return 1
}

# The two longest non-stopword words of a question.
rg_terms() {
  local word first="" second=""
  # Called in a process substitution. Case folding stays local to the word filter.
  shopt -s nocasematch
  for word in $1; do
    word="${word//[![:alnum:]_]/}"
    (( ${#word} >= 3 )) || continue
    stopword "${word}" && continue
    if (( ${#word} > ${#first} )); then
      second="${first}"
      first="${word}"
    elif (( ${#word} > ${#second} )); then
      second="${word}"
    fi
  done
  if [[ -n "${first}" ]]; then printf '%s\n' "${first}"; fi
  if [[ -n "${second}" ]]; then printf '%s\n' "${second}"; fi
}

remove_index() {
  rm -r -- "${index:?}"
}

printf '%-12s %4s %7s %6s %8s %8s %6s %8s %6s %8s\n' \
  corpus n find@5 sym@5 find_any find_tok rg_hit rg_tok gfy_any gfy_tok
for corpus in "${corpora[@]}"; do
  root="$(corpus_root "${corpus}" && printf '.')"
  root="${root%.}"
  questions="$(question_file "${corpus}")"
  [[ -n "${root}" && -d "${root}" && -n "${questions}" ]] || { echo "run-evaluation.sh: ${corpus}: missing corpus or questions" >&2; exit 1; }
  snapshot_args=()
  (( upstream )) && snapshot_args+=(--graphify)
  root="$(env HOME="${BENCHMARK_HOME}" bash "${REPO_ROOT}/scripts/utils/prepare-corpus.sh" "${root}" "${SNAPSHOTS}" ${snapshot_args[@]+"${snapshot_args[@]}"})"
  printf '%s\t%s\t%s\n' "${corpus}" "${root}" "$(sha256_file "${questions}")" >> "${WORK}/identity.tsv"
  index="$(mktemp -d "${WORK}/index-XXXXXXXX")"
  trap remove_index EXIT
  misses="${WORK}/misses-${corpus//\//-}.txt"
  : > "${misses}"
  # A question without any match (exit 4) scores zero instead of aborting the run.
  query() { env HOME="${BENCHMARK_HOME}" "${BINARY}" "$@" -C "${root}" --index-dir "${index}" || (( $? == 4 )); }
  query index >/dev/null
  graph=""
  if (( upstream )); then
    graph="${root}/graphify-out/graph.json"
  fi
  answers="${WORK}/${corpus//\//-}"
  n=0 rg_hits=0 rg_tokens=0
  while IFS=$'\t' read -r question expected || [[ -n "${question}${expected}" ]]; do
    [[ "${question}" == "question" || -z "${question}" ]] && continue
    [[ -n "${expected}" ]] || { echo "run-evaluation.sh: ${corpus}: question has no expected location" >&2; exit 1; }
    n=$(( n + 1 ))
    path="${expected%%::*}"
    answer_dir="${answers}/q-${n}"
    mkdir -p "${answer_dir}"
    printf '%s\t%s\n' "${question}" "${expected}" > "${answer_dir}/question.tsv"
    find_json="$(query find "${question}" --json -b 600 2>"${answer_dir}/find-json.stderr")"
    printf '%s\n' "${find_json}" > "${answer_dir}/find.jsonl"
    find_text="$(query find "${question}" -b 600 2>"${answer_dir}/find-text.stderr")"
    printf '%s\n' "${find_text}" > "${answer_dir}/find.txt"
    terms=()
    while IFS= read -r term; do terms+=(-e "${term}"); done < <(rg_terms "${question}")
    rg_hit=0 spent=0
    if (( ${#terms[@]} > 0 )); then
      # Tab is the same width as colon and cannot occur in a TSV path. Match only
      # the filename field. Count bytes without the final newline, as for Graphify.
      rg_stats="$(
        cd "${root}" || exit 1
        { rg --threads 1 -n -i --no-heading --field-match-separator '\t' --max-columns 200 "${terms[@]}" . || (( $? == 1 )); } \
          | LC_ALL=C EXPECTED="./${path}" awk -F'\t' '
              $1 == ENVIRON["EXPECTED"] { hit = 1 }
              { bytes += length($0) + (NR > 1) }
              END { print hit + 0, int((bytes + 2) / 3) }'
      )"
      read -r rg_hit spent <<<"${rg_stats}"
    fi
    # A stale expectation names a file that is gone; the question then counts as a miss.
    if (( rg_hit )) && [[ -f "${root}/${path}" ]]; then
      rg_hits=$(( rg_hits + 1 ))
      spent=$(( spent + $(tokens < "${root}/${path}") ))
    fi
    rg_tokens=$(( rg_tokens + spent ))
    if [[ -n "${graph}" ]]; then
      gfy_status=0
      gfy_out="$(cd "${root}" && env HOME="${BENCHMARK_HOME}" PYTHONHASHSEED=0 PYTHONSAFEPATH=1 PYTHONDONTWRITEBYTECODE=1 graphify query "${question}" --graph "${graph}" 2>>"${WORK}/upstream-errors.log")" || gfy_status=$?
      printf '%s\n' "${gfy_out}" > "${answer_dir}/graphify.txt"
      printf '%s\n' "${gfy_status}" > "${answer_dir}/graphify.exit"
      # Graphify documents 3 as ambiguous and 4 as no matching node: valid misses, not runtime failures.
      (( gfy_status == 0 || gfy_status == 3 || gfy_status == 4 )) || exit "${gfy_status}"
    fi
  done < "${questions}"
  (( n > 0 )) || { echo "run-evaluation.sh: ${corpus}: no questions" >&2; exit 1; }
  scores="$(score_answers "${answers}" "${n}" "${upstream}")"
  read -r find_hits symbol_hits any_hits find_tokens gfy_hits gfy_tokens missed <<<"${scores}"
  for number in ${missed}; do
    IFS=$'\t' read -r question expected < "${answers}/q-${number}/question.tsv"
    first="$(query find "${question}" -b 60 2>/dev/null | sed -n '1,2p' | tr '\n' ' ')"
    printf 'find miss: %s -> expected %s, got %s\n' "${question}" "${expected}" "${first}" >> "${misses}"
  done
  # Impact recall: the expected dependent among the affected lines of `impact NAME`.
  impact_set="${questions%.tsv}-impact.tsv"
  impact_n=0 impact_hits=0 impact_tokens=0 last_target=""
  if [[ -f "${impact_set}" ]]; then
    while IFS=$'\t' read -r target dependent; do
      [[ "${target}" == "name" || -z "${target}" ]] && continue
      impact_n=$(( impact_n + 1 ))
      dep_path="${dependent%%::*}"
      dep_name="${dependent#*::}"
      # Adjacent labels for the same target need the same two independent answers.
      if [[ "${target}" != "${last_target}" ]]; then
        impact_json="$(query impact "${target}" --json 2>/dev/null)"
        impact_cost="$(query impact "${target}" 2>/dev/null | tokens)"
        last_target="${target}"
      fi
      found="$(jq -sr --arg path "${dep_path}" --arg name "${dep_name}" '
        if any(.[]; .rel == "in" and .path == $path and
            ((.name // "") | . == $name or endswith("." + $name) or endswith("::" + $name)))
        then 1 else 0 end' <<<"${impact_json}")"
      impact_hits=$(( impact_hits + found ))
      impact_tokens=$(( impact_tokens + impact_cost ))
      (( found == 1 )) || printf 'impact miss: %s -> expected dependent %s\n' "${target}" "${dependent}" >> "${misses}"
    done < "${impact_set}"
  fi
  remove_index
  trap - EXIT
  if [[ -n "${graph}" ]]; then
    gfy_rate="$(( 100 * gfy_hits / n ))%"
    gfy_mean=$(( gfy_tokens / n ))
  else
    gfy_rate="-"
    gfy_mean="-"
  fi
  printf '%-12s %4d %6d%% %5d%% %7d%% %8d %5d%% %8d %6s %8s\n' \
    "${corpus}" "${n}" $(( 100 * find_hits / n )) $(( 100 * symbol_hits / n )) $(( 100 * any_hits / n )) \
    $(( find_tokens / n )) $(( 100 * rg_hits / n )) $(( rg_tokens / n )) \
    "${gfy_rate}" "${gfy_mean}"
  if (( impact_n > 0 )); then
    printf '%-12s impact recall %d%% of %d, %d tokens per answer\n' \
      "${corpus}" $(( 100 * impact_hits / impact_n )) "${impact_n}" $(( impact_tokens / impact_n ))
  fi
done
echo "evidence: ${WORK} (identity.tsv, misses-<corpus>.txt, upstream-errors.log)"
finish_output_writer
( set -o noclobber; printf 'silphscope-cache-v1\n' > "${WORK}/.silphscope-disposable" )
