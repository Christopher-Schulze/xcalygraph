"""Calls and overrides of an index store in the form that score-call-oracle.py reads.
Usage: swift-index-calls.py LIBRARY STORE ROOT CALLS METHODS
  LIBRARY: libIndexStore.dylib. Only places inside ROOT count. A function that calls itself is left
  out: SilphScope has no relation for recursion on purpose.
Used by measure-swift-oracle.sh."""

import collections
import ctypes
import pathlib
import re
import sys

library, store_path, root, calls_path, methods_path = sys.argv[1:6]
root = pathlib.Path(root).resolve()
lib = ctypes.CDLL(library)
handle = ctypes.c_void_p


class Text(ctypes.Structure):
    _fields_ = [("data", ctypes.c_void_p), ("length", ctypes.c_size_t)]

    def __str__(self):
        return ctypes.string_at(self.data, self.length).decode("utf-8", "replace") if self.length else ""


def function(name, result, *arguments):
    found = getattr(lib, f"indexstore_{name}")
    found.restype, found.argtypes = result, arguments
    return found


ONE = ctypes.CFUNCTYPE(ctypes.c_bool, handle, handle)
NAME = ctypes.CFUNCTYPE(ctypes.c_bool, handle, Text)
create = function("store_create", handle, ctypes.c_char_p, ctypes.POINTER(handle))
units = function("store_units_apply_f", ctypes.c_bool, handle, ctypes.c_uint, handle, NAME)
open_unit = function("unit_reader_create", handle, handle, ctypes.c_char_p, ctypes.POINTER(handle))
main_file = function("unit_reader_get_main_file", Text, handle)
dependencies = function("unit_reader_dependencies_apply_f", ctypes.c_bool, handle, handle, ONE)
dependency_kind = function("unit_dependency_get_kind", ctypes.c_int, handle)
dependency_name = function("unit_dependency_get_name", Text, handle)
dependency_path = function("unit_dependency_get_filepath", Text, handle)
open_record = function("record_reader_create", handle, handle, ctypes.c_char_p, ctypes.POINTER(handle))
occurrences = function("record_reader_occurrences_apply_f", ctypes.c_bool, handle, handle, ONE)
occurrence_symbol = function("occurrence_get_symbol", handle, handle)
occurrence_roles = function("occurrence_get_roles", ctypes.c_uint64, handle)
occurrence_place = function("occurrence_get_line_col", None, handle, ctypes.POINTER(ctypes.c_uint), ctypes.POINTER(ctypes.c_uint))
relations = function("occurrence_relations_apply_f", ctypes.c_bool, handle, handle, ONE)
relation_roles = function("symbol_relation_get_roles", ctypes.c_uint64, handle)
relation_symbol = function("symbol_relation_get_symbol", handle, handle)
symbol_usr = function("symbol_get_usr", Text, handle)
symbol_name = function("symbol_get_name", Text, handle)
symbol_kind = function("symbol_get_kind", ctypes.c_int, handle)
DEFINITION, CALL, IMPLICIT, CHILD, OVERRIDE = 1 << 1, 1 << 5, 1 << 8, 1 << 9, 1 << 11
CALLER = 1 << 13
RECORD = 2
TYPES, EXTENSION = (5, 6, 7, 8), 9

error = handle()
store = create(store_path.encode(), ctypes.byref(error))
if not store:
    raise SystemExit("swift-index-calls.py: no index store")
names = []
units(store, 0, None, NAME(lambda _, name: names.append(str(name)) or True))
records = {}
for name in names:
    unit = open_unit(store, name.encode(), ctypes.byref(error))
    if not unit:
        continue

    def dependency(_, one):
        path = str(dependency_path(one))
        if dependency_kind(one) == RECORD and path.endswith(".swift"):
            records[str(dependency_name(one))] = path
        return True

    dependencies(unit, None, ONE(dependency))

defined, parents, over, called = {}, {}, collections.defaultdict(set), []
extended, types = {}, collections.defaultdict(set)
sources = {}


def lines(path):
    if path not in sources:
        sources[path] = path.read_text(encoding="utf-8", errors="replace").split("\n")
    return sources[path]


for record, path in records.items():
    path = pathlib.Path(path).resolve()
    if not path.is_relative_to(root):
        continue
    reader = open_record(store, record.encode(), ctypes.byref(error))
    if not reader:
        continue

    def occurrence(_, one):
        roles = occurrence_roles(one)
        symbol = occurrence_symbol(one)
        line, column = ctypes.c_uint(), ctypes.c_uint()
        occurrence_place(one, ctypes.byref(line), ctypes.byref(column))
        usr, name = str(symbol_usr(symbol)), str(symbol_name(symbol))
        if roles & DEFINITION:
            defined[usr] = (path, line.value, name)
            if symbol_kind(symbol) == EXTENSION:
                extended[usr] = name
            elif symbol_kind(symbol) in TYPES:
                types[name].add(usr)

            def relation(_, other):
                kinds, target = relation_roles(other), str(symbol_usr(relation_symbol(other)))
                if kinds & OVERRIDE:
                    over[usr].add(target)
                if kinds & CHILD:
                    parents[usr] = target
                return True

            relations(one, None, ONE(relation))
        elif roles & CALL:
            text = lines(path)[line.value - 1].encode()[column.value - 1:].decode("utf-8", "replace")
            callers = set()

            def caller(_, other):
                if relation_roles(other) & CALLER:
                    callers.add(str(symbol_usr(relation_symbol(other))))
                return True

            relations(one, None, ONE(caller))
            if usr not in callers:
                called.append((path, line.value, re.match(r"`?(\w*)", text)[1], usr))
        return True

    occurrences(reader, None, ONE(occurrence))


def place(usr):
    path, line, _ = defined[usr]
    first = line
    # Attributes stand on lines of their own above a declaration.
    while first > 1 and lines(path)[first - 2].strip().startswith("@"):
        first -= 1
    return f"{path.relative_to(root)}\t{first}\t{line}"


with open(calls_path, "w", encoding="utf-8") as out:
    rows = set()
    for path, line, written, usr in called:
        if usr not in defined:
            continue
        name = defined[usr][2].split("(")[0]
        target = usr
        # SilphScope names the type that `Row(1)` creates.
        if name == "init" and written != "init":
            target = parents.get(usr)
            while target in parents and target not in defined:
                target = parents[target]
            # An initializer of an extension creates the type that is extended.
            if target in extended:
                target = next(iter(types[extended[target]]), None) if len(types[extended[target]]) == 1 else None
            if target not in defined:
                continue
            name = defined[target][2].split("(")[0]
        elif name == "init" and parents.get(usr) in defined and defined[parents[usr]][:2] == defined[usr][:2]:
            # The compiler gives a type its initializer: the type stands for it.
            name = written = defined[parents[usr]][2].split("(")[0]
        if written in (name, "Self") and written:
            rows.add(f"call\t{path.relative_to(root)}\t{line}\t{place(target)}\t{written}\n")
    out.writelines(sorted(rows))
with open(methods_path, "w", encoding="utf-8") as out:
    for usr, bases in sorted(over.items()):
        known = [place(base).replace("\t", ":") for base in sorted(bases) if base in defined]
        if usr in defined and known:
            out.write(f"{place(usr)}\t{defined[usr][2].split('(')[0]}\t{';'.join(known)}\n")
