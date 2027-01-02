#!/usr/bin/env bash
# Verify checkout-specific Cargo targets using real isolated builds.
# Usage: scripts/tests/test-verification-target.sh
set -euo pipefail
(( $# == 0 )) || { echo "usage: test-verification-target.sh" >&2; exit 2; }
REPO_ROOT="$(cd "$(dirname "$0")/../.." && printf '%s.' "$PWD")"
REPO_ROOT="${REPO_ROOT%.}"
[[ ! -L "${REPO_ROOT}/.cache" ]] || { echo "test cache must not be a symlink" >&2; exit 1; }
mkdir -p "${REPO_ROOT}/.cache"
python3 -I - "${REPO_ROOT}" <<'PYTHON'
import fcntl
import hashlib
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile

repo = Path(sys.argv[1])
with tempfile.TemporaryDirectory(prefix="verification-target.", dir=repo / ".cache") as temporary:
    work = Path(temporary)
    home, tmp, shared = (work / name for name in ("home", "tmp", "shared"))
    for directory in (home, tmp, shared):
        directory.mkdir()
    foreign = shared / "unrelated"
    foreign.write_text("keep\n")
    foreign_build = work / "shared-intermediates"
    foreign_build.mkdir()
    foreign_build_sentinel = foreign_build / "sentinel"
    foreign_build_sentinel.write_text("preserve\n")
    environment = {key: value for key, value in os.environ.items()
                   if not key.startswith(("GIT_", "SILPHSCOPE_", "BASH_FUNC_", "CARGO_", "RUSTUP_"))
                   and key not in ("BASH_ENV", "ENV", "CDPATH", "TAR_OPTIONS")}
    environment.update(HOME=str(home), TMPDIR=str(tmp), XDG_CONFIG_HOME=str(home / "config"),
                       RUSTUP_HOME=os.environ.get("RUSTUP_HOME", str(Path.home() / ".rustup")),
                       CARGO_HOME=os.environ.get("CARGO_HOME", str(Path.home() / ".cargo")),
                       CARGO_TARGET_DIR=str(shared), CARGO_BUILD_BUILD_DIR=str(foreign_build), CARGO_NET_OFFLINE="true")

    def project(name):
        root = work / name
        (root / "src").mkdir(parents=True)
        (root / "Cargo.toml").write_text('[package]\nname = "checkout-fixture"\nversion = "0.0.0"\nedition = "2024"\n')
        (root / "Cargo.lock").write_text('version = 4\n\n[[package]]\nname = "checkout-fixture"\nversion = "0.0.0"\n')
        (root / "src/main.rs").write_text(f'fn main() {{ println!("{name}"); }}\n')
        helper = root / "scripts/utils/verification-target.sh"
        helper.parent.mkdir(parents=True)
        source = repo / "scripts/utils/verification-target.sh"
        if source.exists():
            shutil.copyfile(source, helper)
        return root, helper

    def resolve(root, helper, env=environment):
        return subprocess.run(["bash", str(helper)], cwd=root, env=env, capture_output=True, text=True)

    first, first_helper = project("first")
    second, second_helper = project("second")
    first_result = resolve(first, first_helper)
    second_result = resolve(second, second_helper)
    assert first_result.returncode == second_result.returncode == 0, first_result.stderr + second_result.stderr
    first_target, second_target = Path(first_result.stdout.strip()), Path(second_result.stdout.strip())
    assert first_target != second_target and first_target.is_dir() and second_target.is_dir()
    assert (first_target / "CACHEDIR.TAG").is_file() and (second_target / "CACHEDIR.TAG").is_file()
    assert resolve(first, first_helper).stdout.strip() == str(first_target)
    untagged, untagged_helper = project("untagged")
    fresh = dict(environment, CARGO_TARGET_DIR=str(work / "fresh-target"), CARGO_BUILD_BUILD_DIR=str(work / "fresh-target"))
    assert resolve(untagged, untagged_helper, fresh).returncode == 0
    subprocess.run(["cargo", "clean", "--locked", "--target-dir", fresh["CARGO_TARGET_DIR"]],
                   cwd=untagged, env=fresh, capture_output=True, text=True, check=True)
    derived_environment = dict(environment, CARGO_TARGET_DIR=str(first_target))
    assert resolve(first, first_helper, derived_environment).stdout.strip() == str(first_target)
    alias = work / "alias"
    alias.symlink_to(first, target_is_directory=True)
    assert resolve(alias, alias / "scripts/utils/verification-target.sh").stdout.strip() == str(first_target)

    for iteration, (root, target, expected) in enumerate(((first, first_target, "first"),
                                                         (second, second_target, "second"),
                                                         (first, first_target, "first"))):
        subprocess.run(["df", "-h", "/"], check=True, stdout=subprocess.DEVNULL)
        assert shutil.disk_usage(root).free > 2 * 1024**3 + 128 * 1024**2
        build_environment = dict(environment, CARGO_TARGET_DIR=str(target), CARGO_BUILD_BUILD_DIR=str(target))
        built = subprocess.run(["cargo", "build", "--locked", "--bin", "checkout-fixture"],
                               cwd=root, env=build_environment, capture_output=True, text=True, check=True)
        if iteration == 2:
            assert "Compiling checkout-fixture" not in built.stderr
        result = subprocess.run([str(target / "debug/checkout-fixture")], env=build_environment,
                                capture_output=True, text=True, check=True)
        assert result.stdout.strip() == expected

    # Force pressure with a real, unattainable reservation. Only the first target may lose state.
    incremental = first_target / "debug/incremental"
    other = second_target / "debug/incremental"
    assert incremental.is_dir() and other.is_dir()
    built_units = set(incremental.iterdir())
    deps = first_target / "debug/deps"
    first_objects = set(deps.glob("*.rcgu.o"))
    previous, = incremental.glob("*/*/dep-graph.bin")
    reserve = ["bash", "-euo", "pipefail", "-c", 'source "$1"; reserve_gate_space "$2" "${3-}"',
               "gate", repo / "scripts/utils/gate-space.sh"]
    impossible = str(shutil.disk_usage(first_target).total // 1024)
    linux = first_target / "x86_64-unknown-linux-gnu"
    other_graph, = other.glob("*/*/dep-graph.bin")
    linux.symlink_to(second_target, target_is_directory=True)
    lock, = incremental.glob("*/*.lock")
    with lock.open("r+b") as handle:
        fcntl.lockf(handle, fcntl.LOCK_SH)
        busy = subprocess.run([*reserve, impossible], env=derived_environment, capture_output=True, text=True)
        assert busy.returncode != 0 and "insufficient space" in busy.stderr, busy.stderr
        assert previous.is_file() and lock.is_file()
        assert other_graph.is_file()
    linux.unlink()
    (first / "src/main.rs").write_text('fn main() { println!("rebuilt"); }\n')
    checked_environment = dict(derived_environment, CARGO_BUILD_BUILD_DIR=str(first_target))
    subprocess.run(["df", "-h", "/"], check=True, stdout=subprocess.DEVNULL)
    assert shutil.disk_usage(first_target).free > 2 * 1024**3 + 128 * 1024**2
    subprocess.run(["cargo", "build", "--locked", "--jobs", "1"], cwd=first, env=checked_environment,
                   capture_output=True, text=True, check=True)
    assert previous.is_file() and len(list(incremental.glob("*/*/dep-graph.bin"))) == 2
    rebuilt_objects = set(deps.glob("*.rcgu.o")) - first_objects
    if sys.platform == "darwin":
        assert first_objects and rebuilt_objects
        with (first_target / "debug/.cargo-lock").open("r+b") as cargo_lock:
            fcntl.flock(cargo_lock, fcntl.LOCK_EX)
            busy = subprocess.run([*reserve, impossible], env=derived_environment, capture_output=True, text=True)
            assert busy.returncode != 0 and "insufficient space" in busy.stderr, busy.stderr
            assert previous.is_file() and set(deps.glob("*.rcgu.o")) == first_objects | rebuilt_objects
    subprocess.run(["df", "-h", "/"], check=True, stdout=subprocess.DEVNULL)
    assert shutil.disk_usage(first_target).free > 2 * 1024**3 + 128 * 1024**2
    subprocess.run(["cargo", "check", "--locked", "--jobs", "1"], cwd=first, env=checked_environment,
                   capture_output=True, text=True, check=True)
    checked_units = set(incremental.iterdir()) - built_units
    assert built_units and checked_units
    # Reuse the real Cargo generations in the Linux lint layout without another compiler run.
    lint = linux / "debug/incremental"
    shutil.copytree(incremental, lint)
    lint_lock = lint.parent / ".cargo-lock"
    shutil.copyfile(first_target / "debug/.cargo-lock", lint_lock)
    lint_previous = lint / previous.relative_to(incremental)
    # cc keeps its compile inputs beside the static archive. Exercise a real
    # archive, a changed object and a link into an unrelated directory.
    output = first_target / "debug/build/tree-sitter-c-0123456789abcdef/out"
    output.mkdir(parents=True)
    parser = output / "1234567890abcdef-parser.o"
    scanner = output / "1234567890abcdef-scanner.o"
    archive = output / "libtree-sitter-c.a"
    source = work / "parser.c"
    source.write_text('#include <stdlib.h>\nlong number(const char *s) { return strtol(s, NULL, 16); }\n')
    subprocess.run(["cc", "-c", source, "-o", parser], env=environment, check=True)
    subprocess.run(["cc", "-Dnumber=scan", "-c", source, "-o", scanner], env=environment, check=True)
    subprocess.run(["ar", "rcs", archive, parser, scanner], env=environment, check=True)
    scanner.write_bytes(scanner.read_bytes() + b"changed")
    link = output / "fedcba0987654321-parser.o"
    link.symlink_to(foreign)
    digest = hashlib.sha256(archive.read_bytes()).digest()
    release = first_target / "release"
    release_output = release / output.relative_to(first_target / "debug")
    shutil.copytree(output, release_output, symlinks=True)
    runtime = release / "build/tree-sitter-0123456789abcdef/out"
    runtime.mkdir(parents=True)
    library = runtime / "1234567890abcdef-lib.o"
    shutil.copyfile(parser, library)
    subprocess.run(["ar", "rcs", runtime / "libtree-sitter.a", library], env=environment, check=True)
    release_lock = release / ".cargo-lock"
    shutil.copyfile(first_target / "debug/.cargo-lock", release_lock)
    shutil.copytree(incremental, release / "incremental")
    with ((first_target / "debug/.cargo-lock").open("r+b") as native,
          lint_lock.open("r+b") as cross, release_lock.open("r+b") as production):
        for handle in (native, cross, production):
            fcntl.flock(handle, fcntl.LOCK_EX)
        busy = subprocess.run([*reserve, impossible], env=derived_environment, capture_output=True, text=True)
        assert busy.returncode != 0 and "insufficient space" in busy.stderr, busy.stderr
        assert lint_previous.is_file() and previous.is_file()
        assert parser.is_file()
        assert (release_output / parser.name).is_file() and library.is_file()
    (first_target / "tuning").symlink_to(second_target / "debug", target_is_directory=True)
    reclaimed = None
    if shutil.disk_usage(first_target).free >= 11 * 1024**3:
        subprocess.run([*reserve, "0"], env=derived_environment, check=True)
        assert incremental.is_dir()
        assert set(incremental.iterdir()) == checked_units | built_units
        assert lint_previous.is_file()
        # Fit the running phase above the stop threshold, but force debug reclamation.
        growth = str(shutil.disk_usage(first_target).free // 1024 - 7 * 1024**2)
        # Tuning is last. Preserve the reusable units when both current space and the
        # growth-adjusted stop reserve fit, then prove a genuinely impossible forecast fails.
        subprocess.run([*reserve, growth, "tuning"], env=derived_environment, check=True)
        assert set(incremental.iterdir()) == checked_units | built_units
        assert previous.is_file() and lint_previous.is_file()
        reclaimed = subprocess.run([*reserve, growth], env=derived_environment, check=True,
                                   capture_output=True, text=True)
        assert not incremental.exists() and other.is_dir()
    refused = subprocess.run([*reserve, impossible], env=derived_environment, capture_output=True, text=True)
    assert refused.returncode != 0 and "insufficient space" in refused.stderr, refused.stderr
    log = (reclaimed or refused).stderr
    # Checkout names can contain newlines. Match each complete path.
    assert not lint.exists() and not lint_previous.exists(), log
    checked_units |= {lint / unit.name for unit in checked_units}
    built_units |= {lint / unit.name for unit in built_units}
    positions = {unit: log.find(f"gate: reclaiming {unit}\n") for unit in checked_units | built_units}
    assert min(positions.values()) >= 0 and log.count("gate: reclaiming ") == len(positions), log
    assert 0 <= log.find(f"gate: removed previous session {previous.parent}\n") < min(positions.values()), log
    assert 0 <= log.find(f"gate: removed previous session {lint_previous.parent}\n") < min(positions.values()), log
    assert max(map(positions.get, checked_units)) < min(map(positions.get, built_units)), log
    assert not incremental.exists() and other.is_dir()
    assert not parser.exists() and scanner.read_bytes().endswith(b"changed")
    assert link.is_symlink() and foreign.read_text() == "keep\n"
    assert hashlib.sha256(archive.read_bytes()).digest() == digest
    assert not (release_output / parser.name).exists() and not library.exists()
    assert (release_output / scanner.name).read_bytes() == scanner.read_bytes()
    assert (release_output / link.name).is_symlink()
    assert hashlib.sha256((release_output / archive.name).read_bytes()).digest() == digest
    assert (release / "incremental" / previous.relative_to(incremental)).is_file()
    main = work / "main.c"
    main.write_text('long number(const char *);\nint main(void) { return number("2a") != 42; }\n')
    subprocess.run(["cc", main, archive, "-o", work / "parse"], env=environment, check=True)
    subprocess.run([work / "parse"], env=environment, check=True)
    unsafe = subprocess.run([*reserve, impossible, "tuning"], env=derived_environment,
                            capture_output=True, text=True)
    assert unsafe.returncode != 0 and "insufficient space" in unsafe.stderr, unsafe.stderr
    finished = subprocess.run([*reserve, impossible, "finished"], env=derived_environment)
    assert finished.returncode != 0 and other.is_dir()
    assert (first_target / "debug/checkout-fixture").is_file()
    if sys.platform == "darwin":
        assert set(deps.glob("*.rcgu.o")) == rebuilt_objects
        result = subprocess.run([first_target / "debug/checkout-fixture"], env=checked_environment,
                                capture_output=True, text=True, check=True)
        assert result.stdout.strip() == "rebuilt"
    assert (first_target / ".silphscope-verification-owner").is_file()

    # Completion retires the previous generation with no pressure. Cargo must reuse the current build.
    if shutil.disk_usage(second_target).free >= 11 * 1024**3:
        (second / "src/main.rs").write_text('fn main() { println!("latest"); }\n')
        second_env = dict(environment, CARGO_TARGET_DIR=str(second_target), CARGO_BUILD_BUILD_DIR=str(second_target))
        build = ["cargo", "build", "--locked", "--jobs", "1"]
        subprocess.run(["df", "-h", "/"], check=True, stdout=subprocess.DEVNULL)
        subprocess.run(build, cwd=second, env=second_env, capture_output=True, check=True)
        current, = set(other.glob("*/*/dep-graph.bin")) - {other_graph}
        assert other_graph.is_file()
        subprocess.run([*reserve, "0", "finished"], env=second_env, check=True)
        assert not other_graph.parent.exists() and current.is_file()
        # Reuse the retired session prefix for an interrupted writer. No new Cargo build.
        prefix = other_graph.parent.name.rsplit("-", 1)[0]
        draft = current.parent.parent / (prefix + "-working")
        draft_lock = draft.with_name(prefix + ".lock")
        draft.mkdir()
        draft_lock.touch(exist_ok=False)
        partial = draft / "dep-graph.part.bin"
        shutil.copyfile(current, partial)
        finish = [*reserve, "0", "finished"]
        subprocess.run(finish, env=second_env, check=True)
        assert partial.is_file() and draft_lock.is_file()
        for path in (draft_lock, partial, draft):
            os.utime(path, (1, 1))
        with draft_lock.open("r+b") as handle:
            fcntl.lockf(handle, fcntl.LOCK_SH)
            subprocess.run(finish, env=second_env, check=True)
            assert partial.is_file() and draft_lock.is_file()
        subprocess.run(finish, env=second_env, check=True)
        assert not draft.exists() and not draft_lock.exists() and current.is_file()
        subprocess.run(["df", "-h", "/"], check=True, stdout=subprocess.DEVNULL)
        fresh = subprocess.run(build, cwd=second, env=second_env, capture_output=True, text=True, check=True)
        assert "Compiling checkout-fixture" not in fresh.stderr, fresh.stderr
        result = subprocess.run([second_target / "debug/checkout-fixture"], env=second_env,
                                capture_output=True, text=True, check=True)
        assert result.stdout.strip() == "latest"

        # A small drop just after the gate must not cost an entire rebuild. With only
        # half the soft margin available, reclaim check data but keep compiled units.
        subprocess.run(["df", "-h", "/"], check=True, stdout=subprocess.DEVNULL)
        subprocess.run(["cargo", "check", "--locked", "--jobs", "1"], cwd=second, env=second_env,
                       capture_output=True, check=True)
        check_unit, = set(other.iterdir()) - {current.parent.parent}
        assert any(check_unit.glob("*/dep-graph.bin"))
        margin = 128 * 1024
        near_floor = str(shutil.disk_usage(second_target).free // 1024 - 10 * 1024**2 - margin)
        subprocess.run([*reserve, near_floor, "finished"], env=second_env, check=True)
        assert not check_unit.exists() and current.is_file()

        # A guarded build must not lose the entire target to a late drop below
        # the reserve. Exercise its final sweep with a real growth reservation.
        with (second_target / "debug/.cargo-lock").open("r+b") as cargo_lock:
            fcntl.flock(cargo_lock, fcntl.LOCK_EX)
            subprocess.run([*reserve, impossible, "benchmark"], env=second_env, check=True)
            assert current.is_file()
        subprocess.run([*reserve, "0", "benchmark"], env=second_env, check=True)
        assert current.is_file()
        subprocess.run([*reserve, impossible, "benchmark"], env=second_env, check=True)
        assert not current.exists()
        subprocess.run(["df", "-h", "/"], check=True, stdout=subprocess.DEVNULL)
        reused = subprocess.run(build, cwd=second, env=second_env, capture_output=True, text=True, check=True)
        assert "Compiling checkout-fixture" not in reused.stderr, reused.stderr
        assert subprocess.check_output([second_target / "debug/checkout-fixture"], env=second_env,
                                       text=True).strip() == "latest"

    # Without another target the checkout's own one serves, also when an ordinary build made it.
    own_environment = {key: value for key, value in environment.items()
                       if key not in ("CARGO_TARGET_DIR", "CARGO_BUILD_BUILD_DIR")}
    own, own_helper = project("own")
    subprocess.run(["cargo", "build", "--locked"], cwd=own, env=own_environment, capture_output=True, check=True)
    for _ in range(2):
        selected = resolve(own, own_helper, own_environment)
        assert selected.stdout.strip() == str(own.resolve() / "target"), selected.stderr
    assert (own / "target/.silphscope-verification-owner").is_file()
    assert (own / "target/debug/checkout-fixture").is_file()

    # A probe harness competes with the next gate's debug build only at completion.
    tuning = own / "target/tuning/incremental"
    for action in (["build"], ["test", "--no-run"]):
        subprocess.run(["df", "-h", "/"], check=True, stdout=subprocess.DEVNULL)
        assert shutil.disk_usage(own).free > 2 * 1024**3 + 128 * 1024**2
        subprocess.run(["cargo", *action, "--locked", "--jobs", "1", "--profile", "tuning",
                        "--config", 'profile.tuning.inherits="dev"'], cwd=own, env=own_environment,
                       capture_output=True, check=True)
        if action == ["build"]:
            program, = tuning.iterdir()
    harness, = set(tuning.iterdir()) - {program}
    debug, = (own / "target/debug/incremental").iterdir()
    owned = dict(own_environment, CARGO_TARGET_DIR=str(own / "target"))
    completion = subprocess.run([*reserve, impossible, "benchmark"], env=owned, capture_output=True,
                                text=True, check=True)
    order = [completion.stderr.index(f"gate: reclaiming {unit}\n") for unit in (harness, debug, program)]
    assert order == sorted(order), completion.stderr
    assert (own / "target/tuning/checkout-fixture").is_file()

    blocked, blocked_helper = project("blocked")
    digest = hashlib.sha256(os.fsencode(blocked.resolve())).hexdigest()
    occupied = shared / ".silphscope-verification" / digest
    occupied.mkdir()
    sentinel = occupied / "sentinel"
    sentinel.write_text("preserve\n")
    rejected = resolve(blocked, blocked_helper)
    assert rejected.returncode != 0 and "ownership" in rejected.stderr, rejected.stderr
    assert sentinel.read_text() == "preserve\n" and foreign.read_text() == "keep\n"
    linked_base = work / "linked-base"
    linked_base.mkdir()
    (linked_base / ".silphscope-verification").symlink_to(shared, target_is_directory=True)
    rejected_link = resolve(first, first_helper, dict(environment, CARGO_TARGET_DIR=str(linked_base)))
    assert rejected_link.returncode != 0 and "symlink" in rejected_link.stderr, rejected_link.stderr
    assert foreign.read_text() == "keep\n" and foreign_build_sentinel.read_text() == "preserve\n"
    assert list(foreign_build.iterdir()) == [foreign_build_sentinel]
    print("PASS: real cross-checkout builds, reusable targets and preservation of unowned entries")
PYTHON
