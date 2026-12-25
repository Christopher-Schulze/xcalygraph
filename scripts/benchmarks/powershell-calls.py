"""Relations of PowerShell sources by the syntax trees of PowerShell's own parser.

Usage: powershell-calls.py ROOT CALLS METHODS [SITES [NAMES]]
  Runs powershell-syntax.ps1 beside this script with $PWSH (default: pwsh); no source is executed.
  CALLS: form, source, line, target, first line, last line, name, proof. METHODS: the methods that
  override another one, as score-call-oracle.py reads them. SITES: every place that names a
  declaration of the tree without a proven target, with the reason. NAMES: every declaration.
Forms: command, method, new, type, inherit, import, export (manifest), mock (name given to Pester
  or Get-Command), property.
Proofs, strongest first: scope (enclosing function or block), file, dot (dot-sourced file), module
  (files that one module file dot-sources), import (Import-Module, using module), type (receiver
  with a stated type), package (the only declaration below the folder of the nearest manifest, as a
  build merges it), unique (the only declaration of the tree). The last two are inferred.
"""

import collections
import fnmatch
import json
import os
import re
import subprocess
import sys

sys.setrecursionlimit(20000)
ROOT = os.path.realpath(sys.argv[1])
WEAK = ("package", "unique")
# Script blocks that run in the scope around them.
INLINE = {"beforeall", "beforeeach", "beforediscovery", "foreach-object", "where-object", "foreach", "where", "%", "?"}
TEST = re.compile(r"\.tests\.ps1$", re.IGNORECASE)
PESTER = {"describe", "context", "it", "beforeall", "beforeeach", "afterall", "aftereach", "beforediscovery",
          "mock", "should", "inmodulescope", "assert-mockcalled", "assert-verifiablemock", "invoke-pester",
          "set-itresult", "add-shouldoperator", "new-pesterconfiguration", "get-shouldoperator"}
Place = collections.namedtuple("Place", "path first last name")


class Scope:
    def __init__(self, parent, kind, file, owner=None):
        self.parent, self.kind, self.file, self.owner = parent, kind, file, owner
        self.functions = collections.defaultdict(list)
        self.aliases, self.values, self.typed = {}, collections.defaultdict(list), {}
        self.dots, self.imports, self.inside = [], [], []


class File:
    def __init__(self, path, tree, text):
        self.path, self.tree, self.text = path, tree, text
        self.top = Scope(None, "file", self)
        self.sites = []


class Class:
    def __init__(self, file, node):
        self.file, self.node, self.name = file, node, node["Name"]
        self.kind = "enum" if node.get("IsEnum") else "interface" if node.get("IsInterface") else "class"
        self.bases = [base["TypeName"] for base in node.get("BaseTypes", [])]
        self.members = node.get("Members", [])
        self.place = Place(file.path, node["l"], node["e"], self.name)


def children(node):
    for value in node.values():
        if isinstance(value, dict):
            yield value
        elif isinstance(value, list):
            for item in value:
                yield from (part for part in (item if isinstance(item, list) else [item]) if isinstance(part, dict))


def word(node):
    """The text of a constant string, else None."""
    if node and node["k"] == "StringConstantExpression":
        return node.get("Value", "")
    if node and node["k"] == "ParenExpression":
        return word(node.get("Pipeline"))
    if node and node["k"] == "Pipeline" and len(node.get("PipelineElements", [])) == 1:
        return word(node["PipelineElements"][0].get("Expression"))
    return None


def words(node):
    """The constant strings of a list."""
    if not node:
        return []
    if word(node) is not None:
        return [word(node)]
    if node["k"] == "ArrayLiteral":
        return [text for item in node["Elements"] for text in words(item)]
    if node["k"] in ("ArrayExpression", "ParenExpression", "Pipeline", "StatementBlock", "CommandExpression", "SubExpression"):
        return [text for child in children(node) for text in words(child)]
    return []


def arguments(command):
    """(named, positional) arguments; a switch keeps the next value as positional too."""
    named, positional, pending = {}, [], None
    for element in command.get("CommandElements", [])[1:]:
        if element["k"] == "CommandParameter":
            pending = element["ParameterName"].casefold()
            named[pending] = element.get("Argument")
            if element.get("Argument"):
                pending = None
        elif pending and pending not in SWITCHES:
            named[pending], pending = element, None
        else:
            positional.append(element)
            pending = None
    return named, positional


SWITCHES = {"force", "passthru", "recurse", "parent", "leaf", "global", "disablenamechecking", "verbose", "resolve",
            "file", "directory", "noelement", "asstring", "all", "raw"}


def option(named, *names):
    """The argument of a parameter, by its name or an unambiguous beginning of it."""
    for given, value in named.items():
        if value and any(name.startswith(given) for name in names):
            return value
    return None


def command_name(node):
    elements = node.get("CommandElements", [])
    return word(elements[0]) if elements else None


