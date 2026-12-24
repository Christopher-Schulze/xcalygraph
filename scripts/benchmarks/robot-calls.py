"""Keyword calls of Robot Framework sources by the names that Robot Framework itself resolves.

Usage: robot-calls.py ROOT PREFIX [PYTHONPATH_DIR...]
  Needs the package `robotframework`; no suite runs and no library of ROOT is imported: the
  official parser reads suites and resources, `ast` reads Python libraries. PYTHONPATH_DIR are
  folders below ROOT where resources and libraries are looked up besides the importing file;
  ROOT is always one. A resource keyword resolves in every suite that imports the resource, so
  one call can have several targets. Writes
  PREFIX.calls.tsv    form source line target first last name (for score-call-oracle.py)
  PREFIX.methods.tsv  empty
  PREFIX.sites.tsv    form source line owner_line owner verdict text targets
  PREFIX.names.tsv    kind source line name
  PREFIX.imports.tsv  kind source line spec target
"""

import ast
import collections
import functools
import os
import re
import sys

import robot.libraries
from robot.api import Token
from robot.api.parsing import get_model
from robot.conf.languages import Languages
from robot.running.arguments.embedded import EmbeddedArguments
from robot.utils import normalize
from robot.variables import search_variable

ROOT = os.path.realpath(sys.argv[1])
PREFIX = sys.argv[2]
SEARCH = [os.path.realpath(os.path.join(ROOT, folder)) for folder in [*sys.argv[3:], "."]]
STANDARD = os.path.dirname(robot.libraries.__file__)
DEFAULT = ("BuiltIn", "Reserved", "Easter")
SETTINGS = {"SuiteSetup": "suite setup", "SuiteTeardown": "suite teardown", "TestSetup": "test setup",
            "TestTeardown": "test teardown", "TestTemplate": "test template",
            "Setup": "setup", "Teardown": "teardown", "Template": "template"}
# Position of the keyword name in the arguments of keywords that run other keywords.
RUNNERS = {
    "runkeyword": 0, "runkeywordandcontinueonfailure": 0, "runkeywordandignoreerror": 0,
    "runkeywordandreturn": 0, "runkeywordandreturnstatus": 0, "runkeywordandwarnonfailure": 0,
    "runkeywordiftestfailed": 0, "runkeywordiftestpassed": 0, "runkeywordiftimeoutoccurred": 0,
    "runkeywordifalltestspassed": 0, "runkeywordifanytestsfailed": 0,
    "runkeywordandexpecterror": 1, "runkeywordandreturnif": 1, "runkeywordunless": 1,
    "repeatkeyword": 1, "waituntilkeywordsucceeds": 2,
}


def key(name):
    return normalize(name, ignore="_")


def shown(path):
    return os.path.relpath(path, ROOT)


class Keyword:
    def __init__(self, name, path, first, last, label, private=False):
        self.name, self.path, self.first, self.last, self.label = name, path, first, last, label
        self.private = private
        try:
            self.embedded = EmbeddedArguments.from_name(name)
        except Exception:  # an invalid pattern: Robot reports it and drops the keyword
            self.embedded = None

    def matches(self, name):
        return self.embedded.matches(name) if self.embedded else key(self.name) == key(name)

    @property
    def standard(self):
        return self.path is None or self.path.startswith(STANDARD + os.sep)


class Owner:
    """The keywords of one resource, suite or library."""

    def __init__(self, name, keywords):
        self.name, self.keywords = name, keywords
        self.normal = collections.defaultdict(list)
        for keyword in keywords:
            if not keyword.embedded:
                self.normal[key(keyword.name)].append(keyword)
        self.embedded = [keyword for keyword in keywords if keyword.embedded]
        self.found = {}

    def find(self, name):
        if name not in self.found:
            normal = self.normal.get(key(name))
            self.found[name] = normal[-1:] if normal else [
                keyword for keyword in self.embedded if keyword.matches(name)]
        return self.found[name]


# ---- Python libraries

@functools.cache
def python(path):
    try:
        with open(path, "rb") as source:
            return ast.parse(source.read())
    except (SyntaxError, ValueError):
        return ast.Module([], [])


def statements(body):
    for node in body:
        if isinstance(node, (ast.If, ast.Try, ast.With)):
            yield from statements(node.body)
            yield from statements(getattr(node, "orelse", []))
            for handler in getattr(node, "handlers", []):
                yield from statements(handler.body)
        else:
            yield node


