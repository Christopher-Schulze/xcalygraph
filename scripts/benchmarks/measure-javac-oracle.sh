#!/usr/bin/env bash
# Measure call precision and recall for Java corpora against the attributed trees of javac.
# Usage: scripts/benchmarks/measure-javac-oracle.sh CORPUS_OR_DIRECTORY...
#   CORPUS: a name in .cache/edge-baseline/roots.tsv (gson), or a directory with Java sources.
#   All sources are attributed together without their libraries: a call javac cannot resolve
#   is left out, a call it resolves into the sources names its target for certain.
#   Output: .cache/javac-oracle/run.*/ with calls.tsv, methods.tsv, edges.tsv, incorrect.tsv and
#   missed.tsv per corpus; the summary goes to stdout.
# Requires: a JDK (JAVA_HOME, or Homebrew openjdk), python3 and Cargo for the edge dumper.
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && /bin/pwd -P)"
readonly REPO_ROOT
(( $# > 0 )) || { echo "usage: measure-javac-oracle.sh CORPUS_OR_DIRECTORY..." >&2; exit 2; }
java="${JAVA_HOME:-/opt/homebrew/opt/openjdk}/bin/java"
[[ -x "${java}" ]] || { echo "measure-javac-oracle.sh: no JDK (set JAVA_HOME)" >&2; exit 1; }
cd "${REPO_ROOT}"
bash scripts/utils/check-build-space.sh

dumper="$(cargo test --locked --bins --no-run --message-format=json 2>/dev/null | python3 -I -c '
import json, sys
found = [item["executable"] for item in map(json.loads, sys.stdin)
         if item.get("executable") and item["target"]["name"] == "silphscope" and item["profile"]["test"]]
print(found[0] if len(found) == 1 else "")')"
[[ -x "${dumper}" ]] || { echo "measure-javac-oracle.sh: Cargo reported no test binary" >&2; exit 1; }

mkdir -p .cache/javac-oracle
WORK="$(mktemp -d "${REPO_ROOT}/.cache/javac-oracle/run.XXXXXXXX")"
readonly WORK
echo "evidence: ${WORK}" >&2

cat > "${WORK}/Oracle.java" <<'JAVA'
import com.sun.source.tree.*;
import com.sun.source.util.*;
import java.io.*;
import java.nio.file.*;
import java.util.*;
import java.util.stream.*;
import javax.lang.model.element.*;
import javax.lang.model.type.*;
import javax.lang.model.util.*;
import javax.tools.*;

public class Oracle {
  static Trees trees;
  static SourcePositions positions;
  static Path root;

  static String place(Element element) {
    TreePath path = trees.getPath(element);
    if (path == null) return null;
    CompilationUnitTree unit = path.getCompilationUnit();
    long start = positions.getStartPosition(unit, path.getLeaf());
    long end = positions.getEndPosition(unit, path.getLeaf());
    if (start < 0) return null;
    String file = root.relativize(Path.of(unit.getSourceFile().toUri())).toString();
    // The declaration without its body: annotations up to the name and parameters.
    long body = end;
    if (path.getLeaf() instanceof MethodTree method && method.getBody() != null) {
      body = positions.getStartPosition(unit, method.getBody());
    } else if (path.getLeaf() instanceof ClassTree) {
      body = start + 400 < end ? start + 400 : end;
    }
    LineMap lines = unit.getLineMap();
    return file + "\t" + lines.getLineNumber(start) + "\t" + lines.getLineNumber(Math.max(start, body));
  }

  public static void main(String[] arguments) throws Exception {
    root = Path.of(arguments[0]).toRealPath();
    JavaCompiler compiler = ToolProvider.getSystemJavaCompiler();
    StandardJavaFileManager files = compiler.getStandardFileManager(null, null, null);
    List<Path> sources;
    try (Stream<Path> walk = Files.walk(root)) {
      sources = walk.filter(path -> path.toString().endsWith(".java")
          && !path.getFileName().toString().equals("module-info.java")
          && !path.getFileName().toString().equals("package-info.java")).sorted().toList();
    }
    JavacTask task = (JavacTask) compiler.getTask(Writer.nullWriter(), files, diagnostic -> {},
        List.of("-proc:none", "-Xmaxerrs", "100000", "-XDshould-stop.ifError=FLOW"), null,
        files.getJavaFileObjectsFromPaths(sources));
    Iterable<? extends CompilationUnitTree> units = task.parse();
    task.analyze();
    trees = Trees.instance(task);
    positions = trees.getSourcePositions();
    Elements elements = task.getElements();
    Types types = task.getTypes();
    try (PrintWriter calls = new PrintWriter(arguments[1]); PrintWriter methods = new PrintWriter(arguments[2])) {
      for (CompilationUnitTree unit : units) {
        String file = root.relativize(Path.of(unit.getSourceFile().toUri())).toString();
        new TreePathScanner<Void, Void>() {
          void call(Element target, long position, String kind) {
            if (!(target instanceof ExecutableElement method) || position < 0) return;
            String name = method.getSimpleName().toString();
            String place = place(method);
            // SilphScope names the class that `new` creates.
            if (name.equals("<init>")) {
              place = place(method.getEnclosingElement());
              name = method.getEnclosingElement().getSimpleName().toString();
            }
            if (place == null || name.isEmpty()) return;
            calls.println(kind + "\t" + file + "\t" + unit.getLineMap().getLineNumber(position) + "\t" + place + "\t" + name);
          }

          // An argument of a type that is not on the class path makes the choice of javac a guess.
          private boolean guessed(List<? extends ExpressionTree> arguments) {
            for (ExpressionTree argument : arguments) {
              TypeMirror type = trees.getTypeMirror(new TreePath(getCurrentPath(), argument));
              if (type != null && broken(type)) return true;
            }
            return false;
          }

          private boolean broken(TypeMirror type) {
            return type.getKind() == TypeKind.ERROR
                || type instanceof DeclaredType declared && declared.getTypeArguments().stream().anyMatch(this::broken);
          }

          @Override public Void visitMethodInvocation(MethodInvocationTree node, Void unused) {
            ExpressionTree select = node.getMethodSelect();
            String text = select instanceof MemberSelectTree member ? member.getIdentifier().toString() : select.toString();
            long end = positions.getEndPosition(unit, select);
            if (!guessed(node.getArguments())) call(trees.getElement(getCurrentPath()), end - text.length(), text.equals("super") || text.equals("this") ? "chain" : "call");
            return super.visitMethodInvocation(node, unused);
          }

          @Override public Void visitNewClass(NewClassTree node, Void unused) {
            if (node.getClassBody() == null && !guessed(node.getArguments())) {
              call(trees.getElement(getCurrentPath()), positions.getStartPosition(unit, node.getIdentifier()), "new");
            }
            return super.visitNewClass(node, unused);
          }

          @Override public Void visitMemberReference(MemberReferenceTree node, Void unused) {
            call(trees.getElement(getCurrentPath()), positions.getEndPosition(unit, node) - 1, "reference");
            return super.visitMemberReference(node, unused);
          }

          @Override public Void visitMethod(MethodTree node, Void unused) {
            if (trees.getElement(getCurrentPath()) instanceof ExecutableElement method
                && method.getEnclosingElement() instanceof TypeElement owner && place(method) != null) {
              StringJoiner over = new StringJoiner(";");
              Deque<TypeElement> open = new ArrayDeque<>(List.of(owner));
              Set<TypeElement> seen = new HashSet<>();
              while (!open.isEmpty()) {
                TypeElement type = open.pop();
                if (!seen.add(type)) continue;
                types.directSupertypes(type.asType()).forEach(up -> {
                  if (types.asElement(up) instanceof TypeElement next) open.push(next);
                });
                if (type == owner) continue;
                for (ExecutableElement other : ElementFilter.methodsIn(type.getEnclosedElements())) {
                  if (elements.overrides(method, other, owner) && place(other) != null) {
                    over.add(place(other).replace('\t', ':'));
                  }
                }
              }
              methods.println(place(method) + "\t" + method.getSimpleName() + "\t" + over);
            }
            return super.visitMethod(node, unused);
          }
        }.scan(unit, null);
      }
    }
  }
}
JAVA

for corpus in "$@"; do
  root="${corpus}"
  if [[ ! -d "${root}" ]]; then
    root="$(awk -F '\t' -v name="${corpus}" '$1 == name { print $4; exit }' .cache/edge-baseline/roots.tsv)"
  fi
  [[ -n "${root}" && -d "${root}" ]] || { echo "measure-javac-oracle.sh: unknown corpus ${corpus}" >&2; exit 1; }
  name="$(basename "${corpus}")"
  "${java}" "${WORK}/Oracle.java" "${root}" "${WORK}/${name}.calls.tsv" "${WORK}/${name}.methods.tsv" 2>/dev/null
  SILPHSCOPE_DUMP_ROOT="${root}" SILPHSCOPE_DUMP_FILE="${WORK}/${name}.edges.tsv" \
    "${dumper}" resolve::tests::precision_tools::dump_edges --ignored --exact >/dev/null
  python3 -I - "${WORK}" "${name}" <<'PYTHON'
import collections
import sys

work, corpus = sys.argv[1:3]


def rows(kind):
    with open(f"{work}/{corpus}.{kind}.tsv", encoding="utf-8") as lines:
        return [line.rstrip("\n").split("\t") for line in lines]


# (file, line, name) of a call -> targets (file, first line, last line).
calls = collections.defaultdict(set)
for form, source, line, target, first, last, name in rows("calls"):
    # `this(...)` and `super(...)` are the relation of a class to itself and its parent.
    if form == "chain":
        continue
    calls[(source, int(line), name)].add((target, int(first), int(last)))
overridden = collections.defaultdict(set)
for target, first, last, name, over in rows("methods"):
    for place in filter(None, over.split(";")):
        path, start, end = place.rsplit(":", 2)
        overridden[(target, int(first), int(last), name)].add((path, int(start), int(end)))


def names(place, target, line):
    return place[0] == target and place[1] <= line <= place[2]


counts = collections.Counter()
incorrect = []
reached = collections.defaultdict(set)
for edge in rows("edges"):
    kind, confidence, source, line, target, target_line, name = edge[:7]
    if kind not in ("calls", "tests", "uses"):
        continue
    line, target_line = int(line), int(target_line)
    reached[(source, name)].add((target, target_line))
    if kind == "uses" or not source.endswith(".java"):
        continue
    label = "exact" if confidence == "1" else "inferred"
    stated = calls.get((source, line, name))
    if not stated:
        counts[label, "unknown"] += 1
    elif any(names(place, target, target_line) for place in stated):
        counts[label, "correct"] += 1
    else:
        # A method that overrides the stated one may run.
        dispatch = any(
            method == name and names((path, first, last), target, target_line) and stated & over
            for (path, first, last, method), over in overridden.items())
        # Another method of that name in the same file: the overload was not told apart.
        overload = not dispatch and any(place[0] == target for place in stated)
        counts[label, "dispatch" if dispatch else "overload" if overload else "incorrect"] += 1
        if not dispatch:
            incorrect.append(("overload" if overload else "wrong", label, source, line, name, f"{target}:{target_line}", sorted(stated)[0]))
pairs = {(source, name, place) for (source, _, name), places in calls.items() for place in places}
missed = sorted((source, name, place) for source, name, place in pairs
                if not any(names(place, *found) for found in reached[(source, name)]))
with open(f"{work}/{corpus}.incorrect.tsv", "w", encoding="utf-8") as out:
    out.writelines("\t".join(map(str, row)) + "\n" for row in incorrect)
with open(f"{work}/{corpus}.missed.tsv", "w", encoding="utf-8") as out:
    sites = collections.defaultdict(list)
    for (source, line, name), places in calls.items():
        for place in places:
            sites[(source, name, place)].append(line)
    out.writelines(f"{s}\t{n}\t{p[0]}:{p[1]}\t{','.join(map(str, sorted(sites[(s, n, p)])[:6]))}\n" for s, n, p in missed)
total = len(pairs)
print(f"{corpus}: pairs {total}, found {total - len(missed)} ({(total - len(missed)) * 100 / max(total, 1):.1f}%), missed {len(missed)}")
for label in ("exact", "inferred"):
    values = {verdict: counts[label, verdict] for verdict in ("correct", "dispatch", "overload", "incorrect", "unknown")}
    judged = values["correct"] + values["dispatch"] + values["overload"] + values["incorrect"]
    share = (values["correct"] + values["dispatch"]) * 100 / max(judged, 1)
    print(f"  {label}: " + ", ".join(f"{key} {value}" for key, value in values.items()) + f", precision {share:.1f}%")
PYTHON
done
