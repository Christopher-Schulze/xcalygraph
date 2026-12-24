"""Definitions and uses of SQL sources, as the parsers of PostgreSQL and SQLite read them.

Usage: sql-uses.py ROOT DEFINITIONS USES UNREAD [SCHEMA]
  SCHEMA is the search path outside of `SET search_path` (default public).
  Without a sqlc configuration below ROOT every `.sql` file is PostgreSQL and one catalog; with
  configurations each one is its own catalog (its schema, query and generated Go files) in its engine.
  DEFINITIONS: kind file line schema name            (kind `column`: ALTER TABLE t ADD c as `t.c`;
                                                      `renamed`: a new name of a table)
  USES: mode file line scope schema name targets others
    mode: read, write, reference (foreign key, parent, LIKE), ddl (ALTER, DROP, index, trigger,
      grant, comment), type (row type), call, fire (trigger to function), dynamic (names in the
      constant parts of EXECUTE)
    scope: line of the CREATE statement or Go constant around the use, 0 for the file
    targets: `file:line` of every definition the name reaches through its schema or search path
    others: definitions of the same name in other schemas
  UNREAD: file first last reason                     (what no parser accepted; never judged)
  CTE names, aliases, columns and names in strings are no uses. Requires: pglast, PyYAML.
Scored by score-sql-uses.py.
"""

import bisect
import collections
import json
import os
import re
import sqlite3
import sys

import yaml
from pglast import parser

ROOT = os.path.realpath(sys.argv[1])
DEFAULT = sys.argv[5] if len(sys.argv) > 5 else "public"
RELATIONS = {"table", "view", "matview", "foreign"}
ROUTINES = {"function", "procedure"}
OBJECTS = {"OBJECT_TABLE": "table", "OBJECT_VIEW": "view", "OBJECT_MATVIEW": "matview", "OBJECT_FOREIGN_TABLE": "foreign"}
QUERIES = {"SelectStmt", "InsertStmt", "UpdateStmt", "DeleteStmt", "MergeStmt"}

unread, definitions, uses = set(), set(), collections.defaultdict(lambda: (set(), set()))


class Source:
    """One file with its text as ASCII (offsets stay those of the bytes) and its line starts."""

    def __init__(self, name):
        with open(os.path.join(ROOT, name), "rb") as content:
            data = content.read()
        self.name = name
        self.text = re.sub(rb"[\x80-\xff]", b"x", data).replace(b"\0", b" ").decode("ascii")
        self.starts = [0] + [found.end() for found in re.finditer("\n", self.text)]

    def line(self, offset):
        return bisect.bisect_right(self.starts, offset)


def blank(text):
    return re.sub(r"[^\n]", " ", text)


def names(items):
    return [item["String"]["sval"] for item in items if "String" in item]


