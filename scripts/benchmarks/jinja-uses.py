"""References of Jinja templates and of the Python and Ansible sources that render them.

Usage: jinja-uses.py ROOT PREFIX [TEMPLATE_DIR...]
  Needs the packages `jinja2` and `pyyaml`; templates are parsed with Jinja's own lexer and parser,
  Python with `ast`, playbooks with `yaml.compose`; nothing of ROOT runs. TEMPLATE_DIR are loader
  folders below ROOT; without them every folder named `templates` is one. Files with a Jinja suffix
  are templates, and every other text file inside a loader folder that holds `{%`, `{{` or `{#`. Writes
  PREFIX.uses.tsv     form source line holder holder_line target first last name (score-templates.py)
  PREFIX.other.tsv    form source line holder state text: external, unknown, dynamic, ambiguous
  PREFIX.decls.tsv    kind file line end name
  PREFIX.context.tsv  template variable form source line used_at: which value reaches which template
"""
import ast
import collections
import datetime
import os
import re
import sys

import jinja2
import yaml
from jinja2 import nodes
from jinja2.defaults import DEFAULT_FILTERS, DEFAULT_NAMESPACE, DEFAULT_TESTS

ROOT = os.path.realpath(sys.argv[1])
PREFIX = sys.argv[2]
SUFFIXES = (".j2", ".jinja", ".jinja2")
SKIP = {".git", "node_modules", ".venv", "venv", "__pycache__"}
RENDERERS = {"render_template": 0, "TemplateResponse": 0, "get_template": 0, "select_template": 0, "render": 0,
             "render_to_string": 0, "stream_template": 0, "render_block": 0}

uses, other, decls, context = [], [], [], []
# template -> name -> function that the render call hands over under that name.
handed = collections.defaultdict(dict)
files = []
for folder, inner, names in os.walk(ROOT):
    inner[:] = sorted(set(inner) - SKIP)
    files += [os.path.relpath(os.path.join(folder, name), ROOT) for name in sorted(names)]


def read(path):
    with open(os.path.join(ROOT, path), encoding="utf-8", errors="replace") as source:
        return source.read()


given = [folder.strip("/") for folder in sys.argv[3:]]
loaders = given or sorted({path[:match.end() - 1] for path in files for match in re.finditer(r"(?:^|(?<=/))templates/", path)})
texts = {}
for path in files:
    inside = any(path.startswith(folder + "/") for folder in loaders)
    if path.endswith(SUFFIXES) or inside and not path.endswith((".svg", ".png", ".ico", ".mo", ".py")):
        text = read(path)
        if path.endswith(SUFFIXES) or re.search(r"\{[%{#]", text):
            texts[path] = text


def find(name, source=None):
    """The files that a template name means: first the loader folder around the source."""
    found = []
    for folder in sorted(loaders, key=lambda folder: not (source or "").startswith(folder + "/")):
        path = os.path.normpath(os.path.join(folder, name))
        if path in known_files and path not in found:
            found.append(path)
    if source and not found:
        # A theme below the loader folder is a loader folder of its own.
        for folder in sorted(loaders, key=len, reverse=True):
            theme = source.removeprefix(folder + "/").split("/")[0] if source.startswith(folder + "/") else ""
            path = os.path.normpath(os.path.join(folder, theme, name))
            if theme and path in known_files:
                return [path]
    if source and not found:
        path = os.path.normpath(os.path.join(os.path.dirname(source), name))
        found += [path] if path in known_files else []
    return found


known_files = set(files)


def add(form, source, line, holder, targets, text, state="unknown"):
    if len(targets) == 1:
        uses.append((form, source, line, *holder, *targets[0]))
    else:
        text = re.sub(r"\s+", " ", str(text))[:120]
        other.append((form, source, line, holder[0], "ambiguous" if targets else state, text))


def as_file(paths):
    return [(path, 1, 1, path) for path in paths]