def module_file(name, folders):
    for folder in folders:
        base = os.path.join(folder, *name.split("."))
        for path in (base + ".py", os.path.join(base, "__init__.py")):
            if os.path.isfile(path):
                return path
    return None


def imported(path, name):
    """The file and original name behind a name that a module imports."""
    for node in statements(python(path).body):
        if isinstance(node, ast.ImportFrom):
            for alias in node.names:
                if name in (alias.asname, alias.name) or alias.name == "*":
                    folder = os.path.dirname(path)
                    for _ in range(max(node.level - 1, 0)):
                        folder = os.path.dirname(folder)
                    folders = [folder] if node.level else [folder, *SEARCH]
                    source = module_file(node.module or "__init__", folders)
                    original = name if alias.name == "*" else alias.name
                    if source and source != path and (alias.name != "*" or defined(source, original)):
                        return source, original
    return None


def defined(path, name):
    return any(getattr(node, "name", None) == name for node in statements(python(path).body))


def class_node(path, name, depth=0):
    for node in statements(python(path).body):
        if isinstance(node, ast.ClassDef) and node.name == name:
            return path, node
    origin = imported(path, name) if depth < 9 else None
    return class_node(*origin, depth + 1) if origin else None


def decorators(node):
    for decorator in node.decorator_list:
        call = decorator if isinstance(decorator, ast.Call) else None
        target = call.func if call else decorator
        yield getattr(target, "attr", getattr(target, "id", "")), call


def constant(call, argument, position):
    if call:
        for word in call.keywords:
            if word.arg == argument and isinstance(word.value, ast.Constant):
                return word.value.value
        if position is not None and len(call.args) > position and isinstance(call.args[position], ast.Constant):
            return call.args[position].value
    return None


def function_keyword(path, node, automatic):
    explicit, name = False, None
    for decorator, call in decorators(node):
        if decorator == "not_keyword" or decorator in ("property", "cached_property"):
            return None
        if decorator == "keyword":
            explicit, name = True, constant(call, "name", 0)
    if not explicit and (not automatic or node.name.startswith("_")):
        return None
    first = min([node.lineno] + [item.lineno for item in node.decorator_list])
    return Keyword(name or node.name, path, first, node.lineno, node.name)


def class_keywords(path, node, seen=()):
    """Keywords by attribute name, whether plain methods count, and whether names are made at run time."""
    automatic, dynamic, members = True, False, {}
    bases = []
    for base in node.bases:
        name = getattr(base, "attr", getattr(base, "id", ""))
        if name in ("DynamicCore", "HybridCore"):
            dynamic = True
        found = class_node(path, name)
        if found and (found[0], found[1].name) not in seen:
            bases.append(found)
    for source, base in reversed(bases):
        members.update(class_members(source, base, (*seen, (path, node.name))))
    members.update(class_members(path, node, (*seen, (path, node.name)), own=True))
    for decorator, call in decorators(node):
        if decorator == "library":
            automatic = bool(constant(call, "auto_keywords", None))
    for item in node.body:
        if isinstance(item, ast.Assign) and any(getattr(t, "id", "") == "ROBOT_AUTO_KEYWORDS" for t in item.targets):
            automatic = bool(getattr(item.value, "value", True))
    dynamic = dynamic or "get_keyword_names" in members or "getKeywordNames" in members
    keywords = [function_keyword(source, item, automatic) for source, item in members.values()]
    return [keyword for keyword in keywords if keyword], dynamic


def class_members(path, node, seen, own=False):
    members = {}
    if not own:
        for base in reversed(node.bases):
            found = class_node(path, getattr(base, "attr", getattr(base, "id", "")))
            if found and (found[0], found[1].name) not in seen:
                members.update(class_members(*found, (*seen, (path, node.name))))
    for item in statements(node.body):
        if isinstance(item, (ast.FunctionDef, ast.AsyncFunctionDef)):
            members[item.name] = (path, item)
    return members


