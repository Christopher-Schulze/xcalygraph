/* Declarations and references of an Apex (Salesforce) source tree by the rules of the language.

Usage: node apex-uses.mjs ROOT PREFIX
  Needs `npm install --ignore-scripts @apexdevtools/apex-parser@5.3.0` beside this script (the ANTLR
  grammar of Apex, SOQL and SOSL; BSD-3-Clause). Sources are parsed, never run.
  Writes PREFIX.decls.tsv: kind, file, first line (annotations included), name line, end line,
    qualified name, flags (static, test, virtual, override, aura, invocable, future, rest).
  Writes PREFIX.sites.tsv: form, file, line, owner first line, owner, state, text, targets
    (`path:line:name` joined by `;`), dispatch (declarations that override the target), and for calls
    what the choice needs: how the receiver is typed, then `one`, `arity` or `types` of the overloads.
  States: resolved, ambiguous (several declarations fit the known argument types), external (platform
  or standard object), unknown (the receiver could not be typed).
  Writes PREFIX.errors.tsv: files the grammar rejects.
*/
import { ApexErrorListener, ApexParserFactory } from "@apexdevtools/apex-parser";
import fs from "node:fs";
import path from "node:path";

const [root, prefix] = process.argv.slice(2);
if (!prefix) {
  console.error("usage: node apex-uses.mjs ROOT PREFIX");
  process.exit(2);
}
const low = (text) => text.toLowerCase();
const files = [];
(function walk(dir) {
  for (const entry of fs.readdirSync(dir, { withFileTypes: true }).sort((a, b) => (a.name < b.name ? -1 : 1))) {
    if (entry.name === ".git" || entry.name === "node_modules") continue;
    const full = path.join(dir, entry.name);
    if (entry.isDirectory()) walk(full);
    else if (entry.isFile()) files.push(path.relative(root, full));
  }
})(root);
const read = (file) => fs.readFileSync(path.join(root, file), "utf8");
const lineAt = (text, at) => text.slice(0, at).split("\n").length;

// ---------------------------------------------------------------- tree helpers
const is = (node, name) => node?.constructor.name === name + "Context";
const kids = (node, name) => (node?.children ?? []).filter((child) => is(child, name));
const kid = (node, name) => (node?.children ?? []).find((child) => is(child, name));
const token = (node, text) => (node?.children ?? []).some((child) => !child.children && low(child.getText()) === text);
const lineOf = (node) => node.start.line;

// ---------------------------------------------------------------- metadata of objects
const objects = new Map(); // lower api name -> {name, file, line, fields: Map, kind:'object'}
const objectOf = (name, file) => {
  const key = low(name);
  if (!objects.has(key)) objects.set(key, { kind: "object", name, qname: name, file: null, line: 1, fields: new Map() });
  const found = objects.get(key);
  if (file) found.file = file;
  return found;
};
const tag = (text, name) => new RegExp(`<${name}>([^<]*)</${name}>`).exec(text)?.[1].trim();
for (const file of files) {
  let found = /([^/]+)\.object-meta\.xml$/.exec(file);
  if (found) objectOf(found[1], file);
  found = /([^/]+)\/fields\/([^/]+)\.field-meta\.xml$/.exec(file);
  if (found) {
    const text = read(file);
    objectOf(found[1]).fields.set(low(found[2]), {
      kind: "object-field", name: found[2], qname: `${found[1]}.${found[2]}`, file, line: 1,
      type: tag(text, "type"), to: tag(text, "referenceTo"), relation: tag(text, "relationshipName"),
    });
  }
}
const labels = new Map();
for (const file of files.filter((name) => name.endsWith(".labels-meta.xml"))) {
  const text = read(file);
  for (const found of text.matchAll(/<fullName>([^<]+)<\/fullName>/g))
    labels.set(low(found[1]), { kind: "label", name: found[1], qname: found[1], file, line: lineAt(text, found.index) });
}
const weaves = new Map();
for (const file of files.filter((name) => name.endsWith(".dwl")))
  weaves.set(low(path.basename(file, ".dwl")), { kind: "dataweave", name: path.basename(file, ".dwl"), qname: path.basename(file, ".dwl"), file, line: 1 });

// ---------------------------------------------------------------- declarations
const decls = [];
const top = new Map(); // lower name -> [type]
const units = [];
const errors = [];
class Errors extends ApexErrorListener {
  constructor(file) { super(); this.file = file; }
  apexSyntaxError(line, column, message) { errors.push([this.file, line, column, message.replace(/\s+/g, " ")]); }
}
const typeRef = (node) => {
  if (is(node, "TypeRef")) {
    const parts = kids(node, "TypeName").map((name) => ({
      name: name.children[0].getText(), line: lineOf(name),
      args: kids(kid(kid(name, "TypeArguments"), "TypeList"), "TypeRef").map(typeRef),
    }));
    const array = (kid(node, "ArraySubscripts")?.children?.length ?? 0) / 2;
    return { parts, array };
  }
  return { parts: node.getText().split(".").map((name) => ({ name, line: lineOf(node), args: [] })), array: 0 };
};
const modifiersOf = (nodes) => {
  const out = { words: new Set(), notes: new Set(), line: nodes.length ? lineOf(nodes[0]) : null };
  for (const node of nodes) {
    const note = kid(node, "Annotation");
    if (note) out.notes.add(low(kid(note, "Id").getText()));
    else node.children.forEach((child) => out.words.add(low(child.getText())));
  }
  return out;
};
const declare = (kind, file, node, nameNode, modifiers, owner, name = nameNode.getText()) => {
  const decl = {
    kind, file, name, owner, first: modifiers.line ?? lineOf(node), line: lineOf(nameNode), end: node.stop.line,
    qname: owner ? `${owner.qname}.${name}` : name, words: modifiers.words, notes: modifiers.notes,
  };
  decls.push(decl);
  return decl;
};
const params = (node) => kids(kid(node, "FormalParameterList"), "FormalParameter")
  .map((item) => ({ name: kid(item, "Id").getText(), type: typeRef(kid(item, "TypeRef")) }));