# ---- Python: filters, tests, globals and render calls -------------------------------------
python = {}
registered = {"filter": {}, "test": {}, "global": {}}
functions = collections.defaultdict(list)
for path in files:
    if path.endswith(".py"):
        try:
            python[path] = ast.parse(read(path))
        except SyntaxError as error:
            print("unparsed", path, error, file=sys.stderr)


def text_of(node):
    return node.value if isinstance(node, ast.Constant) and isinstance(node.value, str) else None


for path, tree in python.items():
    for node in ast.walk(tree):
        if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef, ast.ClassDef)):
            functions[node.name].append((path, node.lineno, node.end_lineno, node.name))


def function(path, name):
    own = [place for place in functions[name] if place[0] == path]
    return own or functions[name]


for path, tree in python.items():
    for node in ast.walk(tree):
        if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)):
            place = (path, node.lineno, node.end_lineno, node.name)
            for decorator in node.decorator_list:
                call = decorator if isinstance(decorator, ast.Call) else None
                named = call.func if call else decorator
                last = named.attr if isinstance(named, ast.Attribute) else getattr(named, "id", "")
                match = re.fullmatch(r"(?:app_)?template_(filter|test|global)", last)
                if match:
                    stated = [text_of(argument) for argument in (call.args if call else [])] + \
                             [text_of(word.value) for word in (call.keywords if call else []) if word.arg == "name"]
                    registered[match[1]][next(filter(None, stated), node.name)] = [place]
        if isinstance(node, ast.Assign) and isinstance(node.targets[0], ast.Subscript):
            holder, name = node.targets[0].value, text_of(node.targets[0].slice)
            if name and isinstance(holder, ast.Attribute) and holder.attr in ("filters", "tests", "globals"):
                last = node.value.attr if isinstance(node.value, ast.Attribute) else getattr(node.value, "id", None)
                places = function(path, last) if last else []
                registered[holder.attr[:-1]][name] = places or [(path, node.lineno, node.end_lineno, name)]
        if isinstance(node, ast.Call) and isinstance(node.func, ast.Attribute) and node.func.attr == "update" \
                and isinstance(node.func.value, ast.Attribute) and node.func.value.attr in ("filters", "tests", "globals"):
            entries = [(text_of(key), value) for argument in node.args if isinstance(argument, ast.Dict)
                       for key, value in zip(argument.keys, argument.values)]
            entries += [(word.arg, word.value) for word in node.keywords if word.arg]
            for name, value in entries:
                last = value.attr if isinstance(value, ast.Attribute) else getattr(value, "id", None)
                places = function(path, last) if last else []
                registered[node.func.value.attr[:-1]][name] = places or [(path, value.lineno, value.end_lineno, name)]


def owners(tree):
    """Every node with the innermost function around it."""
    todo = [(tree, ("", 0))]
    while todo:
        node, holder = todo.pop()
        yield node, holder
        inner = (node.name, node.lineno) if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)) else holder
        todo += [(child, inner) for child in ast.iter_child_nodes(node)]


def template_names(value):
    """Literal template names of an argument: a string, a list, both sides of a condition."""
    if text_of(value) is not None:
        return [text_of(value)]
    if isinstance(value, (ast.List, ast.Tuple)):
        return [name for item in value.elts for name in template_names(item)]
    if isinstance(value, ast.IfExp):
        return template_names(value.body) + template_names(value.orelse)
    return []


# A project function that hands its first parameter on to a render call renders for its callers.
wrappers = {}
for path, tree in python.items():
    for node in ast.walk(tree):
        if isinstance(node, ast.FunctionDef) and node.args.args:
            first = node.args.args[0].arg
            for call in ast.walk(node):
                if isinstance(call, ast.Call) and call.args and getattr(call.func, "id", getattr(call.func, "attr", "")) in RENDERERS \
                        and any(isinstance(part, ast.Name) and part.id == first for part in ast.walk(call.args[0])):
                    wrappers[path, node.name] = node.lineno