@functools.cache
def library_code(path, wanted):
    """Keywords of a Python file as a library, and whether names are made at run time."""
    found = class_node(path, wanted)
    if not found:
        marked = [node for node in statements(python(path).body) if isinstance(node, ast.ClassDef)
                  and any(name == "library" for name, _ in decorators(node))]
        found = (path, marked[0]) if len(marked) == 1 else None
    if found:
        return class_keywords(*found)
    keywords, exported, automatic = {}, None, True
    for node in statements(python(path).body):
        if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)):
            keywords[node.name] = (path, node)
        elif isinstance(node, ast.ImportFrom):
            for alias in node.names:
                name = alias.asname or alias.name
                origin = imported(path, name)
                if alias.name == "*" and node.module:
                    source = module_file(node.module, [os.path.dirname(path), *SEARCH])
                    for item in statements(python(source).body) if source else []:
                        if isinstance(item, ast.FunctionDef):
                            keywords[item.name] = (source, item)
                elif origin:
                    for item in statements(python(origin[0]).body):
                        if isinstance(item, ast.FunctionDef) and item.name == origin[1]:
                            keywords[name] = (origin[0], item)
        elif isinstance(node, ast.Assign):
            names = [getattr(target, "id", "") for target in node.targets]
            if "__all__" in names and isinstance(node.value, (ast.List, ast.Tuple)):
                exported = [getattr(item, "value", None) for item in node.value.elts]
            if "ROBOT_AUTO_KEYWORDS" in names:
                automatic = bool(getattr(node.value, "value", True))
    made = [function_keyword(source, node, automatic) for name, (source, node) in keywords.items()
            if exported is None or name in exported]
    return [keyword for keyword in made if keyword], False


# ---- Suites and resources

class Source:
    def __init__(self, path):
        self.path = path
        self.model = get_model(path, curdir=os.path.dirname(path).replace("\\", "\\\\"))
        self.calls, self.imports, self.keywords, self.variables = [], [], [], {}
        self.tests, self.names, self.applied = [], [], 0
        languages = Languages(tuple(self.model.languages or ()))
        self.prefixes = languages.bdd_prefix_regexp
        for section in self.model.sections:
            for node in section.body:
                self.read(type(section).__name__, node)
        self.owner = Owner(os.path.splitext(os.path.basename(path))[0], self.keywords)

    def read(self, section, node):
        kind = type(node).__name__
        if kind in ("ResourceImport", "LibraryImport", "VariablesImport"):
            self.imports.append((kind[:-6].lower(), node.lineno, node.name, getattr(node, "alias", None)))
        elif kind in SETTINGS:
            self.setting(node, "", 1)
            self.test_settings = getattr(self, "test_settings", set()) | {kind}
        elif kind == "Variable" and node.name:
            self.names.append(("variable", node.lineno, node.name))
            if node.name.startswith("$") and len(node.value) == 1:
                self.variables.setdefault(key(node.name.rstrip("= ")[2:-1]), node.value[0])
        elif kind in ("Keyword", "TestCase"):
            task = kind == "TestCase" and node_section_is_task(self.model, node)
            label = "keyword" if kind == "Keyword" else "task" if task else "test"
            self.names.append((label, node.lineno, node.name))
            if kind == "Keyword":
                tags = [value.lower() for item in node.body if type(item).__name__ == "Tags" for value in item.values]
                self.keywords.append(Keyword(node.name, self.path, node.lineno, node.lineno, node.name,
                                             "robot:private" in tags))
            else:
                self.tests.append((node.lineno, node.name, {type(item).__name__ for item in node.body}))
            for item in ast.walk(node):
                name = type(item).__name__
                if name in SETTINGS:
                    self.setting(item, node.name, node.lineno)
                elif name == "KeywordCall" and item.get_token(Token.KEYWORD):
                    self.call("step", [item.get_token(Token.KEYWORD), *item.get_tokens(Token.ARGUMENT)],
                              node.name, node.lineno)

    def setting(self, node, owner, owner_line):
        name = node.get_token(Token.NAME)
        if name and name.value and name.value.upper() != "NONE":
            self.call(SETTINGS[type(node).__name__], [name, *node.get_tokens(Token.ARGUMENT)], owner, owner_line)

    def call(self, form, tokens, owner, owner_line):
        self.calls.append((form, tokens[0].lineno, tokens[0].value, owner, owner_line,
                           [(token.value, token.lineno) for token in tokens[1:]]))