class Postgres:
    """Reads one file; `found` gets raw uses (mode, line, scope, schema, name, search path)."""

    def __init__(self, source, first=0, text=None, scope=0):
        self.source, self.defined, self.found = source, [], []
        self.search, self.scope, self.base, self.shift = [DEFAULT], scope, first, None
        text = source.text if text is None else text
        # Commands of psql and the rows of COPY are not SQL.
        text = re.sub(r"(?im)^(copy\b[^;]*\bfrom\s+stdin\b[^;]*;[^\n]*\n)(.*?^\\\.$)", lambda m: m[1] + blank(m[2]), text, flags=re.S)
        text = re.sub(r"(?m)^\s*\\[^\n]*", lambda m: blank(m[0]), text)
        text = re.sub(r"(?<![:\w\]]):(?=[A-Za-z_'\"])", " ", text)
        try:
            tokens = [t for t in parser.scan(text) if t.name not in ("SQL_COMMENT", "C_COMMENT")]
        except parser.ParseError as error:
            unread.add((source.name, source.line(first), source.line(first + len(text)), f"scan: {error.args[0]}"))
            return
        # The splitter of the library stops silently in some files, so the tokens split here.
        start, depth, atomic = None, 0, 0
        for token in tokens:
            start = token.start if start is None else start
            depth += {"ASCII_40": 1, "ASCII_41": -1}.get(token.name, 0)
            if token.name == "ATOMIC" or atomic and token.name in ("CASE", "END_P"):
                atomic += -1 if token.name == "END_P" else 1
            if token.name == "ASCII_59" and depth <= 0 and not atomic:
                if token.start > start:
                    self.statement(text[start:token.start], first + start)
                start, depth = None, 0
        if start is not None:
            self.statement(text[start:], first + start)

    def statement(self, text, base):
        self.base, self.text = base, text
        try:
            trees = json.loads(parser.parse_sql_json(text))["stmts"]
        except parser.ParseError as error:
            self.skip(base, len(text), error)
            return
        for tree in trees:
            (kind, node), = tree["stmt"].items()
            self.top(kind, node)

    def skip(self, base, length, error):
        unread.add((self.source.name, self.source.line(base), self.source.line(base + length - 1), str(error.args[0]).replace("\n", " ")))

    def line(self, node, name=None):
        """The line of a node; trees without a place are searched for the name."""
        if self.shift is not None:
            return self.shift(node, name)
        if "location" in node:
            return self.source.line(self.base + max(node["location"], 0))
        found = re.search(rf"(?i)\b{re.escape(name or '')}\b", self.text)
        return self.source.line(self.base + (found.start() if found else 0))

    def define(self, kind, schema, name, temporary=False):
        line = self.source.line(self.base)
        self.defined.append((kind, line, "pg_temp" if temporary else schema or self.search[0], name))
        return line

    def use(self, mode, node, schema, name):
        self.found.append((mode, self.line(node, name), self.scope, schema, name, tuple(self.search)))

    def relation(self, mode, node):
        self.use(mode, node, node.get("schemaname"), node["relname"])

    def path(self, mode, node, parts):
        self.use(mode, node, parts[-2] if len(parts) > 1 else None, parts[-1])

    def top(self, kind, node):
        scoped, search = self.scope, self.search
        if kind == "VariableSetStmt":
            if node.get("name") == "search_path" and node.get("args"):
                self.search = self.searched(node)
            return
        if kind in ("CreateStmt", "CreateForeignTableStmt"):
            node = {**node.pop("base", node.pop("baseStmt", {})), **node}
            rel = node.pop("relation")
            self.scope = self.define("table" if kind == "CreateStmt" else "foreign", rel.get("schemaname"), rel["relname"], rel.get("relpersistence") == "t")
            self.walk(node.pop("inhRelations", []), (), "reference")
            self.walk(node, (), "reference")
        elif kind == "CreateTableAsStmt":
            rel = node["into"]["rel"]
            self.scope = self.define(OBJECTS.get(node["objtype"], "table"), rel.get("schemaname"), rel["relname"], rel.get("relpersistence") == "t")
            self.walk(node["query"], (), "read")
        elif kind == "ViewStmt":
            rel = node["view"]
            self.scope = self.define("view", rel.get("schemaname"), rel["relname"], rel.get("relpersistence") == "t")
            self.walk(node["query"], (), "read")
        elif kind == "CreateFunctionStmt":
            self.routine(node)
        elif kind == "CreateTrigStmt":
            self.scope = self.define("trigger", None, node["trigname"])
            self.relation("ddl", node["relation"])
            self.path("fire", {}, names(node["funcname"]))
            self.walk(node.get("whenClause"), (), "read")
        elif kind == "IndexStmt":
            if node.get("idxname"):
                self.define("index", None, node["idxname"])
            self.walk(node, (), "ddl")
        elif kind == "CreateSeqStmt":
            self.define("sequence", node["sequence"].get("schemaname"), node["sequence"]["relname"])
        elif kind in ("CreateEnumStmt", "CreateRangeStmt", "CreateDomainStmt"):
            parts = names(node.get("typeName") or node.get("domainname"))
            self.define("type", parts[-2] if len(parts) > 1 else None, parts[-1])
        elif kind == "CompositeTypeStmt":
            rel = node.pop("typevar")
            self.define("type", rel.get("schemaname"), rel["relname"])
            self.walk(node, (), "ddl")
        elif kind == "CreateSchemaStmt":
            self.define("schema", None, node.get("schemaname", ""))
            for element in node.get("schemaElts", []):
                (inner, body), = element.items()
                self.search = [node.get("schemaname", "public")]
                self.top(inner, body)
        elif kind == "AlterTableStmt":
            if node.get("objtype", "OBJECT_TABLE") in OBJECTS:
                self.relation("ddl", node["relation"])
            for command in node.get("cmds", []):
                command = command["AlterTableCmd"]
                if command["subtype"] == "AT_AddColumn":
                    self.define("column", node["relation"].get("schemaname"), node["relation"]["relname"] + "." + command["def"]["ColumnDef"]["colname"])
                self.walk(command, (), "reference")
        elif kind == "DropStmt":
            for item in node["objects"]:
                parts = names(item["List"]["items"]) if "List" in item else []
                if node["removeType"] in OBJECTS and parts:
                    self.path("ddl", {}, parts)
                elif node["removeType"] in ("OBJECT_TRIGGER", "OBJECT_RULE", "OBJECT_POLICY") and len(parts) > 1:
                    self.path("ddl", {}, parts[:-1])
        elif kind == "RenameStmt":
            if "relation" in node and node.get("renameType") in (*OBJECTS, "OBJECT_COLUMN", "OBJECT_TABCONSTRAINT", "OBJECT_TRIGGER"):
                self.relation("ddl", node["relation"])
                if node["renameType"] in OBJECTS:
                    self.define("renamed", node["relation"].get("schemaname"), node["newname"])
        elif kind == "CommentStmt":
            items = node.get("object", {}).get("List", {}).get("items", [])
            if node["objtype"] in OBJECTS and items:
                self.path("ddl", {}, names(items))
            elif node["objtype"] in ("OBJECT_COLUMN", "OBJECT_TRIGGER") and len(items) > 1:
                self.path("ddl", {}, names(items)[:-1])
        elif kind == "CopyStmt":
            if "relation" in node:
                self.relation("write" if node.get("is_from") else "read", node["relation"])
            self.walk(node.get("query"), (), "read")
        elif kind in ("TruncateStmt", "RefreshMatViewStmt"):
            self.walk(node, (), "write")
        elif kind == "DoStmt":
            body = next((i["DefElem"] for i in node["args"] if i["DefElem"]["defname"] == "as"), None)
            language = next((i["DefElem"]["arg"]["String"]["sval"] for i in node["args"] if i["DefElem"]["defname"] == "language"), "plpgsql")
            if body and language == "plpgsql":
                text = body["arg"]["String"]["sval"]
                self.plpgsql("CREATE FUNCTION x() RETURNS void LANGUAGE plpgsql AS $_x_$" + text + "$_x_$", self.inside(body, text), text)
        elif kind == "GrantStmt":
            if node.get("objtype") == "OBJECT_TABLE":
                self.walk(node.get("objects"), (), "ddl")
        elif kind in QUERIES:
            self.walk({kind: node}, (), "read")
        elif kind in ("ExplainStmt", "PrepareStmt", "DeclareCursorStmt"):
            self.walk(node, (), "read")
        else:
            self.walk(node, (), "ddl")
        self.scope, self.search = scoped, search

    @staticmethod
    def searched(node):
        paths = [i["A_Const"]["sval"].get("sval", "") for i in node["args"] if "sval" in i.get("A_Const", {})]
        return [p.strip().strip('"') for path in paths for p in path.split(",")] or [DEFAULT]

    def inside(self, element, body):
        """Offset in the file of a quoted body."""
        start = max(element.get("arg_location", element["location"]), element["location"])
        found = self.text.find(body, start)
        return self.base + (found if found >= 0 else start)

    def routine(self, node):
        parts = names(node["funcname"])
        self.scope = self.define("procedure" if node.get("is_procedure") else "function", parts[-2] if len(parts) > 1 else None, parts[-1])
        self.walk(node.get("parameters"), (), "read")
        self.walk(node.get("returnType"), (), "read")
        options = collections.defaultdict(list)
        for option in node.get("options", []):
            options[option["DefElem"]["defname"]].append(option["DefElem"])
        for setting in options["set"]:
            setting = setting["arg"].get("VariableSetStmt", {})
            if setting.get("name") == "search_path" and setting.get("args"):
                self.search = self.searched(setting)
        self.walk(node.get("sql_body"), (), "read")
        language = options["language"][0]["arg"]["String"]["sval"].lower() if options["language"] else "sql"
        if not options["as"]:
            return
        body = names(options["as"][0]["arg"]["List"]["items"])[0]
        first = self.inside(options["as"][0], body)
        if language == "sql":
            inner = Postgres.__new__(Postgres)
            inner.__init__(self.source, first, body, self.scope)
            # The path of the routine holds in its body.
            self.found += [(*row[:5], tuple(self.search)) for row in inner.found]
        elif language == "plpgsql":
            self.plpgsql(self.text, first, body)

    def plpgsql(self, statement, first, body):
        try:
            trees = json.loads(parser.parse_plpgsql_json(statement))
        except (parser.ParseError, ValueError) as error:
            self.skip(first, max(len(body), 1), ValueError(f"plpgsql: {error.args[0]}"))
            return
        starts = [0] + [found.end() for found in re.finditer("\n", body)]

        def visit(node, line, dynamic, executed=False):
            if isinstance(node, list):
                for item in node:
                    visit(item, line, dynamic)
            elif isinstance(node, dict):
                line = node.get("lineno", line)
                for key, value in node.items():
                    if key == "PLpgSQL_expr":
                        expression(value, line, dynamic)
                    elif key == "PLpgSQL_type":
                        row = re.fullmatch(r'(?:"?(\w+)"?\.)?"?(\w+)"?%ROWTYPE', value.get("typname", ""), re.I)
                        if row:
                            self.found.append(("type", place(line, row[2]), self.scope, row[1] and row[1].lower(), row[2].lower(), tuple(self.search)))
                    else:
                        if key in ("PLpgSQL_stmt_dynexecute", "PLpgSQL_stmt_dynfors"):
                            visit(value, line, dynamic, True)
                            continue
                        visit(value, line, key == "dynquery" or key == "query" and executed)

        def place(line, name):
            start = starts[min(max(line - 1, 0), len(starts) - 1)]
            found = re.compile(rf"(?i)\b{re.escape(name)}\b").search(body, start)
            return self.source.line(first + (found.start() if found else start))

        def expression(node, line, dynamic):
            query = node["query"]
            assigned = re.match(r"\s*[\w.\"\[\]]+\s*:?=(?!=)", query) if node.get("parseMode", 0) >= 3 else None
            forms = [query, "SELECT " + (query[assigned.end():] if assigned else query)]
            if node.get("parseMode", 0):
                forms.reverse()
            for form in forms:
                try:
                    trees = json.loads(parser.parse_sql_json(form))["stmts"]
                    break
                except parser.ParseError as error:
                    failure = error
            else:
                self.skip(first + starts[min(max(line - 1, 0), len(starts) - 1)], 1, failure)
                return
            self.shift = lambda _, name: place(line, name)
            for tree in trees:
                (kind, statement), = tree["stmt"].items()
                self.top(kind, statement)
                if dynamic:
                    self.constants(statement, place, line)
            self.shift = None

        visit(trees, 1, False)

    def constants(self, node, place, line):
        """Names after a table keyword in the string constants of a statement built at run time."""
        if isinstance(node, list):
            for item in node:
                self.constants(item, place, line)
        elif isinstance(node, dict):
            for word in re.findall(r"(?i)\b(?:from|join|into|update|table|references)\s+(?:only\s+)?((?:\w+\.)?\w+)", node.get("sval", "") if isinstance(node.get("sval"), str) else ""):
                space, _, name = word.lower().rpartition(".")
                self.found.append(("dynamic", place(line, name), self.scope, space or None, name, tuple(self.search)))
            for value in node.values():
                self.constants(value, place, line)

    def walk(self, node, ctes, mode):
        if isinstance(node, list):
            for item in node:
                self.walk(item, ctes, mode)
            return
        if not isinstance(node, dict):
            return
        if "relname" in node:
            if node.get("schemaname") or node["relname"] not in ctes or mode == "write":
                self.relation(mode, node)
            return
        if "withClause" in node:
            clause = node["withClause"]
            known = [i["CommonTableExpr"]["ctename"] for i in clause["ctes"]]
            visible = (*ctes, *known) if clause.get("recursive") else ctes
            for item in clause["ctes"]:
                self.walk(item["CommonTableExpr"]["ctequery"], visible, "read")
                visible = (*visible, item["CommonTableExpr"]["ctename"])
            ctes = visible
        for key, value in node.items():
            if key in ("withClause", "lockingClause"):
                continue
            if key == "intoClause":
                rel = value["rel"]
                if self.shift is None:
                    self.define("table", rel.get("schemaname"), rel["relname"], rel.get("relpersistence") == "t")
            elif key in ("InsertStmt", "UpdateStmt", "DeleteStmt", "MergeStmt"):
                self.relation("write", value["relation"])
                self.walk({k: v for k, v in value.items() if k != "relation"}, ctes, "read")
            elif key == "SelectStmt":
                self.walk(value, ctes, "read")
            elif key == "FuncCall":
                self.path("call", value, names(value["funcname"]))
                self.walk({k: v for k, v in value.items() if k != "funcname"}, ctes, "read")
            elif key in ("TypeName", "typeName", "returnType", "argType") and isinstance(value, dict) and "names" in value:
                parts = names(value["names"])
                parts = parts[:-1] if value.get("pct_type") else parts
                if parts and parts[0] != "pg_catalog":
                    self.path("type", value, parts)
            elif key == "pktable":
                self.relation("reference", value)
            else:
                self.walk(value, ctes, mode)


