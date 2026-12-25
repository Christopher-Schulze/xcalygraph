// References of EJS templates and of the Express code that renders them, by the rules of EJS.
//
// Usage: bun ejs-uses.mjs MODULES ROOT PREFIX
//   MODULES is a node_modules folder with `ejs` and `@babel/parser`. Templates are cut by EJS's own
//   tokenizer, scriptlets, inline scripts and host code are parsed by Babel; nothing of ROOT runs. Writes
//   PREFIX.uses.tsv     form source line holder holder_line target first last name (score-templates.py)
//   PREFIX.other.tsv    form source line holder state text: external, unknown, dynamic, ambiguous
//   PREFIX.decls.tsv    kind file line end name
//   PREFIX.context.tsv  template variable form source line used_at: which value reaches which template
import fs from 'node:fs';
import path from 'node:path';
import { createRequire } from 'node:module';

const [modules, rootArgument, prefix] = process.argv.slice(2);
const load = createRequire(path.resolve(modules, 'x.js'));
const ejs = load('ejs');
const babel = load('@babel/parser');
const root = fs.realpathSync(rootArgument);
const uses = [], other = [], decls = [], context = [];
const SKIP = new Set(['node_modules', '.git', 'dist', 'coverage']);
const files = fs.readdirSync(root, { recursive: true, withFileTypes: true })
  .filter((entry) => entry.isFile()).map((entry) => path.relative(root, path.join(entry.parentPath, entry.name)))
  .filter((file) => !file.split('/').some((part) => SKIP.has(part))).sort();
const known = new Set(files);
const read = (file) => fs.readFileSync(path.join(root, file), 'utf8');
const lineAt = (text, offset) => text.slice(0, offset).split('\n').length;

function parse(code, typescript) {
  try {
    return babel.parse(code, { sourceType: 'unambiguous', errorRecovery: true, allowReturnOutsideFunction: true, allowAwaitOutsideFunction: true,
      allowUndeclaredExports: true, plugins: typescript ? ['typescript', 'decorators-legacy'] : ['jsx'] }).program;
  } catch (error) {
    return null;
  }
}

function walk(node, visit, parents = []) {
  if (!node || typeof node.type !== 'string') return;
  visit(node, parents);
  for (const [key, value] of Object.entries(node)) {
    if (key === 'loc' || key.endsWith('Comments') || key === 'errors') continue;
    for (const child of Array.isArray(value) ? value : [value]) {
      if (child && typeof child.type === 'string') walk(child, visit, [...parents, [node, key]]);
    }
  }
}

function add(form, source, line, holder, target, text, state = 'unknown') {
  if (target) uses.push([form, source, line, holder[0], holder[1], target[0], target[1], target[2], target[3]]);
  else other.push([form, source, line, holder[0], state, String(text).replace(/\s+/g, ' ').slice(0, 120)]);
}
const asFile = (file) => file && [file, 1, 1, file];

// ---- Host code: view folders, layouts, helpers and render calls ----------------------------
const literal = (node) => node?.type === 'StringLiteral' ? node.value
  : node?.type === 'TemplateLiteral' && !node.expressions.length ? node.quasis[0].value.cooked : null;
const literals = (node) => node?.type === 'ConditionalExpression' ? [...literals(node.consequent), ...literals(node.alternate)]
  : node?.type === 'LogicalExpression' ? [...literals(node.left), ...literals(node.right)] : literal(node) === null ? [] : [literal(node)];