def node_section_is_task(model, node):
    for section in model.sections:
        if any(item is node for item in section.body):
            return bool(getattr(section.header, "name", "") and "task" in section.header.name.lower())
    return False


def inner(name, arguments):
    """Keywords that a keyword of BuiltIn gets as arguments: (text, line, arguments)."""
    name = key(name.split(".", 1)[1] if name.lower().startswith("builtin.") else name)
    if name == "runkeywords":
        if any(text == "AND" for text, _ in arguments):
            part = []
            for item in [*arguments, ("AND", 0)]:
                if item[0] == "AND":
                    if part:
                        yield (*part[0], part[1:])
                    part = []
                else:
                    part.append(item)
        else:
            for text, line in arguments:
                yield text, line, []
    elif name == "runkeywordif":
        rest, skip = arguments, 1
        while rest:
            end = next((at for at, (text, _) in enumerate(rest) if at and text in ("ELSE", "ELSE IF")), len(rest))
            part = rest[skip:end]
            if part:
                yield (*part[0], part[1:])
            if end == len(rest):
                break
            skip = 2 if rest[end][0] == "ELSE IF" else 1
            rest = rest[end:]
    elif name in RUNNERS and len(arguments) > RUNNERS[name]:
        at = RUNNERS[name]
        end = len(arguments)
        yield (*arguments[at], arguments[at + 1:end])


sources = {}
for folder, folders, names in os.walk(ROOT):
    folders[:] = sorted(name for name in folders if name not in (".git", "node_modules"))
    for name in sorted(names):
        if name.lower().endswith((".robot", ".resource")):
            path = os.path.join(folder, name)
            sources[path] = Source(path)


def substitute(text, variables, depth=0):
    """Replaces variables with one known value; None if one is not known."""
    found = search_variable(text, identifiers="$%", ignore_errors=True)
    if not found:
        return text
    name = key(found.base or "")
    fixed = {"/": "/", "execdir": ROOT, "space": " ", "empty": ""}
    value = fixed.get(name) if found.identifier == "$" else None
    if value is None and found.identifier == "$" and depth < 9 and name in variables:
        value = substitute(variables[name], variables, depth + 1)
    rest = substitute(found.after, variables, depth)
    return None if value is None or rest is None else found.before + value + rest


def find_file(name, folder):
    for base in [folder, *SEARCH]:
        path = os.path.normpath(os.path.join(base, name))
        if os.path.isfile(path):
            return path
        if os.path.isfile(os.path.join(path, "__init__.py")):
            return os.path.join(path, "__init__.py")
    return None


def library(name, alias, folder):
    """The owner of a library import, its file, and whether all its names are known."""
    if name.lower().endswith((".py", "/")):
        path = find_file(name, folder)
        title = os.path.splitext(os.path.basename(name.rstrip("/")))[0]
        wanted = title
    else:
        standard = name in robot.libraries.STDLIBS or name == "Reserved"
        path = module_file(name, [STANDARD] if standard else SEARCH)
        title, wanted = name, name.rsplit(".", 1)[-1]
        if not path and "." in name:
            path = module_file(name.rsplit(".", 1)[0], SEARCH)
    if not path:
        return Owner(alias or title, []), None, False
    keywords, dynamic = library_code(path, wanted)
    return Owner(alias or title, keywords), path, not dynamic


imports = set()