class Sqlite:
    """A database in memory that the schema builds; its authorizer names what a statement touches."""

    READS, WRITES = {20}, {9: 0, 18: 0, 23: 0}
    CHANGES = {1: 1, 7: 1, 26: 1, 11: 0, 17: 0, 10: 1, 16: 1}

    def __init__(self):
        self.base = sqlite3.connect(":memory:", cached_statements=0)
        self.base.enable_load_extension(False)
        self.seen = []
        self.base.set_authorizer(lambda *row: self.seen.append(row) or 0)

    def run(self, text, prepare):
        self.seen.clear()
        text = re.sub(r"(?i)\bsqlc\.embed\(\s*(\w+)\s*\)", r"\1.*", text)
        text = re.sub(r"(?i)\bsqlc\.\w+\([^)]*\)", "?", text)
        try:
            self.base.execute(("EXPLAIN " if prepare else "") + text).fetchall()
        except sqlite3.ProgrammingError as error:
            if "binding" not in str(error).lower():
                return error
        except sqlite3.Error as error:
            return error
        return None

    def objects(self):
        self.base.set_authorizer(None)
        rows = {(kind, name.lower()) for kind, name in self.base.execute("SELECT type, name FROM sqlite_master WHERE name NOT LIKE 'sqlite_%' UNION ALL SELECT type, name FROM sqlite_temp_master")}
        self.base.set_authorizer(lambda *row: self.seen.append(row) or 0)
        return rows

    def touched(self, inside=None):
        rows, seen = set(), self.seen[:]
        views = {name for kind, name in self.objects() if kind in ("view", "trigger")}
        for action, one, two, _, through in seen:
            # A read inside a CTE or subquery names that one; only views and triggers stand for themselves.
            through = (through or "").lower()
            if through != inside if inside else through in views:
                continue
            pair = (one, two)
            if action in self.READS:
                rows.add(("read", (one or "").lower()))
            elif action in self.WRITES:
                rows.add(("write", (one or "").lower()))
            elif action in self.CHANGES:
                rows.add(("ddl", (pair[self.CHANGES[action]] or "").lower()))
        written = {name for mode, name in rows if mode == "write"}
        return {(mode, name) for mode, name in rows if not name.startswith("sqlite_") and (mode == "write" or name not in written or mode == "ddl")}

    def file(self, source, schema, first=0, text=None, scope=0):
        text = source.text if text is None else text
        defined, found, start = [], [], 0
        for end in [m.end() for m in re.finditer(";", text)] + [len(text)]:
            piece = text[start:end]
            if end < len(text) and not sqlite3.complete_statement(piece):
                continue
            lead = re.match(r"(?:\s+|--[^\n]*(?:\n|$)|/\*.*?\*/)*", piece, re.S).end()
            offset, piece = start + lead, piece[lead:]
            start = end
            if not piece.strip(" \n\t\r;"):
                continue
            line = source.line(first + offset)
            creating = bool(re.match(r"(?i)\s*(create|drop|alter)\b", piece))
            before = self.objects() if creating else set()
            error = self.run(piece, not (creating and schema))
            if error:
                unread.add((source.name, line, source.line(first + end - 1), f"sqlite: {error}"))
                continue
            touched = self.touched()
            new = self.objects() - before if creating else set()
            owner = scope
            for kind, name in sorted(new):
                defined.append((kind, line, "main", name))
                if kind in ("table", "view", "trigger"):
                    owner = line
            for kind, name in new:
                if kind == "trigger":
                    # Its body is read when it fires, not when it is made.
                    unread.add((source.name, line + 1, source.line(first + end - 1), "sqlite: body of a trigger"))
                if kind == "table":
                    self.base.set_authorizer(None)
                    for row in self.base.execute(f'PRAGMA foreign_key_list("{name}")').fetchall():
                        found.append(("reference", line, line, None, row[2].lower(), ("main",)))
                    self.base.set_authorizer(lambda *row: self.seen.append(row) or 0)
                elif kind == "view" and not self.run(f'SELECT * FROM "{name}"', True):
                    touched |= self.touched(name)
            made = {name for _, name in new}
            found += [(mode, line, owner, None, name, ("main",)) for mode, name in touched if name not in made]
        return defined, found