/** Constants of the host code: `views` of `const paths = { views: .. }` or `const views = ..`. */
const constants = new Map();
/** Folder that an expression of `path.join`, `__dirname`, `process.cwd()` and strings names. */
function folder(node, file) {
  const here = path.dirname(file);
  if (literal(node) !== null) return path.normalize(literal(node));
  if (node?.type === 'Identifier' && node.name === '__dirname') return '/' + here;
  const stated = node?.type === 'Identifier' ? constants.get(`${file}\t${node.name}`)
    : node?.type === 'MemberExpression' && node.object.type === 'Identifier' ? constants.get(`${node.object.name}.${node.property.name}`) : null;
  if (stated && stated[1] !== node) return folder(stated[1], stated[0]);
  if (node?.type === 'MetaProperty' || node?.type === 'MemberExpression' && node.property.name === 'dirname') return '/' + here;
  if (node?.type === 'CallExpression') {
    const name = node.callee.property?.name ?? node.callee.name;
    if (name === 'cwd') return '/.';
    if (name === 'join' || name === 'resolve') {
      const parts = node.arguments.map((argument) => folder(argument, file));
      return parts.includes(null) ? null : path.normalize(parts.join('/'));
    }
  }
  if (node?.type === 'TemplateLiteral') {
    const parts = node.quasis.flatMap((quasi, index) => [quasi.value.cooked, ...(node.expressions[index] ? [folder(node.expressions[index], file)] : [])]);
    return parts.includes(null) ? null : path.normalize(parts.join(''));
  }
  if (node?.type === 'BinaryExpression') {
    const parts = [folder(node.left, file), folder(node.right, file)];
    return parts.includes(null) ? null : path.normalize(parts.join(''));
  }
  return null;
}
const relative = (name) => name === null ? null : path.normalize(name.replace(/^\/+/, '')).replace(/\/$/, '') || '.';

const hosts = new Map(), apps = [], helpers = new Map(), globals = [];
for (const file of files.filter((file) => /\.(js|cjs|mjs|ts|mts|cts)$/.test(file) && !file.endsWith('.min.js'))) {
  const text = read(file);
  if (/^.{4096}/m.test(text)) continue;
  const tree = parse(text, /ts$/.test(file));
  if (tree) hosts.set(file, tree); else other.push(['file', file, 1, '', 'unparsed', '']);
}
const app = (file) => {
  let found = apps.find((entry) => entry.file === file);
  if (!found) apps.push(found = { file, folder: path.dirname(file), views: null, layout: null, engine: 'ejs', kind: null });
  return found;
};
for (const [file, tree] of hosts) {
  walk(tree, (node) => {
    if (node.type !== 'VariableDeclarator' || !node.init || node.id.type !== 'Identifier') return;
    constants.set(`${file}\t${node.id.name}`, [file, node.init]);
    for (const item of node.init.type === 'ObjectExpression' ? node.init.properties : []) if (item.value) constants.set(`${node.id.name}.${item.key.name ?? item.key.value}`, [file, item.value]);
  });
}
for (const [file, tree] of hosts) {
  walk(tree, (node) => {
    if (node.type === 'CallExpression' && node.callee.property?.name === 'set' && node.arguments.length === 2) {
      const [name, value] = node.arguments;
      if (literal(name) === 'views') {
        app(file).array = value.type === 'ArrayExpression';
        app(file).views = (value.type === 'ArrayExpression' ? value.elements : [value]).map((item) => relative(folder(item, file))).filter(Boolean);
      }
      if (literal(name) === 'view engine') app(file).engine = literal(value) ?? 'ejs';
      if (literal(name) === 'layout') app(file).layout = value.type === 'BooleanLiteral' ? false : literal(value);
    }
    const module = node.type === 'ImportDeclaration' ? node.source.value
      : node.type === 'CallExpression' && node.callee.name === 'require' ? literal(node.arguments[0]) : null;
    if (module === 'express-ejs-layouts' || module === 'ejs-mate') app(file).kind = module;
    // `res.locals.x = ..`, `app.locals.x = ..`, `res.locals = {..}`: values for every view.
    if (node.type === 'AssignmentExpression' && node.left.type === 'MemberExpression') {
      const entry = (name, value) => {
        const at = value.type === 'Identifier' ? node : value;
        globals.push([name, file, node.loc.start.line]);
        helpers.set(name, [file, node.loc.start.line, at.loc.end.line, name, value]);
      };
      if (node.left.object.property?.name === 'locals') entry(node.left.property.name ?? literal(node.left.property), node.right);
      if (node.left.property.name === 'locals' && node.right.type === 'ObjectExpression') {
        for (const item of node.right.properties) if (item.key) globals.push([item.key.name ?? item.key.value, file, item.loc.start.line]);
      }
    }
  });
}
/** The settings that hold for a file: the application in the nearest folder around it. */
const settings = (file) => apps.filter((entry) => entry.views || entry.kind)
  .map((entry) => ({ entry, near: entry.file === file ? 1e6 : entry.folder === '.' || file.startsWith(entry.folder + '/') ? entry.folder.length + 1000 : common(entry.folder, file) }))
  .sort((a, b) => b.near - a.near)[0]?.entry ?? { views: ['views'], engine: 'ejs', kind: null };