for path, tree in python.items():
    for node, holder in owners(tree):
        if not isinstance(node, ast.Call):
            continue
        name = getattr(node.func, "id", getattr(node.func, "attr", ""))
        if name not in RENDERERS:
            continue
        # `render(request, 'x.html', {..})` and `TemplateResponse(request, 'x.html', {..})`.
        arguments = list(node.args) + [word.value for word in node.keywords if word.arg in ("name", "template_name")]
        named = [(index, template_names(argument)) for index, argument in enumerate(arguments[:2])]
        index, names = next(((index, names) for index, names in named if names), (0, []))
        if not names:
            if name != "render" and arguments:
                add("render", path, node.lineno, holder, [], ast.unparse(arguments[0]), "dynamic")
            continue
        for template in names:
            targets = find(template)
            themed = [] if targets or (path, name) not in wrappers else \
                [file for file in texts if file.endswith("/" + template) and any(
                    file[len(folder) + 1:].count("/") == template.count("/") + 1 for folder in loaders if file.startswith(folder + "/"))]
            if not targets and not themed and "." not in template:
                continue
            add("render" if not themed else "render by a wrapper", path, node.lineno, holder, as_file(targets or themed), template)
            for target in targets or themed:
                stated = {word.arg: word.value for word in node.keywords if word.arg and word.arg not in ("name", "context", "request")}
                for argument in list(node.args[index + 1:]) + [word.value for word in node.keywords if word.arg == "context"]:
                    if isinstance(argument, ast.Dict):
                        stated.update({text_of(key): value for key, value in zip(argument.keys, argument.values) if key and text_of(key)})
                for variable, value in stated.items():
                    context.append((target, variable, "render", path, value.lineno))
                    last = value.attr if isinstance(value, ast.Attribute) else getattr(value, "id", None)
                    places = function(path, last) if last else []
                    if len(places) == 1:
                        handed[target][variable] = places

# ---- Ansible: `template: src=`, defaults, vars, host_vars, group_vars, set_fact, register ---
variables = collections.defaultdict(list)


def role_of(path):
    match = re.match(r"(.*?)(?:^|/)?(?:tasks|handlers|defaults|vars|templates|meta|files|library|filter_plugins)/", path)
    return match[1] if match else None


def place_of(path, key, value):
    return path, key.start_mark.line + 1, max(value.end_mark.line, key.start_mark.line + 1), key.value


def yaml_nodes(node, seen=None):
    yield node
    if isinstance(node, yaml.MappingNode):
        for key, value in node.value:
            yield from yaml_nodes(value)
    elif isinstance(node, yaml.SequenceNode):
        for value in node.value:
            yield from yaml_nodes(value)


is_ansible = any(re.search(r"(^|/)tasks/[^/]+\.ya?ml$", path) for path in files)
renders = []
for path in files if is_ansible else []:
    if not path.endswith((".yml", ".yaml")) or path.startswith("."):
        continue
    try:
        documents = list(yaml.compose_all(read(path), Loader=yaml.SafeLoader))
    except yaml.YAMLError as error:
        print("unparsed", path, str(error).split("\n")[0], file=sys.stderr)
        continue
    kind = re.search(r"(?:^|/)(defaults|vars|host_vars|group_vars)/", path)
    for document in filter(None, documents):
        if kind and isinstance(document, yaml.MappingNode):
            for key, value in document.value:
                variables[key.value].append((kind[1], role_of(path), place_of(path, key, value)))
        for node in yaml_nodes(document):
            if not isinstance(node, yaml.MappingNode):
                continue
            entries = {key.value: (key, value) for key, value in node.value if isinstance(key, yaml.ScalarNode)}
            task = entries["name"][1].value if "name" in entries and isinstance(entries["name"][1], yaml.ScalarNode) else ""
            loop = entries.get("loop", entries.get("with_items", (None, None)))[1]
            if "vars" in entries and isinstance(entries["vars"][1], yaml.MappingNode):
                for key, value in entries["vars"][1].value:
                    variables[key.value].append(("task vars", role_of(path), place_of(path, key, value)))
            if "register" in entries:
                key, value = entries["register"]
                variables[value.value].append(("register", role_of(path), (path, key.start_mark.line + 1, key.start_mark.line + 1, value.value)))
            for module in ("set_fact", "ansible.builtin.set_fact"):
                if module in entries and isinstance(entries[module][1], yaml.MappingNode):
                    for key, value in entries[module][1].value:
                        variables[key.value].append(("set_fact", role_of(path), place_of(path, key, value)))
            for module in ("template", "ansible.builtin.template", "win_template"):
                if module not in entries:
                    continue
                key, value = entries[module]
                line = key.start_mark.line + 1
                source = None
                if isinstance(value, yaml.ScalarNode):
                    match = re.search(r"\bsrc=(\"[^\"]+\"|'[^']+'|\S+)", value.value)
                    source = match and match[1].strip("\"'")
                elif isinstance(value, yaml.MappingNode):
                    for inner, stated in value.value:
                        if inner.value == "src":
                            source, line = stated.value, inner.start_mark.line + 1
                if source:
                    renders.append((path, line, (task, node.start_mark.line + 1), source, loop))