function readType(file, node, modifiers, owner) {
  const kind = is(node, "ClassDeclaration") ? "class" : is(node, "EnumDeclaration") ? "enum" : "interface";
  const type = declare(kind, file, node, kid(node, "Id"), modifiers, owner);
  Object.assign(type, { inner: new Map(), methods: [], constructors: [], fields: new Map(), base: null, faces: [], subs: [], node, blocks: [] });
  type.test = modifiers.notes.has("istest") || Boolean(owner?.test);
  if (kind === "enum") {
    for (const id of kids(kid(node, "EnumConstants"), "Id")) {
      const value = declare("enum-value", file, id, id, { words: new Set(["static"]), notes: new Set() }, type);
      value.of = type;
      type.fields.set(low(value.name), value);
    }
    return type;
  }
  const list = kids(kid(node, "TypeList"), "TypeRef").map(typeRef);
  if (kind === "class") {
    if (kid(node, "TypeRef")) type.baseRef = typeRef(kid(node, "TypeRef"));
    type.faceRefs = list;
  } else type.faceRefs = list;
  type.headLine = lineOf(node);
  const addMethod = (item, mods) => {
    const method = declare("method", file, item, kid(item, "Id"), mods, type);
    method.params = params(kid(item, "FormalParameters"));
    method.returns = kid(item, "TypeRef") ? typeRef(kid(item, "TypeRef")) : null;
    method.body = kid(item, "Block");
    method.test = type.test && (mods.notes.has("istest") || mods.words.has("testmethod"));
    type.methods.push(method);
  };
  for (const item of kids(kid(node, "InterfaceBody"), "InterfaceMethodDeclaration")) addMethod(item, modifiersOf(kids(item, "Modifier")));
  for (const body of kids(kid(node, "ClassBody"), "ClassBodyDeclaration")) {
    const block = kid(body, "Block");
    if (block) { type.blocks.push({ node: block, fixed: token(body, "static") }); continue; }
    const mods = modifiersOf(kids(body, "Modifier"));
    const item = kid(body, "MemberDeclaration")?.children[0];
    if (!item) continue;
    if (is(item, "MethodDeclaration")) addMethod(item, mods);
    else if (is(item, "ConstructorDeclaration")) {
      const made = declare("constructor", file, item, kid(item, "QualifiedName"), mods, type);
      made.params = params(kid(item, "FormalParameters"));
      made.body = kid(item, "Block");
      type.constructors.push(made);
    } else if (is(item, "FieldDeclaration")) {
      for (const one of kids(kid(item, "VariableDeclarators"), "VariableDeclarator")) {
        const constant = mods.words.has("static") && mods.words.has("final");
        const field = declare(constant ? "constant" : "field", file, item, kid(one, "Id"), mods, type);
        field.type = typeRef(kid(item, "TypeRef"));
        field.init = one;
        type.fields.set(low(field.name), field);
      }
    } else if (is(item, "PropertyDeclaration")) {
      const field = declare("property", file, item, kid(item, "Id"), mods, type);
      field.type = typeRef(kid(item, "TypeRef"));
      field.blocks = kids(item, "PropertyBlock");
      type.fields.set(low(field.name), field);
    } else {
      const inner = readType(file, item, mods, type);
      type.inner.set(low(inner.name), inner);
    }
  }
  return type;
}

for (const file of files.filter((name) => /\.(cls|trigger|apex)$/i.test(name))) {
  const { parser } = ApexParserFactory.createLexerAndParser(read(file), new Errors(file));
  if (/\.cls$/i.test(file)) {
    const node = kid(parser.compilationUnit(), "TypeDeclaration");
    const body = node?.children.find((child) => /^(Class|Enum|Interface)Declaration/.test(child.constructor.name));
    // Other languages use the suffix too (LaTeX, Visual Basic 6, ObjectScript): their first lines are no Apex.
    const wrong = errors.find((error) => error[0] === file);
    if (!body || !kid(body, "Id") || (wrong && wrong[1] <= lineOf(body))) { errors.push([file, 0, 0, "no declaration"]); continue; }
    const type = readType(file, body, modifiersOf(kids(node, "Modifier")), null);
    top.set(low(type.name), [...(top.get(low(type.name)) ?? []), type]);
    units.push({ file, type });
  } else if (/\.trigger$/i.test(file)) {
    const node = parser.triggerUnit();
    const [name, object] = kids(node, "Id");
    const trigger = declare("trigger", file, node, name, { words: new Set(), notes: new Set() }, null);
    trigger.end = node.stop.line;
    trigger.object = object.getText();
    trigger.objectLine = lineOf(object);
    trigger.events = kids(node, "TriggerCase").map((item) => low(item.children.map((child) => child.getText()).join(" ")));
    trigger.words = new Set(trigger.events.map((event) => event.replace(" ", "-")));
    units.push({ file, trigger, node });
  } else {
    const node = parser.anonymousUnit();
    const script = { kind: "script", file, name: path.basename(file), qname: path.basename(file), first: 1, line: 1, end: 1e9, owner: null, words: new Set(), notes: new Set() };
    units.push({ file, trigger: script, node });
  }
}
const triggers = units.filter((unit) => unit.trigger?.kind === "trigger").map((unit) => unit.trigger);

// ---------------------------------------------------------------- types
const STANDARD = new Set(("account contact opportunity lead case user task event profile permissionset permissionsetassignment group groupmember "
  + "contentversion contentdocument contentdocumentlink attachment document folder organization asyncapexjob crontrigger campaign campaignmember "
  + "order orderitem product2 pricebook2 pricebookentry quote contract asset individual userrole queuesobject recordtype apexclass apextrigger "
  + "emailmessage emailtemplate note solution opportunitylineitem opportunitycontactrole entitydefinition fielddefinition loginhistory "
  + "holiday businesshours network site domain staticresource apexlog flowinterview flowdefinitionview accountcontactrelation apextestresult "
  + "campaignmemberstatus feeditem feedcomment casecomment opportunitystage userrecordaccess setupentityaccess objectpermissions fieldpermissions "
  + "contentworkspace topic topicassignment knowledgearticleversion accountshare contactpointemail contactpointaddress idea vote paymentgateway").split(" "));
const CUSTOM = /__(c|mdt|e|x|b|share|history|feed|changeevent|tag|kav)$/i;
const sys = (n, ...a) => ({ k: "sys", n: low(n), a });
const cls = (d) => ({ k: "cls", d });
const sobj = (name) => ({ k: "sobj", n: low(name), name, o: objects.get(low(name)) });
const isSobject = (t) => t?.k === "sobj" || (t?.k === "sys" && t.n === "sobject");
const collection = (t) => t?.k === "sys" && ["list", "set", "map", "iterable", "iterator"].includes(t.n);

const supers = (type) => { // nearest first: base classes, then interfaces
  const out = [], seen = new Set();
  const add = (item) => { if (item && !seen.has(item)) { seen.add(item); out.push(item); return true; } return false; };
  for (let at = type; at && add(at); at = at.base);
  for (let index = 0; index < out.length; index++) out[index].faces.forEach(add);
  return out;
};
const outers = (type) => { const out = []; for (let at = type; at; at = at.owner) out.push(at); return out; };
const innerOf = (type, name) => { for (const item of supers(type)) { const hit = item.inner.get(name); if (hit) return hit; } return null; };
const topOf = (name, file) => {
  const found = top.get(name);
  if (!found) return null;
  if (found.length > 1) return found.find((item) => item.file.split("/")[0] === file.split("/")[0]) ?? found[0];
  return found[0];
};
const typeNamed = (name, from, file) => {
  for (const item of outers(from)) {
    if (low(item.name) === name) return item;
    const hit = innerOf(item, name);
    if (hit) return hit;
  }
  return topOf(name, file);
};
const SPACES = new Set(["system", "schema"]);
/** Type a written reference means; `emit(part, decl)` is told every declaration it names. */
function resolveRef(ref, from, file, emit = () => {}) {
  if (!ref) return null;
  let parts = ref.parts;
  const args = parts[parts.length - 1].args.map((item) => resolveRef(item, from, file, emit));
  let out = null;
  let decl = typeNamed(low(parts[0].name), from, file);
  if (decl) {
    for (const part of parts.slice(1)) { const inner = innerOf(decl, low(part.name)); if (!inner) { decl = null; break; } decl = inner; }
    if (decl) { emit(parts[parts.length - 1], decl, parts); out = cls(decl); }
  }
  if (!out) {
    if (parts.length > 1 && SPACES.has(low(parts[0].name))) parts = parts.slice(1);
    const name = parts.map((part) => part.name).join(".");
    if (parts.length === 1 && (CUSTOM.test(name) || STANDARD.has(low(name)))) {
      out = sobj(name);
      emit(parts[0], out.o?.file ? out.o : null, parts);
    } else { out = sys(name, ...args); emit(parts[0], null, parts); }
  }
  for (let count = 0; count < ref.array; count++) out = sys("list", out);
  return out;
}
const everyType = [];
(function collect(list) { for (const type of list) { everyType.push(type); collect([...type.inner.values()]); } })(units.filter((unit) => unit.type).map((unit) => unit.type));
// Base classes first by their plain names, so that inherited inner types can be found afterwards.
for (let round = 0; round < 2; round++)
  for (const type of everyType) {
    if (type.baseRef) { const base = resolveRef(type.baseRef, type.owner ?? type, type.file); type.base = base?.k === "cls" && base.d !== type ? base.d : null; type.baseType = base; }
    type.faces = (type.faceRefs ?? []).map((item) => resolveRef(item, type.owner ?? type, type.file)).filter((item) => item?.k === "cls").map((item) => item.d);
  }
