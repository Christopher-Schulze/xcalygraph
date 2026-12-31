#!/usr/bin/env bash
# Write the public types of the Java platform to src/resolve/jdk_types.tsv.
# Usage: scripts/build/generate-jdk-types.sh
#   One line per type: name, package, marks (`f` final, a number for the parameters of the one
#   abstract method), all types above it, and its own members with what they give (`size()int`,
#   `MAX_VALUEint`). A member is left out where its overloads differ or a type parameter is given.
#   Run it for a new release of the JDK and review the difference.
# Requires: a JDK (JAVA_HOME, or Homebrew openjdk).
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && /bin/pwd -P)"
readonly REPO_ROOT
readonly TARGET="${REPO_ROOT}/src/resolve/jdk_types.tsv"
java="${JAVA_HOME:-/opt/homebrew/opt/openjdk}/bin/java"
[[ -x "${java}" ]] || { echo "generate-jdk-types.sh: no JDK (set JAVA_HOME)" >&2; exit 1; }
work="$(mktemp -d)"
trap 'rm -rf -- "${work}"' EXIT

cat > "${work}/Types.java" <<'JAVA'
import java.lang.module.*;
import java.lang.reflect.*;
import java.util.*;
import java.util.stream.*;

public class Types {
  static final List<String> LEFT_OUT = List.of("java.lang.classfile", "java.lang.constant", "java.lang.foreign",
      "java.lang.module", "java.security.interfaces", "java.security.spec", "javax.crypto.interfaces", "javax.crypto.spec",
      "javax.security");

  static String name(Class<?> type) {
    return type.isArray() ? name(type.getComponentType()) + "[]" : type.getSimpleName();
  }

  static boolean open(Type type) {
    return type instanceof TypeVariable || type instanceof GenericArrayType array && open(array.getGenericComponentType());
  }

  static void above(Class<?> type, Set<String> found) {
    for (Class<?> up : Stream.concat(Stream.ofNullable(type.getSuperclass()), Stream.of(type.getInterfaces())).toList()) {
      if (up != Object.class && Modifier.isPublic(up.getModifiers())) found.add(name(up));
      above(up, found);
    }
  }

  // A question mark hides what a type above says.
  static Map<String, String> members(Class<?> type) {
    Map<String, Set<String>> found = new TreeMap<>();
    for (Method method : type.getMethods()) {
      if (method.isBridge() || method.isSynthetic() || method.getDeclaringClass() == Object.class) continue;
      String result = open(method.getGenericReturnType()) ? "?" : name(method.getReturnType());
      if (!result.equals("void")) found.computeIfAbsent(method.getName() + "()", it -> new TreeSet<>()).add(result);
    }
    for (Field field : type.getFields()) {
      if (field.isSynthetic()) continue;
      found.computeIfAbsent(field.getName(), it -> new TreeSet<>()).add(open(field.getGenericType()) ? "?" : name(field.getType()));
    }
    Map<String, String> members = new TreeMap<>();
    found.forEach((member, types) -> members.put(member, types.size() == 1 ? types.iterator().next() : "?"));
    return members;
  }

  static int functional(Class<?> type) {
    if (!type.isInterface()) return -1;
    Map<String, Integer> found = new HashMap<>();
    for (Method method : type.getMethods()) {
      if (!Modifier.isAbstract(method.getModifiers())) continue;
      try {
        Object.class.getMethod(method.getName(), method.getParameterTypes());
      } catch (NoSuchMethodException none) {
        found.put(method.getName() + method.getParameterCount(), method.getParameterCount());
      }
    }
    return found.size() == 1 ? found.values().iterator().next() : -1;
  }

  public static void main(String[] modules) throws Exception {
    TreeSet<String> lines = new TreeSet<>();
    for (String module : modules) {
      ModuleReference reference = ModuleFinder.ofSystem().find(module).orElseThrow();
      Set<String> exported = reference.descriptor().exports().stream().filter(it -> !it.isQualified())
          .map(ModuleDescriptor.Exports::source)
          .filter(it -> !it.endsWith(".spi") && LEFT_OUT.stream().noneMatch(it::startsWith)).collect(Collectors.toSet());
      try (ModuleReader reader = reference.open(); Stream<String> names = reader.list()) {
        for (String file : names.filter(it -> it.endsWith(".class") && !it.contains("-info")).toList()) {
          int cut = file.lastIndexOf('/');
          if (cut < 0 || !exported.contains(file.substring(0, cut).replace('/', '.'))) continue;
          Class<?> type = Class.forName(file.substring(0, file.length() - 6).replace('/', '.'), false,
              ClassLoader.getPlatformClassLoader());
          if (!Modifier.isPublic(type.getModifiers()) || type.getSimpleName().isEmpty() || type.isLocalClass()) continue;
          Set<String> parents = new TreeSet<>();
          above(type, parents);
          Map<String, String> own = members(type);
          List<Class<?>> up = new ArrayList<>(List.of(type.getInterfaces()));
          for (Class<?> next = type.getSuperclass(); next != null; next = next.getSuperclass()) up.add(next);
          // What a type above says already is found there.
          for (Class<?> next : up) {
            if (Modifier.isPublic(next.getModifiers())) own.entrySet().removeAll(members(next).entrySet());
          }
          StringJoiner members = new StringJoiner(",");
          own.forEach((member, result) -> members.add(member + result));
          int functional = functional(type);
          lines.add(name(type) + "\t" + type.getPackageName() + "\t" + (Modifier.isFinal(type.getModifiers()) ? "f" : "")
              + (functional < 0 ? "" : functional) + "\t" + String.join(",", parents) + "\t" + members);
        }
      }
    }
    lines.forEach(System.out::println);
  }
}
JAVA
"${java}" "${work}/Types.java" java.base java.sql java.net.http java.compiler java.logging > "${work}/types.tsv"
[[ "$(wc -l < "${work}/types.tsv")" -gt 1000 ]] || { echo "generate-jdk-types.sh: too few types" >&2; exit 1; }
cp -- "${work}/types.tsv" "${TARGET}"
wc -lc "${TARGET}"