def type_names(text):
    return [name for name in re.split(r"[\[\],\s]+", text) if name]


def element_type(text):
    if not text:
        return None
    if text.endswith("[]"):
        return text[:-2]
    held = re.fullmatch(r"(?:System\.)?(?:Collections\.Generic\.)?(?:List|IList|HashSet|Queue|Stack|IEnumerable)\[(.+)\]", text, re.I)
    return held[1] if held else text


class Project:
    def __init__(self, lines):
        self.commands = {name.casefold() for name in json.loads(next(lines))["commands"]} | PESTER
        self.files, self.classes, self.names, self.rows, self.open = {}, collections.defaultdict(list), [], set(), set()
        self.broken, self.active = [], set()
        for line in lines:
            entry = json.loads(line)
            with open(os.path.join(ROOT, entry["path"]), "rb") as source:
                raw = source.read()
            text = raw.decode("utf-16" if raw[:2] in (b"\xff\xfe", b"\xfe\xff") else "utf-8-sig", errors="replace")
            self.files[entry["path"].casefold()] = File(entry["path"], entry["tree"], text)
            if entry["errors"]:
                self.broken.append((entry["path"], entry["errors"]))
        self.modules, self.manifests = collections.defaultdict(list), {}
        for file in self.files.values():
            if file.path.lower().endswith(".psd1"):
                self.manifest(file)
        for file in self.files.values():
            if not file.path.lower().endswith(".psd1"):
                self.visit(file.tree, file.top, None)
        for file in self.files.values():
            self.link(file)
        self.sessions = collections.defaultdict(list)
        for file in self.files.values():
            for member in self.closure(file):
                if member is not file:
                    self.sessions[member.path].append(file)
        self.functions = collections.defaultdict(list)
        for file in self.files.values():
            for name, places in file.top.functions.items():
                self.functions[name] += places
        self.every = collections.defaultdict(list)
        for kind, place in self.names:
            if kind in ("function", "filter"):
                self.every[place.name.casefold()].append(place)

    # Declarations and scopes.

    def manifest(self, file):
        table = next((node for node in every(file.tree) if node["k"] == "Hashtable"), None)
        keys = {}
        for pair in (table or {}).get("KeyValuePairs", []):
            if len(pair) == 2 and word(pair[0]):
                keys[word(pair[0]).casefold()] = pair[1]
        if {"moduleversion", "rootmodule", "guid"} & keys.keys():
            self.manifests[file.path] = keys
            file.keys = keys

    def visit(self, node, scope, command):
        kind, file = node["k"], scope.file
        if kind == "FunctionDefinition":
            name = node["Name"]
            holder = scope
            if ":" in name:
                qualifier, name = name.split(":", 1)
                holder = file.top if qualifier.casefold() in ("script", "global") else scope
            place = Place(file.path, node["l"], node["e"], name)
            holder.functions[name.casefold()].append(place)
            self.names.append(("filter" if node.get("IsFilter") else "function", place))
            inner = Scope(scope, "function", file, place)
            for parameter in node.get("Parameters", []):
                self.parameter(parameter, inner)
            block = node["Body"].get("ParamBlock") or {}
            for attribute in block.get("Attributes", []):
                if attribute.get("TypeName", "").casefold() == "alias":
                    for argument in attribute.get("PositionalArguments", []):
                        for alias in words(argument):
                            holder.aliases[alias.casefold()] = name
            for child in children(node):
                self.visit(child, inner, None)
            return
        if kind == "TypeDefinition":
            found = Class(file, node)
            self.classes[found.name.casefold()].append(found)
            self.names.append((found.kind, found.place))
            for base in node.get("BaseTypes", []):
                file.sites.append(("inherit", base, scope))
            holder = Scope(scope, "class", file, found)
            for member in found.members:
                if member["k"] == "PropertyMember":
                    self.names.append(("value" if found.kind == "enum" else "property",
                                       Place(file.path, member["l"], member["e"], member["Name"])))
                    for child in children(member):
                        self.visit(child, holder, None)
                    continue
                self.names.append(("method", Place(file.path, member["l"], member["e"], member["Name"])))
                inner = Scope(holder, "method", file, found)
                for parameter in member.get("Parameters", []):
                    self.parameter(parameter, inner)
                for child in children(member):
                    self.visit(child, inner, None)
            return
        if kind == "ConfigurationDefinition":
            name = word(node.get("InstanceName")) or "?"
            place = Place(file.path, node["l"], node["e"], name)
            self.names.append(("configuration", place))
            scope.functions[name.casefold()].append(place)
        if kind == "ParamBlock":
            for parameter in node.get("Parameters", []):
                self.parameter(parameter, scope)
        if kind == "AssignmentStatement":
            left, stated = node["Left"], None
            while left["k"] in ("ConvertExpression", "AttributedExpression"):
                stated = stated or (left.get("Type") or left["Attribute"]).get("TypeName")
                left = left["Child"]
            if left["k"] == "VariableExpression":
                name, holder = self.variable(left["VariablePath"], scope)
                if stated:
                    holder.typed[name] = stated
                holder.values[name].append(("value", node["Right"], scope))
        if kind == "ForEachStatement":
            name, holder = self.variable(node["Variable"]["VariablePath"], scope)
            holder.values[name].append(("element", node["Condition"], scope))
        if kind == "Pipeline":
            before = None
            for element in node.get("PipelineElements", []):
                self.visit(element, scope, before)
                before = {"k": "Pipeline", "PipelineElements": (before or {}).get("PipelineElements", []) + [element]}
            return
        if kind == "Command":
            self.command(node, scope, command)
            return
        if kind == "UsingStatement":
            if node.get("UsingStatementKind") == "Module":
                scope.imports.append((node.get("Name"), node["l"], scope))
        elif kind == "ScriptBlockExpression":
            scope = Scope(scope, "block", file)
        elif kind == "InvokeMemberExpression":
            file.sites.append(("method", node, scope))
        elif kind == "MemberExpression":
            file.sites.append(("property", node, scope))
        if kind in ("TypeConstraint", "TypeExpression", "Attribute"):
            file.sites.append(("type", node, scope))
        for child in children(node):
            self.visit(child, scope, None)

    def command(self, node, scope, upstream):
        name = command_name(node)
        lowered = (name or "").casefold()
        operator = node.get("InvocationOperator")
        elements = node.get("CommandElements", [])
        if operator == "Dot":
            scope.dots.append((elements[0], node["l"], scope))
        elif name is None:
            if operator == "Ampersand":
                scope.file.sites.append(("run", node, scope))
        else:
            scope.file.sites.append(("command", node, scope))
        named, positional = arguments(node)
        if lowered in ("import-module", "ipmo"):
            target = option(named, "name") or (positional[0] if positional else upstream)
            if target:
                scope.imports.append((target, node["l"], scope))
        elif lowered in ("set-alias", "new-alias", "sal", "nal"):
            rest = list(positional)
            alias = word(option(named, "name") or (rest.pop(0) if rest else None))
            target = word(option(named, "value") or (rest.pop(0) if rest else None))
            if alias and target:
                scope.aliases[alias.casefold()] = target
        elif lowered == "inmodulescope":
            target = option(named, "modulename") or (positional[0] if positional else None)
            if target:
                scope.file.sites.append(("module", target, scope))
        for index, element in enumerate(elements):
            if element["k"] == "ScriptBlockExpression":
                inner = scope if lowered in INLINE or (index == 0 and operator == "Dot") else Scope(scope, "block", scope.file)
                if lowered == "inmodulescope" and target:
                    inner.inside.append(target)
                if upstream and inner is scope:
                    scope.values["_"].append(("element", upstream, scope))
                for child in children(element):
                    self.visit(child, inner, None)
            elif index or name is None:
                self.visit(element, scope, None)

    def parameter(self, node, scope):
        name = node["Name"]["VariablePath"].casefold()
        for attribute in node.get("Attributes", []):
            if attribute["k"] == "TypeConstraint":
                scope.typed.setdefault(name, attribute["TypeName"])
        scope.values.setdefault(name, []).append(("parameter", node.get("DefaultValue"), scope))

    @staticmethod
    def variable(path, scope):
        qualifier, _, name = path.casefold().rpartition(":")
        return name, scope.file.top if qualifier in ("script", "global") else scope

    # Paths, dot-sourcing, modules.

    def link(self, file):
        for scope in scopes(file):
            for target, line, at in scope.dots:
                found = self.paths(target, at)
                if found is None:
                    self.open.add(("dynamic", file.path, line, file.text[target["o"]:target["p"]].split("\n")[0], "dot-source"))
                scope.sourced = getattr(scope, "sourced", [])
                for path in found or []:
                    hit = self.file(path, file)
                    if hit and hit is not file:
                        scope.sourced.append(hit)
                        self.row("import", file.path, line, whole(hit), "dot")
            scope.brought = []
            for target, line, at in scope.imports:
                literal = target if isinstance(target, str) else word(target)
                for path in [literal] if literal else self.paths(target, at) or []:
                    hit = self.module(path, file)
                    if hit:
                        scope.brought.append(hit)
                        self.row("import", file.path, line, whole(hit), "import")
                if not literal and not scope.brought:
                    self.open.add(("dynamic", file.path, line, file.text[target.get("o", 0):target.get("p", 0)].split("\n")[0], "import"))
        keys = getattr(file, "keys", None)
        for text in words((keys or {}).get("requiredmodules")):
            hit = self.module(text, file)
            if hit and hit is not file:
                file.top.brought.append(hit)
                self.row("import", file.path, keys["requiredmodules"]["l"], whole(hit), "import")
        file.parts = []
        for key in ("rootmodule", "moduletoprocess", "nestedmodules", "scriptstoprocess"):
            for text in words((keys or {}).get(key)):
                hit = self.file(text, file) or self.file(text + ".psm1", file)
                if hit and hit is not file:
                    file.parts.append(hit)
                    line = next((node["l"] for node in every(keys[key]) if word(node) == text), keys[key]["l"])
                    self.row("import", file.path, line, whole(hit), "import")

    def file(self, path, origin):
        path = path.replace("\\", "/")
        bases = [""] if path.startswith("/") else [os.path.join(ROOT, os.path.dirname(origin.path)), ROOT]
        for base in bases:
            full = os.path.normpath(os.path.join(base, path))
            hit = self.files.get(os.path.relpath(full, ROOT).casefold())
            if hit:
                return hit
        return None

    def module(self, path, origin):
        """The manifest or module file of a name or path."""
        path = path.replace("\\", "/").rstrip("/")
        leaf = path.rsplit("/", 1)[-1]
        for ending in ("", ".psd1", ".psm1", f"/{leaf}.psd1", f"/{leaf}.psm1"):
            hit = self.file(path + ending, origin)
            if hit and ("/" in path or ending.endswith(leaf + ".psd1") or "." in leaf):
                return hit
        if "/" in path:
            return None
        named = [file for file in self.files.values() if os.path.basename(file.path).casefold() in (f"{leaf}.psd1".casefold(), f"{leaf}.psm1".casefold())]
        folders = {os.path.dirname(file.path) for file in named}
        return min(named, key=lambda file: file.path) if len(folders) == 1 else None

    def closure(self, file, seen=None):
        """The file and all that it dot-sources at its top, or loads as the parts of a manifest."""
        seen = {} if seen is None else seen
        if file.path not in seen:
            seen[file.path] = file
            for other in getattr(file.top, "sourced", []) + file.parts:
                self.closure(other, seen)
        return list(seen.values())

    def paths(self, node, scope, depth=0):
        """The texts that an expression can give, as paths; None if they are not constant."""
        if node is None or depth > 40:
            return None
        file, kind = scope.file, node["k"]
        here = os.path.join(ROOT, file.path)
        again = lambda part: self.paths(part, scope, depth + 1)
        if kind == "StringConstantExpression":
            return [node.get("Value", "")]
        if kind == "ExpandableStringExpression":
            texts = [node.get("Value", "")]
            for nested in node.get("NestedExpressions", []):
                values, source = again(nested), file.text[nested["o"]:nested["p"]]
                if not values:
                    return None
                texts = [text.replace(source, value, 1) for text in texts for value in values]
            return texts
        if kind == "VariableExpression":
            name = node["VariablePath"].casefold()
            if name == "psscriptroot":
                return [os.path.dirname(here)]
            if name == "pscommandpath":
                return [here]
            name, holder = self.variable(node["VariablePath"], scope)
            while holder:
                if name in holder.values:
                    if (id(holder), name) in self.active:
                        return None
                    self.active.add((id(holder), name))
                    found = [self.paths(value, at, depth + 1) for _, value, at in holder.values[name] if value]
                    self.active.discard((id(holder), name))
                    known = [text for texts in found if texts for text in texts]
                    return list(dict.fromkeys(known)) or None
                holder = holder.parent
            return None
        if kind == "MemberExpression":
            source = file.text[node["o"]:node["p"]].casefold()
            if source.startswith("$myinvocation.mycommand."):
                return [here]
            values, member = again(node["Expression"]), (word(node["Member"]) or "").casefold()
            if member in ("fullname", "path", "providerpath", "pspath"):
                return values
            if member in ("directoryname", "directory", "parent", "psparentpath"):
                return values and [os.path.dirname(value) for value in values]
            if member == "name":
                return values and [os.path.basename(value) for value in values]
            return None
        if kind == "InvokeMemberExpression":
            member, given = (word(node["Member"]) or "").casefold(), node.get("Arguments", [])
            if node.get("Static") and node["Expression"].get("TypeName", "").casefold() in ("io.path", "system.io.path"):
                parts = [again(argument) for argument in given]
                return joined(parts) if member in ("combine", "join", "getfullpath") else None
            if member == "replace" and len(given) == 2 and None not in map(word, given):
                return [value.replace(word(given[0]), word(given[1])) for value in again(node["Expression"]) or []] or None
            return None
        if kind == "BinaryExpression":
            left = again(node["Left"])
            if node["Operator"] in ("Ireplace", "Creplace") and left:
                pair = words(node["Right"]) + [""]
                try:
                    return [re.sub(pair[0], pair[1], value, flags=re.IGNORECASE) for value in left]
                except re.error:
                    return None
            if node["Operator"] == "Plus":
                right = again(node["Right"])
                if left and right and all("/" in value for value in left + right):
                    return left + right
                return left and right and [a + b for a in left for b in right]
            return None
        if kind == "Pipeline":
            values = None
            for element in node.get("PipelineElements", []):
                if element["k"] == "CommandExpression":
                    values = again(element["Expression"])
                elif (command_name(element) or "").casefold() in ("where-object", "sort-object", "select-object", "where", "sort", "select", "?", "foreach-object", "%", "resolve-path", "convert-path", "get-item") and values:
                    pass
                else:
                    values = again(element)
            return values
        if kind == "Command":
            return self.path_command(node, scope, depth)
        if kind in ("ArrayLiteral", "ArrayExpression", "ParenExpression", "SubExpression", "StatementBlock", "ConvertExpression", "CommandExpression"):
            found = [again(child) for child in children(node) if child["k"] != "TypeConstraint"]
            return [text for texts in found if texts for text in texts] or None
        return None

    def path_command(self, node, scope, depth):
        name = (command_name(node) or "").casefold()
        named, positional = arguments(node)
        again = lambda part: self.paths(part, scope, depth + 1)
        if name == "join-path":
            first, second = option(named, "path"), option(named, "childpath")
            parts = [part for part in (first,) if part] + ([second] if first and second else [])
            if not first:
                parts = positional[:1] + ([second] if second else []) + positional[1:]
            elif not second:
                parts += positional
            return joined([again(part) for part in parts])
        if name in ("split-path", "resolve-path", "convert-path", "get-item", "rvpa", "gi"):
            values = again(option(named, "path", "literalpath") or (positional[0] if positional else None))
            if name != "split-path" or not values:
                return values
            return [(os.path.basename if "leaf" in named else os.path.dirname)(value.replace("\\", "/")) for value in values]
        if name in ("get-childitem", "gci", "ls", "dir"):
            values = again(option(named, "path", "literalpath") or (positional[0] if positional else None))
            wanted = words(option(named, "filter", "include")) or [word(part) for part in positional[1:2] if word(part)] or ["*"]
            found, folder = [], os.path.dirname(scope.file.path)
            for value in values or []:
                value = value.replace("\\", "/")
                value = os.path.relpath(os.path.normpath(os.path.join(ROOT, folder, value)), ROOT).casefold()
                for path, file in self.files.items():
                    parent, leaf = os.path.split(path)
                    below = parent == value or parent.startswith(value + "/") and "recurse" in named or value == "."  and "recurse" in named
                    if (below and any(fnmatch.fnmatch(leaf, pattern.casefold()) for pattern in wanted)
                            or "*" in value and fnmatch.fnmatch(path, value) and path.count("/") == value.count("/")):
                        found.append(os.path.join(ROOT, file.path))
            return found or None
        return None

    # Names.

    def package(self, path):
        folder = os.path.dirname(path)
        while True:
            if any(os.path.dirname(manifest) == folder for manifest in self.manifests):
                return folder
            if not folder:
                return None
            folder = os.path.dirname(folder)

    def exported(self, file, name):
        for part in self.closure(file):
            if part.top.functions.get(name):
                return part.top.functions[name]
            if name in part.top.aliases:
                return self.exported(file, part.top.aliases[name].casefold())
        return []

    def hidden(self, file, name):
        """True if a manifest or module file lists its functions by name and leaves this one out."""
        listed = [text.casefold() for text in words(getattr(file, "keys", {}).get("functionstoexport"))]
        for part in [] if listed else self.closure(file):
            for form, node, _ in part.sites:
                if form == "command" and command_name(node).casefold() == "export-modulemember":
                    named, positional = arguments(node)
                    stated = option(named, "function") or (positional[0] if positional else None)
                    if stated and not words(stated):
                        return False  # Computed when the module loads.
                    listed += [text.casefold() for text in words(stated)]
        return bool(listed) and not any(fnmatch.fnmatch(name, pattern) for pattern in listed)

    def given(self, file, name, inside=False):
        """(proof, places) of a name in a module: from its files, or from those that a build merges into it."""
        places = self.exported(file, name)
        if not inside and any(place.name.casefold() == name for place in places) and self.hidden(file, name):
            return None, []
        if places:
            return "import", places
        folder = self.package(file.path)
        near = [place for place in self.functions.get(name, []) if folder is not None and self.package(place.path) == folder
                and not TEST.search(place.path)]
        return ("package", near) if len(near) == 1 and os.path.dirname(file.path) == folder else (None, [])

    def function(self, name, scope, depth=0):
        """(proof, places) of a command name, or (None, reason)."""
        name = name.casefold()
        if depth > 5:
            return None, "alias loop"
        if "\\" in name:
            module, name = name.rsplit("\\", 1)
            hit = self.module(module, scope.file)
            proof, places = self.given(hit, name) if hit else (None, [])
            return (proof, places) if places else (None, "other module")
        at = scope
        while at:
            if name in at.aliases and at.aliases[name].casefold() != name:
                return self.function(at.aliases[name], scope, depth + 1)
            if at.functions.get(name):
                return ("file" if at.kind == "file" else "scope"), at.functions[name]
            for source in getattr(at, "sourced", []):
                places = self.exported(source, name)
                if places:
                    return "dot", places
            for target in at.inside + [None]:
                hit = target and self.module(word(target) or "", scope.file)
                proof, places = self.given(hit, name, inside=True) if hit else (None, [])
                if places:
                    return proof, places
            for hit in getattr(at, "brought", []):
                proof, places = self.given(hit, name)
                if places:
                    return proof, places
                if self.exported(hit, name):
                    return None, "not exported"
            at = at.parent
        for session in self.sessions[scope.file.path]:
            places = self.exported(session, name)
            if places:
                return "module", places
            for hit in session.top.brought:
                proof, places = self.given(hit, name)
                if places:
                    return proof, places
        candidates = [place for place in self.functions.get(name, []) if not TEST.search(place.path)]
        folder = self.package(scope.file.path)
        if folder is not None:
            near = [place for place in candidates if self.package(place.path) == folder]
            if len(near) == 1:
                return "package", near
        if name in self.commands:
            return None, "command of PowerShell or Pester"
        if len(candidates) == 1:
            return "unique", candidates
        if candidates:
            return None, "ambiguous"
        aliased = {file.path: file.top.aliases[name] for file in self.files.values() if name in file.top.aliases}
        if len(set(aliased.values())) == 1:
            proof, places = self.function(next(iter(aliased.values())), scope, depth + 1)
            return (("package" if proof == "package" else "unique"), places) if proof else (None, places)
        return None, "declared only in another function, block or test" if self.every.get(name) else "unknown"

    def type(self, name, scope):
        """(proof, classes) of a type name."""
        found = self.classes.get(name.casefold(), []) if name else []
        if not found:
            return None, []
        path = scope.file.path
        own = [one for one in found if one.file.path == path]
        if own:
            return "file", own
        together = {file.path for session in self.sessions[path] for file in self.closure(session)}
        together |= {file.path for file in self.closure(scope.file)}
        shared = [one for one in found if one.file.path in together]
        if shared:
            return "module", shared
        folder = self.package(path)
        near = [one for one in found if self.package(one.file.path) == folder]
        for proof, choice in (("package", near if folder is not None else []), ("unique", found)):
            if len(choice) == 1:
                return proof, choice
        return None, []

    def lineage(self, name, scope):
        """The class of a type name and its parents in the tree; the last item tells if all are known."""
        chain, proof = [], "type"
        while name:
            how, found = self.type(name, scope)
            if not found or found[0] in chain:
                return proof, chain, False
            proof = how if how in WEAK else proof
            chain.append(found[0])
            scope = found[0].file.top
            name = found[0].bases[0] if found[0].bases else None
        return proof, chain, True

    def member(self, name, member, scope, kinds):
        proof, chain, known = self.lineage(name, scope)
        for owner in chain:
            found = [node for node in owner.members if node["k"] == kinds and node["Name"].casefold() == member.casefold()]
            if found:
                return proof, owner, found
        return (None, None, "member of an outer type") if known or not chain else (None, None, "outer parent")

    def type_of(self, node, scope, depth=0):
        """The stated type of an expression, else None."""
        if node is None or depth > 40:
            return None
        kind = node["k"]
        again = lambda part: self.type_of(part, scope, depth + 1)
        if kind == "VariableExpression":
            name = node["VariablePath"].casefold()
            name, at = self.variable(node["VariablePath"], scope)
            if name == "this":
                while at and at.kind != "class":
                    at = at.parent
                return at.owner.name if at else None
            while at:
                if name in at.typed:
                    return at.typed[name]
                if name in at.values:
                    if (id(at), name) in self.active:
                        return None
                    self.active.add((id(at), name))
                    kinds = set()
                    for how, value, origin in at.values[name]:
                        found = self.type_of(value, origin, depth + 1)
                        kinds.add(element_type(found) if how == "element" else found)
                    self.active.discard((id(at), name))
                    kinds.discard("null")
                    return kinds.pop() if len(kinds) == 1 else None
                at = at.parent if at.kind != "method" else at.file.top if ":" in node["VariablePath"] else None
            return "null" if name == "null" else None
        if kind == "ConvertExpression":
            return node["Type"]["TypeName"]
        if kind == "IndexExpression":
            held = again(node["Target"])
            return element_type(held) if held and element_type(held) != held else None
        if kind == "MemberExpression":
            member = word(node["Member"])
            if node.get("Static"):
                owner = node["Expression"].get("TypeName")
            else:
                owner = again(node["Expression"])
            if not owner or not member:
                return None
            _, _, found = self.member(owner, member, scope, "PropertyMember")
            return (found[0].get("PropertyType") or {}).get("TypeName") if isinstance(found, list) else None
        if kind == "InvokeMemberExpression":
            member = word(node["Member"])
            owner = node["Expression"].get("TypeName") if node.get("Static") else again(node["Expression"])
            if node.get("Static") and (member or "").casefold() == "new":
                return owner
            if not owner or not member:
                return None
            _, _, found = self.member(owner, member, scope, "FunctionMember")
            return (found[0].get("ReturnType") or {}).get("TypeName") if isinstance(found, list) else None
        if kind == "Command" and (command_name(node) or "").casefold() == "new-object":
            named, positional = arguments(node)
            return word(option(named, "typename") or (positional[0] if positional else None))
        if kind in ("ParenExpression", "SubExpression", "StatementBlock", "CommandExpression", "Pipeline"):
            parts = list(children(node))
            return again(parts[0]) if len(parts) == 1 else None
        return None

    # Relations.

    def row(self, form, path, line, target, proof):
        self.rows.add((form, path, line, target.path, target.first, target.last, target.name, proof))

    def state(self, form, path, line, name, proof, places):
        if proof:
            for place in places:
                # A function that calls itself is no relation.
                if not (place.path == path and place.first <= line <= place.last and form in ("command", "method")):
                    self.row(form, path, line, place, proof)
        elif form != "command" or self.every.get(name.casefold().rsplit("\\", 1)[-1]):
            self.open.add(("open", path, line, name, places))

    def relate(self):
        for file in self.files.values():
            for form, node, scope in file.sites:
                if form == "command":
                    self.command_site(file, node, scope)
                elif form == "run":
                    for path in self.paths(node["CommandElements"][0], scope) or []:
                        hit = self.file(path, file)
                        if hit and hit is not file:
                            self.row("import", file.path, node["l"], whole(hit), "dot")
                elif form == "module":
                    hit = self.module(word(node) or "", file)
                    if hit:
                        self.row("import", file.path, node["l"], whole(hit), "import")
                elif form in ("type", "inherit"):
                    for name in type_names(node["TypeName"]):
                        proof, found = self.type(name, scope)
                        if name.casefold() in self.classes:
                            self.state(form, file.path, node["l"], name, proof, [one.place for one in found] if proof else "ambiguous type")
                elif form == "method":
                    self.method_site(file, node, scope)
                elif form == "property" and word(node["Member"]):
                    owner = node["Expression"].get("TypeName") if node.get("Static") else self.type_of(node["Expression"], scope)
                    proof, _, found = self.member(element_type(owner), word(node["Member"]), scope, "PropertyMember") if owner else (None, None, None)
                    if proof:
                        home = self.lineage(element_type(owner), scope)[1]
                        place = next(place for place in home if found[0] in place.members)
                        self.row("property", file.path, node["Member"]["l"], Place(place.file.path, found[0]["l"], found[0]["e"], found[0]["Name"]), proof)
            for key in ("functionstoexport", "aliasestoexport"):
                value = getattr(file, "keys", {}).get(key)
                for node in every(value or {}):
                    if node.get("k") == "StringConstantExpression" and "*" not in node.get("Value", "*"):
                        name = node["Value"].casefold()
                        places = self.exported(file, name)
                        proof = "module" if places else None
                        if not places:
                            near = [place for place in self.functions.get(name, []) if self.package(place.path) == os.path.dirname(file.path)]
                            proof, places = ("package", near) if len(near) == 1 else (None, [])
                        if proof:
                            self.state("export", file.path, node["l"], node["Value"], proof, places)

    def command_site(self, file, node, scope):
        name, line = command_name(node), node["CommandElements"][0]["l"]
        if re.search(r"[/\\][^/\\]*\.ps1$", name, re.I):
            hit = self.file(name, file)
            if hit and hit is not file:
                self.row("import", file.path, line, whole(hit), "dot")
            return
        proof, places = self.function(name, scope)
        self.state("command", file.path, line, name, proof, places)
        lowered = name.casefold()
        named, positional = arguments(node)
        if lowered == "new-object":
            made = word(option(named, "typename") or (positional[0] if positional else None))
            proof, found = self.type(made, scope)
            if proof:
                self.state("new", file.path, line, made, proof, [one.place for one in found])
        given = None
        if lowered in ("mock", "assert-mockcalled"):
            given = option(named, "commandname") or (positional[0] if positional else None)
        elif lowered in ("get-command", "gcm"):
            given = option(named, "name") or (positional[0] if positional else None)
        elif lowered == "should" and ("invoke" in named or "havecalled" in named):
            given = option(named, "commandname") or named.get("invoke") or named.get("havecalled") or (positional[0] if positional else None)
        for text in words(given):
            proof, places = self.function(text, scope)
            if proof:
                self.state("mock", file.path, given["l"], text, proof, places)

    def method_site(self, file, node, scope):
        member, line = word(node["Member"]), node["Member"]["l"]
        if not member or node["k"] != "InvokeMemberExpression":
            return
        owner = node["Expression"].get("TypeName") if node.get("Static") else self.type_of(node["Expression"], scope)
        given = len(node.get("Arguments", []))
        if node.get("Static") and member.casefold() == "new":
            proof, found = self.type(owner, scope)
            if proof:
                self.state("new", file.path, line, owner, proof, [one.place for one in found])
            elif owner.casefold() in self.classes:
                self.open.add(("open", file.path, line, owner, "ambiguous type"))
            return
        declared = any(entry["Name"].casefold() == member.casefold() for group in self.classes.values()
                       for one in group for entry in one.members if entry["k"] == "FunctionMember")
        if not declared:
            return
        if not owner:
            self.open.add(("open", file.path, line, member, "receiver without a stated type"))
            return
        proof, home, found = self.member(owner, member, scope, "FunctionMember")
        if not proof:
            self.open.add(("open", file.path, line, member, found))
            return
        same = [one for one in found if len(one.get("Parameters", [])) == given] or found
        if len(same) > 1:
            ranks = [self.fitting(node.get("Arguments", []), one.get("Parameters", []), scope) for one in same]
            same = [one for one, rank in zip(same, ranks) if rank == max(ranks)]
        self.state("method", file.path, line, member, proof, [Place(home.file.path, one["l"], one["e"], one["Name"]) for one in same])

    def fitting(self, given, parameters, scope):
        """How well stated arguments fit the parameters of an overload."""
        rank = 0
        for argument, parameter in zip(given, parameters):
            stated = "string" if argument["k"] in ("StringConstantExpression", "ExpandableStringExpression") else self.type_of(argument, scope)
            if argument["k"] == "MemberExpression" and argument.get("Static"):
                owner = argument["Expression"].get("TypeName", "")
                stated = owner if any(one.kind == "enum" for one in self.classes.get(owner.casefold(), [])) else stated
            wanted = next((one["TypeName"] for one in parameter.get("Attributes", []) if one["k"] == "TypeConstraint"), "object")
            if stated and wanted.casefold() != "object":
                line = {one.name.casefold() for one in self.lineage(stated, scope)[1]} | {stated.casefold()}
                rank += 2 if wanted.casefold() in line else -5
        return rank

    def overrides(self):
        for group in self.classes.values():
            for one in group:
                _, chain, _ = self.lineage(one.name, one.file.top)
                for node in one.members:
                    if node["k"] != "FunctionMember":
                        continue
                    over = [f"{parent.file.path}:{other['l']}:{other['e']}" for parent in chain[1:] for other in parent.members
                            if other["k"] == "FunctionMember" and other["Name"].casefold() == node["Name"].casefold()
                            and len(other.get("Parameters", [])) == len(node.get("Parameters", []))]
                    if over:
                        yield one.file.path, node["l"], node["e"], node["Name"], ";".join(over)


