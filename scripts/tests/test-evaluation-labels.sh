#!/usr/bin/env bash
# Exercise the real sealed evaluator, binary and Graphify on an exclusive temporary git corpus.
# Usage: scripts/tests/test-evaluation-labels.sh [BINARY]
set -euo pipefail
REPO_ROOT="$(cd "$(dirname "$0")/../.." && printf '%s.' "$PWD")"
REPO_ROOT="${REPO_ROOT%.}"
(( $# <= 1 )) || { echo "usage: test-evaluation-labels.sh [BINARY]" >&2; exit 2; }
[[ ! -L "${REPO_ROOT}/.cache" ]] || { echo "test cache must not be a symlink" >&2; exit 1; }
mkdir -p "${REPO_ROOT}/.cache"
python3 -I - "$REPO_ROOT" "${1:-}" <<'PYTHON'
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile

repo = Path(sys.argv[1])
target = Path(os.environ.get("CARGO_TARGET_DIR", repo / "target"))
if not target.is_absolute():
    target = repo / target
binary = Path(sys.argv[2]).resolve(strict=True) if sys.argv[2] else (target / "debug/silphscope").resolve(strict=True)
with tempfile.TemporaryDirectory(prefix="evaluation-labels.", dir=repo / ".cache") as temporary:
    work = Path(temporary)
    root = work / "repo\n\n"
    home = work / "home"
    root.mkdir()
    home.mkdir()
    decoy = work / "repo"
    decoy.mkdir()
    sentinel = decoy / "sentinel"
    sentinel.write_text("preserve\n")
    temporary_directory = work / "temporary"
    temporary_directory.mkdir()
    function_marker = work / "unexpected-cargo-function"
    inherited = dict(os.environ, TEST_CARGO_PROBE=str(function_marker))
    inherited["BASH_FUNC_cargo%%"] = '() { printf invoked > "$TEST_CARGO_PROBE"; return 127; }'
    environment = {key: value for key, value in inherited.items()
                   if not key.startswith(("GIT_", "SILPHSCOPE_", "BASH_FUNC_"))
                   and key not in ("BASH_ENV", "ENV", "CDPATH", "TAR_OPTIONS")}
    environment.update(HOME=str(home), TMPDIR=str(temporary_directory), XDG_CONFIG_HOME=str(home / "config"),
                       GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM="1")
    for relative in ("scripts/utils/prepare-corpus.sh", "scripts/benchmarks/evaluate-sealed.sh",
                     "scripts/benchmarks/run-evaluation.sh"):
        path = root / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(repo / relative, path)
        path.chmod(0o755)
    (root / ".gitignore").write_text(".cache/\n")
    (root / "main.go").write_text('package sample\n// Create returns a sample star.\nfunc Create() string { return "star" }\n\nfunc Other() {}\n')
    (root / "right.go").write_text("package sample\nfunc Delete() {}\n")
    for command in (["git", "init", "-q", "-b", "main", str(root)],
                    ["git", "-C", str(root), "add", "."],
                    ["git", "-C", str(root), "-c", "user.name=Test", "-c", "user.email=test@example.invalid",
                     "commit", "-qm", "fixture"]):
        subprocess.run(command, env=environment, check=True)
    helper = root / "scripts/utils/prepare-corpus.sh"
    result = subprocess.run(["bash", str(helper), str(root), str(root / ".cache/original"), "--graphify"],
                            env=environment, capture_output=True, text=True, check=True)
    source = Path(result.stdout.strip())
    metadata = json.loads((source.parent / "snapshot.json").read_text())
    # Force the real pinned-commit restore path without removing or mutating any evidence.
    frozen = root / ".cache/corpus-snapshots" / metadata["source_sha256"] / source.parent.name / "source"
    assert not frozen.exists()
    cases_dir = root / ".cache/cases"
    cases_dir.mkdir()

    def locator(path, line, name):
        data = (source / path).read_bytes()
        lines = data.decode().splitlines(keepends=True)
        end = min(line + 11, len(lines))
        return {"path": path, "line": line, "name": name,
                "file_sha256": hashlib.sha256(data).hexdigest(), "evidence_end": end,
                "evidence_sha256": hashlib.sha256("".join(lines[line-1:end]).encode()).hexdigest()}

    create = locator("main.go", 3, "Create")
    other = locator("main.go", 5, "Other")
    delete = locator("right.go", 2, "Delete")
    group = lambda loc: {"alternatives": [loc]}
    # Real answers to Create must not earn a definition hit for Other in the same file,
    # or a complete result for the two required source locations.
    cases = [
        {"id": "correct", "family": "symbol", "question": "Create", "requires": [group(create)]},
        {"id": "wrong-definition", "family": "behavior", "question": "Create", "requires": [group(other)]},
        {"id": "partial", "family": "multi", "question": "Create", "requires": [group(create), group(delete)]},
        {"id": "relationship", "family": "relationship", "question": "Create", "requires": [group(create), group(delete)]},
        {"id": "negative", "family": "negative", "question": "CreateAbsent", "requires": [],
         "absence": {"identifier": "CreateAbsent", "source_sha256": metadata["source_sha256"]}},
    ]
    case_data = "".join(json.dumps(case) + "\n" for case in cases).encode()
    (cases_dir / "fixture.jsonl").write_bytes(case_data)
    commit = subprocess.run(["git", "-C", str(root), "rev-parse", "HEAD"], env=environment,
                            capture_output=True, text=True, check=True).stdout.strip()
    manifest = {"schema": 1, "budgets": [200, 600], "exposure": "isolated real-tool regression",
                "corpora": [{"name": "silphscope", "commit": commit,
                             "snapshot": str(frozen.relative_to(root)),
                             "source_sha256": metadata["source_sha256"], "upstream": metadata["upstream"],
                             "cases": "fixture.jsonl", "cases_sha256": hashlib.sha256(case_data).hexdigest(), "count": 5}]}
    manifest_path = cases_dir / "manifest.json"
    manifest_path.write_text(json.dumps(manifest))
    (root / "scripts/benchmarks/questions").mkdir()
    entry = root / "scripts/benchmarks/run-evaluation.sh"
    def evidence(result):
        directory = root / ".cache/evaluation"
        marker = "evidence: " + str(directory) + "/"
        assert marker in result.stdout, result.stdout
        return directory / result.stdout.rsplit(marker, 1)[1].removesuffix("\n")

    validation_tools = work / "validation-tools"
    validation_tools.mkdir()
    for name in ("bash", "dirname", "git", "jq", "rg", "python3", "graphify"):
        executable = shutil.which(name)
        assert executable, name
        (validation_tools / name).symlink_to(executable)
    validation_environment = dict(environment, PATH=str(validation_tools), LC_ALL="C")
    assert shutil.which("cargo", path=validation_environment["PATH"]) is None
    alias = work / "repo-alias"
    alias.symlink_to(root, target_is_directory=True)
    alias_environment = dict(validation_environment, PWD=str(alias))
    foreign_git = work / "foreign-git"
    foreign_git.mkdir()
    (foreign_git / "decoy.txt").write_text("foreign source\n")
    for command in (["git", "init", "-q", "-b", "main", str(foreign_git)],
                    ["git", "-C", str(foreign_git), "add", "."],
                    ["git", "-C", str(foreign_git), "-c", "user.name=Test", "-c", "user.email=test@example.invalid",
                     "commit", "-qm", "foreign fixture"]):
        subprocess.run(command, env=environment, check=True)
    poisoned_alias_environment = dict(alias_environment, GIT_DIR=str(foreign_git / ".git"),
                                      GIT_WORK_TREE=str(alias), GIT_INDEX_FILE=str(work / "foreign.index"))
    alias_entry = alias / "scripts/benchmarks/run-evaluation.sh"
    alias_validation = subprocess.run(["bash", str(alias_entry), "--set", "../../../.cache/cases", "--validate"],
                                      cwd=alias, env=poisoned_alias_environment, capture_output=True, text=True)
    assert alias_validation.returncode == 0, alias_validation.stderr + alias_validation.stdout
    assert str(alias) in alias_validation.stdout, alias_validation.stdout
    assert not (work / "foreign.index").exists(), "evaluator wrote through the inherited Git index override"
    restored_metadata = json.loads((frozen.parent / "snapshot.json").read_text())
    assert restored_metadata == metadata

    (root / "changed.go").write_text("package sample\nfunc Changed() {}\n")
    subprocess.run(["git", "-C", str(root), "add", "changed.go"], env=environment, check=True)
    subprocess.run(["git", "-C", str(root), "-c", "user.name=Test", "-c", "user.email=test@example.invalid",
                    "commit", "-qm", "different source snapshot"], env=environment, check=True)
    changed_commit = subprocess.run(["git", "-C", str(root), "rev-parse", "HEAD"], env=environment,
                                    capture_output=True, text=True, check=True).stdout.strip()
    changed = subprocess.run(["bash", str(helper), str(root), str(root / ".cache/corpus-snapshots"), "--graphify"],
                             env=environment, capture_output=True, text=True, check=True)
    changed_source = Path(changed.stdout.strip())
    changed_metadata = json.loads((changed_source.parent / "snapshot.json").read_text())
    assert changed_metadata["source_sha256"] != metadata["source_sha256"]
    different_corpus = dict(manifest["corpora"][0], commit=changed_commit,
                            snapshot=str(changed_source.relative_to(root)))
    different_manifest = dict(manifest, corpora=[different_corpus])
    different_manifest_path = cases_dir / "different-snapshot.json"
    different_manifest_path.write_text(json.dumps(different_manifest))
    different_validation = subprocess.run(
        ["bash", str(alias / "scripts/benchmarks/evaluate-sealed.sh"),
         str(alias / different_manifest_path.relative_to(root)), "validate", str(binary)],
        cwd=alias, env=alias_environment, capture_output=True, text=True)
    assert different_validation.returncode != 0 and "frozen source/tool identity mismatch" in different_validation.stderr, \
        different_validation.stderr + different_validation.stdout

    validation_args = ["bash", str(entry), "--set", "../../../.cache/cases", "--validate"]
    entry_validation = subprocess.run(validation_args, env=validation_environment, capture_output=True, text=True)
    assert entry_validation.returncode == 0, entry_validation.stderr + entry_validation.stdout
    validation_evidence = evidence(entry_validation)
    assert json.loads((validation_evidence / "identity.json").read_text())["binary_sha256"] is None
    original_entry = entry.read_text()
    mutated_entry = original_entry.replace('    BINARY=""\n', '    BINARY="$(build_binary)"\n', 1)
    assert mutated_entry != original_entry
    entry.write_text(mutated_entry)
    mutation = subprocess.run(validation_args, env=validation_environment, capture_output=True, text=True)
    assert mutation.returncode != 0 and "cargo: command not found" in mutation.stderr, mutation.stderr
    assert not function_marker.exists(), "exported cargo function was invoked"
    entry.write_text(original_entry)
    runner = root / "scripts/benchmarks/evaluate-sealed.sh"
    arguments = ["bash", str(runner), str(manifest_path), "final", str(binary)]
    run = subprocess.run(arguments, env=environment, capture_output=True, text=True)
    assert run.returncode == 0, run.stderr + run.stdout
    final_evidence = evidence(run)
    assert not list(final_evidence.glob("index-*"))
    assert json.loads((final_evidence / "silphscope/index.json").read_text())["exit"] == 0
    assert (final_evidence / "silphscope/index.stdout").is_file()
    assert (final_evidence / "silphscope/index.stderr").is_file()
    assert (final_evidence / ".silphscope-disposable").read_bytes() == b"silphscope-cache-v1\n"
    report = json.loads((final_evidence / "report.json").read_text())
    public = json.loads((final_evidence / "public-report.json").read_text())
    assert public["manifest_sha256"] == hashlib.sha256(manifest_path.read_bytes()).hexdigest()
    binary_hash = hashlib.sha256()
    with binary.open("rb") as stream:
        for block in iter(lambda: stream.read(65536), b""):
            binary_hash.update(block)
    assert public["binary_sha256"] == binary_hash.hexdigest()
    assert public["corpora"] == report["corpora"] and json.dumps(str(root))[1:-1] not in json.dumps(public)
    assert report["exposure"]["silphscope"]["first_evaluation"]
    for arm in ("find-text", "find-json"):
        scores = [json.loads(line) for line in (final_evidence / "silphscope" / (arm + "-600.scores.jsonl")).read_text().splitlines()]
        correct, wrong, partial, relationship, negative = scores
        assert correct["complete"] and correct["complete5"], scores
        assert wrong["file5"] and not wrong["complete"], scores
        assert partial["covered"] == 1 and partial["required"] == 2 and not partial["complete"], scores
        assert relationship["required"] == 2 and not relationship["complete"], scores
        assert negative["false_positive"], scores
    metrics = report["corpora"]["silphscope"]["metrics"]
    assert metrics["find-text-600"]["multi_total"] == 1
    assert metrics["find-text-600"]["multi_location_total"] == 2
    existing = set((root / ".cache/evaluation").glob("sealed.*"))
    repeat = subprocess.run(arguments, env=environment, capture_output=True, text=True)
    assert repeat.returncode != 0 and "already evaluated" in repeat.stderr
    failed, = set((root / ".cache/evaluation").glob("sealed.*")) - existing
    assert not (failed / ".silphscope-disposable").exists()
    assert len(list((root / ".cache/evaluation").glob("sealed.*/report.json"))) == 1
    validation = subprocess.run(arguments[:3] + ["validate", arguments[4]], env=environment,
                                capture_output=True, text=True)
    assert validation.returncode == 0, validation.stderr + validation.stdout
    validated = evidence(validation)
    assert (validated / ".silphscope-disposable").read_bytes() == b"silphscope-cache-v1\n"
    assert not (root / ".cache/evaluation/exposure/.silphscope-disposable").exists()
    focused = subprocess.run(arguments[:3] + ["development", arguments[4], "--budget", "600",
                                              "--reuse-graphify", str(final_evidence)],
                             env=environment, capture_output=True, text=True)
    assert focused.returncode == 0, focused.stderr + focused.stdout
    focused_evidence = evidence(focused)
    assert (focused_evidence / ".silphscope-disposable").read_bytes() == b"silphscope-cache-v1\n"
    identity = json.loads((focused_evidence / "identity.json").read_text())
    focused_report = json.loads((focused_evidence / "report.json").read_text())
    focused_public = json.loads((focused_evidence / "public-report.json").read_text())
    assert identity["budgets"] == [600]
    assert identity["manifest_sha256"] == hashlib.sha256(manifest_path.read_bytes()).hexdigest()
    assert not focused_report["exposure"]["silphscope"]["first_evaluation"]
    assert focused_public["prior_exposure"]["silphscope"] and focused_public["graphify_baseline_reused"]
    metrics = focused_report["corpora"]["silphscope"]["metrics"]
    assert "find-text-600" in metrics and "find-text-200" not in metrics
    assert "graphify-legacy-2000" in metrics
    baseline = final_evidence / "silphscope/correct/graphify-legacy.stdout"
    reused = focused_evidence / "silphscope/correct/graphify-legacy.stdout"
    observation = json.loads(reused.with_suffix(".json").read_text())
    assert reused.read_bytes() == baseline.read_bytes()
    assert observation["reused_from"] == str(baseline.with_suffix(""))
    assert observation["stdout_sha256"] == hashlib.sha256(reused.read_bytes()).hexdigest()
    invalid = subprocess.run(arguments[:3] + ["development", arguments[4], "--budget", "300"],
                             env=environment, capture_output=True, text=True)
    assert invalid.returncode != 0 and "budget" in invalid.stderr
    bad_baseline = work / "bad-baseline"
    bad_baseline.mkdir()
    (bad_baseline / "identity.json").write_text(json.dumps({"manifest_sha256": "wrong"}))
    bad_reuse = subprocess.run(arguments[:3] + ["development", arguments[4], "--reuse-graphify", str(bad_baseline)],
                               env=environment, capture_output=True, text=True)
    assert bad_reuse.returncode != 0 and "manifest" in bad_reuse.stderr
    final_subset = subprocess.run(arguments + ["--budget", "600"],
                                  env=environment, capture_output=True, text=True)
    assert final_subset.returncode != 0 and "development" in final_subset.stderr
    original_output = reused.read_bytes()
    assert original_output
    reused.write_bytes(bytes([original_output[0] ^ 1]) + original_output[1:])
    existing = set((root / ".cache/evaluation").glob("sealed.*"))
    corrupted = subprocess.run(arguments[:3] + ["development", arguments[4], "--budget", "600",
                                                "--reuse-graphify", str(focused_evidence)],
                               env=environment, capture_output=True, text=True)
    assert corrupted.returncode != 0 and "checksum mismatch" in corrupted.stderr
    failed, = set((root / ".cache/evaluation").glob("sealed.*")) - existing
    assert (failed / "silphscope/index.json").is_file()
    assert not list(failed.glob("index-*"))
    baseline_output = final_evidence / "silphscope/correct/graphify-legacy.stdout"
    baseline_bytes = baseline_output.read_bytes()
    baseline_output.unlink()
    missing = subprocess.run(arguments[:3] + ["development", arguments[4], "--budget", "600",
                                              "--reuse-graphify", str(final_evidence)],
                             env=environment, capture_output=True, text=True)
    assert missing.returncode != 0 and "No such file" in missing.stderr, missing.stderr
    baseline_output.write_bytes(baseline_bytes)
    linked = work / "linked-repo"
    linked_runner = linked / "scripts/benchmarks/evaluate-sealed.sh"
    linked_runner.parent.mkdir(parents=True)
    shutil.copyfile(runner, linked_runner)
    foreign = work / "foreign-cache"
    foreign.mkdir()
    (linked / ".cache").symlink_to(foreign, target_is_directory=True)
    rejected = subprocess.run(["bash", str(linked_runner), str(manifest_path), "validate", str(binary)],
                              env=environment, capture_output=True, text=True)
    assert rejected.returncode != 0 and "symlink" in rejected.stderr
    assert not list(foreign.iterdir())
    assert sentinel.read_text() == "preserve\n" and list(decoy.iterdir()) == [sentinel]
    print("PASS: evaluator scoring, Git override isolation, exposure, baseline reuse, completed-run markers and linked-cache refusal")
PYTHON