for (const type of everyType) for (const parent of supers(type).slice(1)) parent.subs.push(type);
const refType = (ref, decl) => resolveRef(ref, decl.owner ?? (decl.inner ? decl : null), decl.file);

const NUMBER = ["integer", "long", "double", "decimal"];
/** Cost of passing `arg` for `param`; null = impossible, undefined = unknown. */
function cost(arg, param) {
  if (!param) return undefined;
  const object = param.k === "sys" && param.n === "object";
  if (!arg) return object ? 40 : undefined;
  if (arg.k === "null") return param.k === "sys" && NUMBER.includes(param.n) ? 1 : object ? 2 : 1;
  if (object) return 40;
  if (arg.k === "cls") {
    if (param.k !== "cls") {
      if (param.k === "sys") return supers(arg.d).some((item) => (item.baseType?.k === "sys" && low(item.baseType.n) === param.n)
        || (item.faceRefs ?? []).some((ref) => low(ref.parts.map((part) => part.name).join(".")).replace(/^system\./, "") === param.n)) ? 5 : null;
      return null;
    }
    const at = supers(arg.d).indexOf(param.d);
    return at < 0 ? null : at;
  }
  if (arg.k === "sobj") return param.k === "sobj" ? (param.n === arg.n ? 0 : null) : param.k === "sys" && param.n === "sobject" ? 5 : null;
  if (arg.n === "object") return param.k === "sys" && param.n === "object" ? 0 : null;
  if (arg.n === "sobject") return param.k === "sys" && param.n === "sobject" ? 0 : param.k === "sobj" ? 20 : null;
  if (arg.soql && isSobject(param)) return 3 + (cost(arg.a[0], param) ?? 5);
  if (param.k !== "sys") return null;
  if (arg.n === param.n) {
    if (!collection(arg)) return 0;
    let sum = 0;
    for (let index = 0; index < Math.max(arg.a.length, param.a.length); index++) {
      const one = cost(arg.a[index], param.a[index]);
      if (one === undefined) return undefined;
      if (one === null) return null;
      sum += one;
    }
    return sum;
  }
  if (["list", "set"].includes(arg.n) && param.n === "iterable") return 10;
  const [a, b] = [NUMBER.indexOf(arg.n), NUMBER.indexOf(param.n)];
  if (a >= 0 && b >= 0) return b > a ? b - a : arg.n === "double" || arg.n === "decimal" ? (b >= 2 ? 1 : null) : null;
  if ((arg.n === "id" && param.n === "string") || (arg.n === "string" && param.n === "id")) return 2;
  if (arg.n === "date" && param.n === "datetime") return 2;
  if (param.n === "exception" && /exception$/.test(arg.n)) return 3;
  const known = (n) => ["string", "id", "boolean", "date", "datetime", "time", "blob", "list", "set", "map", "type", "sobjecttype", "sobjectfield", "triggeroperation", ...NUMBER].includes(n);
  return known(arg.n) || known(param.n) ? null : undefined;
}
/** Declarations of `list` that fit the arguments: {state, targets}. */
function choose(list, args) {
  const seen = new Set();
  const fit = [];
  for (const item of list) {
    if (item.params.length !== args.length) continue;
    const types = item.params.map((param) => refType(param.type, item));
    const mark = item.params.map((param) => low(param.type.parts.map((part) => part.name + part.args.map((arg) => arg.parts.map((x) => x.name).join(".")).join()).join(".")) + param.type.array).join("|");
    if (seen.has(mark)) continue; // overridden nearer
    seen.add(mark);
    const costs = types.map((type, index) => cost(args[index], type));
    fit.push({ item, costs, sum: costs.reduce((sum, one) => sum + (one ?? 0), 0) });
  }
  const possible = fit.filter((one) => !one.costs.includes(null));
  if (fit.length === 1) return { state: "resolved", targets: [fit[0].item], by: list.length > 1 ? "arity" : "one" };
  if (possible.length === 1) return { state: "resolved", targets: [possible[0].item], by: "types" };
  if (!possible.length) return fit.length ? { state: "ambiguous", targets: fit.map((one) => one.item) } : { state: "unknown", targets: [] };
  const certain = possible.every((one) => !one.costs.includes(undefined));
  const best = Math.min(...possible.map((one) => one.sum));
  const winners = possible.filter((one) => one.sum === best);
  // An argument whose type is unknown leaves every candidate that differs there open.
  if (certain && winners.length === 1) return { state: "resolved", targets: [winners[0].item], by: "types" };
  return { state: "ambiguous", targets: (certain ? winners : possible).map((one) => one.item) };
}