function common(a, b) {
  const left = a.split('/'), right = b.split('/');
  let index = 0;
  while (index < left.length && left[index] === right[index]) index++;
  return index;
}
const viewFolders = [...new Set(apps.flatMap((entry) => entry.views ?? []))];
if (!viewFolders.length) viewFolders.push('views');

function viewFile(name, file) {
  const { views, engine } = settings(file);
  for (const place of views ?? ['views']) {
    for (const candidate of path.extname(name) ? [name, `${name}.${engine}`] : [`${name}.${engine}`, `${name}/index.${engine}`]) {
      const found = path.normalize(path.join(place, candidate));
      if (known.has(found)) return found;
    }
  }
  return null;
}
const keysOf = (node) => (node?.type === 'ObjectExpression' ? node.properties : []).flatMap((item) => item.key
  ? [[item.key.name ?? item.key.value, item.loc.start.line, item.value]] : [['...', item.loc.start.line, item.argument]]);

for (const [file, tree] of hosts) {
  walk(tree, (node, parents) => {
    if (node.type !== 'CallExpression') return;
    const name = node.callee.property?.name ?? node.callee.name;
    const object = node.callee.object?.type === 'CallExpression' ? node.callee.object.callee.object?.name : node.callee.object?.name;
    const line = node.loc.start.line;
    let holder = ['', 0];
    for (const [parent, ] of parents) {
      const owner = /Function|Method/.test(parent.type) ? parent.id ?? parent.key : null;
      if (owner?.name) holder = [owner.name, owner.loc.start.line];
      if (parent.type === 'VariableDeclarator' && /Function/.test(parent.init?.type ?? '')) holder = [parent.id.name, parent.id.loc.start.line];
      if (parent.type === 'ObjectProperty' && /Function/.test(parent.value?.type ?? '')) holder = [parent.key.name ?? parent.key.value, parent.key.loc.start.line];
    }
    let targets = null, data = node.arguments[1], form = 'render';
    if (name === 'render' && object !== 'ejs' && (object === 'res' || object === 'response' || object === 'reply' || object === 'app')) {
      const names = literals(node.arguments[0]);
      if (!names.length) add('render', file, line, holder, null, 'dynamic view name', 'dynamic');
      targets = names.map((view) => [viewFile(view, file), view]);
    } else if (object === 'ejs' && ['renderFile', 'render', 'compile'].includes(name)) {
      let first = node.arguments[0];
      if (first?.type === 'CallExpression' && /^readFile/.test(first.callee.property?.name ?? first.callee.name ?? '')) first = first.arguments[0];
      const stated = relative(folder(first, file));
      form = 'ejs.render';
      targets = stated ? [[known.has(stated) ? stated : null, stated]] : [];
      if (!stated) add(form, file, line, holder, null, 'dynamic', 'dynamic');
    }
    for (const [target, view] of targets ?? []) {
      add(form, file, line, holder, asFile(target), view);
      if (!target) continue;
      for (const [key, at] of keysOf(data)) context.push([target, key, form, file, at]);
      const { kind, layout } = settings(file);
      if (kind === 'express-ejs-layouts' && form === 'render') {
        const own = keysOf(data).find(([key]) => key === 'layout')?.[2];
        const stated = own ? (own.type === 'BooleanLiteral' ? false : literal(own)) : layout ?? 'layout';
        if (stated) add('layout', target, 1, ['', 0], asFile(viewFile(stated, file)), stated);
      }
    }
  });
}