for path, line, holder, source, loop in renders:
    names = [source]
    form = "template task"
    variable = re.fullmatch(r"\{\{\s*([\w.]+)\s*\}\}", source)
    if variable and variable[1].split(".")[0] in variables:
        form = "template task by a variable"
        names = []
        for _, role, place in variables[variable[1]]:
            stated = yaml.safe_load("\n".join(read(place[0]).split("\n")[place[1] - 1:place[2]]))
            if role == role_of(path) and isinstance(stated, dict) and isinstance(stated[variable[1]], str):
                names.append(stated[variable[1]])
    elif "{{" in source and loop is not None and isinstance(loop, yaml.SequenceNode):
        form = "template task by a loop"
        field = re.fullmatch(r"(.*)\{\{\s*item(?:\.(\w+))?\s*\}\}(.*)", source)
        names = []
        for item in loop.value if field else []:
            if field[2] is None and isinstance(item, yaml.ScalarNode):
                names.append(field[1] + item.value + field[3])
            elif isinstance(item, yaml.MappingNode):
                names += [field[1] + value.value + field[3] for key, value in item.value if key.value == field[2]]
    if not names or "{{" in names[0]:
        add("template task", path, line, holder, [], source, "dynamic")
        continue
    role = role_of(path)
    for name in names:
        places = [os.path.normpath(os.path.join(folder, name)) for folder in
                  ([os.path.join(role, "templates"), role] if role is not None else []) + [os.path.dirname(path) + "/templates", os.path.dirname(path)]]
        targets = [place for place in dict.fromkeys(places) if place in known_files][:1]
        if targets:
            texts.setdefault(targets[0], read(targets[0]))
        add(form, path, line, holder, as_file(targets), name)

# ---- Templates ------------------------------------------------------------------------------
environment = jinja2.Environment(extensions=["jinja2.ext.do", "jinja2.ext.loopcontrols", "jinja2.ext.i18n"])
for kind, table in (("filter", environment.filters), ("test", environment.tests)):
    for name in registered[kind]:
        table[name] = str
trees = {}
for path, text in sorted(texts.items()):
    try:
        trees[path] = environment.parse(text)
    except jinja2.TemplateSyntaxError as error:
        # An own tag of the project or another language with the same braces.
        other.append(("file", path, error.lineno, "", "unparsed", str(error.message)[:120]))


def ends(text):
    """Last line of every block, macro and call, by the lexer."""
    found, stack, tag = {}, [], None
    previous = None
    for line, token, value in environment.lex(text):
        if token == "block_begin":
            tag = "open"
        elif tag == "open" and token == "name":
            tag = None
            if value in ("block", "macro", "call", "set", "filter"):
                previous = (value, line)
                stack.append(previous)
            elif value in ("endblock", "endmacro", "endcall", "endset", "endfilter"):
                while stack:
                    kind, start = stack.pop()
                    if kind == value[3:]:
                        found[kind, start] = line
                        break
    return found


