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

          // A call whose target stays open: no claim about that name on that line is wrong.
          void skip(long position, String name) {
            if (position >= 0) calls.println("skipped\t" + file + "\t" + unit.getLineMap().getLineNumber(position) + "\t\t\t\t" + name);
          }

          // An argument of a type that is not on the class path makes the choice of javac a guess.
          private boolean guessed(List<? extends ExpressionTree> arguments) {
            for (ExpressionTree argument : arguments) {
              TypeMirror type = trees.getTypeMirror(new TreePath(getCurrentPath(), argument));
              if (type != null && broken(type)) return true;
            }
            return false;
          }

          // So does such a parameter in one of several methods of the name.
          private boolean guessed(Element target) {
            if (!(target instanceof ExecutableElement method)) return false;
            List<ExecutableElement> named = ElementFilter.methodsIn(method.getEnclosingElement().getEnclosedElements()).stream()
                .filter(other -> other.getSimpleName().equals(method.getSimpleName())).toList();
            return named.size() > 1 && named.stream().flatMap(other -> other.getParameters().stream())
                .anyMatch(parameter -> broken(parameter.asType()));
          }

          private boolean broken(TypeMirror type) {
            if (type instanceof ArrayType array) return broken(array.getComponentType());
            return type.getKind() == TypeKind.ERROR
                || type instanceof DeclaredType declared && declared.getTypeArguments().stream().anyMatch(this::broken);
          }

          @Override public Void visitMethodInvocation(MethodInvocationTree node, Void unused) {
            ExpressionTree select = node.getMethodSelect();
            String text = select instanceof MemberSelectTree member ? member.getIdentifier().toString() : select.toString();
            long end = positions.getEndPosition(unit, select);
            if (guessed(node.getArguments()) || guessed(trees.getElement(getCurrentPath()))) skip(end - text.length(), text);
            else call(trees.getElement(getCurrentPath()), end - text.length(), text.equals("super") || text.equals("this") ? "chain" : "call");
            return super.visitMethodInvocation(node, unused);
          }

          @Override public Void visitNewClass(NewClassTree node, Void unused) {
            if (node.getClassBody() == null) {
              Element made = trees.getElement(getCurrentPath());
              long position = positions.getStartPosition(unit, node.getIdentifier());
              if (!guessed(node.getArguments()) && !guessed(made)) call(made, position, "new");
              else if (made != null) skip(position, made.getEnclosingElement().getSimpleName().toString());
            }
            return super.visitNewClass(node, unused);
          }

          @Override public Void visitMemberReference(MemberReferenceTree node, Void unused) {
            call(trees.getElement(getCurrentPath()), positions.getEndPosition(unit, node) - 1, "reference");
            return super.visitMemberReference(node, unused);
          }

          // `class Row extends Base implements Shut`: a method of Base can implement one of Shut.
          @Override public Void visitClass(ClassTree node, Void unused) {
            if (trees.getElement(getCurrentPath()) instanceof TypeElement owner && !owner.getKind().isInterface()) {
              List<ExecutableElement> members = ElementFilter.methodsIn(elements.getAllMembers(owner));
              Set<TypeElement> above = above(owner);
              for (ExecutableElement method : members) {
                if (method.getEnclosingElement() == owner || method.getEnclosingElement().getKind().isInterface() || place(method) == null) continue;
                StringJoiner over = new StringJoiner(";");
                for (TypeElement type : above) {
                  if (!type.getKind().isInterface()) continue;
                  for (ExecutableElement other : ElementFilter.methodsIn(type.getEnclosedElements())) {
                    if (other.getSimpleName().equals(method.getSimpleName()) && elements.overrides(method, other, owner) && place(other) != null) {
                      over.add(place(other).replace('\t', ':'));
                    }
                  }
                }
                if (over.length() > 0) methods.println(place(method) + "\t" + method.getSimpleName() + "\t" + over);
              }
            }
            return super.visitClass(node, unused);
          }

          private Set<TypeElement> above(TypeElement owner) {
            Deque<TypeElement> open = new ArrayDeque<>(List.of(owner));
            Set<TypeElement> seen = new LinkedHashSet<>();
            while (!open.isEmpty()) {
              TypeElement type = open.pop();
              if (!seen.add(type)) continue;
              types.directSupertypes(type.asType()).forEach(up -> {
                if (types.asElement(up) instanceof TypeElement next) open.push(next);
              });
            }
            seen.remove(owner);
            return seen;
          }

          @Override public Void visitMethod(MethodTree node, Void unused) {
            if (trees.getElement(getCurrentPath()) instanceof ExecutableElement method
                && method.getEnclosingElement() instanceof TypeElement owner && place(method) != null) {
              StringJoiner over = new StringJoiner(";");
              for (TypeElement type : above(owner)) {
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
  python3 -I scripts/benchmarks/score-call-oracle.py "${WORK}" "${name}" .java
done