def whole(file):
    return Place(file.path, 1, file.text.count("\n") + 1, os.path.basename(file.path))


def joined(parts):
    texts = [""]
    for part in parts:
        if not part:
            return None
        texts = [text and text + "/" + value.replace("\\", "/").strip("/") or value.replace("\\", "/") for text in texts for value in part]
    return texts if parts else None


def every(node):
    if node:
        yield node
        for child in children(node):
            yield from every(child)


def scopes(file):
    seen = {id(file.top): file.top}
    for _, _, scope in file.sites:
        while scope:
            seen.setdefault(id(scope), scope)
            scope = scope.parent
    return list(seen.values())


def pester(project):
    """Describe, Context and It with their literal names."""
    for file in project.files.values():
        for form, node, _ in file.sites:
            name = form == "command" and command_name(node).casefold()
            if name in ("describe", "context", "it"):
                named, positional = arguments(node)
                title = word(option(named, "name") or next((part for part in positional if part["k"] != "ScriptBlockExpression"), None))
                yield name, Place(file.path, node["l"], node["e"], title or "?")


def write(path, rows):
    with open(path, "w", encoding="utf-8") as out:
        out.writelines("\t".join(str(value).replace("\t", " ").replace("\n", " ") for value in row) + "\n" for row in rows)


def main():
    script = os.path.join(os.path.dirname(os.path.abspath(__file__)), "powershell-syntax.ps1")
    run = subprocess.run([os.environ.get("PWSH", "pwsh"), "-NoProfile", "-NonInteractive", "-File", script, ROOT],
                         stdout=subprocess.PIPE, check=True)
    project = Project(iter(run.stdout.decode().splitlines()))
    project.relate()
    write(sys.argv[2], sorted(project.rows))
    write(sys.argv[3], sorted(project.overrides()))
    if len(sys.argv) > 4:
        write(sys.argv[4], sorted(project.open, key=str))
    if len(sys.argv) > 5:
        write(sys.argv[5], sorted((kind, *place) for kind, place in project.names + list(pester(project))))
    print(f"sources {len(project.files)}, with syntax errors {len(project.broken)}", file=sys.stderr)
    for path, errors in project.broken:
        print(f"  {path}: {', '.join(errors[:3])}", file=sys.stderr)


if __name__ == "__main__":
    main()