// ---- Templates ------------------------------------------------------------------------------
/** Scriptlets as one JavaScript text; `lines` maps every line of it to a line of the template. */
function scriptlets(text) {
  const template = new ejs.Template(text, {});
  let mode = null, at = 0, code = '';
  const lines = [0], pieces = [];
  const put = (piece, line) => {
    for (const part of piece.split(/(\n)/)) {
      code += part;
      if (part === '\n') lines.push(++line); else lines[lines.length - 1] ||= line;
    }
  };
  for (const token of template.parseTemplateText()) {
    const line = lineAt(text, at);
    if (token === '<%' || token === '<%_') mode = 'eval';
    else if (token === '<%=' || token === '<%-') mode = 'output';
    else if (token === '<%#') mode = 'comment';
    else if (token === '<%%' || token === '%%>') mode = null;
    else if (token === '%>' || token === '-%>' || token === '_%>') mode = null;
    else if (mode === 'eval' || mode === 'output') {
      const legacy = /^\s*include\s+([^\s(]\S*)\s*$/.exec(token);
      if (legacy) pieces.push([legacy[1].replace(/^['"]|['"]$/g, ''), line]);
      else {
        lines[lines.length - 1] = 0;
        put(mode === 'output' ? `;__append(${token.replace(/;\s*$/, '')}` : token, line);
        code += mode === 'output' ? '\n);\n' : '\n';
        if (mode === 'output') lines.push(line);
        lines.push(0);
      }
    }
    at += token.length;
  }
  return { code, lines, legacy: pieces };
}

function include(name, file) {
  const named = path.extname(name) ? name : `${name}.ejs`;
  const near = path.normalize(path.join(path.dirname(file), named));
  if (!name.startsWith('/') && known.has(near)) return [near, 'include'];
  const theme = path.dirname(file).split('/').lastIndexOf('layout');
  if (theme >= 0) {
    const found = path.normalize(path.join(...path.dirname(file).split('/').slice(0, theme + 1), named));
    if (known.has(found)) return [found, 'partial of Hexo'];
  }
  // `/name` starts at the option `root`, which no setting of Express gives.
  if (name.startsWith('/')) return [null, 'include'];
  // EJS looks into `views` only if the setting is an array, Express hands on what `app.set` got.
  const { views, array } = settings(file);
  for (const place of views ?? viewFolders) {
    const found = path.normalize(path.join(place, named));
    if (known.has(found)) return [found, array ? 'include from views' : 'include that only an array of views finds'];
  }
  return [null, 'include'];
}
/** Names that a scope or the language already gives a scriptlet. */
const GIVEN = new Set(['include', '__append', 'locals', 'undefined', 'arguments', ...Object.getOwnPropertyNames(globalThis), 'require', 'layout', 'block', 'script', 'stylesheet', 'partial', 'contentFor', 'defineContent', 'body', 'style']);

const templates = files.filter((file) => file.endsWith('.ejs'));
const free = new Map(), includes = new Map(), scripts = new Map();
function functionsOf(tree, line, file, kind) {
  const found = new Map();
  walk(tree, (node) => {
    const place = (id) => [file, line(id.loc.start.line), line(node.loc.end.line), id.name];
    if (node.type === 'FunctionDeclaration' && node.id) found.set(node.id.name, place(node.id));
    if (node.type === 'VariableDeclarator' && node.id.type === 'Identifier' && /Function/.test(node.init?.type ?? '')) found.set(node.id.name, place(node.id));
    if (node.type === 'AssignmentExpression' && node.left.type === 'MemberExpression' && node.left.object.name === 'window' && /Function/.test(node.right.type)) {
      found.set(node.left.property.name, [file, line(node.loc.start.line), line(node.loc.end.line), node.left.property.name]);
    }
  });
  for (const place of found.values()) decls.push([kind, place[0], place[1], place[2], place[3]]);
  return found;
}
for (const file of templates) {
  const text = read(file);
  const { code, lines, legacy } = scriptlets(text);
  const tree = parse(code, false);
  const line = (at) => lines[at - 1] || lines.slice(0, at).findLast(Boolean) || 1;
  includes.set(file, []);
  free.set(file, new Map());
  for (const [name, at] of legacy) {
    const [target] = include(name, file);
    add('include of the old form', file, at, ['', 0], asFile(target), name);
    if (target) includes.get(file).push([target, new Map(), at]);
  }
  if (!tree) other.push(['file', file, 1, '', 'unparsed', '']);
  const declared = tree ? functionsOf(tree, line, file, 'scriptlet function') : new Map();
  const bound = new Set();
  if (tree) {
    walk(tree, (node, parents) => {
      const [parent, key] = parents.at(-1) ?? [];
      if (node.type === 'VariableDeclarator') walk(node.id, (inner) => inner.type === 'Identifier' && bound.add(inner.name));
      if (/Function/.test(node.type)) for (const parameter of [...node.params, ...(node.id ? [node.id] : [])]) walk(parameter, (inner) => inner.type === 'Identifier' && bound.add(inner.name));
      if (node.type === 'Identifier' && !(key === 'property' && !parent.computed) && !(key === 'key' && !parent.computed && !parent.shorthand)) {
        const seen = free.get(file).get(node.name) ?? new Set();
        free.get(file).set(node.name, seen.add(line(node.loc.start.line)));
      }
      // `locals.user` names the value like `user`.
      if (node.type === 'MemberExpression' && node.object.name === 'locals' && !node.computed) {
        const seen = free.get(file).get(node.property.name) ?? new Set();
        free.get(file).set(node.property.name, seen.add(line(node.loc.start.line)));
      }
      if (node.type !== 'CallExpression') return;
      const at = line(node.loc.start.line);
      const name = node.callee.name;
      if (name === 'include' || name === 'layout' && settings(file).kind === 'ejs-mate' || name === 'partial') {
        const names = literals(node.arguments[0]);
        if (!names.length) add('include', file, at, ['', 0], null, code.slice(node.start, node.end), 'dynamic');
        for (const stated of names) {
          const [target, form] = include(stated, file);
          add(name === 'layout' ? 'layout' : form, file, line(node.arguments[0].loc.start.line), ['', 0], asFile(target), stated);
          if (target) includes.get(file).push([target, new Map(keysOf(node.arguments[1]).map(([key, inner]) => [key, line(inner)])), at]);
        }
      } else if (declared.has(name)) {
        add('scriptlet call', file, at, ['', 0], declared.get(name), name);
      }
      // `helpers.format(x)`: a function that `app.locals` or `res.locals` holds.
      let base = node.callee, member = null;
      if (base.type === 'MemberExpression' && base.object.type === 'MemberExpression' && base.object.object.name === 'locals') {
        member = base.property.name; base = base.object.property;
      } else if (base.type === 'MemberExpression' && base.object.type === 'Identifier') {
        member = base.object.name === 'locals' ? null : base.property.name;
        base = base.object.name === 'locals' ? base.property : base.object;
      }
      const helper = helpers.get(base.name);
      if (helper && !bound.has(base.name)) {
        const inner = member && helper[4].type === 'ObjectExpression' ? helper[4].properties.find((item) => (item.key?.name ?? item.key?.value) === member) : null;
        if (inner) add('helper', file, at, ['', 0], [helper[0], inner.loc.start.line, inner.loc.end.line, member], member);
        else if (!member) add('helper', file, at, ['', 0], helper.slice(0, 4), base.name);
      }
    });
  }
  for (const name of [...free.get(file).keys()]) if (bound.has(name) || GIVEN.has(name)) free.get(file).delete(name);

  // Inline scripts: tags become a word or blanks of the same length, so every offset stays.
  const plain = text.replace(/<%[=-]([\s\S]*?)%>/g, (tag) => tag.replace(/[^\n]/g, '_')).replace(/<%[\s\S]*?%>/g, (tag) => tag.replace(/[^\n]/g, ' '));
  const own = new Map(), calls = [];
  for (const block of plain.matchAll(/<script\b([^>]*)>([\s\S]*?)<\/script>/gi)) {
    if (/\btype\s*=\s*["']?(?!text\/javascript|module|application\/javascript)/i.test(block[1]) || !block[2].trim()) continue;
    const start = lineAt(text, block.index + block[0].indexOf('>') + 1) - 1;
    const inner = parse(block[2], false);
    if (!inner) { other.push(['script', file, start + 1, '', 'unparsed', '']); continue; }
    for (const [name, place] of functionsOf(inner, (at) => at + start, file, 'script function')) own.set(name, place);
    walk(inner, (node, parents) => {
      if (node.type === 'CallExpression' && node.callee.type === 'Identifier') {
        const owner = parents.map(([parent]) => parent).filter((parent) => parent.type === 'FunctionDeclaration' && parent.id).at(-1);
        calls.push(['script call', node.callee.name, node.loc.start.line + start, owner ? [owner.id.name, owner.id.loc.start.line + start] : ['', 0]]);
      }
    });
  }
  for (const handler of plain.matchAll(/\bon[a-z]+\s*=\s*(?:"([^"]*)"|'([^']*)')/g)) {
    const inner = parse(handler[1] ?? handler[2], false);
    if (inner) walk(inner, (node) => {
      if (node.type === 'CallExpression' && node.callee.type === 'Identifier') calls.push(['handler attribute', node.callee.name, lineAt(text, handler.index), ['', 0]]);
    });
  }
  scripts.set(file, { own, calls });
}
// Scripts of a page share one scope with the scripts of its layout and its includes.
const shown = new Map(templates.map((file) => [file, new Set()]));
for (const use of uses) if (shown.has(use[1]) && shown.has(use[5]) && /include|layout/.test(use[0])) {
  shown.get(use[1]).add(use[5]);
  shown.get(use[5]).add(use[1]);
}
const served = new Map();
for (const [file, tree] of hosts) if (/(^|\/)(public|static|assets)\//.test(file) && !/vendor|\blib\//.test(file)) {
  walk({ type: 'Top', body: tree.body }, (node, parents) => {
    if (node.type === 'FunctionDeclaration' && node.id && parents.length === 1) served.set(node.id.name, [...(served.get(node.id.name) ?? []), [file, node.id.loc.start.line, node.loc.end.line, node.id.name]]);
  });
}
for (const [file, { own, calls }] of scripts) {
  for (const [form, name, line, holder] of calls) {
    const places = own.has(name) ? [own.get(name)] : [...shown.get(file)].map((near) => scripts.get(near).own.get(name)).filter(Boolean);
    const all = places.length ? places : served.get(name) ?? [];
    if (all.length === 1) add(own.has(name) ? form : `${form} into another file`, file, line, holder, all[0], name);
    else if (all.length) add(form, file, line, holder, null, name, 'ambiguous');
  }
}
for (const [file, list] of includes) for (const [target, keys, at] of list) for (const [key, line] of keys) context.push([target, key, 'include', file, line || at]);
for (const [name, file, line] of globals) for (const template of templates) if (free.get(template).has(name)) context.push([template, name, 'locals', file, line]);
const rows = context.map(([template, name, form, source, line]) => {
  // An include sees the values of the view around it, a layout those of the render call.
  const reach = new Set(), todo = [template];
  while (todo.length) {
    const file = todo.pop();
    if (reach.has(file)) continue;
    reach.add(file);
    for (const [target, keys] of includes.get(file) ?? []) if (!keys.has(name)) todo.push(target);
  }
  return [template, name, form, source, line, [...reach].flatMap((file) => [...(free.get(file)?.get(name) ?? [])].map((at) => `${file}:${at}`)).slice(0, 12).join(',')];
});
for (const [name, table] of Object.entries({ uses, other, decls, context: rows })) {
  const text = [...new Set(table.map((row) => row.join('\t') + '\n'))];
  fs.writeFileSync(`${prefix}.${name}.tsv`, text.join(''));
  console.log(name, text.length);
}
console.log('templates', templates.length, 'apps', JSON.stringify(apps.map(({ file, views, layout, kind }) => ({ file, views, layout, kind }))));
