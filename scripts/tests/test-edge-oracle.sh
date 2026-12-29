#!/usr/bin/env bash
# Compare real recorded rust-analyzer identities against nearby and unrelated edge targets.
set -euo pipefail
REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && /bin/pwd -P)"
readonly REPO_ROOT
python3 -I - "${REPO_ROOT}" <<'PYTHON'
import csv
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile

repo = Path(sys.argv[1])
fixture = repo / "tests/fixtures/oracle/receiver-identities"
compiler = fixture / "compiler.json"
index = json.loads(compiler.read_text())
for relative, expected in index["provenance"]["source_sha256"].items():
    actual = hashlib.sha256((fixture / relative).read_bytes()).hexdigest()
    assert actual == expected, f"compiler fixture is stale: {relative}"

# Exercise the comparator used by the measurement script, with no indexer needed in the gate.
script = repo / "scripts/benchmarks/measure-edge-oracle.sh"
source = script.read_text()
delimiter = "<<'PYTHON'\n"
assert source.count(delimiter) == 1, "oracle comparator boundary changed"
program, boundary, _ = source.split(delimiter, 1)[1].partition("\nPYTHON\n")
assert boundary, "oracle comparator has no closing delimiter"
compile(program, str(script), "exec")

cache = repo / ".cache"
assert not cache.is_symlink(), "test cache must not be a symlink"
cache.mkdir(exist_ok=True)
with tempfile.TemporaryDirectory(prefix="edge-oracle-regression.", dir=cache) as temporary:
    work = Path(temporary)
    home = work / "home"
    home.mkdir()
    edges = work / "fixture.edges.tsv"
    verdicts = work / "fixture.verdicts.tsv"
    cases = [
        # The real call at line 11 resolves to Value::finish at line 9, not Wrapper::finish.
        ("1", "src/lib.rs", 11, "src/lib.rs", 6, "finish", "incorrect"),
        ("0", "src/lib.rs", 11, "src/lib.rs", 6, "finish", "unknown"),
        ("1", "src/lib.rs", 11, "src/lib.rs", 9, "finish", "correct"),
        # An unrelated same-named method is not compiler evidence for inferred dispatch.
        ("0", "src/lib.rs", 11, "src/unrelated.rs", 3, "finish", "unknown"),
        # Two definitions sharing a line cannot be identified by the dumped location.
        ("1", "src/lib.rs", 16, "src/lib.rs", 15, "clash", "unknown"),
        ("1", "src/lib.rs", 11, "src/lib.rs", 7, "finish", "unknown"),
    ]
    with edges.open("x", newline="") as output:
        writer = csv.writer(output, delimiter="\t", lineterminator="\n")
        for confidence, path, line, target, target_line, name, _ in cases:
            caller = (16, "ambiguous_line") if line == 16 else (11, "entry")
            writer.writerow(("calls", confidence, path, line, target, target_line, name, *caller, "symbol"))
    result = subprocess.run(
        [sys.executable, "-I", "-", "fixture", "rust", str(compiler), str(edges), str(verdicts)],
        input=program, text=True, capture_output=True, env=dict(os.environ, HOME=str(home)),
        check=True,
    )
    actual = [row[0] for row in csv.reader(verdicts.open(), delimiter="\t")]
    expected = [case[-1] for case in cases]
    assert actual == expected, f"oracle verdicts: {actual}; expected {expected}"
    summaries = list(csv.reader(result.stdout.splitlines(), delimiter="\t"))
    exact = next(row for row in summaries if row[2:4] == ["calls", "exact"])
    inferred = next(row for row in summaries if row[2:4] == ["calls", "inferred"])
    assert exact[4:] == ["4", "1", "1", "2", "50.0", "0", "50.0"], exact
    assert inferred[4:] == ["2", "0", "0", "2", "-", "0", "-"], inferred

    # The compiler contradicts a target only if it says something about the name on the line.
    (work / "silent").symlink_to(fixture)
    silent_edges = work / "silent.edges.tsv"
    silent_edges.write_text("calls\t1\tsrc/lib.rs\t11\tsrc/lib.rs\t6\tfinish\t11\tentry\tsymbol\n")
    column = (fixture / "src/lib.rs").read_text().split("\n")[10].index("finish")
    for silent, wanted in ((False, "incorrect"), (True, "unknown")):
        changed = json.loads(compiler.read_text())
        for document in changed["documents"]:
            if silent and document["relative_path"] == "src/lib.rs":
                document["occurrences"] = [occurrence for occurrence in document["occurrences"]
                                           if occurrence["range"][:2] != [10, column]]
        silent_compiler = work / f"silent-{silent}.json"
        silent_compiler.write_text(json.dumps(changed))
        silent_verdicts = work / f"silent-{silent}.verdicts.tsv"
        subprocess.run(
            [sys.executable, "-I", "-", "silent", "rust", str(silent_compiler), str(silent_edges), str(silent_verdicts)],
            input=program, text=True, capture_output=True, env=dict(os.environ, HOME=str(home)), check=True,
        )
        assert [row[0] for row in csv.reader(silent_verdicts.open(), delimiter="\t")] == [wanted], \
            silent_verdicts.read_text()

    caller_fixture = repo / "tests/fixtures/oracle/caller-identities"
    caller_index = caller_fixture / "compiler.json"
    for relative, expected_hash in json.loads(caller_index.read_text())["provenance"]["source_sha256"].items():
        assert hashlib.sha256((caller_fixture / relative).read_bytes()).hexdigest() == expected_hash, relative
    caller_edges = work / "callers.edges.tsv"
    caller_verdicts = work / "callers.verdicts.tsv"
    caller_cases = [
        # Same physical reference line, different real enclosing functions.
        ("src/lib.rs", 3, "src/lib.rs", 1, "first", 3, "left", "correct"),
        ("src/lib.rs", 3, "src/lib.rs", 2, "second", 3, "left", "incorrect"),
        ("src/lib.rs", 3, "src/lib.rs", 1, "first", 3, "right", "incorrect"),
        ("src/lib.rs", 3, "src/lib.rs", 2, "second", 3, "right", "correct"),
        # A nested function's call is not a call by its enclosing function.
        ("src/lib.rs", 4, "src/lib.rs", 1, "first", 4, "outer", "incorrect"),
        ("src/lib.rs", 4, "src/lib.rs", 1, "first", 4, "nested", "correct"),
        ("src/lib.rs", 4, "src/lib.rs", 4, "nested", 4, "outer", "correct"),
        # rust-analyzer shares the target identity between two test crates.
        ("tests/a.rs", 1, "tests/b.rs", 3, "target", 1, "repeated", "unknown"),
        ("src/lib.rs", 3, "src/lib.rs", 1, "first", 3, "missing", "target"),
    ]
    with caller_edges.open("x", newline="") as output:
        writer = csv.writer(output, delimiter="\t", lineterminator="\n")
        for path, line, target, target_line, name, caller_line, caller, _ in caller_cases:
            writer.writerow(("calls", "1", path, line, target, target_line, name, caller_line, caller, "symbol"))
        # Historical seven-column evidence cannot prove the identity of the caller.
        writer.writerow(("calls", "1", "src/lib.rs", 3, "src/lib.rs", 1, "first"))
    caller_result = subprocess.run(
        [sys.executable, "-I", "-", "callers", "rust", str(caller_index), str(caller_edges), str(caller_verdicts)],
        input=program, text=True, capture_output=True, env=dict(os.environ, HOME=str(home)), check=True,
    )
    actual = [row[0] for row in csv.reader(caller_verdicts.open(), delimiter="\t")]
    expected = [case[-1] for case in caller_cases] + ["target"]
    assert actual == expected, f"caller oracle verdicts: {actual}; expected {expected}"
    recall = next(row for row in csv.reader(caller_result.stdout.splitlines(), delimiter="\t") if row[2] == "recall-calls")
    assert recall[4:] == ["5", "3", "0", "2", "100.0"], recall
    # A key of an object names the member it sets and is no call; `sink.send(1)` is one.
    keys = work / "keys"
    keys.mkdir()
    (keys / "a.ts").write_text(
        "interface Sink { send(n: number): void }\n"
        "const sink: Sink = { send: (n) => {} }\n"
        "sink.send(1)\n"
        "const both: Sink = { send: (n) => sink.send(n) }\n"
    )
    member = "scip-typescript npm keys 1.0.0 `a.ts`/Sink#send()."
    for used, wanted in (([[1, 21, 25]], None), ([[1, 21, 25], [2, 5, 9]], "3"), ([[3, 21, 25], [3, 39, 43]], "4")):
        keys_compiler = work / "keys.json"
        keys_compiler.write_text(json.dumps({"documents": [{
            "language": "typescript", "relative_path": "a.ts",
            "occurrences": [{"range": [0, 17, 21], "symbol": member, "symbol_roles": 1}]
            + [{"range": place, "symbol": member} for place in used],
            "symbols": [{"symbol": member, "kind": 26, "display_name": "send"}],
        }]}))
        keys_edges = work / "keys.edges.tsv"
        keys_edges.write_text("")
        keys_verdicts = work / "keys.verdicts.tsv"
        subprocess.run(
            [sys.executable, "-I", "-", "keys", "typescript", str(keys_compiler), str(keys_edges), str(keys_verdicts)],
            input=program, text=True, capture_output=True, env=dict(os.environ, HOME=str(home)), check=True,
        )
        missed = [row[4] for row in csv.reader((work / "keys.missed.tsv").open(), delimiter="\t")]
        assert missed == ([wanted] if wanted else []), (used, missed)

    # A macro invocation resolved to its definition under a generated expansion owner names the
    # target on the line without proving the caller.
    macro_compiler = work / "macro.scip.json"
    macro_symbol = "rust-analyzer cargo oracle_caller_identities 0.0.0 lib/syntax!"
    generated = "rust-analyzer cargo oracle_caller_identities 0.0.0 lib/literal1()."
    helper = "rust-analyzer cargo oracle_caller_identities 0.0.0 lib/class()."
    macro_compiler.write_text(json.dumps({
        "documents": [{
            "language": "rust", "relative_path": "src/lib.rs",
            "occurrences": [
                {"range": [1, 4, 10], "symbol": macro_symbol, "symbol_roles": 1,
                 "enclosing_range": [1, 0, 3, 1]},
                {"range": [2, 4, 10], "symbol": macro_symbol,
                 "enclosing_range": [1, 0, 3, 1]},
                {"range": [2, 12, 20], "symbol": generated, "symbol_roles": 1,
                 "enclosing_range": [2, 4, 30]},
                {"range": [2, 21, 26], "symbol": helper,
                 "enclosing_range": [2, 4, 30]},
                {"range": [3, 0, 5], "symbol": helper, "symbol_roles": 1,
                 "enclosing_range": [3, 0, 10]},
            ],
            "symbols": [
                {"symbol": macro_symbol, "kind": 17, "display_name": "syntax!"},
                {"symbol": generated, "kind": 17, "display_name": "literal1"},
                {"symbol": helper, "kind": 17, "display_name": "class"},
            ],
        }],
    }))
    macro_edges = work / "macro.edges.tsv"
    macro_edges.write_text(
        "calls\t1\tsrc/lib.rs\t3\tsrc/lib.rs\t2\tsyntax\t1\tsrc/lib.rs\tfile\n"
        "calls\t1\tsrc/lib.rs\t3\tsrc/lib.rs\t4\tclass\t1\tsrc/lib.rs\tfile\n"
    )
    macro_verdicts = work / "macro.verdicts.tsv"
    macro_result = subprocess.run(
        [sys.executable, "-I", "-", "macro", "rust", str(macro_compiler), str(macro_edges), str(macro_verdicts)],
        input=program, text=True, capture_output=True, env=dict(os.environ, HOME=str(home)), check=True,
    )
    assert [row[0] for row in csv.reader(macro_verdicts.open(), delimiter="\t")] == ["target", "target"], \
        macro_verdicts.read_text()
    # A generated function declared on a macro invocation line owns references whose source file
    # has no declaration; the compiler names the target, while a plain generated declaration
    # without a macro on its line stays incorrect.
    wrap = "rust-analyzer cargo oracle_caller_identities 0.0.0 macros/wrap!"
    generated_fn = "rust-analyzer cargo oracle_caller_identities 0.0.0 lib/wrapped()."
    plain_fn = "rust-analyzer cargo oracle_caller_identities 0.0.0 lib/plain()."
    helper_fn = "rust-analyzer cargo oracle_caller_identities 0.0.0 lib/helper()."
    owner_compiler = work / "macro-owner.scip.json"
    owner_compiler.write_text(json.dumps({
        "documents": [{
            "language": "rust", "relative_path": "src/lib.rs",
            "occurrences": [
                {"range": [0, 0, 5], "symbol": wrap, "symbol_roles": 1,
                 "enclosing_range": [0, 0, 1, 1]},
                {"range": [5, 0, 4], "symbol": wrap},
                {"range": [5, 5, 12], "symbol": generated_fn, "symbol_roles": 1,
                 "enclosing_range": [5, 0, 9, 1]},
                {"range": [7, 4, 10], "symbol": helper_fn,
                 "enclosing_range": [5, 0, 9, 1]},
                {"range": [10, 5, 12], "symbol": plain_fn, "symbol_roles": 1,
                 "enclosing_range": [10, 0, 14, 1]},
                {"range": [12, 4, 10], "symbol": helper_fn,
                 "enclosing_range": [10, 0, 14, 1]},
                {"range": [15, 0, 5], "symbol": helper_fn, "symbol_roles": 1,
                 "enclosing_range": [15, 0, 20, 1]},
            ],
            "symbols": [
                {"symbol": wrap, "kind": 17, "display_name": "wrap!"},
                {"symbol": generated_fn, "kind": 17, "display_name": "wrapped"},
                {"symbol": plain_fn, "kind": 17, "display_name": "plain"},
                {"symbol": helper_fn, "kind": 17, "display_name": "helper"},
            ],
        }],
    }))
    owner_edges = work / "macro-owner.edges.tsv"
    owner_edges.write_text(
        "tests\t1\tsrc/lib.rs\t8\tsrc/lib.rs\t16\thelper\t1\tsrc/lib.rs\tfile\n"
        "tests\t1\tsrc/lib.rs\t13\tsrc/lib.rs\t16\thelper\t1\tsrc/lib.rs\tfile\n"
    )
    owner_verdicts = work / "macro-owner.verdicts.tsv"
    subprocess.run(
        [sys.executable, "-I", "-", "macro", "rust", str(owner_compiler), str(owner_edges), str(owner_verdicts)],
        input=program, text=True, capture_output=True, env=dict(os.environ, HOME=str(home)), check=True,
    )
    assert [row[0] for row in csv.reader(owner_verdicts.open(), delimiter="\t")] == ["target", "incorrect"], \
        owner_verdicts.read_text()
    # A Rust trait-qualified method reference is named by the compiler through one of its
    # implementations; the trait's own method declaration remains the same target, while a
    # different method name on the same line stays incorrect.
    trait = "rust-analyzer cargo oracle_trait 0.0.0 lib/T#"
    trait_method = "rust-analyzer cargo oracle_trait 0.0.0 lib/T#method()."
    other_method = "rust-analyzer cargo oracle_trait 0.0.0 lib/T#other()."
    other_impl = "rust-analyzer cargo oracle_trait 0.0.0 lib/T#other()."
    receiver_type = "rust-analyzer cargo oracle_trait 0.0.0 lib/S#"
    impl_method = "rust-analyzer cargo oracle_trait 0.0.0 impl#[S][T]method()."
    trait_compiler = work / "trait.scip.json"
    trait_compiler.write_text(json.dumps({
        "documents": [{
            "language": "rust", "relative_path": "src/lib.rs",
            "occurrences": [
                {"range": [0, 0, 1], "symbol": trait, "symbol_roles": 1,
                 "enclosing_range": [0, 0, 3, 1]},
                {"range": [1, 4, 10], "symbol": trait_method, "symbol_roles": 1,
                 "enclosing_range": [0, 0, 3, 1]},
                {"range": [2, 4, 9], "symbol": other_method, "symbol_roles": 1,
                 "enclosing_range": [0, 0, 3, 1]},
                {"range": [4, 0, 1], "symbol": receiver_type, "symbol_roles": 1,
                 "enclosing_range": [4, 0, 6, 1]},
                {"range": [5, 4, 10], "symbol": impl_method, "symbol_roles": 1,
                 "enclosing_range": [5, 0, 7, 0]},
                {"range": [7, 0, 1], "symbol": trait},
                {"range": [7, 2, 8], "symbol": impl_method},
            ],
            "symbols": [
                {"symbol": trait, "kind": 53, "display_name": "T"},
                {"symbol": trait_method, "kind": 26, "display_name": "method"},
                {"symbol": other_method, "kind": 26, "display_name": "other"},
                {"symbol": receiver_type, "kind": 49, "display_name": "S"},
                {"symbol": impl_method, "kind": 26, "display_name": "method"},
            ],
        }],
    }))
    trait_edges = work / "trait.edges.tsv"
    trait_edges.write_text(
        "uses\t1\tsrc/lib.rs\t8\tsrc/lib.rs\t2\tmethod\t1\tsrc/lib.rs\tfile\n"
        "uses\t1\tsrc/lib.rs\t8\tsrc/lib.rs\t3\tother\t1\tsrc/lib.rs\tfile\n"
    )
    trait_verdicts = work / "trait.verdicts.tsv"
    subprocess.run(
        [sys.executable, "-I", "-", "trait", "rust", str(trait_compiler), str(trait_edges), str(trait_verdicts)],
        input=program, text=True, capture_output=True, env=dict(os.environ, HOME=str(home)), check=True,
    )
    assert [row[0] for row in csv.reader(trait_verdicts.open(), delimiter="\t")] == ["correct", "incorrect"], \
        trait_verdicts.read_text()
    # Missing pairs must retain every compiler reference line after bulky SCIP input is pruned.
    for name, language, expected in [
        ("caller-identities", "rust", {"src/lib.rs:1": "3,4", "src/lib.rs:2": "3"}),
        ("go-caller-identities", "go", {"caller.go:2": "4,6", "caller.go:3": "4"}),
    ]:
        empty = work / (name + ".empty.edges.tsv")
        empty.touch(exist_ok=False)
        missing_verdicts = work / (name + ".missing.verdicts.tsv")
        subprocess.run(
            [sys.executable, "-I", "-", name, language,
             str(repo / "tests/fixtures/oracle" / name / "compiler.json"), str(empty), str(missing_verdicts)],
            input=program, text=True, capture_output=True, env=dict(os.environ, HOME=str(home)), check=True,
        )
        rows = list(csv.reader(missing_verdicts.with_name(name + ".missing.missed.tsv").open(), delimiter="\t"))
        assert rows and all(len(row) == 5 and row[4] for row in rows), rows
        prefix = "rust-analyzer " if language == "rust" else "scip-go "
        assert all(row[3].startswith(prefix) for row in rows), rows
        actual = {row[2]: row[4] for row in rows}
        assert expected.items() <= actual.items(), (name, actual, expected)
    associated = repo / "tests/fixtures/oracle/associated-type-identities"
    recorded = json.loads((associated / "compiler.json").read_text())
    for relative, expected_hash in recorded["provenance"]["source_sha256"].items():
        assert hashlib.sha256((associated / relative).read_bytes()).hexdigest() == expected_hash, relative
    for order, documents in [
        ("recorded", recorded["documents"]),
        ("reversed", list(reversed(recorded["documents"]))),
    ]:
        compiler = work / (order + ".scip.json")
        with compiler.open("x") as output:
            json.dump({"documents": documents}, output)
        empty = work / (order + ".edges.tsv")
        empty.touch(exist_ok=False)
        verdicts = work / (order + ".verdicts.tsv")
        subprocess.run(
            [sys.executable, "-I", "-", order, "rust", str(compiler), str(empty), str(verdicts)],
            input=program, text=True, capture_output=True, env=dict(os.environ, HOME=str(home)), check=True,
        )
        rows = list(csv.reader((work / (order + ".missed.tsv")).open(), delimiter="\t"))
        item = [row for row in rows if row[1:3] == ["src/lib.rs", "src/lib.rs:2"]]
        assert len(item) == 1 and item[0][0] == "recall-types" and item[0][4] == "3", (order, rows)
    for fixture_name, language, kind, cases in [
        ("accessor-identities", "typescript", "calls", [("index.ts", 3, "index.ts", 1, "first", 2, "Box", "target")]),
        ("local-accessor-identities", "typescript", "calls", [
            ("index.ts", 2, "index.ts", 1, "first", 2, "outer", "target"),
            ("plain.ts", 2, "plain.ts", 1, "first", 2, "caller", "correct"),
        ]),
        ("go-caller-identities", "go", "calls", [
            ("caller.go", 4, "caller.go", 2, "First", 4, "Left", "correct"),
            ("caller.go", 4, "caller.go", 3, "Second", 4, "Left", "incorrect"),
            ("caller.go", 4, "caller.go", 2, "First", 4, "Right", "incorrect"),
            ("caller.go", 4, "caller.go", 3, "Second", 4, "Right", "correct"),
            ("caller.go", 6, "caller.go", 2, "First", 5, "Multi", "correct"),
        ]),
        ("opaque-import-identities", "typescript", "uses", [
            ("index.ts", 3, "definitions.ts", 1, "Target", 3, "caller", "unknown"),
            ("index.ts", 4, "definitions.ts", 1, "Target", 4, "wrong", "incorrect"),
            ("index.ts", 4, "index.ts", 2, "Other", 4, "wrong", "correct"),
        ]),
    ]:
        fixture = repo / "tests/fixtures/oracle" / fixture_name
        compiler = fixture / "compiler.json"
        for relative, expected_hash in json.loads(compiler.read_text())["provenance"]["source_sha256"].items():
            assert hashlib.sha256((fixture / relative).read_bytes()).hexdigest() == expected_hash, relative
        edges = work / (fixture_name + ".edges.tsv")
        verdicts = work / (fixture_name + ".verdicts.tsv")
        with edges.open("x", newline="") as output:
            writer = csv.writer(output, delimiter="\t", lineterminator="\n")
            for path, line, target, target_line, name, caller_line, caller, _ in cases:
                writer.writerow((kind, "1", path, line, target, target_line, name, caller_line, caller, "symbol"))
        subprocess.run(
            [sys.executable, "-I", "-", fixture_name, language, str(compiler), str(edges), str(verdicts)],
            input=program, text=True, capture_output=True, env=dict(os.environ, HOME=str(home)), check=True,
        )
        actual = [row[0] for row in csv.reader(verdicts.open(), delimiter="\t")]
        assert actual == [case[-1] for case in cases], f"{fixture_name}: {actual}"
    # The overloads of a method are one compiler symbol. An inferred edge to the same name in
    # another class is wrong, because the compiler found a method of a class.
    fixture = repo / "tests/fixtures/oracle/overload-identities"
    compiler = fixture / "compiler.json"
    for relative, expected_hash in json.loads(compiler.read_text())["provenance"]["source_sha256"].items():
        assert hashlib.sha256((fixture / relative).read_bytes()).hexdigest() == expected_hash, relative
    (work / "overloads").symlink_to(fixture)
    for kind in ("edges", "resolved"):
        with (work / f"overloads.{kind}.tsv").open("x") as rows:
            for line in (4, 9):
                rows.write(f"calls\t2\tindex.ts\t12\tindex.ts\t{line}\theader\t11\tread\tsymbol\n")
    result = subprocess.run(
        [sys.executable, "-I", "-", "overloads", "typescript", str(compiler),
         str(work / "overloads.edges.tsv"), str(work / "overloads.verdicts.tsv")],
        input=program, text=True, capture_output=True, env=dict(os.environ, HOME=str(home)), check=True,
    )
    actual = [row[0] for row in csv.reader((work / "overloads.verdicts.tsv").open(), delimiter="\t")]
    assert actual == ["correct", "incorrect"], actual
    assert "\tsite-calls\tall\t1\t1\t0\t0\t" in result.stdout, result.stdout
    # Names in import and export lists (lines 2, 3 and 5) are no call or type sites. One written
    # name with a value and a type meaning is one site, found by an edge to either declaration.
    merged = [
        "calls\t1\tindex.ts\t4\tdefinitions.ts\t4\tStore\t3\tcaller\tsymbol",
        "calls\t1\tindex.ts\t5\tdefinitions.ts\t2\trun\t3\tcaller\tsymbol",
    ]
    # The compiler keeps the quotes of `"~run"() {}` in the name of the method.
    quoted = ["calls\t1\tindex.ts\t4\tdefinitions.ts\t2\t~run\t3\tcaller\tsymbol"]
    lists = {"site-calls": ("1", "0"), "site-types": ("3", "0"), "import-calls": ("1", "0"), "import-types": ("3", "0")}
    # Lines 14, 16 and 17 define `read`: none of them is a use, and the last one, which carries the
    # body, is the target of the call in line 22 and the caller in line 18.
    python = {"import-calls": ("1", "0"), "import-types": ("1", "0"), "site-types": ("3", "0")}
    further = [
        "calls\t1\tindex.py\t22\tindex.py\t17\tread\t21\treader\tsymbol",
        "calls\t1\tindex.py\t18\tdefinitions.py\t5\tmake\t17\tread\tsymbol",
    ]
    for number, (name, language, edges, expected) in enumerate((
        ("python-definitions", "python", [], {**python, "site-calls": ("3", "0")}),
        ("python-definitions", "python", further, {**python, "site-calls": ("3", "2")}),
        ("script-import-lists", "typescript", [], lists),
        ("script-merged-names", "typescript", merged, {"site-types": ("3", "1"), "site-calls": ("1", "1")}),
        ("script-merged-names", "typescript", merged[1:], {"site-types": ("3", "0"), "site-calls": ("1", "1")}),
        ("script-quoted-names", "typescript", quoted, {"site-calls": ("1", "1")}),
    )):
        fixture = repo / "tests/fixtures/oracle" / name
        compiler = fixture / "compiler.json"
        for relative, expected_hash in json.loads(compiler.read_text())["provenance"]["source_sha256"].items():
            assert hashlib.sha256((fixture / relative).read_bytes()).hexdigest() == expected_hash, relative
        corpus = f"names{number}"
        (work / corpus).symlink_to(fixture)
        for kind in ("edges", "resolved"):
            with (work / f"{corpus}.{kind}.tsv").open("x") as rows:
                rows.writelines(edge + "\n" for edge in edges)
        result = subprocess.run(
            [sys.executable, "-I", "-", corpus, language, str(compiler),
             str(work / f"{corpus}.edges.tsv"), str(work / f"{corpus}.verdicts.tsv")],
            input=program, text=True, capture_output=True, env=dict(os.environ, HOME=str(home)), check=True,
        )
        totals = {row.split("\t")[2]: tuple(row.split("\t")[4:6]) for row in result.stdout.splitlines()}
        assert expected.items() <= totals.items(), (name, totals, expected)
print("PASS: real compiler identities prove targets and callers, reject shared-line/nested calls, and retain recall reference lines")
PYTHON