def folder(base, path):
    """Files named by one entry of a sqlc configuration."""
    path = os.path.normpath(os.path.join(base, path))
    whole = os.path.join(ROOT, path)
    if os.path.isdir(whole):
        return [os.path.join(path, name) for name in sorted(os.listdir(whole)) if name.endswith(".sql")]
    return [path] if os.path.isfile(whole) and path.endswith(".sql") else []


def catalogs():
    """(engine, schema files, query files, generated Go files) per catalog."""
    configured, everything = [], []
    for base, _, files in os.walk(ROOT):
        base = os.path.relpath(base, ROOT)
        everything += [os.path.normpath(os.path.join(base, name)) for name in files if name.endswith(".sql")]
        for name in files:
            if name not in ("sqlc.json", "sqlc.yaml", "sqlc.yml"):
                continue
            with open(os.path.join(ROOT, base, name), encoding="utf-8") as content:
                try:
                    settings = yaml.safe_load(content.read().replace("\t", " "))
                    for item in settings.get("packages") or settings.get("sql") or []:
                        listed = lambda key: [f for path in ([item[key]] if isinstance(item.get(key), str) else item.get(key) or []) for f in folder(base, path)]
                        out = item.get("path") or (item.get("gen") or {}).get("go", {}).get("out")
                        out = out and os.path.normpath(os.path.join(base, out))
                        made = sorted(os.path.join(out, f) for f in os.listdir(os.path.join(ROOT, out)) if f.endswith(".go")) if out and os.path.isdir(os.path.join(ROOT, out)) else []
                        configured.append((item.get("engine", "postgresql"), listed("schema"), listed("queries"), made))
                except (yaml.YAMLError, AttributeError, TypeError) as error:
                    print(f"{base}/{name}: {type(error).__name__}", file=sys.stderr)
    everything.sort()
    if not configured:
        return [("postgresql", everything, [], [])]
    covered = {name for _, schema, queries, _ in configured for name in schema + queries}
    for name in set(everything) - covered:
        unread.add((name, 1, 10**9, "in no catalog"))
    return configured