class Template:
    def __init__(self):
        self.blocks, self.macros, self.sets, self.extends = {}, {}, {}, []
        self.modules, self.names, self.includes = {}, {}, []


read_templates = {}
for path, tree in trees.items():
    template = read_templates[path] = Template()
    last = ends(texts[path])
    for node in tree.find_all((nodes.Block, nodes.Macro)):
        kind = "block" if isinstance(node, nodes.Block) else "macro"
        # The statement starts at its first token, the node at its keyword.
        end = min((end for (what, start), end in last.items() if what == kind and node.lineno <= start <= node.lineno + 1),
                  default=node.lineno)
        place = (path, node.lineno, end, node.name)
        (template.blocks if kind == "block" else template.macros).setdefault(node.name, place)
        decls.append((kind, path, node.lineno, end, node.name))
    # Only assignments at the top level are exported; those in a block or loop end with it.
    todo = list(tree.body)
    for node in todo:
        if isinstance(node, (nodes.If, nodes.With)):
            todo += [inner for inner in node.iter_child_nodes() if isinstance(inner, nodes.Stmt)]
        if isinstance(node, (nodes.Assign, nodes.AssignBlock)):
            for name in [node.target] if isinstance(node.target, nodes.Name) else node.target.find_all(nodes.Name):
                template.sets.setdefault(name.name, (path, node.lineno, node.lineno, name.name))
    for node in tree.find_all((nodes.Assign, nodes.AssignBlock)):
        for name in [node.target] if isinstance(node.target, nodes.Name) else node.target.find_all(nodes.Name):
            decls.append(("set", path, node.lineno, node.lineno, name.name))


def names_in(value):
    if isinstance(value, nodes.Const) and isinstance(value.value, str):
        return [value.value]
    if isinstance(value, nodes.Const):
        return [name for name in value.value if isinstance(name, str)] if isinstance(value.value, (tuple, list)) else []
    if isinstance(value, (nodes.List, nodes.Tuple)):
        return [name for item in value.items for name in names_in(item)]
    if isinstance(value, nodes.CondExpr):
        return names_in(value.expr1) + (names_in(value.expr2) if value.expr2 else [])
    return []


for path, tree in trees.items():
    template = read_templates[path]
    for node in tree.find_all(nodes.Extends):
        template.extends += [found for name in names_in(node.template) for found in find(name, path)[:1]]


def chain(path):
    seen, todo = [], list(read_templates[path].extends)
    while todo:
        parent = todo.pop(0)
        if parent not in seen and parent in read_templates:
            seen.append(parent)
            todo += read_templates[parent].extends
    return seen


free = collections.defaultdict(dict)
OF_PYTHON = {name for kind in (str, bytes, dict, list, set, tuple, int, float, datetime.datetime, datetime.timedelta) for name in dir(kind)}


def imported_names(path):
    """Macros and assignments that the top level of a template gets by `from .. import`."""
    found = {}
    for node in trees[path].find_all(nodes.FromImport):
        targets = [target for name in names_in(node.template) for target in find(name, path)[:1] if target in read_templates]
        for name in node.names:
            source, alias = name if isinstance(name, tuple) else (name, name)
            found[alias] = [place for target in targets for place in
                            [read_templates[target].macros.get(source) or read_templates[target].sets.get(source)] if place]
    return found


# An include sees the names of the template around it; `without context` takes them away.
includers = collections.defaultdict(set)
for path, tree in trees.items():
    for node in tree.find_all(nodes.Include):
        for name in names_in(node.template) if node.with_context else []:
            for target in find(name, path)[:1]:
                includers[target].add(path)


def from_around(path, name):
    """Functions that a name means by the templates that include or extend this one, or by a render call."""
    seen, todo, places = {path}, [path], set()
    while todo:
        file = todo.pop()
        found = handed[file].get(name, [])
        if file != path and file in read_templates:
            own = read_templates[file].macros.get(name)
            found = found + ([own] if own else imported_names(file).get(name, []))
        places |= set(found)
        above = set(read_templates[file].extends) if file in read_templates else set()
        around = set() if found else includers[file] | above | {child for child in read_templates if file in read_templates[child].extends}
        todo += around - seen
        seen |= around
    return sorted(places)


