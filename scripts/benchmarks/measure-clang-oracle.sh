#!/usr/bin/env bash
# Measure call precision and recall for C, C++ and Objective-C corpora against Apple/Clang ASTs (libclang).
# Usage: scripts/benchmarks/measure-clang-oracle.sh CORPUS_OR_DIRECTORY...
#   CORPUS: a pinned name in .cache/edge-baseline/roots.tsv (lua, leveldb, afnetworking), or the
#   directory of a project; CLANG_FLAGS adds what its units need (-Isrc -DHAVE_CONFIG_H).
#   Corpora are read from the verified source snapshots below .cache/corpus-snapshots/;
#   translation units that do not parse cleanly with clang are skipped and listed. Objective-C
#   units keep the messages clang resolves when a framework (UIKit, XCTest) is not installed.
#   Output: .cache/clang-oracle/run.*/ with per-corpus edges.tsv, clang.tsv, calls.tsv, verdicts.tsv,
#   missed.tsv, incorrect.tsv, skipped.tsv and recall.tsv, plus summary.tsv.
# Requires: clang, python3 (ctypes) and a local libclang (LIBCLANG_PATH may name it),
# plus Cargo for the edge dumper.
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && /bin/pwd -P)"
readonly REPO_ROOT
(( $# > 0 )) || { echo "usage: measure-clang-oracle.sh CORPUS_OR_DIRECTORY..." >&2; exit 2; }
for tool in clang python3 cargo; do
  command -v "${tool}" >/dev/null || { echo "measure-clang-oracle.sh: ${tool} is required" >&2; exit 1; }
done
cd "${REPO_ROOT}"
[[ -f .cache/edge-baseline/roots.tsv ]] || { echo "measure-clang-oracle.sh: no local corpora" >&2; exit 1; }
if ! bash scripts/utils/verification-lock.sh; then
  exec bash scripts/utils/guard-benchmark.sh bash "$0" "$@"
fi
bash scripts/utils/check-build-space.sh

dumper="$(cargo test --locked --bins --no-run --message-format=json | python3 -I -c '
import json, sys
found = [item["executable"] for item in map(json.loads, sys.stdin)
         if item.get("executable") and item["target"]["name"] == "silphscope" and item["profile"]["test"]]
print(found[0] if len(found) == 1 else "")')"
[[ -x "${dumper}" ]] || { echo "measure-clang-oracle.sh: Cargo reported no test binary" >&2; exit 1; }

mkdir -p .cache/clang-oracle
WORK="$(mktemp -d "${REPO_ROOT}/.cache/clang-oracle/run.XXXXXXXX")"
readonly WORK
echo "evidence: ${WORK}" >&2
printf 'corpus\tlanguage\tkind\tconfidence\tedges\tcorrect\tincorrect\tunknown\tprecision\n' > "${WORK}/summary.tsv"

for corpus in "$@"; do
  root="${corpus}"
  if [[ ! -d "${root}" ]]; then
    root="$(awk -F '\t' -v name="${corpus}" '$1 == name { print $4; exit }' .cache/edge-baseline/roots.tsv)"
  fi
  corpus="$(basename "${corpus}")"
  [[ -n "${root}" && -d "${root}" ]] || { echo "measure-clang-oracle.sh: unknown corpus ${corpus}" >&2; exit 1; }
  edges="${WORK}/${corpus}.edges.tsv"
  SILPHSCOPE_DUMP_ROOT="${root}" SILPHSCOPE_DUMP_FILE="${edges}" \
    "${dumper}" resolve::tests::precision_tools::dump_edges --ignored --exact >/dev/null
  python3 -I - "${corpus}" "${root}" "${edges}" "${WORK}" <<'PYTHON'
import collections
import ctypes
import functools
import glob
import os
from pathlib import Path
import shutil
import subprocess
import sys

corpus, root, edges_path, work = sys.argv[1], os.path.realpath(sys.argv[2]), sys.argv[3], Path(sys.argv[4])


clang_binary = shutil.which("clang") or "clang"


def driver_search_paths(language):
    result = subprocess.run(
        [clang_binary, "-E", "-x", language, "-", "-v"],
        input=b"", capture_output=True, check=False,
    )
    paths = []
    active = False
    for raw in result.stderr.decode("utf-8", "replace").splitlines():
        line = raw.strip()
        if line.startswith("#include <...> search starts here:"):
            active = True
            continue
        if active and line.startswith("End of search list"):
            break
        if active and line:
            framework = line.endswith("(framework directory)")
            path = line.removesuffix("(framework directory)").strip()
            paths.append((path, framework))
    return paths


def find_libclang():
    candidates = []
    if os.environ.get("LIBCLANG_PATH"):
        candidates.append(os.environ["LIBCLANG_PATH"])
    try:
        resource = subprocess.check_output(
            [clang_binary, "--print-resource-dir"], text=True, stderr=subprocess.DEVNULL).strip()
        libdir = Path(resource).parents[1]
        for pattern in ("libclang.dylib", "libclang.so", "libclang.so.*"):
            candidates.extend(sorted(glob.glob(str(libdir / pattern))))
    except Exception:
        pass
    for path in candidates:
        if path and os.path.exists(path):
            return path
    raise SystemExit("measure-clang-oracle.sh: libclang not found (set LIBCLANG_PATH)")


C_SEARCH = driver_search_paths("c")
CPP_SEARCH = driver_search_paths("c++")
OBJC_SEARCH = driver_search_paths("objective-c")
OBJC = (".m", ".mm")


lib = ctypes.CDLL(find_libclang())


class CXCursor(ctypes.Structure):
    _fields_ = [("kind", ctypes.c_uint), ("xdata", ctypes.c_int), ("data", ctypes.c_void_p * 3)]


class CXSourceLocation(ctypes.Structure):
    _fields_ = [("ptr_data", ctypes.c_void_p * 2), ("int_data", ctypes.c_uint)]


class CXSourceRange(ctypes.Structure):
    _fields_ = [("ptr_data", ctypes.c_void_p * 2), ("begin_int_data", ctypes.c_uint),
                ("end_int_data", ctypes.c_uint)]


class CXString(ctypes.Structure):
    _fields_ = [("data", ctypes.c_void_p), ("private_flags", ctypes.c_uint)]


def bind(name, restype, *argtypes):
    fn = getattr(lib, name)
    fn.restype = restype
    fn.argtypes = list(argtypes)
    return fn


create_index = bind("clang_createIndex", ctypes.c_void_p, ctypes.c_int, ctypes.c_int)
parse_tu = bind("clang_parseTranslationUnit2", ctypes.c_int, ctypes.c_void_p, ctypes.c_char_p,
                ctypes.POINTER(ctypes.c_char_p), ctypes.c_int, ctypes.c_void_p, ctypes.c_uint,
                ctypes.c_uint, ctypes.POINTER(ctypes.c_void_p))
dispose_tu = bind("clang_disposeTranslationUnit", None, ctypes.c_void_p)
dispose_index = bind("clang_disposeIndex", None, ctypes.c_void_p)
tu_cursor = bind("clang_getTranslationUnitCursor", CXCursor, ctypes.c_void_p)
c_string = bind("clang_getCString", ctypes.c_char_p, CXString)
dispose_string = bind("clang_disposeString", None, CXString)
kind_spelling = bind("clang_getCursorKindSpelling", CXString, ctypes.c_uint)
cursor_spelling = bind("clang_getCursorSpelling", CXString, CXCursor)
cursor_location = bind("clang_getCursorLocation", CXSourceLocation, CXCursor)
cursor_extent = bind("clang_getCursorExtent", CXSourceRange, CXCursor)
range_start = bind("clang_getRangeStart", CXSourceLocation, CXSourceRange)
spelling_location = bind("clang_getSpellingLocation", None, CXSourceLocation,
                         ctypes.POINTER(ctypes.c_void_p), ctypes.POINTER(ctypes.c_uint),
                         ctypes.POINTER(ctypes.c_uint), ctypes.POINTER(ctypes.c_uint))
get_file_name = bind("clang_getFileName", CXString, ctypes.c_void_p)
cursor_referenced = bind("clang_getCursorReferenced", CXCursor, CXCursor)
cursor_definition = bind("clang_getCursorDefinition", CXCursor, CXCursor)
cursor_semantic_parent = bind("clang_getCursorSemanticParent", CXCursor, CXCursor)
cursor_usr = bind("clang_getCursorUSR", CXString, CXCursor)
is_cursor_definition = bind("clang_isCursorDefinition", ctypes.c_uint, CXCursor)
cursor_is_null = bind("clang_Cursor_isNull", ctypes.c_int, CXCursor)
overridden_cursors = bind("clang_getOverriddenCursors", None, CXCursor,
                          ctypes.POINTER(ctypes.POINTER(CXCursor)), ctypes.POINTER(ctypes.c_uint))
dispose_overridden = bind("clang_disposeOverriddenCursors", None, ctypes.POINTER(CXCursor))
visit_children = bind("clang_visitChildren", ctypes.c_uint, CXCursor, ctypes.c_void_p, ctypes.c_void_p)
VISITOR = ctypes.CFUNCTYPE(ctypes.c_uint, CXCursor, CXCursor, ctypes.c_void_p)
num_diagnostics = bind("clang_getNumDiagnostics", ctypes.c_uint, ctypes.c_void_p)
get_diagnostic = bind("clang_getDiagnostic", ctypes.c_void_p, ctypes.c_void_p, ctypes.c_uint)
dispose_diagnostic = bind("clang_disposeDiagnostic", None, ctypes.c_void_p)
diagnostic_severity = bind("clang_getDiagnosticSeverity", ctypes.c_int, ctypes.c_void_p)
diagnostic_spelling = bind("clang_getDiagnosticSpelling", CXString, ctypes.c_void_p)


def text(cx):
    pointer = c_string(cx)
    value = pointer.decode("utf-8", "replace") if pointer else ""
    dispose_string(cx)
    return value


@functools.cache
def kind_name(number):
    return text(kind_spelling(number))


def kind(cursor):
    return kind_name(cursor.kind)


def spelling(cursor):
    name = text(cursor_spelling(cursor))
    # SilphScope names a method by the first part of its selector; the line tells the rest.
    return name.split(":")[0] if kind(cursor).startswith("ObjC") else name


def location(cursor):
    return location_from(cursor_location(cursor))


def start_location(cursor):
    return location_from(range_start(cursor_extent(cursor)))


def location_from(loc):
    # Spelling location attributes calls expanded from a macro body to the macro
    # definition line, matching SilphScope's macro-body references.
    file_handle = ctypes.c_void_p()
    line, col, offset = ctypes.c_uint(), ctypes.c_uint(), ctypes.c_uint()
    spelling_location(loc, ctypes.byref(file_handle), ctypes.byref(line), ctypes.byref(col), ctypes.byref(offset))
    path = text(get_file_name(file_handle)) if file_handle.value else ""
    return path, line.value


def children(cursor):
    found = []

    @VISITOR
    def callback(child, parent, data):
        found.append(child)
        return 1  # Continue: collect direct children without descending here.

    visit_children(cursor, callback, None)
    return found


@functools.cache
def relative(path):
    if not path:
        return None
    absolute = os.path.realpath(path)
    try:
        rel = os.path.relpath(absolute, root)
    except ValueError:
        return None
    if rel == ".." or rel.startswith("../") or rel.startswith("/"):
        return None
    return rel


def is_function_kind(name):
    return name in {
        "FunctionDecl", "CXXMethod", "CXXMethodDecl", "CXXConstructor", "CXXDestructor",
        "ObjCInstanceMethodDecl", "ObjCClassMethodDecl",
        "CXXConversion", "ConversionFunction", "FunctionTemplate", "Constructor", "Destructor",
    }


def is_constructor_kind(name):
    return "Constructor" in name or "Destructor" in name


def is_type_kind(name):
    return name in {"ClassDecl", "StructDecl", "ClassTemplate", "ClassTemplateSpecialization"}


def record_objc(cursor, rel):
    cursor_kind = kind(cursor)
    if cursor_kind == "ObjCInterfaceDecl":
        for child in children(cursor):
            if kind(child) == "ObjCSuperClassRef":
                superclass[spelling(cursor)] = spelling(child)
    if cursor_kind in ("ObjCImplementationDecl", "ObjCCategoryImplDecl"):
        owner = spelling(cursor)
        if cursor_kind == "ObjCCategoryImplDecl":
            owner = next((spelling(child) for child in children(cursor) if kind(child) == "ObjCClassRef"), owner)
        for child in children(cursor):
            if kind(child).endswith("MethodDecl"):
                implementations[(rel, start_location(child)[1], spelling(child))].add(owner)
    if cursor_kind == "ObjCProtocolDecl":
        for child in children(cursor):
            if kind(child).endswith("MethodDecl"):
                protocol_methods.add((rel, start_location(child)[1], spelling(child)))


def overrides(ours, clangs):
    """Our target implements what clang names: a protocol method, or the method of a superclass
    that the implementation overrides without repeating it in its header."""
    owners = implementations.get(ours)
    if not owners or ours[2] != clangs[2]:
        return False
    if clangs in protocol_methods:
        return True
    declared = implementations.get(clangs, set())
    for owner in owners:
        parent = superclass.get(owner)
        while parent:
            if parent in declared:
                return True
            parent = superclass.get(parent)
    return False


def parse_flags(source, suffix):
    flags = ["-fsyntax-only", f"-I{root}"]
    if suffix in OBJC:
        # Every folder with a header, as the header maps of Xcode offer them.
        flags += ["-fobjc-arc", "-ferror-limit=0"]
        flags += [f"-I{directory}" for directory in HEADER_DIRS]
        search = OBJC_SEARCH
    elif suffix == ".c":
        flags += ["-std=c11"]
        search = C_SEARCH
    else:
        flags += ["-std=c++17", f"-I{root}/include"]
        search = CPP_SEARCH
        if (Path(root) / "include" / "leveldb").is_dir():
            flags += ["-DLEVELDB_PLATFORM_POSIX", "-DHAVE_FDATASYNC=1", "-DHAVE_FULLFSYNC=1",
                      "-DHAVE_O_CLOEXEC=1", "-DHAVE_UNISTD_H=1"]
    for flag in os.environ.get("CLANG_FLAGS", "").split():
        flags.append(f"-I{root}/{flag[2:]}" if flag.startswith("-I") else flag)
    for path, framework in search:
        flags += ["-F" + path] if framework else ["-isystem", path]
    return flags


SKIP_DIRS = {".git", "node_modules", "third_party"}
HEADER_DIRS = sorted({str(path.parent) for path in Path(root).rglob("*.h")})
units = []
for directory, dirs, files in os.walk(root):
    dirs[:] = sorted(d for d in dirs if d not in SKIP_DIRS)
    for name in sorted(files):
        suffix = os.path.splitext(name)[1].lower()
        if suffix in (".c", ".cc", ".cpp", ".cxx", *OBJC) and not name.endswith(
                ("_test.c", "_test.cc", "_test.cpp", "_bench.cc", "_bench.cpp")):
            units.append(os.path.join(directory, name))
if corpus == "lua":
    # ltests.c is Lua's internal test harness; keep it when it parses cleanly.
    for extra in sorted(glob.glob(os.path.join(root, "*.c"))):
        if extra not in units:
            units.append(extra)

index = create_index(0, 0)
# Objective-C implementations: file -> [(first line, last line, class, superclass)], methods per
# class, and the protocol or class that declares each method clang names.
implementations = collections.defaultdict(set)  # (rel, line, name) -> class
superclass = {}
protocol_methods = set()  # (rel, line, name)
raw_calls = []  # (source_rel, line, target_kind, target_usr, target_name, fallback_rel, fallback_line)
definitions = collections.defaultdict(set)  # usr -> {(rel, line, name)}
skipped = []
parsed = 0


compiled = set()  # (path, line) of every function and type that this build contains
declared = {}  # USR -> its first declaration
overridden = collections.defaultdict(set)  # USR of a method -> USRs of those it overrides


def record_override(cursor):
    found, count = ctypes.POINTER(CXCursor)(), ctypes.c_uint()
    overridden_cursors(cursor, ctypes.byref(found), ctypes.byref(count))
    overridden[text(cursor_usr(cursor))].update(text(cursor_usr(found[at])) for at in range(count.value))
    if count.value:
        dispose_overridden(found)


def record_definition(cursor, rel):
    cursor_kind = kind(cursor)
    if not (is_function_kind(cursor_kind) or is_type_kind(cursor_kind)):
        return
    path, line = start_location(cursor)
    if relative(path) is not None:
        compiled.add((relative(path), line))
        declared.setdefault(text(cursor_usr(cursor)), (relative(path), line, spelling(cursor)))
    if cursor_kind == "CXXMethod":
        record_override(cursor)
    if not is_cursor_definition(cursor):
        return
    usr = text(cursor_usr(cursor))
    if not usr:
        return
    path, line = start_location(cursor)
    target_rel = relative(path)
    if target_rel is not None and line > 0:
        definitions[usr].add((target_rel, line, spelling(cursor)))


for source in units:
    suffix = os.path.splitext(source)[1].lower()
    args = [flag.encode() for flag in parse_flags(source, suffix)]
    argv = (ctypes.c_char_p * len(args))(*args)
    tu = ctypes.c_void_p()
    result = parse_tu(index, source.encode(), argv, len(args), None, 0, 0x0200, ctypes.byref(tu))
    if result != 0 or not tu.value:
        skipped.append((os.path.relpath(source, root), f"parse error {result}"))
        continue
    errors = []
    for i in range(num_diagnostics(tu)):
        diagnostic = get_diagnostic(tu, i)
        if diagnostic_severity(diagnostic) >= 3:
            errors.append(text(diagnostic_spelling(diagnostic)))
        dispose_diagnostic(diagnostic)
    if errors and suffix not in OBJC:
        skipped.append((os.path.relpath(source, root), f"compile errors: {errors[0]}"))
        dispose_tu(tu)
        continue
    parsed += 1
    stack = [tu_cursor(tu)]
    while stack:
        cursor = stack.pop()
        path, _ = location(cursor)
        rel = relative(path)
        if path and rel is None:
            continue  # System header subtree; no repo call can be defined inside it.
        if rel is not None:
            record_definition(cursor, rel)
            record_objc(cursor, rel)
        if kind(cursor) in ("CallExpr", "ObjCMessageExpr") and rel is not None:
            line = location(cursor)[1]
            referenced = cursor_referenced(cursor)
            if cursor_is_null(referenced):
                call_children = children(cursor)
                if call_children:
                    referenced = cursor_referenced(call_children[0])
            if not cursor_is_null(referenced):
                target = referenced
                target_kind = kind(target)
                constructor = ""
                if is_constructor_kind(target_kind):
                    constructor = text(cursor_usr(target))
                    parent = cursor_semantic_parent(target)
                    if is_function_kind(kind(parent)) or cursor_is_null(parent):
                        parent = cursor_semantic_parent(parent)
                    if not cursor_is_null(parent):
                        target = parent
                        target_kind = kind(target)
                if is_type_kind(target_kind) or is_function_kind(target_kind):
                    usr = text(cursor_usr(target))
                    target_path, target_line = start_location(target)
                    fallback_rel = relative(target_path)
                    if not usr and fallback_rel is None:
                        pass
                    else:
                        raw_calls.append((rel, line, target_kind, usr, spelling(target),
                                          fallback_rel, target_line, constructor))
        for child in children(cursor):
            stack.append(child)
    dispose_tu(tu)
dispose_index(index)

source_lines = {}


def line_text(path, line):
    if path not in source_lines:
        try:
            source_lines[path] = (Path(root) / path).read_text(errors="replace").splitlines()
        except OSError:
            source_lines[path] = []
    lines = source_lines[path]
    return lines[line - 1].lstrip() if 1 <= line <= len(lines) else ""


accessors = 0  # messages to the accessors of an `@property`
references = collections.defaultdict(set)  # (source_rel, line) -> set(target_key)
pairs = set()  # (source_rel, target_key)
# (source_rel, line) -> written constructors that run there: a call means its class, a relation to
# the very constructor is right as well.
constructed = collections.defaultdict(set)
for source_rel, line, target_kind, usr, name, fallback_rel, fallback_line, constructor in raw_calls:
    if name.startswith("__builtin"):
        continue
    resolved = definitions.get(usr, set())
    if len(resolved) == 1:
        target_rel, target_line, target_name = next(iter(resolved))
    elif len(resolved) > 1:
        # Duplicate external linkage of one USR (test libraries): no unambiguous target.
        continue
    elif target_kind in {"ClassDecl", "StructDecl"} and fallback_rel is not None and fallback_line > 0:
        # A class without a definition cursor (forward declaration) is not a usable target.
        continue
    elif fallback_rel is not None and fallback_line > 0:
        # Whole-program index: a declaration whose definition lives in another TU.
        target_rel, target_line, target_name = fallback_rel, fallback_line, name
    else:
        continue
    if target_kind.startswith("ObjC") and line_text(target_rel, target_line).startswith("@property"):
        # `[row setName:x]` without a written method: a property is no symbol of the graph,
        # `show Row.name` lists its writes and reads.
        accessors += 1
        continue
    target_key = (target_rel, target_line, target_name)
    references[(source_rel, line)].add(target_key)
    pairs.add((source_rel, target_key))
    written = definitions.get(constructor, set())
    if len(written) == 1:
        constructed[(source_rel, line)].add((*next(iter(written)), target_key))

def same_target(left, right):
    # Template definitions: SilphScope records the declaration start (template line excluded),
    # clang the template keyword line; one line apart names the same definition.
    return left[0] == right[0] and left[2] == right[2] and abs(left[1] - right[1]) <= 1


def is_macro_target(target_path, target_line):
    return line_text(target_path, target_line).startswith("#")


# SilphScope edges (10 columns: kind confidence source line target target_line name
# source_decl_line source_name source_node_kind).
edge_pairs = []
constructors = {(source_rel, made[:3], made[3]) for (source_rel, _), all_made in constructed.items() for made in all_made}
verdict_rows = []
incorrect_rows = []
counts = collections.Counter()
for raw in open(edges_path, encoding="utf-8"):
    fields = raw.rstrip("\n").split("\t")
    if len(fields) < 7:
        continue
    edge_kind, confidence, source, line, target, target_line, name = fields[:7]
    if edge_kind not in ("calls", "tests"):
        continue
    source_rel = source
    line = int(line)
    target_key = (target, int(target_line), name)
    edge_pairs.append((source_rel, target_key))
    if confidence not in ("1", "2"):
        continue
    conf = "exact" if confidence == "1" else "inferred"
    targets_on_line = references.get((source_rel, line), set())
    names_on_line = {item[2] for item in targets_on_line}
    if any(same_target(target_key, candidate) for candidate in targets_on_line):
        verdict = "correct"
    elif any(same_target(target_key, made[:3]) for made in constructed.get((source_rel, line), ())):
        verdict = "correct"
    elif any(overrides(target_key, candidate) for candidate in targets_on_line):
        # Clang names what the header declares, the implementation is what runs.
        verdict = "correct"
    elif is_macro_target(target, int(target_line)):
        # Clang expands macros before the call graph; a macro call is not proven wrong.
        verdict = "unknown"
    elif targets_on_line and conf == "inferred" and name in names_on_line:
        # A dynamic-dispatch fan-out names a member the compiler also calls on this line;
        # the compiler does not prove which override runs.
        verdict = "unknown"
    elif name in names_on_line:
        verdict = "incorrect"
    else:
        # A receiver without a known type, a call through a pointer or another build variant: what
        # else clang calls on the line says nothing about this name.
        verdict = "unknown"
    counts[(f"calls", conf, verdict)] += 1
    verdict_rows.append((edge_kind, conf, verdict, source_rel, line, target, target_line, name))
    if verdict == "incorrect":
        incorrect_rows.append((source_rel, line, target, target_line, name,
                               ";".join(f"{p}:{l}:{n}" for p, l, n in sorted(targets_on_line))))

edges_by_source = collections.defaultdict(list)
for source_rel, target_key in edge_pairs:
    edges_by_source[source_rel].append(target_key)
for source_rel, made, made_class in constructors:
    if any(same_target(made, candidate) for candidate in edges_by_source[source_rel]):
        edges_by_source[source_rel].append(made_class)
missed_rows = []
for source_rel, target_key in sorted(pairs):
    if not any(same_target(target_key, candidate) or overrides(candidate, target_key)
               for candidate in edges_by_source.get(source_rel, ())):
        target_rel, target_line, name = target_key
        missed_rows.append((source_rel, target_rel, target_line, name))

with open(work / f"{corpus}.clang.tsv", "w", encoding="utf-8") as out:
    out.write("source_rel\tsource_line\ttarget_path\ttarget_line\ttarget_name\n")
    for (source_rel, line), targets in sorted(references.items()):
        for target_rel, target_line, name in sorted(targets):
            out.write(f"{source_rel}\t{line}\t{target_rel}\t{target_line}\t{name}\n")
# The same in the form of score-call-oracle.py: what may run in place of a target counts as well,
# and a template may start one line above or below.
with open(work / f"{corpus}.calls.tsv", "w", encoding="utf-8") as out:
    for (source_rel, line), targets in sorted(references.items()):
        running = {ours for ours in implementations if any(overrides(ours, target) for target in targets)}
        for target_rel, target_line, name in sorted(targets | running):
            out.write(f"call\t{source_rel}\t{line}\t{target_rel}\t{target_line - 1}\t{target_line + 1}\t{name}\n")
    for (source_rel, line), all_made in sorted(constructed.items()):
        for target_rel, target_line, name, _ in sorted(all_made):
            out.write(f"also\t{source_rel}\t{line}\t{target_rel}\t{target_line - 1}\t{target_line + 1}\t{name}\n")
with open(work / f"{corpus}.methods.tsv", "w", encoding="utf-8") as out:
    places = {usr: next(iter(definitions[usr])) if len(definitions.get(usr, ())) == 1 else place
              for usr, place in declared.items()}
    for usr in sorted(overridden):
        above, open_usrs = set(), list(overridden[usr])
        while open_usrs:
            parent = open_usrs.pop()
            if parent not in above:
                above.add(parent)
                open_usrs.extend(overridden.get(parent, ()))
        over = ";".join(sorted(f"{places[one][0]}:{places[one][1] - 1}:{places[one][1] + 1}" for one in above if one in places))
        if over and usr in places:
            target_rel, target_line, name = places[usr]
            out.write(f"{target_rel}\t{target_line - 1}\t{target_line + 1}\t{name}\t{over}\n")
with open(work / f"{corpus}.compiled.tsv", "w", encoding="utf-8") as out:
    out.writelines(f"{path}\t{line}\n" for path, line in sorted(compiled))
with open(work / f"{corpus}.verdicts.tsv", "w", encoding="utf-8") as out:
    out.write("kind\tconfidence\tverdict\tsource_path\tsource_line\ttarget_path\ttarget_line\ttarget_name\n")
    for row in verdict_rows:
        out.write("\t".join(map(str, row)) + "\n")
with open(work / f"{corpus}.incorrect.tsv", "w", encoding="utf-8") as out:
    out.write("source_path\tsource_line\ttarget_path\ttarget_line\ttarget_name\tclang_targets\n")
    for row in incorrect_rows:
        out.write("\t".join(map(str, row)) + "\n")
with open(work / f"{corpus}.missed.tsv", "w", encoding="utf-8") as out:
    out.write("source_path\ttarget_path\ttarget_line\ttarget_name\n")
    for row in missed_rows:
        out.write("\t".join(map(str, row)) + "\n")
with open(work / f"{corpus}.skipped.tsv", "w", encoding="utf-8") as out:
    for path, why in skipped:
        out.write(f"{path}\t{why}\n")

language = "c" if corpus == "lua" else "cpp" if corpus == "leveldb" else "c-family"
with open(work / "summary.tsv", "a", encoding="utf-8") as summary:
    for conf in ("exact", "inferred"):
        correct = counts[("calls", conf, "correct")]
        incorrect = counts[("calls", conf, "incorrect")]
        unknown = counts[("calls", conf, "unknown")]
        judged = correct + incorrect
        precision = f"{100.0 * correct / judged:.1f}" if judged else "-"
        summary.write(f"{corpus}\t{language}\tcalls\t{conf}\t{judged + unknown}\t{correct}\t{incorrect}\t{unknown}\t{precision}\n")
total_pairs = len(pairs)
found_pairs = total_pairs - len(missed_rows)
recall = f"{100.0 * found_pairs / total_pairs:.1f}" if total_pairs else "-"
with open(work / f"{corpus}.recall.tsv", "w", encoding="utf-8") as recall_file:
    recall_file.write("corpus\tunits_parsed\tunits_total\tclang_call_pairs\tfound\tmissed\trecall\n")
    recall_file.write(f"{corpus}\t{parsed}\t{len(units)}\t{total_pairs}\t{found_pairs}\t"
                      f"{len(missed_rows)}\t{recall}\n")
print(f"{corpus}: units parsed {parsed}/{len(units)}, skipped {len(skipped)}; "
      f"clang call pairs {total_pairs}, found {found_pairs} ({recall}%), missed {len(missed_rows)}; "
      f"incorrect edges {len(incorrect_rows)}, property accessors left out {accessors}", file=sys.stderr)
for conf in ("exact", "inferred"):
    correct = counts[("calls", conf, "correct")]
    incorrect = counts[("calls", conf, "incorrect")]
    unknown = counts[("calls", conf, "unknown")]
    judged = correct + incorrect
    precision = f"{100.0 * correct / judged:.1f}" if judged else "-"
    print(f"  {conf}: edges {judged + unknown} correct {correct} incorrect {incorrect} "
          f"unknown {unknown} precision {precision}%", file=sys.stderr)
PYTHON
done
column -t -s $'\t' "${WORK}/summary.tsv"
( set -o noclobber; printf 'silphscope-cache-v1\n' > "${WORK}/.silphscope-disposable" )