def generated(source):
    """Go constants that hold a query: (line of the constant, offset, text)."""
    for found in re.finditer(r"(?m)^(?:const|var)\s+\w+\s*=\s*`(-- name:[^`]*)`", source.text):
        yield source.line(found.start()), found.start(1), found[1]


def main():
    sources = {}
    for engine, schema, queries, made in catalogs():
        known, found = collections.defaultdict(set), []
        database = Sqlite() if engine == "sqlite" else None
        for name in dict.fromkeys([*schema, *queries, *made]):
            source = sources.get(name) or sources.setdefault(name, Source(name))
            if engine not in ("sqlite", "postgresql"):
                unread.add((name, 1, 10**9, f"engine {engine}"))
                continue
            pieces = [(scope, first, text) for scope, first, text in generated(source)] if name.endswith(".go") else [(0, 0, None)]
            for scope, first, text in pieces:
                if database:
                    defined, uses_here = database.file(source, name in schema, first, text, scope)
                else:
                    reader = Postgres(source, first, text, scope)
                    defined, uses_here = reader.defined, reader.found
                for kind, line, space, title in defined:
                    definitions.add((kind, name, line, space, title))
                    kind = "relation" if kind in RELATIONS else "routine" if kind in ROUTINES else kind
                    # A temporary table lives in its file.
                    known[kind, title].add(((space, name) if space == "pg_temp" else space, f"{name}:{line}"))
                found += [(name, *row) for row in uses_here]
        for name, mode, line, scope, space, title, search in found:
            kind = "routine" if mode in ("call", "fire") else "relation"
            places = known.get((kind, title), set())
            here = [space] if space else [("pg_temp", name), *search]
            targets = next((hit for hit in ({p for s, p in places if s == path} for path in here) if hit), set())
            others = {p for _, p in places} - targets
            if mode in ("call", "fire", "type") and not places:
                continue
            row = uses[mode, name, line, scope, space or "", title]
            row[0].update(targets)
            row[1].update(others)
    with open(sys.argv[2], "w", encoding="utf-8") as out:
        out.writelines("\t".join(map(str, row)) + "\n" for row in sorted(definitions))
    with open(sys.argv[3], "w", encoding="utf-8") as out:
        out.writelines("\t".join(map(str, key)) + f"\t{';'.join(sorted(hit))}\t{';'.join(sorted(other - hit))}\n" for key, (hit, other) in sorted(uses.items()))
    with open(sys.argv[4], "w", encoding="utf-8") as out:
        out.writelines("\t".join(map(str, row)) + "\n" for row in sorted(unread))
    print(f"files {len(sources)}, definitions {len(definitions)}, uses {len(uses)}, unread ranges {len(unread)}", file=sys.stderr)


main()