for path, tree in trees.items():
    template = read_templates[path]
    ranges = sorted((start, end, name) for kind, file, start, end, name in decls if file == path and kind in ("block", "macro"))

    def holder(line):
        return max(((start, name) for start, end, name in ranges if start <= line <= end), default=(0, ""))[::-1]

    def visit(node, bound, imported):
        line = node.lineno
        if isinstance(node, (nodes.Extends, nodes.Include, nodes.Import, nodes.FromImport)):
            form = {nodes.Extends: "extends", nodes.Include: "include"}.get(type(node), "import")
            names = names_in(node.template)
            targets = []
            for name in names:
                found = find(name, path)[:1]
                targets += found
                add(form, path, line, holder(line), as_file(found), name, "missing allowed" if getattr(node, "ignore_missing", False) else "unknown")
            if not names:
                add(form, path, line, holder(line), [], environment_text(node.template), "dynamic")
            if isinstance(node, nodes.Import):
                imported[node.target] = ("module", targets)
                bound.add(node.target)
            elif isinstance(node, nodes.FromImport):
                for name in node.names:
                    source, alias = name if isinstance(name, tuple) else (name, name)
                    places = [place for target in targets if target in read_templates for place in
                              [read_templates[target].macros.get(source) or read_templates[target].sets.get(source)] if place]
                    imported[alias] = ("name", places)
                    bound.add(alias)
                    add("imported name", path, line, holder(line), places, source)
            return
        if isinstance(node, nodes.Call):
            called = node.node
            if isinstance(called, nodes.Name) and called.name in imported and imported[called.name][0] == "name":
                add("macro call", path, line, holder(line), imported[called.name][1], called.name)
            elif isinstance(called, nodes.Name) and called.name in template.macros and called.name not in bound:
                add("macro call", path, line, holder(line), [template.macros[called.name]], called.name)
            elif isinstance(called, nodes.Getattr) and isinstance(called.node, nodes.Name):
                base = called.node.name
                if base in imported and imported[base][0] == "module":
                    places = [place for target in imported[base][1] if target in read_templates
                              for place in [read_templates[target].macros.get(called.attr)] if place]
                    add("macro call", path, line, holder(line), places, f"{base}.{called.attr}")
                elif base == "self":
                    places = [read_templates[file].blocks[called.attr] for file in [path, *chain(path)] if called.attr in read_templates[file].blocks]
                    add("self.block()", path, line, holder(line), places[:1], called.attr)
                elif called.attr in functions and called.attr not in OF_PYTHON:
                    add("method", path, line, holder(line), functions[called.attr], called.attr)
            elif isinstance(called, nodes.Name) and called.name not in bound and called.name != "super" and from_around(path, called.name):
                places = from_around(path, called.name)
                add("call by context", path, line, holder(line), places, called.name)
            elif isinstance(called, nodes.Name) and called.name == "super":
                name = holder(line)[0]
                places = [read_templates[file].blocks[name] for file in chain(path) if name in read_templates[file].blocks]
                add("super()", path, line, holder(line), places[:1], name)
            if isinstance(called, nodes.Name) and called.name in registered["global"] and called.name not in bound:
                add("global", path, line, holder(line), registered["global"][called.name], called.name)
        if isinstance(node, (nodes.Filter, nodes.Test)):
            kind = "filter" if isinstance(node, nodes.Filter) else "test"
            if node.name in registered[kind]:
                add(kind, path, line, holder(line), registered[kind][node.name], node.name)
            elif node.name not in (DEFAULT_FILTERS if kind == "filter" else DEFAULT_TESTS):
                add(kind, path, line, holder(line), [], node.name, "external")
        if isinstance(node, nodes.Name) and node.ctx == "load" and node.name not in bound and node.name not in imported \
                and node.name not in DEFAULT_NAMESPACE and node.name not in template.macros and node.name not in ("self", "super", "caller", "loop", "varargs", "kwargs"):
            free[path].setdefault(node.name, set()).add(line)
        if isinstance(node, nodes.Macro):
            inner = bound | {argument.name for argument in node.args}
            for default in node.defaults:
                visit(default, bound, imported)
            walk(node.body, inner, dict(imported))
        elif isinstance(node, nodes.For):
            visit(node.iter, bound, imported)
            inner = bound | {name.name for name in ([node.target] if isinstance(node.target, nodes.Name) else node.target.find_all(nodes.Name))}
            for part in [node.test] if node.test else []:
                visit(part, inner, imported)
            walk(node.body, inner, dict(imported))
            walk(node.else_, set(bound), dict(imported))
        elif isinstance(node, nodes.With):
            for value in node.values:
                visit(value, bound, imported)
            walk(node.body, bound | {name.name for target in node.targets for name in ([target] if isinstance(target, nodes.Name) else target.find_all(nodes.Name))},
                 dict(imported))
        elif isinstance(node, nodes.Block):
            # A block sees the names of the top level of its template, not of the loop around it.
            walk(node.body, set(template.sets) | set(imported), dict(imported))
        elif isinstance(node, nodes.CallBlock):
            visit(node.call, bound, imported)
            walk(node.body, bound | {argument.name for argument in node.args}, dict(imported))
        elif isinstance(node, (nodes.Assign, nodes.AssignBlock)):
            if isinstance(node, nodes.Assign):
                visit(node.node, bound, imported)
            else:
                walk(node.body, set(bound), dict(imported))
            bound |= {name.name for name in ([node.target] if isinstance(node.target, nodes.Name) else node.target.find_all(nodes.Name))}
        else:
            for child in node.iter_child_nodes():
                visit(child, bound, imported)

    def walk(body, bound, imported):
        for node in body:
            visit(node, bound, imported)

    def environment_text(node):
        return texts[path].split("\n")[node.lineno - 1].strip()

    walk(tree.body, set(), {})
    for name, place in template.blocks.items():
        parents = [read_templates[file].blocks[name] for file in chain(path) if name in read_templates[file].blocks]
        if parents:
            add("block override", path, place[1], (name, place[1]), parents[:1], name)
        elif template.extends:
            add("block override", path, place[1], (name, place[1]), [], name, "no hole")