// ---------------------------------------------------------------- platform results
const S = sys("String"), I = sys("Integer"), B = sys("Boolean"), O = sys("Object"), L = (t) => sys("List", t);
const FIXED = {
  string: { split: L(S), length: I, indexof: I, lastindexof: I, compareto: I, countmatches: I, codepointat: I, hashcode: I, getchars: L(I), contains: B, startswith: B, endswith: B, equals: B, equalsignorecase: B, isblank: B, isnotblank: B, isempty: B, isnotempty: B, isnumeric: B, isalpha: B, isalphanumeric: B, isalllowercase: B, isalluppercase: B, containsignorecase: B, startswithignorecase: B, containsonly: B, containsnone: B, containsany: B, iswhitespace: B, "*": S },
  id: { getsobjecttype: sys("SObjectType"), valueof: sys("Id"), to15: S, "*": S },
  integer: { format: S, valueof: I, "*": null }, long: { format: S, intvalue: I, valueof: sys("Long") },
  decimal: { format: S, toplainstring: S, intvalue: I, longvalue: sys("Long"), doublevalue: sys("Double"), scale: I, precision: I, round: sys("Long"), "*": sys("Decimal") },
  double: { format: S, intvalue: I, longvalue: sys("Long"), round: sys("Long"), "*": sys("Double") },
  boolean: { valueof: B }, blob: { tostring: S, size: I, valueof: sys("Blob"), topdf: sys("Blob") },
  date: { year: I, month: I, day: I, daysbetween: I, monthsbetween: I, daysinmonth: I, dayofyear: I, issameday: B, isleapyear: B, format: S, "*": sys("Date") },
  datetime: { gettime: sys("Long"), date: sys("Date"), dategmt: sys("Date"), time: sys("Time"), year: I, month: I, day: I, hour: I, minute: I, second: I, format: S, formatgmt: S, formatlong: S, issameday: B, "*": sys("Datetime") },
  time: { "*": null, newinstance: sys("Time") },
  system: { now: sys("Datetime"), today: sys("Date"), currenttimemillis: sys("Long"), enqueuejob: sys("Id"), schedule: S, schedulebatch: S, isbatch: B, isfuture: B, isqueueable: B, isscheduled: B, requestversion: sys("Version") },
  json: { serialize: S, serializepretty: S, deserialize: O, deserializestrict: O, deserializeuntyped: O, creategenerator: sys("JSONGenerator"), createparser: sys("JSONParser") },
  type: { forname: sys("Type"), newinstance: O, getname: S, tostring: S, isassignablefrom: B },
  database: { query: { ...L(sys("SObject")), soql: true }, querywithbinds: { ...L(sys("SObject")), soql: true }, countquery: I, executebatch: sys("Id"), getquerylocator: sys("Database.QueryLocator"), setsavepoint: sys("System.Savepoint") },
  sobject: { get: O, put: O, getsobjecttype: sys("SObjectType"), getsobject: sys("SObject"), getsobjects: L(sys("SObject")), isset: B, isclone: B, haserrors: B, getpopulatedfieldsasmap: sys("Map", S, O) },
  userinfo: { getuserid: sys("Id"), getprofileid: sys("Id"), getorganizationid: sys("Id"), "*": S },
  sobjecttype: { getdescribe: sys("DescribeSObjectResult"), newsobject: sys("SObject") },
  describesobjectresult: { getname: S, getlabel: S, getkeyprefix: S, isaccessible: B, iscreateable: B, isupdateable: B, isdeletable: B, isqueryable: B, getsobjecttype: sys("SObjectType") },
  sobjectfield: { getdescribe: sys("DescribeFieldResult"), tostring: S }, describefieldresult: { getname: S, getlabel: S, getsobjectfield: sys("SObjectField"), getrelationshipname: S, isaccessible: B, isnillable: B, isupdateable: B, iscreateable: B },
  math: { "*": null, random: sys("Double"), round: I }, string_: {}, encodingutil: { base64encode: S, base64decode: sys("Blob"), urlencode: S, urldecode: S, converttohex: S, convertfromhex: sys("Blob") },
  crypto: { "*": sys("Blob"), getrandominteger: I, getrandomlong: sys("Long") }, uuid: { randomuuid: sys("UUID"), tostring: S },
  request: { getcurrent: sys("Request"), getrequestid: S, getquiddity: sys("Quiddity") },
  httpresponse: { getbody: S, getstatuscode: I, getstatus: S, getbodyasblob: sys("Blob"), getheader: S }, http: { send: sys("HttpResponse") },
  schema: { getglobaldescribe: sys("Map", S, sys("SObjectType")) }, assert: {}, test: { isrunningtest: B, getstandardpricebookid: sys("Id") },
  limits: { "*": I }, "database.querylocator": { iterator: sys("Database.QueryLocatorIterator"), getquery: S }, url: { toexternalform: S, "*": sys("Url") },
  restcontext: {}, "database.batchablecontext": { getjobid: sys("Id") }, queueablecontext: { getjobid: sys("Id") }, schedulablecontext: { gettriggerid: sys("Id") },
};
const EXCEPTION = { getmessage: S, getstacktracestring: S, gettypename: S, getlinenumber: I, getcause: sys("Exception"), getdmlmessage: S, getnumdml: I };
const ofField = (t, name) => { // field of a record
  const key = low(name);
  const field = t.o?.fields.get(key);
  if (/__r$/.test(key)) {
    const source = [...(t.o?.fields.values() ?? [])].find((item) => low(item.name) === key.replace(/__r$/, "__c"));
    if (source?.to) return { t: sobj(source.to), field: source };
    for (const object of objects.values()) for (const item of object.fields.values())
      if (item.relation && low(item.relation) + "__r" === key && item.to && low(item.to) === t.n) return { t: L(sobj(object.name)), field: item, child: object };
    return { t: null, field: null };
  }
  if (field) {
    const kind = field.type;
    const map = { Text: S, TextArea: S, LongTextArea: S, Html: S, Picklist: S, Email: S, Phone: S, Url: S, AutoNumber: S, Number: sys("Decimal"), Currency: sys("Decimal"), Percent: sys("Decimal"), Checkbox: B, Date: sys("Date"), DateTime: sys("Datetime"), Time: sys("Time"), Lookup: sys("Id"), MasterDetail: sys("Id"), MetadataRelationship: S, MultiselectPicklist: S };
    return { t: map[kind] ?? null, field };
  }
  if (key === "id" || /id$/.test(key)) return { t: sys("Id"), field: null };
  if (["name", "developername", "masterlabel", "qualifiedapiname", "title", "email", "phone", "lastname", "firstname", "description", "subject", "status", "body", "website", "industry", "shippingstreet", "shippingcity", "shippingstate", "shippingcountry", "billingcity", "namespaceprefix", "username"].includes(key) && !(key === "body")) return { t: S, field: null };
  if (/date$/.test(key)) return { t: key === "createddate" || key === "lastmodifieddate" ? sys("Datetime") : sys("Date"), field: null };
  if (key === "amount" || key === "annualrevenue") return { t: sys("Decimal"), field: null };
  if (key === "numberofemployees") return { t: I, field: null };
  if (["owner", "createdby", "lastmodifiedby", "manager"].includes(key)) return { t: sobj("User"), field: null };
  if (key === "parent" && t.n === "account") return { t: sobj("Account"), field: null };
  if (STANDARD.has(key)) return { t: sobj(name), field: null };
  if (key.endsWith("s") && STANDARD.has(key.slice(0, -1))) return { t: L(sobj(name.slice(0, -1))), field: null };
  if (key === "opportunities") return { t: L(sobj("Opportunity")), field: null };
  return { t: null, field: null };
};