class Namespace:
    def __init__(self, path):
        self.suite = sources[path]
        self.resources, self.libraries, self.whole = {}, {}, True
        self.variables = dict(self.suite.variables)
        self.memory = {}
        for name in DEFAULT:
            self.libraries[name] = library(name, None, STANDARD)[0]
        self.include(self.suite)

    def include(self, source):
        folder = os.path.dirname(source.path)
        for kind, line, spec, alias in source.imports:
            name = substitute(spec or "", self.variables)
            target = None
            if name is None:
                self.whole = False
            elif kind == "resource":
                target = find_file(name, folder)
                if target is None:
                    self.whole = False
                elif target not in self.resources and target != self.suite.path and target in sources:
                    self.resources[target] = sources[target]
                    for variable, value in sources[target].variables.items():
                        self.variables.setdefault(variable, value)
                    self.include(sources[target])
            elif kind == "library":
                owner, target, whole = library(name, alias, folder)
                self.whole = self.whole and whole
                self.libraries.setdefault(owner.name, owner)
            elif kind == "variables":
                target = find_file(name, folder)
            state = "external" if target is None or not target.startswith(ROOT + os.sep) else shown(target)
            imports.add((kind, shown(source.path), line, spec, "unknown" if name is None else state))

    def resolve(self, name, caller, prefixes):
        """The keywords that a name can mean here: none, one, or several that Robot rejects."""
        if (name, caller) not in self.memory:
            self.memory[name, caller] = self.search(name, caller, prefixes)
        return self.memory[name, caller]

    def search(self, name, caller, prefixes):
        prefix = prefixes.match(name)
        if prefix:
            found = self.search_plain(name[prefix.end():], caller)
            if found:
                return found
        return self.search_plain(name, caller)

    def search_plain(self, name, caller):
        found = best(self.suite.owner.find(name))
        if found or not name:
            return found
        if "." in name:
            owners = [*self.libraries.values(), *(source.owner for source in self.resources.values())]
            for at in (at for at, letter in enumerate(name) if letter == "."):
                found = [keyword for owner in owners if key(owner.name) == key(name[:at])
                         for keyword in owner.find(name[at + 1:])]
                if found:
                    return best(found)
        found = [keyword for source in self.resources.values() for keyword in source.owner.find(name)]
        if len(found) > 1:
            found = ([keyword for keyword in found if caller and keyword.path == caller]
                     or [keyword for keyword in found if not keyword.private] or found)
        if found:
            return best(found)
        found = best([keyword for owner in self.libraries.values() for keyword in owner.find(name)])
        if len(found) == 2 and found[0].standard != found[1].standard:
            found = [keyword for keyword in found if not keyword.standard]
        return found


def best(found):
    if len(found) < 2:
        return found
    normal = [keyword for keyword in found if not keyword.embedded]
    if normal:
        return normal

    def better(one, other):
        return other.matches(one.name) and not one.matches(other.name)

    return [one for one in found if not any(
        other is not one and better(other, one) and not better(one, other) for other in found)] or found


suites = [path for path, source in sources.items()
          if source.tests or os.path.basename(path).lower().startswith("__init__.")]
spaces = {path: Namespace(path) for path in suites}
users = collections.defaultdict(list)
for path, space in spaces.items():
    users[path].append(space)
    for resource in space.resources:
        users[resource].append(space)
for path in sources:
    if not users[path]:
        users[path].append(Namespace(path))

calls, sites = set(), []


def visit(source, form, line, text, owner, owner_line, arguments):
    targets, states = {}, set()
    for space in users[source.path]:
        caller = source.path if owner and not source.tests else None
        found = space.resolve(text, caller, source.prefixes)
        if len({(item.path, item.first) for item in found}) > 1:
            states.add("ambiguous")
        elif found:
            states.add("standard" if found[0].standard else "tree")
        elif "${" in text or "@{" in text or "%{" in text:
            states.add("dynamic")
        else:
            states.add("unresolved" if space.whole else "foreign")
        for item in found:
            if not item.standard:
                targets[shown(item.path), item.first, item.last, item.label] = item
    state = "+".join(sorted(states))
    sites.append((form, shown(source.path), line, owner_line, owner or "-", state, text,
                  ";".join(f"{path}:{last}:{label}" for path, _, last, label in sorted(targets))))
    if "ambiguous" not in states:
        for path, first, last, label in targets:
            calls.add((form.replace(" ", "-"), shown(source.path), line, path, first, last, label))
    if "standard" in state:
        for name, at, rest in inner(text, arguments):
            visit(source, "argument", at, name, owner, owner_line, rest)


def write(kind, rows):
    with open(f"{PREFIX}.{kind}.tsv", "w", encoding="utf-8") as out:
        for row in rows:
            out.write("\t".join(re.sub(r"[\t\n]", " ", str(field)) for field in row) + "\n")


for source in sources.values():
    for form, line, text, owner, owner_line, arguments in source.calls:
        visit(source, form, line, text, owner, owner_line, arguments)
write("calls", sorted(calls))
write("methods", [])
write("sites", sites)
write("names", [(kind, shown(path), line, name) for path, source in sources.items() for kind, line, name in source.names])
write("imports", sorted(imports))
print(f"sources {len(sources)}, suites {len(suites)}, calls {len(sites)}", file=sys.stderr)