# Ansible variables of a template: the role's own defaults, vars, facts and registered results.
if is_ansible:
    for path in trees:
        role = role_of(path)
        for name, lines in free[path].items():
            places = [(kind, place) for kind, owner, place in variables.get(name, []) if owner == role and kind != "task vars"]
            shared = [(kind, place) for kind, owner, place in variables.get(name, []) if kind in ("host_vars", "group_vars")]
            line = min(lines)
            for kind, place in places + shared:
                add(f"variable of {kind}", path, line, ("", 0), [place], name)
            if not places + shared:
                add("variable", path, line, ("", 0), [], name, "external")

rows = []
for template, variable, form, source, line in context:
    # A value reaches the template, its ancestors and what it includes.
    reach, todo = [], [template]
    while todo:
        file = todo.pop()
        if file in read_templates and file not in reach:
            reach.append(file)
            todo += read_templates[file].extends + [use[5] for use in uses if use[0] == "include" and use[1] == file]
    used = [f"{file}:{line_used}" for file in reach for line_used in sorted(free[file].get(variable, ()))]
    rows.append((template, variable, form, source, line, ",".join(used[:12])))
for name, table in (("uses", uses), ("other", other), ("decls", decls), ("context", rows)):
    table = list(dict.fromkeys(table))
    with open(f"{PREFIX}.{name}.tsv", "w", encoding="utf-8") as out:
        out.writelines("\t".join(map(str, row)) + "\n" for row in table)
    print(name, len(table))
print("templates", len(texts), "parsed", len(trees))