// ---------------------------------------------------------------- bodies
const sites = [];
const place = (decl) => `${decl.file}:${decl.line}:${decl.qname}`;
class Body {
  constructor(file, type, owner, fixed) { Object.assign(this, { file, type, owner, fixed, scopes: [new Map()] }); }
  site(form, line, state, text, targets = [], dispatch = [], needs = "") {
    sites.push([form, this.file, line, this.owner.first, this.owner.qname, state, text.replace(/\s+/g, " ").slice(0, 80), targets.map(place).join(";"), dispatch.map(place).join(";"), needs]);
  }
  bind(name, type) { this.scopes[this.scopes.length - 1].set(low(name), type); }
  within(work) { this.scopes.push(new Map()); work(); this.scopes.pop(); }
  use(ref, form = "type") {
    return resolveRef(ref, this.type, this.file, (part, decl, parts) => this.site(decl?.kind === "object" ? "object" : form, part.line, decl ? "resolved" : "external", parts.map((item) => item.name).join("."), decl ? [decl] : []));
  }
  // --- names
  fieldIn(type, name, onlyStatic) {
    for (const item of supers(type)) { const hit = item.fields.get(name); if (hit && (!onlyStatic || hit.words.has("static"))) return hit; }
    return null;
  }
  fieldType(field) { return field.kind === "enum-value" ? cls(field.of) : refType(field.type, field); }
  touch(field, line, text) {
    const form = { "enum-value": "enum value", constant: "constant", property: "property", field: "field" }[field.kind];
    this.site(form, line, "resolved", text, [field]);
    return { t: this.fieldType(field) };
  }
  name(node, asType = false) {
    const text = node.getText(), key = low(text), line = lineOf(node);
    if (!asType) {
      for (let index = this.scopes.length - 1; index >= 0; index--) if (this.scopes[index].has(key)) return { t: this.scopes[index].get(key) };
      for (const [index, type] of outers(this.type).entries()) { const field = this.fieldIn(type, key, index > 0); if (field) return this.touch(field, line, text); }
    }
    const type = typeNamed(key, this.type, this.file);
    if (type) { this.site("static receiver", line, "resolved", text, [type]); return { t: cls(type), fixed: true }; }
    if (CUSTOM.test(text) || STANDARD.has(key)) {
      const t = sobj(text);
      this.site("object", line, t.o?.file ? "resolved" : "external", text, t.o?.file ? [t.o] : []);
      return { t, fixed: true };
    }
    return { t: sys(text), fixed: true, bare: true };
  }
  member(left, node, expression) {
    const text = node.getText(), key = low(text), line = lineOf(node);
    let t = left.t;
    if (!t) return { t: null };
    if (t.soql) t = t.a[0];
    if (t.k === "cls") {
      const field = this.fieldIn(t.d, key, false);
      if (field) return this.touch(field, line, expression.getText());
      if (left.fixed) {
        const inner = innerOf(t.d, key);
        if (inner) { this.site("static receiver", line, "resolved", expression.getText(), [inner]); return { t: cls(inner), fixed: true }; }
      }
      this.site("field", line, "unknown", expression.getText());
      return { t: null };
    }
    if (t.k === "sobj") {
      if (left.fixed && ["sobjecttype", "fields"].includes(key)) return { t: key === "fields" ? t : sys("SObjectType"), fixed: key === "fields" };
      const { t: type, field } = ofField(t, text);
      if (field) this.site("record field", line, "resolved", expression.getText(), [field]);
      else if (/__(c|r)$/.test(key)) this.site("record field", line, t.o ? "external" : "external", expression.getText());
      return { t: left.fixed ? sys("SObjectField") : type };
    }
    if (t.k === "sys") {
      if (left.fixed) {
        if (t.n === "trigger") {
          const object = this.owner.object ? sobj(this.owner.object) : sys("SObject");
          return { t: { new: L(object), old: L(object), newmap: sys("Map", sys("Id"), object), oldmap: sys("Map", sys("Id"), object), size: I, operationtype: sys("TriggerOperation") }[key] ?? B };
        }
        if (t.n === "label") {
          const label = labels.get(key);
          this.site("label", line, label ? "resolved" : "external", expression.getText(), label ? [label] : []);
          return label || key !== "c" ? { t: S } : { t, fixed: true };
        }
        if (left.bare && SPACES.has(t.n)) {
          if (CUSTOM.test(text) || STANDARD.has(key)) return this.name(node, true);
          return { t: sys(text), fixed: true };
        }
        if (t.n === "sobjecttype") return this.name(node, true);
        if (left.bare) return { t: sys(`${t.n}.${text}`), fixed: true };
        if (/^triggeroperation/.test(t.n)) return { t: sys("TriggerOperation") };
      }
    }
    return { t: null };
  }
  // --- calls
  args(node) { return kids(kid(node, "ExpressionList") ?? node, "").concat((kid(node, "ExpressionList")?.children ?? []).filter((child) => child.children)).map((item) => this.value(item).t); }
  methods(type, name) { return supers(type).flatMap((item) => item.methods.filter((method) => low(method.name) === name)); }
  dispatch(method) {
    if (!method || method.kind !== "method" || method.words.has("static")) return [];
    return method.owner.subs.flatMap((sub) => sub.methods.filter((other) => low(other.name) === low(method.name) && other.params.length === method.params.length));
  }
  invoke(list, args, line, text, form = "call", receiver = "own") {
    const { state, targets, by } = choose(list, args);
    if (state === "unknown") { this.site(form, line, "unknown", text); return null; }
    this.site(form, line, state, text, targets, targets.flatMap((target) => this.dispatch(target)), `${receiver}, ${by ?? state}`);
    const types = targets.map((target) => target.returns && refType(target.returns, target));
    return targets.length === 1 || types.every((type) => JSON.stringify(type?.n ?? type?.d?.qname) === JSON.stringify(types[0]?.n ?? types[0]?.d?.qname)) ? types[0] ?? null : null;
  }
  construct(type, args, line, text) {
    const shown = type.constructors;
    if (!shown.length) { this.site("new", line, "resolved", text, [type]); return; }
    const { state, targets, by } = choose(shown, args);
    if (state === "unknown") this.site("new", line, "resolved", text, [type]);
    else this.site(shown.length > 1 ? "new overloaded" : "new", line, state, text, targets, [], `new, ${by ?? state}`);
  }
  own(node) { // `f(..)`, `this(..)`, `super(..)`
    const args = this.args(node), line = lineOf(node), id = kid(node, "Id");
    if (!id) {
      const target = token(node, "this") ? this.type : this.type.base;
      if (target) this.construct(target, args, line, `${node.children[0].getText()}(${args.length})`);
      return { t: null };
    }
    const name = low(id.getText());
    const local = this.owner.localMethods?.filter((method) => low(method.name) === name);
    if (local?.length) return { t: this.invoke(local, args, line, id.getText()) };
    for (const type of outers(this.type)) { const found = this.methods(type, name).filter((item) => item.params.length === args.length); if (found.length) return { t: this.invoke(found, args, line, id.getText()) }; }
    this.site("call", line, outers(this.type).some((type) => supers(type).some((item) => item.baseType?.k === "sys")) ? "external" : "unknown", id.getText());
    return { t: null };
  }
  receiver(node) {
    if (node === "super") return "super";
    while (is(node, "SubExpression") || is(node, "PrimaryExpression")) node = node.children.find((child) => child.children);
    if (is(node, "ThisPrimary")) return "this";
    if (is(node, "IdPrimary")) return this.scopes.some((scope) => scope.has(low(node.getText()))) ? "local or parameter" : "own field";
    if (is(node, "NewExpression")) return "new T()";
    if (is(node, "CastExpression")) return "cast";
    if (is(node, "ArrayExpression")) return "element of a collection";
    if (is(node, "MethodCallExpression")) return "result of a call";
    if (is(node, "DotExpression")) {
      const [left, right] = node.children.filter((child) => child.children);
      if (is(right, "DotMethodCall")) return ["get", "remove", "next", "values", "put"].includes(low(right.children[0].getText())) ? "element of a collection" : "result of a call";
      return low(left.getText()) === "this" ? "own field" : "field of a value or type";
    }
    return "other expression";
  }
  async(name, node, args, line) {
    const jobs = { "system.enqueuejob": ["execute"], "database.executebatch": ["start", "execute", "finish"], "system.schedule": ["execute"], "system.schedulebatch": ["start", "execute", "finish"] }[name];
    const job = jobs && args.find((arg) => arg?.k === "cls");
    if (job) for (const method of jobs) {
      const found = this.methods(job.d, method)[0];
      if (found) this.site("job", line, "resolved", `${name} ${job.d.qname}`, [found], this.dispatch(found));
    }
  }
  fire(operation, t, line, text) {
    if (!t) return;
    const record = collection(t) ? t.a[0] : t;
    if (record?.k !== "sobj") return;
    const found = triggers.filter((trigger) => low(trigger.object) === record.n && trigger.events.some((event) => event.endsWith(operation)));
    if (found.length) this.site("fires trigger", line, "resolved", text, found);
  }
  call(leftNode, left, node, whole) { // `left.name(..)`
    const id = node.children[0], key = low(id.getText()), line = lineOf(id), args = this.args(node);
    const text = whole.getText();
    let t = left.t;
    if (t?.soql && !(key in { size: 1, isempty: 1, get: 1 })) t = t.a[0];
    if (!t) { this.site("call", line, "unknown", text); return { t: null }; }
    if (t.k === "cls") {
      const type = t.d;
      if (type.kind === "enum") return { t: { name: S, ordinal: I, values: L(t), valueof: t }[key] ?? null };
      const found = this.methods(type, key);
      if (found.length) {
        const result = this.invoke(found, args, line, text, leftNode === "super" ? "super call" : left.fixed ? "static call" : "call", left.fixed ? "type name" : this.receiver(leftNode));
        return { t: result };
      }
      if (supers(type).some((item) => item.baseType?.k === "sys") || ["tostring", "hashcode", "equals", "clone"].includes(key)) { this.site("call", line, "external", text); return { t: EXCEPTION[key] ?? (key === "tostring" ? S : null) }; }
      this.site("call", line, supers(type).some((item) => (item.faceRefs ?? []).length) ? "external" : "unknown", text);
      return { t: null };
    }
    if (t.k === "sobj" || t.n === "sobject") return { t: key === "clone" ? t : key === "getinstance" || key === "getorgdefaults" || key === "getvalues" ? t : key === "getall" ? sys("Map", S, t) : FIXED.sobject[key] ?? null };
    if (left.fixed) {
      const space = left.bare || t.n.includes(".") ? t.n : t.n;
      this.async(`${space}.${key}`, node, args, line);
      if (space === "type" && key === "forname") {
        const literal = /'([\w.]+)'/.exec(node.getText())?.[1];
        const named = literal && typeNamed(low(literal.split(".").pop()), null, this.file);
        if (named) this.site("type by name", line, "resolved", literal, [named]);
      }
      if (space === "database" && ["insert", "update", "delete", "undelete", "upsert", "merge", "insertimmediate"].includes(key)) {
        for (const operation of key === "upsert" ? ["insert", "update"] : [key]) this.fire(operation, args[0], line, `${space}.${key}`);
        const one = sys(`Database.${{ insert: "Save", update: "Save", delete: "Delete", undelete: "Undelete", upsert: "Upsert", merge: "Merge" }[key] ?? "Save"}Result`);
        return { t: args[0] ? (collection(args[0]) ? L(one) : one) : null };
      }
      if (space === "eventbus" && key === "publish") { this.fire("insert", args[0], line, "EventBus.publish"); return { t: args[0] ? (collection(args[0]) ? L(sys("Database.SaveResult")) : sys("Database.SaveResult")) : null }; }
      if (space === "dataweave.script" && key === "createscript") {
        const literal = /'([^']+)'/.exec(node.getText())?.[1];
        const script = literal && weaves.get(low(literal));
        this.site("dataweave", line, script ? "resolved" : "unknown", text, script ? [script] : []);
      }
      if (["integer", "long", "decimal", "double", "date", "datetime", "blob", "id"].includes(space) && key === "valueof") return { t: sys(space) };
      if (space === "string" && key === "valueof") return { t: S };
    }
    if (collection(t)) {
      const element = t.a[0];
      const map = t.n === "map";
      return { t: { get: map ? t.a[1] : element, remove: map ? t.a[1] : t.n === "set" ? B : element, next: element, put: t.a[1], values: map ? L(t.a[1]) : null, keyset: map ? sys("Set", element) : null, clone: t, deepclone: t, iterator: sys("Iterator", element), size: I, indexof: I, isempty: B, contains: B, containskey: B, hasnext: B, getsobjecttype: sys("SObjectType") }[key] ?? null };
    }
    const table = FIXED[t.n.replace(/^(system|schema)\./, "")];
    if (key in EXCEPTION && /exception$/.test(t.n)) return { t: EXCEPTION[key] };
    if (key === "newinstance" && left.fixed && ["date", "datetime", "time"].includes(t.n)) return { t: sys(t.n) };
    if (key === "name" && !args.length && t.n !== "string") return { t: S }; // value of a platform enum
    if (key === "abs" || key === "max" || key === "min" || key === "mod") return { t: args[0] };
    return { t: table ? (key in table ? table[key] : table["*"] ?? (key === "tostring" ? S : null)) : key === "tostring" ? S : null };
  }
  create(node) {
    const creator = kid(node, "Creator"), created = kid(creator, "CreatedName");
    const pairs = kids(created, "IdCreatedNamePair");
    const ref = { array: 0, parts: pairs.map((pair) => ({ name: pair.children[0].getText(), line: lineOf(pair), args: kids(kid(pair, "TypeList"), "TypeRef").map(typeRef) })) };
    if (kid(creator, "ArrayCreatorRest")) ref.array = 1;
    let named = null;
    const t = resolveRef(ref, this.type, this.file, (part, decl, parts) => {
      if (parts === ref.parts) { named = decl; if (decl && decl.kind !== "object" && !ref.array) return; }
      this.site(decl?.kind === "object" ? "object" : "type", part.line, decl ? "resolved" : "external", parts.map((item) => item.name).join("."), decl ? [decl] : []);
    });
    const rest = kid(creator, "ClassCreatorRest");
    if (rest) {
      const list = kid(kid(rest, "Arguments"), "ExpressionList");
      if (t?.k === "sobj") { // `new Account(Name = 'x')`
        for (const item of list?.children.filter((child) => child.children) ?? []) {
          if (is(item, "AssignExpression")) { this.member({ t }, item.children[0], item.children[0]); this.value(item.children[2]); } else this.value(item);
        }
        return { t };
      }
      const args = (list?.children ?? []).filter((child) => child.children).map((item) => this.value(item).t);
      if (t?.k === "cls") this.construct(t.d, args, lineOf(created), `new ${created.getText()}(${args.length})`);
      const weave = low(ref.parts[0].name) === "dataweavescriptresource" && ref.parts[1];
      if (weave) { const script = weaves.get(low(weave.name)); this.site("dataweave", weave.line, script ? "resolved" : "unknown", created.getText(), script ? [script] : []); }
      return { t };
    }
    this.visitChildren(creator.children[1]);
    return { t };
  }
  // --- SOQL
  query(node, parent = null) {
    const from = kid(node, "FromNameList");
    let first = null;
    const aliases = new Map();
    for (const name of kids(from, "FieldName")) {
      const text = name.getText();
      let t;
      if (parent) {
        const { t: list, field, child } = ofField(parent, text);
        t = list?.a?.[0] ?? null;
        if (child?.file || field) this.site("query object", lineOf(name), "resolved", text, [child?.file ? child : field]);
        else this.site("query object", lineOf(name), "external", text);
      } else {
        t = sobj(text);
        this.site("query object", lineOf(name), t.o?.file ? "resolved" : "external", text, t.o?.file ? [t.o] : []);
      }
      first ??= t;
      const alias = from.children[from.children.indexOf(name) + 1];
      if (is(alias, "SoqlId")) aliases.set(low(alias.getText()), t);
    }
    const scan = (item, inType) => {
      if (!item.children) return;
      if (item === from) return;
      if (is(item, "SubQuery")) { this.query(item, isIn(item) ? null : first); return; }
      if (is(item, "BoundExpression")) { item.children.filter((child) => child.children).forEach((child) => this.value(child)); return; }
      if (is(item, "WhenClause")) { const [head, list] = [kid(item, "FieldName"), kid(item, "FieldNameList")]; const t = sobj(head.getText()); kids(list, "FieldName").forEach((name) => this.path(name, t, aliases)); return; }
      if (is(item, "FieldName")) { this.path(item, first, aliases); return; }
      item.children.forEach((child) => scan(child));
    };
    const isIn = (item) => { for (let at = item.parentCtx; at && at !== node; at = at.parentCtx) if (is(at, "Value")) return true; return false; };
    node.children.forEach((child) => scan(child));
    const text = low(kid(node, "SelectList")?.getText() ?? "");
    if (text === "count()") return { t: I };
    const aggregate = kid(node, "GroupByClause") || /^(count|sum|min|max|avg|count_distinct)\(/.test(text);
    return { t: { ...L(aggregate ? sys("AggregateResult") : first), soql: true } };
  }
  path(node, start, aliases) {
    let t = start;
    const names = kids(node, "SoqlId");
    names.forEach((part, index) => {
      const text = part.getText();
      if (index === 0 && names.length > 1 && (aliases.has(low(text)) || (start && low(text) === start.n))) { t = aliases.get(low(text)) ?? start; return; }
      if (!t || t.k !== "sobj") return;
      const { t: next, field } = ofField(t, text);
      if (field) this.site("query field", lineOf(part), "resolved", node.getText(), [field]);
      else if (/__(c|r)$/i.test(text)) this.site("query field", lineOf(part), "external", node.getText());
      t = next?.n === "list" ? next.a[0] : next;
    });
  }
  // --- expressions
  value(node) {
    if (!node?.children) return { t: null };
    const name = node.constructor.name.replace(/Context$/, "");
    const inner = node.children.filter((child) => child.children);
    switch (name) {
      case "PrimaryExpression": return this.value(inner[0]);
      case "SubExpression": return this.value(inner[0]);
      case "IdPrimary": return this.name(kid(node, "Id"));
      case "ThisPrimary": return { t: this.type ? cls(this.type) : null };
      case "SuperPrimary": return { t: this.type?.base ? cls(this.type.base) : this.type?.baseType ?? null };
      case "LiteralPrimary": {
        const text = node.getText();
        return { t: /^'/.test(text) ? S : /^(true|false)$/i.test(text) ? B : /^null$/i.test(text) ? { k: "null" } : /l$/i.test(text) ? sys("Long") : /d$/i.test(text) ? sys("Double") : /\./.test(text) ? sys("Decimal") : I };
      }
      case "TypeRefPrimary": this.use(typeRef(kid(node, "TypeRef")), "class literal"); return { t: sys("Type") };
      case "SoqlPrimary": return this.query(kid(kid(node, "SoqlLiteral"), "Query"));
      case "SoslPrimary": this.sosl(node); return { t: L(L(sys("SObject"))) };
      case "NewExpression": return this.create(node);
      case "MethodCallExpression": return this.own(kid(node, "MethodCall"));
      case "CastExpression": { this.value(inner[1]); return { t: this.use(typeRef(inner[0]), "cast") }; }
      case "InstanceOfExpression": this.value(inner[0]); this.use(typeRef(inner[1]), "instanceof"); return { t: B };
      case "DotExpression": {
        const left = this.value(inner[0]);
        const right = inner[1];
        const isSuper = low(inner[0].getText()) === "super";
        return is(right, "DotMethodCall") ? this.call(isSuper ? "super" : inner[0], left, right, node) : this.member(left, right, node);
      }
      case "ArrayExpression": { const left = this.value(inner[0]).t; this.value(inner[1]); return { t: left?.n === "list" ? left.a[0] : null }; }
      case "AssignExpression": { const left = this.value(inner[0]); this.value(inner[1]); return { t: left.t }; }
      case "CondExpression": { this.value(inner[0]); const [a, b] = [this.value(inner[1]).t, this.value(inner[2]).t]; return { t: a && a.k !== "null" ? (b && b.k === "cls" && a.k === "cls" && a.d !== b.d && supers(a.d).includes(b.d) ? b : a) : b }; }
      case "CoalExpression": { const [a, b] = inner.map((item) => this.value(item).t); return { t: a ?? b }; }
      case "Arth1Expression": case "Arth2Expression": {
        const [a, b] = inner.map((item) => this.value(item).t);
        if (name === "Arth2Expression" && (a?.n === "string" || b?.n === "string") && token(node, "+")) return { t: S };
        if (a?.n === "date" || a?.n === "datetime") return { t: a };
        const [x, y] = [NUMBER.indexOf(a?.n), NUMBER.indexOf(b?.n)];
        return { t: x < 0 || y < 0 ? null : sys(NUMBER[Math.max(x, y)]) };
      }
      case "PostOpExpression": case "PreOpExpression": return { t: this.value(inner[0]).t };
      case "NegExpression": this.value(inner[0]); return { t: B };
      case "CmpExpression": case "EqualityExpression": case "LogAndExpression": case "LogOrExpression": inner.forEach((item) => this.value(item)); return { t: B };
      case "BitAndExpression": case "BitOrExpression": case "BitNotExpression": case "BitExpression": { const t = inner.map((item) => this.value(item).t); return { t: t[0] }; }
      default: this.visit(node); return { t: null };
    }
  }
  sosl(node) {
    const scan = (item) => {
      if (!item.children) return;
      if (is(item, "BoundExpression")) { item.children.filter((child) => child.children).forEach((child) => this.value(child)); return; }
      if (is(item, "FieldSpec")) {
        const id = kid(item, "SoslId") ?? kid(item, "SoqlId") ?? item.children[0];
        const t = sobj(id.getText());
        this.site("query object", lineOf(item), t.o?.file ? "resolved" : "external", id.getText(), t.o?.file ? [t.o] : []);
      }
      item.children.forEach(scan);
    };
    scan(node);
  }
  // --- statements
  visitChildren(node) { (node?.children ?? []).forEach((child) => this.visit(child)); }
  visit(node) {
    if (!node?.children) return;
    const name = node.constructor.name.replace(/Context$/, "");
    if (/(Expression|Primary)$/.test(name) && !["ParExpression", "BoundExpression"].includes(name)) { this.value(node); return; }
    switch (name) {
      case "Block": this.within(() => this.visitChildren(node)); return;
      case "LocalVariableDeclaration": {
        const type = this.use(typeRef(kid(node, "TypeRef")));
        for (const one of kids(kid(node, "VariableDeclarators"), "VariableDeclarator")) {
          this.visit(one.children[2]);
          this.bind(kid(one, "Id").getText(), type);
        }
        return;
      }
      case "ForStatement": this.within(() => this.visitChildren(node)); return;
      case "EnhancedForControl": {
        const type = this.use(typeRef(kid(node, "TypeRef")));
        this.value(node.children[node.children.length - 1]);
        this.bind(kid(node, "Id").getText(), type);
        return;
      }
      case "CatchClause": this.within(() => { this.bind(kid(node, "Id").getText(), this.use(typeRef(kid(node, "QualifiedName")), "catch")); this.visit(kid(node, "Block")); }); return;
      case "SwitchStatement": {
        const on = this.value(node.children[2]).t;
        for (const control of kids(node, "WhenControl")) this.within(() => {
          const when = kid(control, "WhenValue");
          if (kid(when, "TypeRef")) this.bind(kid(when, "Id").getText(), this.use(typeRef(kid(when, "TypeRef")), "when type"));
          else for (const literal of kids(when, "WhenLiteral")) {
            const label = kid(literal, "QualifiedName");
            if (!label) continue;
            const last = label.getText().split(".").pop();
            const value = on?.k === "cls" ? on.d.fields.get(low(last)) : null;
            if (value) this.touch(value, lineOf(label), label.getText());
            else this.site("enum value", lineOf(label), on?.k === "sys" ? "external" : "unknown", label.getText());
          }
          this.visit(kid(control, "Block"));
        });
        return;
      }
      case "InsertStatement": case "UpdateStatement": case "DeleteStatement": case "UndeleteStatement": case "UpsertStatement": case "MergeStatement": {
        const word = low(node.children[0].getText());
        const t = this.value(node.children.find((child) => child.children && !is(child, "AccessLevel"))).t;
        for (const operation of word === "upsert" ? ["insert", "update"] : [word]) this.fire(operation, t, lineOf(node), word);
        return;
      }
      default: this.visitChildren(node);
    }
  }
}
const header = (type) => {
  const body = new Body(type.file, type.owner ?? type, type, true);
  const note = (ref, form) => resolveRef(ref, type.owner ?? type, type.file, (part, decl, parts) => body.site(parts === ref.parts ? form : "type", part.line, decl ? "resolved" : "external", parts.map((item) => item.name).join("."), decl ? [decl] : []));
  if (type.baseRef) note(type.baseRef, "extends");
  for (const ref of type.faceRefs ?? []) note(ref, type.kind === "interface" ? "extends" : "implements");
};
function runType(type) {
  header(type);
  for (const method of [...type.methods, ...type.constructors]) {
    const body = new Body(type.file, type, method, method.words.has("static"));
    if (method.returns) body.use(method.returns);
    for (const param of method.params) body.bind(param.name, body.use(param.type));
    if (method.body) body.visit(method.body);
  }
  for (const field of type.fields.values()) {
    if (field.kind === "enum-value") continue;
    const body = new Body(type.file, type, type, true);
    const t = body.use(field.type);
    if (field.init) body.visit(field.init.children[2]);
    if (field.blocks) {
      const inside = new Body(type.file, type, field, field.words.has("static"));
      for (const block of field.blocks) inside.within(() => { if (kid(block, "Setter")) inside.bind("value", t); inside.visit(kid(kid(block, "Getter") ?? kid(block, "Setter"), "Block")); });
    }
  }
  for (const block of type.blocks) new Body(type.file, type, type, block.fixed).visit(block.node);
  for (const inner of type.inner.values()) runType(inner);
}
for (const unit of units) {
  if (unit.type) { runType(unit.type); continue; }
  const body = new Body(unit.file, null, unit.trigger, false);
  if (unit.trigger.object) { const t = sobj(unit.trigger.object); body.site("trigger object", unit.trigger.objectLine, t.o?.file ? "resolved" : "external", unit.trigger.object, t.o?.file ? [t.o] : []); }
  const block = kid(unit.node, "TriggerBlock") ?? kid(unit.node, "AnonymousBlock");
  const members = (block?.children ?? []).filter((child) => /BlockMember/.test(child.constructor.name));
  unit.trigger.localMethods = [];
  for (const member of members) {
    const item = kid(kid(member, "AnonymousMemberDeclaration") ?? kid(member, "TriggerMemberDeclaration"), "MethodDeclaration");
    if (item) { const method = declare("method", unit.file, item, kid(item, "Id"), modifiersOf(kids(member, "Modifier")), null); method.params = params(kid(item, "FormalParameters")); method.returns = kid(item, "TypeRef") ? typeRef(kid(item, "TypeRef")) : null; method.body = kid(item, "Block"); unit.trigger.localMethods.push(method); }
  }
  body.visit(block);
}

// ---------------------------------------------------------------- other files that name Apex
const outside = (file, line, form, text, target) => sites.push([form, file, line, 0, "", target ? "resolved" : "external", text, target ? place(target) : "", ""]);
for (const file of files) {
  if (/\.js$/.test(file) && !/staticresources/.test(file)) {
    const text = read(file);
    for (const found of text.matchAll(/['"]@salesforce\/(apex|schema|label)\/([\w.]+)['"]/g)) {
      const parts = found[2].split(".");
      const line = lineAt(text, found.index);
      if (found[1] === "apex") {
        const [name, method] = parts.slice(-2);
        const type = topOf(low(name), file);
        outside(file, line, /import\s[^;]*$/.test(text.slice(0, found.index).split("\n").slice(-4).join("\n").split(";").pop()) ? "lwc import" : "lwc mock", found[2], type?.methods.find((item) => low(item.name) === low(method)) ?? null);
      } else if (found[1] === "schema") {
        const object = objects.get(low(parts[0]));
        outside(file, line, "lwc schema", found[2], (parts[1] && object?.fields.get(low(parts[1]))) ?? (object?.file ? object : null));
      } else outside(file, line, "lwc label", found[2], labels.get(low(parts.pop())) ?? null);
    }
  }
  if (/\.(cmp|app|page|component)$/.test(file)) {
    const text = read(file);
    for (const found of text.matchAll(/\b(?:controller|extensions)\s*=\s*"([\w.,\s]+)"/g)) for (const name of found[1].split(",")) outside(file, lineAt(text, found.index), "markup controller", name.trim(), topOf(low(name.trim().split(".").pop()), file));
  }
  if (/-meta\.xml$/.test(file)) {
    const text = read(file);
    const all = (pattern, form, target) => { for (const found of text.matchAll(pattern)) outside(file, lineAt(text, found.index), form, found[1], target(found[1])); };
    const type = (name) => topOf(low(name.split("__").pop()), file);
    if (/\.flow-meta/.test(file)) for (const found of text.matchAll(/<actionCalls>[\s\S]*?<\/actionCalls>/g)) if (/<actionType>apex</.test(found[0])) {
      const name = tag(found[0], "actionName");
      outside(file, lineAt(text, found.index + found[0].indexOf("<actionName>")), "flow action", name, type(name)?.methods.find((item) => item.notes.has("invocablemethod")) ?? null);
    }
    if (/\.permissionset-meta|\.profile-meta/.test(file)) all(/<apexClass>([^<]+)</g, "permission", type);
    if (/\.testSuite-meta/.test(file)) all(/<testClassName>([^<]+)</g, "test suite", type);
    if (/\.md-meta/.test(file)) {
      for (const found of text.matchAll(/<value [^>]*xsd:string">([\w.]+)</g)) { const named = topOf(low(found[1].split(".").pop()), file); if (named) outside(file, lineAt(text, found.index), "metadata class", found[1], named); }
      const record = path.basename(file).split(".")[0];
      const object = objects.get(low(record) + "__mdt");
      outside(file, 1, "metadata record", record, object?.file ? object : null);
    }
  }
}

const write = (name, rows) => fs.writeFileSync(`${prefix}.${name}.tsv`, rows.map((row) => row.join("\t")).join("\n") + (rows.length ? "\n" : ""));
write("decls", decls.map((decl) => [decl.kind, decl.file, decl.first, decl.line, decl.end, decl.qname, [...decl.words, ...[...decl.notes].map((note) => "@" + note), decl.test ? "test" : ""].filter(Boolean).join(",")]));
write("sites", sites);
write("errors", errors);
const count = (rows, at) => [...rows.reduce((sum, row) => sum.set(row[at], (sum.get(row[at]) ?? 0) + 1), new Map())].sort((a, b) => b[1] - a[1]);
console.log("declarations", Object.fromEntries(count(decls.map((decl) => [decl.kind]), 0)));
console.log("states", Object.fromEntries(count(sites, 5)), "syntax errors", errors.length);
console.log("same top-level name", [...top.values()].filter((list) => list.length > 1).map((list) => list[0].name).join(" ") || "none");
