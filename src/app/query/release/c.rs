//! C and C++: a function that takes the resource as its argument releases it (`fclose(f)`), locks come in
//! pairs, and a forward `goto` runs the clean-up behind its label. Such a jump is read as a copy
//! of that part, so an exit names the jump that led there.

use super::{
    ERROR, Fact, Facts, Function, Handler, Known, NIL, Op, Operand, SET, Site, Var, both, either,
};
use crate::domain::filetype::FileType;
use std::collections::{HashMap, HashSet};
use tree_sitter::Node;

/// Words of a function name that give a resource back.
const RELEASES: [&str; 16] = [
    "free", "close", "destroy", "release", "unref", "unlock", "put", "delete", "dispose", "decref",
    "xdecref", "munmap", "unmap", "fini", "deinit", "freep",
];
/// Endings without a boundary of words: `fclose`, `kfree`, `freeaddrinfo`, `closedir`.
const JOINED: [&str; 2] = ["free", "close"];
/// Calls that never come back.
const STOPS: [&str; 16] = [
    "exit",
    "_exit",
    "_Exit",
    "abort",
    "err",
    "errx",
    "verr",
    "verrx",
    "die",
    "panic",
    "BUG",
    "longjmp",
    "siglongjmp",
    "luaL_error",
    "lua_error",
    "__builtin_unreachable",
];
/// Macros that hand their first argument on as a condition.
const HINTS: [&str; 6] = [
    "likely",
    "unlikely",
    "__builtin_expect",
    "G_LIKELY",
    "G_UNLIKELY",
    "__glibc_unlikely",
];
/// Variables that hold a status and never the resource.
const STATUS: [&str; 12] = [
    "ret", "rc", "rv", "err", "error", "status", "res", "result", "r", "n", "len", "ok",
];
/// A name with one of these words gives a value that something else keeps, ...
const LOOKUPS: [&str; 23] = [
    "get", "find", "lookup", "fetch", "search", "check", "peek", "by", "for", "at", "first",
    "next", "last", "head", "tail", "entry", "elem", "ptr", "cast", "self", "error", "empty",
    "invalid",
];
/// ... unless it also says that the value is new.
const CREATES: [&str; 14] = [
    "new", "create", "alloc", "malloc", "calloc", "zalloc", "dup", "strdup", "strndup", "open",
    "make", "copy", "clone", "acquire",
];
/// Functions of the C library and of POSIX use what they get and never keep it.
const LIBRARY: [&str; 45] = [
    "fread",
    "fwrite",
    "fgets",
    "fputs",
    "fputc",
    "fgetc",
    "getc",
    "putc",
    "ungetc",
    "fseek",
    "fseeko",
    "ftell",
    "fflush",
    "feof",
    "ferror",
    "fileno",
    "rewind",
    "getline",
    "read",
    "write",
    "pread",
    "pwrite",
    "readv",
    "writev",
    "lseek",
    "fstat",
    "fsync",
    "ftruncate",
    "ioctl",
    "fcntl",
    "setsockopt",
    "getsockopt",
    "getsockname",
    "bind",
    "listen",
    "connect",
    "send",
    "recv",
    "sendto",
    "recvfrom",
    "readdir",
    "puts",
    "qsort",
    "assert",
    "dup2",
];
/// Families of such functions: `strcmp`, `memcpy`, `fprintf`, `isalpha`, `wcslen`.
const FAMILIES: [&str; 3] = ["str", "mem", "wcs"];
/// Words of macros and functions that go on only if their argument holds.
const CHECKS: [&str; 6] = ["assert", "check", "expect", "require", "verify", "ensure"];
/// Types without a pointer that count or measure. An `int` can be a descriptor.
const MEASURES: [&str; 12] = [
    "size_t", "ssize_t", "off_t", "time_t", "bool", "_Bool", "char", "long", "short", "unsigned",
    "double", "float",
];
/// Marks of a declaration that the compiler cleans up at the end of its scope.
const SCOPED: [&str; 5] = ["cleanup", "_autofree", "_autoptr", "_auto(", "__free("];

/// The file of the function, where its callees can stand too.
#[derive(Clone, Copy)]
pub(super) struct File<'s> {
    pub path: &'s str,
    pub source: &'s str,
    pub language: FileType,
}

impl File<'_> {
    /// A function of this file that only shows what something else keeps: every value it returns
    /// is a part, a lookup or nothing.
    fn shows(&self, name: &str) -> bool {
        let finder = memchr::memmem::Finder::new(name);
        let body = finder.find_iter(self.source.as_bytes()).find_map(|at| {
            let before = self.source[..at].chars().next_back()?;
            let rest = &self.source[at..];
            let list = &rest[name.len()..];
            if !before.is_whitespace() && !"*&:".contains(before) || !list.starts_with('(') {
                return None;
            }
            // Its own line follows the type, and its end stands in the first column.
            let open = list.find('{')?;
            let end = open + list[open..].find("\n}")? + 2;
            (!list[..open].contains([';', '='])).then(|| &rest[..name.len() + end])
        });
        let Some(code) = body.map(|body| format!("int {body}")) else {
            return false;
        };
        let Some(tree) = super::super::local::parse(self.path, &code, self.language) else {
            return false;
        };
        let mut shows = false;
        let mut stack = vec![tree.root_node()];
        while let Some(node) = stack.pop() {
            if node.kind() == "return_statement" {
                let Some(value) = named(node).into_iter().next().map(bare) else {
                    continue;
                };
                let text = &code[value.byte_range()];
                let value = if value.kind() == "call_expression" && text.contains("_cast<") {
                    value
                        .child_by_field_name("arguments")
                        .and_then(|arguments| arguments.named_child(0))
                        .map_or(value, bare)
                } else {
                    value
                };
                let part = match value.kind() {
                    "field_expression" | "subscript_expression" | "pointer_expression" => true,
                    "call_expression" => value
                        .child_by_field_name("function")
                        .is_some_and(|function| is_lookup(&code[function.byte_range()])),
                    _ => false,
                };
                if part {
                    shows = true;
                } else if !is_failure(text) {
                    return false;
                }
            }
            stack.extend(named(node));
        }
        shows
    }
}

struct Lower<'s, 't> {
    source: &'s str,
    file: File<'s>,
    /// Names of the variables that the function releases.
    keys: HashSet<&'s str>,
    /// Lock operands that the function unlocks, by the name of the pair and the operand.
    locks: HashSet<(String, &'s str)>,
    vars: HashMap<(usize, &'s str), Var>,
    scopes: Vec<(&'s str, usize)>,
    outer: HashMap<&'s str, usize>,
    decls: usize,
    /// Statements of the function body with its labels: where a jump goes.
    body: Vec<Node<'t>>,
    /// Names in front of the outermost inner block, which a jump to the end leaves.
    floor: Option<usize>,
    /// Pairs of lock functions, each with variables of its own.
    pairs: HashMap<String, usize>,
    /// The variable acquired by the last statement and the names its call received.
    fresh: Option<(Var, Vec<&'s str>)>,
    /// `m = tip = open()`: what is known of `m` holds for `tip`.
    aliases: HashMap<&'s str, Var>,
    /// Calls whose status a variable holds.
    pending: HashMap<&'s str, Node<'t>>,
    /// Variables of each hand-off.
    handed: HashMap<usize, Vec<Var>>,
    /// Hand-offs per side of the test on the status of a call.
    sides: HashMap<(usize, bool), usize>,
    /// Depth of `try` blocks. Outside of them an exception is no exit that the walk follows.
    guarded: usize,
    /// The jump whose clean-up is being read.
    jump: Option<Node<'t>>,
    out: Function<'t>,
}

fn named(node: Node<'_>) -> Vec<Node<'_>> {
    node.named_children(&mut node.walk())
        .filter(|n| n.kind() != "comment")
        .collect()
}

/// Without parentheses and casts.
fn bare(mut node: Node<'_>) -> Node<'_> {
    loop {
        let inner = match node.kind() {
            "parenthesized_expression" => named(node).into_iter().next(),
            // C++ can declare something in front of its test: `if (auto n = size(); n > 2)`.
            "cast_expression" | "condition_clause" => node.child_by_field_name("value"),
            _ => None,
        };
        match inner {
            Some(inner) => node = inner,
            None => return node,
        }
    }
}

/// `open(p)`, `new Node(p)`; `new (place) Node` takes no memory.
fn creates(node: Node<'_>) -> bool {
    node.kind() == "call_expression"
        || node.kind() == "new_expression" && node.child_by_field_name("placement").is_none()
}

/// Lowercase words of `ZSTD_freeCCtx` and `g_object_unref`.
fn words(name: &str) -> Vec<String> {
    let mut words: Vec<String> = Vec::new();
    let mut lower = false;
    for ch in name.chars() {
        let boundary = ch == '_' || ch.is_uppercase() && lower;
        if boundary || words.is_empty() {
            words.push(String::new());
        }
        lower = ch.is_lowercase() || ch.is_ascii_digit();
        if ch != '_'
            && let Some(word) = words.last_mut()
        {
            word.extend(ch.to_lowercase());
        }
    }
    words
}

fn is_release(name: &str) -> bool {
    words(name).iter().any(|word| {
        RELEASES.contains(&word.as_str())
            || JOINED
                .iter()
                .any(|part| word.starts_with(part) || word.ends_with(part))
    })
}

fn is_lookup(name: &str) -> bool {
    let words = words(name);
    let any = |list: &[&str]| words.iter().any(|word| list.contains(&word.as_str()));
    // `INDEX_STATE_INIT(r)` is a value written out, `CONTEXT(c)` a cast.
    let macro_name = !name.chars().any(|ch| ch.is_ascii_lowercase());
    macro_name || any(&LOOKUPS) && !any(&CREATES)
}

fn is_library(name: &str) -> bool {
    LIBRARY.contains(&name)
        || name.ends_with("printf")
        || name.ends_with("scanf")
        || !name.contains('_')
            && FAMILIES.iter().any(|family| name.starts_with(family))
            && !name.contains("dup")
}

/// `NULL`, `-1`, `(iconv_t)-1`, `INVALID_SOCKET`, `ANET_ERR`
pub(super) fn is_failure(value: &str) -> bool {
    const PARTS: [&str; 7] = ["NULL", "NIL", "INVALID", "BAD", "FAIL", "ERR", "NONE"];
    let constant = value
        .chars()
        .all(|ch| ch.is_ascii_uppercase() || ch.is_ascii_digit() || ch == '_');
    matches!(value, "0" | "-1" | "nullptr")
        || value.ends_with(")-1")
        || value.ends_with(") -1")
        || constant && PARTS.iter().any(|part| value.contains(part))
}

/// The pair of a lock function and whether it locks: `pthread_mutex_lock` and
/// `pthread_mutex_unlock` are `pthread_mutex_`. A lock that can fail belongs to none.
fn lock_pair(name: &str) -> Option<(String, bool)> {
    const FAILS: [&str; 5] = ["try", "timed", "interruptible", "killable", "timeout"];
    if FAILS.iter().any(|word| name.contains(word)) {
        return None;
    }
    let (locks, at, length) = match name.find("unlock") {
        Some(at) => (false, at, "unlock".len()),
        None => (true, name.find("lock")?, "lock".len()),
    };
    let mut front = &name[..at];
    for mode in ["_rd", "_wr", "_r", "_w"] {
        if front.ends_with(mode) {
            front = &front[..front.len() - mode.len() + 1];
        }
    }
    let mut behind = &name[at + length..];
    for suffix in [
        "_irqsave",
        "_irqrestore",
        "_irq",
        "_bh",
        "_shared",
        "_nested",
    ] {
        behind = behind.strip_suffix(suffix).unwrap_or(behind);
    }
    // `block`, `clock` and `lock_file(path)` are no pair of a lock.
    let word = front.is_empty() || front.ends_with('_') || front.len() < at;
    (word && (behind.is_empty() || behind == "_")).then(|| (front.to_owned(), locks))
}

/// A cheap look before the function is parsed.
pub(super) fn may_release(body: &str) -> bool {
    let bytes = body.as_bytes();
    memchr::memchr_iter(b'(', bytes).any(|open| {
        let start = bytes[..open]
            .iter()
            .rposition(|byte| !byte.is_ascii_alphanumeric() && *byte != b'_')
            .map_or(0, |at| at + 1);
        start < open && is_release(&body[start..open])
    })
}

pub(super) fn lower<'t>(
    function: Node<'t>,
    source: &'t str,
    known: &'t Known,
    file: File<'t>,
) -> Option<Function<'t>> {
    let body = function.child_by_field_name("body")?;
    let mut lower = Lower {
        source,
        file,
        keys: HashSet::new(),
        locks: HashSet::new(),
        vars: HashMap::new(),
        scopes: Vec::new(),
        outer: HashMap::new(),
        decls: 0,
        body: named(body),
        floor: None,
        pairs: HashMap::new(),
        fresh: None,
        aliases: HashMap::new(),
        pending: HashMap::new(),
        handed: HashMap::new(),
        sides: HashMap::new(),
        guarded: 0,
        jump: None,
        out: Function {
            careful: true,
            ..Function::default()
        },
    };
    lower.contract(body);
    for Operand { name, lock, .. } in &known.operands {
        if !lock {
            lower.keys.insert(name.as_str());
        }
    }
    if lower.keys.is_empty() && lower.locks.is_empty() {
        return None;
    }
    let mut ops = Vec::new();
    for statement in lower.body.clone() {
        lower.statement(statement, &mut ops)?;
    }
    lower.out.body = ops;
    Some(lower.out)
}

impl<'t> Lower<'t, 't> {
    fn text(&self, node: Node<'_>) -> &'t str {
        &self.source[node.byte_range()]
    }

    fn name(&self, call: Node<'_>) -> Option<&'t str> {
        let mut function = call.child_by_field_name("function")?;
        // `std::free`, `make<T>`
        while let "qualified_identifier" | "template_function" = function.kind() {
            function = function.child_by_field_name("name")?;
        }
        (function.kind() == "identifier").then(|| self.text(function))
    }

    /// Without parentheses and casts, `static_cast<char *>(block)` included.
    fn bare<'n>(&self, node: Node<'n>) -> Node<'n> {
        let mut node = bare(node);
        while node.kind() == "call_expression"
            && self.name(node).is_some_and(|name| name.ends_with("_cast"))
            && let Some(inner) = node
                .child_by_field_name("arguments")
                .and_then(|arguments| arguments.named_child(0))
        {
            node = bare(inner);
        }
        node
    }

    /// What the function gives back by itself.
    fn contract(&mut self, body: Node<'t>) {
        let mut scoped = HashSet::new();
        let mut local = HashSet::new();
        let mut resized = HashSet::new();
        let mut stack = vec![body];
        while let Some(node) = stack.pop() {
            match node.kind() {
                // It runs at another time.
                "lambda_expression" => continue,
                "delete_expression" => {
                    if let Some(operand) = self.released(node) {
                        self.keys.insert(self.text(operand));
                    }
                }
                "call_expression" => {
                    if let Some(operand) = self.released(node) {
                        self.keys.insert(self.text(operand));
                    }
                    if let Some((pair, false, operand)) = self.lock(node) {
                        self.locks.insert((pair, operand));
                    }
                    if self.name(node).is_some_and(|name| name.contains("realloc")) {
                        resized.extend(
                            self.arguments(node)
                                .first()
                                .map(|p| self.text(self.bare(*p))),
                        );
                    }
                }
                "declaration" => {
                    let text = self.text(node);
                    let measures = node
                        .child_by_field_name("type")
                        .is_some_and(|kind| self.measures(kind));
                    // An object of C++ by value has a destructor.
                    let class = self.file.language == FileType::Cpp
                        && node
                            .child_by_field_name("type")
                            .is_some_and(|kind| self.is_class(kind));
                    let kept = SCOPED.iter().any(|mark| text.contains(mark))
                        || text.starts_with("static ");
                    for part in named(node) {
                        let Some(name) = declared(part) else {
                            continue;
                        };
                        let value = part.child_by_field_name("value");
                        let made = value.is_some_and(|value| value.kind() == "new_expression");
                        // `char *name` points to something, `char name` does not.
                        let direct = match part.kind() {
                            "init_declarator" => part
                                .child_by_field_name("declarator")
                                .is_some_and(|inner| inner.kind() == "identifier"),
                            kind => kind == "identifier",
                        };
                        // `Lock guard(mutex)` is read as a function.
                        let object = part.kind() == "function_declarator";
                        if kept || object || (measures || class && !made) && direct {
                            scoped.insert(self.text(name));
                        } else {
                            local.insert(self.text(name));
                        }
                    }
                }
                _ => {}
            }
            stack.extend(node.named_children(&mut node.walk()));
        }
        // `std::unique_lock guard(mutex)` gives itself back.
        self.locks.retain(|(pair, operand)| {
            !pair.starts_with('.') || !local.contains(operand) && !scoped.contains(operand)
        });
        // What the function did not declare outlives it. A block that `realloc` moves changes its
        // name on success only.
        self.keys.retain(|name| {
            local.contains(name) && !scoped.contains(name) && !resized.contains(name)
        });
    }

    /// `std::string`, `Slice`, `auto`, but not `FILE`, `HANDLE` or `socket_t`.
    fn is_class(&self, kind: Node<'_>) -> bool {
        let name = self.text(kind);
        kind.kind() != "primitive_type"
            && kind.kind() != "sized_type_specifier"
            && !name.ends_with("_t")
            && name.contains(|ch: char| ch.is_ascii_lowercase())
    }

    fn measures(&self, kind: Node<'_>) -> bool {
        let text = self.text(kind);
        let sized = |prefix: &str| {
            let digits = text
                .strip_prefix(prefix)
                .and_then(|rest| rest.strip_suffix("_t"));
            digits.is_some_and(|digits| digits.bytes().all(|byte| byte.is_ascii_digit()))
        };
        // A structure by value has parts to release, but it is none itself.
        kind.kind() == "struct_specifier"
            || text.split_whitespace().any(|word| MEASURES.contains(&word))
            || sized("int")
            || sized("uint")
    }

    fn arguments(&self, call: Node<'t>) -> Vec<Node<'t>> {
        call.child_by_field_name("arguments")
            .map_or(Vec::new(), named)
    }

    /// The variable that a call gives back: `fclose(f)`, `av_freep(&p)`. With several variables
    /// the call does not say which.
    fn released(&self, call: Node<'t>) -> Option<Node<'t>> {
        if call.kind() == "delete_expression" {
            let operand = self.bare(named(call).into_iter().last()?);
            return (operand.kind() == "identifier").then_some(operand);
        }
        let name = self.name(call)?;
        if !is_release(name) || lock_pair(name).is_some() {
            return None;
        }
        let mut operands = self.arguments(call).into_iter().filter_map(|argument| {
            let argument = self.bare(argument);
            let inner = match argument.kind() {
                "pointer_expression" if self.text(argument).starts_with('&') => {
                    self.bare(argument.child_by_field_name("argument")?)
                }
                _ => argument,
            };
            (inner.kind() == "identifier").then_some(inner)
        });
        let first = operands.next()?;
        operands.next().is_none().then_some(first)
    }

    fn lock(&self, call: Node<'t>) -> Option<(String, bool, &'t str)> {
        // A result that somebody reads says whether the lock was taken.
        let alone = call
            .parent()
            .is_some_and(|parent| parent.kind() == "expression_statement");
        // `mutex.lock()`
        if let Some(function) = call.child_by_field_name("function")
            && function.kind() == "field_expression"
        {
            let (pair, locks) = match self.text(function.child_by_field_name("field")?) {
                "lock" | "Lock" => (".", true),
                "unlock" | "Unlock" => (".", false),
                "lock_shared" => (".shared", true),
                "unlock_shared" => (".shared", false),
                _ => return None,
            };
            let operand = self.text(function.child_by_field_name("argument")?);
            let whole = self.arguments(call).is_empty() && (alone || !locks);
            return whole.then(|| (pair.to_owned(), locks, operand));
        }
        let name = self.name(call)?;
        let (pair, locks) = lock_pair(name)?;
        let arguments = self.arguments(call);
        // `malloc_mutex_lock(tsdn, &mutex)`
        let address = arguments
            .iter()
            .rev()
            .find(|argument| self.text(**argument).starts_with('&'));
        let operand = match (address, &arguments[..]) {
            (Some(address), _) => self.text(*address),
            (None, [first, .., last]) => &self.source[first.start_byte()..last.end_byte()],
            (None, [operand]) => self.text(*operand),
            (None, []) => name.trim_end_matches("_lock").trim_end_matches("_unlock"),
        };
        (alone || !locks).then_some((pair, locks, operand))
    }

    /// The result of the call can belong to the caller.
    fn gives(&self, call: Node<'t>) -> bool {
        // `view->current()` shows what the view keeps, `factory->create()` does not.
        if let Some(function) = call.child_by_field_name("function")
            && function.kind() == "field_expression"
            && let Some(field) = function.child_by_field_name("field")
        {
            return words(self.text(field)).iter().any(|word| {
                CREATES.contains(&word.as_str()) || word == "take" || word == "release"
            });
        }
        self.name(call)
            .is_none_or(|name| !is_lookup(name) && !self.file.shows(name))
    }

    fn declare(&mut self, name: &'t str) -> usize {
        self.decls += 1;
        self.scopes.push((name, self.decls));
        self.decls
    }

    fn resolve(&mut self, name: &'t str) -> usize {
        if let Some((_, decl)) = self.scopes.iter().rev().find(|(n, _)| *n == name) {
            return *decl;
        }
        let next = self.decls + 1;
        let decl = *self.outer.entry(name).or_insert(next);
        self.decls = self.decls.max(decl);
        decl
    }

    fn var(&mut self, name: &'t str) -> Var {
        let decl = self.resolve(name);
        self.variable(decl, name)
    }

    fn variable(&mut self, decl: usize, name: &'t str) -> Var {
        let next = self.vars.len();
        let var = *self.vars.entry((decl, name)).or_insert(next);
        if var == self.out.keys.len() {
            self.out.keys.push(name);
        }
        var
    }

    /// The variable of an expression that is nothing but one of the followed names.
    fn followed(&mut self, node: Node<'t>) -> Option<Var> {
        let node = self.bare(node);
        let name = self.text(node);
        (node.kind() == "identifier" && self.keys.contains(name)).then(|| self.var(name))
    }

    fn pass(&mut self, var: Var, witness: Node<'t>, ops: &mut Vec<Op<'t>>) {
        let borrows = self.borrows(witness);
        self.hand(var, (witness, borrows), ops);
    }

    /// Notes that something else can own the value now, or that a test asks whether it exists.
    fn hand(&mut self, var: Var, pass: (Node<'t>, bool), ops: &mut Vec<Op<'t>>) {
        let at = self.out.passes.iter().position(|known| *known == pass);
        let at = at.unwrap_or_else(|| {
            self.out.passes.push(pass);
            self.out.passes.len() - 1
        });
        let vars = self.handed.entry(at).or_default();
        if !vars.contains(&var) {
            vars.push(var);
        }
        ops.push(Op::Pass(var, at));
    }

    /// `rc = send(f)` only uses the file, `b = wrap(f)` can own it from there on.
    fn borrows(&self, call: Node<'t>) -> bool {
        if call.kind() != "call_expression" {
            return false;
        }
        let mut node = call;
        while let Some(parent) = node.parent() {
            let target = match parent.kind() {
                "parenthesized_expression" | "cast_expression" => {
                    node = parent;
                    continue;
                }
                "init_declarator" => parent.child_by_field_name("declarator"),
                "assignment_expression" => parent.child_by_field_name("left"),
                "return_statement" => return false,
                _ => return true,
            };
            return target.is_some_and(|target| {
                let name = declared(target).map_or("", |name| self.text(name));
                target.kind() != "pointer_declarator" && STATUS.contains(&name)
            });
        }
        true
    }

    /// Events of one expression in evaluation order. `witness` receives handed values.
    fn value(&mut self, node: Node<'t>, witness: Node<'t>, ops: &mut Vec<Op<'t>>) -> Option<()> {
        match node.kind() {
            "identifier" => {
                if let Some(var) = self.followed(node) {
                    self.pass(var, witness, ops);
                }
            }
            "call_expression" => self.call(node, ops)?,
            "delete_expression" => {
                match self
                    .released(node)
                    .and_then(|operand| self.followed(operand))
                {
                    Some(var) => ops.push(Op::Release(var, node)),
                    None => {
                        for part in named(node) {
                            self.value(part, node, ops)?;
                        }
                    }
                }
            }
            "new_expression" => {
                for argument in self.arguments(node) {
                    self.value(argument, node, ops)?;
                }
                self.throws(node, ops);
            }
            "lambda_expression" => {
                let mut stack = named(node);
                while let Some(part) = stack.pop() {
                    if let Some(var) = self.followed(part) {
                        self.pass(var, node, ops);
                    }
                    stack.extend(named(part));
                }
            }
            // `if (FILE *file = open(path))`
            "declaration" => {
                let name = node.child_by_field_name("declarator").and_then(declared);
                if let (Some(name), Some(value)) = (name, node.child_by_field_name("value")) {
                    self.bind(node, name, value, ops)?;
                }
            }
            "assignment_expression" => {
                let left = node.child_by_field_name("left")?;
                let right = node.child_by_field_name("right")?;
                let plain = node
                    .child_by_field_name("operator")
                    .is_some_and(|operator| operator.kind() == "=");
                if left.kind() == "identifier" && plain {
                    self.assign(node, left, right, ops)?;
                } else {
                    self.value(left, left, ops)?;
                    self.value(right, node, ops)?;
                    // `loop->heap = heap = alloc()`
                    if left.kind() != "identifier"
                        && self.bare(right).kind() == "assignment_expression"
                        && let Some(var) = self.tested(right)
                    {
                        self.pass(var, node, ops);
                    }
                }
            }
            // Reading through a pointer or comparing it hands nothing over.
            "field_expression" | "subscript_expression" | "pointer_expression" => {
                let inner = self.bare(node.child_by_field_name("argument")?);
                if self.text(node).starts_with('&') {
                    // Whoever has the address of a part can reach and release the whole.
                    let mut root = inner;
                    while let "field_expression" | "subscript_expression" = root.kind() {
                        root = self.bare(root.child_by_field_name("argument")?);
                    }
                    if let Some(var) = self.followed(root) {
                        self.pass(var, node, ops);
                    }
                } else if inner.kind() != "identifier" {
                    self.value(inner, node, ops)?;
                } else if node.kind() == "field_expression"
                    && witness.kind() == "call_expression"
                    && let Some(var) = self.followed(inner)
                {
                    // `connect(link->conn)` can come to own the link through its part.
                    self.pass(var, witness, ops);
                }
                if let Some(index) = node.child_by_field_name("index") {
                    self.value(index, node, ops)?;
                }
            }
            "binary_expression" | "unary_expression" | "update_expression" => {
                // `failed = fd == -1`: a later test of `failed` asks for the value.
                let kept = matches!(witness.kind(), "init_declarator" | "assignment_expression");
                if kept
                    && let Some(var) = named(node).into_iter().find_map(|part| self.tested(part))
                {
                    self.hand(var, (node, false), ops);
                }
                for part in named(node) {
                    if self.bare(part).kind() != "identifier" {
                        self.value(part, if kept { witness } else { node }, ops)?;
                    }
                }
            }
            "conditional_expression" => {
                let test = node.child_by_field_name("condition")?;
                if self.bare(test).kind() != "identifier" {
                    self.value(test, node, ops)?;
                }
                for part in ["consequence", "alternative"] {
                    if let Some(part) = node.child_by_field_name(part) {
                        self.value(part, witness, ops)?;
                    }
                }
            }
            "sizeof_expression" | "alignof_expression" | "offsetof_expression" => {}
            // `({ ...; value; })`
            "compound_statement" => {
                let inner = self.block(node)?;
                ops.extend(inner);
            }
            _ => {
                for child in named(node) {
                    self.value(child, witness, ops)?;
                }
            }
        }
        Some(())
    }

    fn call(&mut self, call: Node<'t>, ops: &mut Vec<Op<'t>>) -> Option<()> {
        if let Some((pair, locks, operand)) = self.lock(call)
            && self.locks.contains(&(pair.clone(), operand))
        {
            // One operand can carry several locks: `peers_lock(p)`, `peer_lock(p)`.
            let next = self.pairs.len();
            let pair = *self.pairs.entry(pair).or_insert(next);
            let var = self.variable(usize::MAX - pair, operand);
            if locks {
                self.acquire(var, call, None, ops);
            } else {
                ops.push(Op::Release(var, call));
            }
            return Some(());
        }
        let released = self
            .released(call)
            .and_then(|operand| self.followed(operand));
        if let Some(function) = call.child_by_field_name("function")
            && function.kind() != "identifier"
        {
            self.value(function, call, ops)?;
        }
        let library = self.name(call).is_some_and(is_library);
        // `std::move(p)` is the value itself on its way to another owner.
        let moves = matches!(self.name(call), Some("move" | "forward" | "exchange"));
        for argument in self.arguments(call) {
            let nested = self.bare(argument).kind() == "call_expression";
            if moves && let Some(var) = self.followed(argument) {
                self.hand(var, (call, false), ops);
            } else if released.is_none() && !library || nested {
                self.value(argument, call, ops)?;
            }
        }
        if let Some(var) = released {
            ops.push(Op::Release(var, call));
        }
        if !library {
            self.throws(call, ops);
        }
        Some(())
    }

    /// Inside `try` a call can lead to the handlers.
    fn throws(&self, call: Node<'t>, ops: &mut Vec<Op<'t>>) {
        if self.guarded > 0 {
            ops.push(Op::Throw(call, ERROR));
        }
    }

    fn acquire(&mut self, var: Var, node: Node<'t>, call: Option<Node<'t>>, ops: &mut Vec<Op<'t>>) {
        let arguments = call.map_or(Vec::new(), |call| self.arguments(call));
        let from: Vec<Var> = arguments
            .into_iter()
            .filter_map(|argument| self.followed(argument))
            .collect();
        let sites = &mut self.out.sites;
        let at = sites.iter().position(|s| s.var == var && s.node == node);
        let at = at.unwrap_or_else(|| {
            sites.push(Site {
                var,
                node,
                flag: None,
                lock: call.is_none(),
                from,
                part: false,
            });
            sites.len() - 1
        });
        ops.push(Op::Acquire(at));
        self.fresh = call.map(|call| {
            // `open(in, &status)`: with the sign, for what the call itself writes.
            let arguments = self.arguments(call).into_iter().map(|node| self.bare(node));
            let names = arguments.filter(|argument| {
                argument.kind() == "identifier" || self.text(*argument).starts_with('&')
            });
            // `if (OPEN_ERROR(descriptor))` asks the value itself.
            let own = self.out.keys[var];
            let names = names.map(|name| self.text(name)).chain([own]);
            (var, names.collect())
        });
    }

    fn assign(
        &mut self,
        node: Node<'t>,
        target: Node<'t>,
        value: Node<'t>,
        ops: &mut Vec<Op<'t>>,
    ) -> Option<()> {
        self.value(value, node, ops)?;
        let inner = self.bare(value);
        self.remember(target, inner);
        self.aliases.remove(self.text(target));
        if inner.kind() == "assignment_expression"
            && let Some(var) = self.tested(inner)
        {
            self.aliases.insert(self.text(target), var);
        }
        let Some(var) = self.followed(target) else {
            return Some(());
        };
        let call = Some(inner).filter(|inner| creates(*inner));
        // `list = push(list, x)` keeps one responsibility under one name.
        let continues = call.is_some_and(|call| {
            self.arguments(call).iter().any(|argument| {
                let argument = self.text(self.bare(*argument)).trim_start_matches('&');
                argument == self.text(target)
            })
        });
        if continues {
            return Some(());
        }
        if call.is_some_and(|call| self.gives(call)) {
            self.acquire(var, node, call, ops);
        } else {
            ops.push(Op::Clobber(var, node));
        }
        Some(())
    }

    /// The followed variable that a test looks at; `(p = open())` tests `p`.
    fn tested(&mut self, node: Node<'t>) -> Option<Var> {
        let mut node = self.bare(node);
        if node.kind() == "assignment_expression" {
            node = self.bare(node.child_by_field_name("left")?);
        } else if node.kind() == "declaration" {
            node = node.child_by_field_name("declarator").and_then(declared)?;
        }
        self.followed(node)
            .or_else(|| self.aliases.get(self.text(node)).copied())
    }

    fn facts(&mut self, test: Node<'t>) -> (Facts, Facts) {
        let unknown = || (vec![Vec::new()], vec![Vec::new()]);
        let test = self.bare(test);
        let present = |var| {
            (
                vec![vec![Fact::Var(var, SET)]],
                vec![vec![Fact::Var(var, NIL)]],
            )
        };
        match test.kind() {
            "identifier" | "assignment_expression" | "declaration" => {
                self.tested(test).map_or_else(unknown, present)
            }
            "unary_expression" if self.text(test).starts_with('!') => {
                let inner = test.child_by_field_name("argument");
                let (yes, no) = inner.map_or_else(unknown, |inner| self.facts(inner));
                (no, yes)
            }
            "call_expression" => {
                let Some(first) = self.arguments(test).first().copied() else {
                    return unknown();
                };
                match self.name(test) {
                    Some(name) if HINTS.contains(&name) => self.facts(first),
                    // An error in the place of a pointer.
                    Some("IS_ERR" | "IS_ERR_OR_NULL") => {
                        let (yes, no) = self.tested(first).map_or_else(unknown, present);
                        (no, yes)
                    }
                    _ => unknown(),
                }
            }
            "binary_expression" => {
                let field = |name| test.child_by_field_name(name);
                let (Some(left), Some(right), Some(operator)) =
                    (field("left"), field("right"), field("operator"))
                else {
                    return unknown();
                };
                if matches!(operator.kind(), "&&" | "||") {
                    let (yes, no) = self.facts(left);
                    let (yes2, no2) = self.facts(right);
                    return if operator.kind() == "&&" {
                        (both(&yes, &yes2), either(no, no2))
                    } else {
                        (either(yes, yes2), both(&no, &no2))
                    };
                }
                // `NULL == p`
                let (var, value, turned) = match self.tested(left) {
                    Some(var) => (var, right, false),
                    None => match self.tested(right) {
                        Some(var) => (var, left, true),
                        None => return unknown(),
                    },
                };
                let value = self.text(self.bare(value));
                let failure = is_failure(value);
                let (yes, no) = present(var);
                match (operator.kind(), turned) {
                    ("==", _) if failure => (no, yes),
                    ("!=", _) if failure => (yes, no),
                    // Descriptors: negative numbers are failures.
                    ("<", false) | (">", true) if value == "0" => (no, yes),
                    (">=", false) | ("<=", true) if value == "0" => (yes, no),
                    (">", false) | ("<", true) if matches!(value, "-1" | "0") => (yes, no),
                    ("<=", false) | (">=", true) if matches!(value, "-1" | "0") => (no, yes),
                    _ => unknown(),
                }
            }
            _ => unknown(),
        }
    }

    /// A followed variable that the test compares with anything but a failure.
    fn compared(&mut self, test: Node<'t>) -> Option<Var> {
        let test = self.bare(test);
        if test.kind() != "binary_expression" {
            return None;
        }
        let left = test.child_by_field_name("left")?;
        let right = test.child_by_field_name("right")?;
        match test.child_by_field_name("operator")?.kind() {
            "&&" | "||" => self.compared(left).or_else(|| self.compared(right)),
            "==" | "!=" => {
                let (var, value) = match self.tested(left) {
                    Some(var) => (var, right),
                    None => (self.tested(right)?, left),
                };
                let value = self.bare(value);
                (matches!(value.kind(), "identifier" | "field_expression")
                    && !is_failure(self.text(value)))
                .then_some(var)
            }
            _ => None,
        }
    }

    /// The test calls something with one of these names or reads the error of the system.
    fn mentions(&self, test: Node<'t>, names: &[&str]) -> bool {
        let mut stack = vec![(test, false)];
        while let Some((node, inside)) = stack.pop() {
            if node.kind() == "identifier" {
                let name = self.text(node);
                let written = |given: &&str| given.strip_prefix('&') == Some(name);
                if name == "errno" || inside && names.contains(&name) || names.iter().any(written) {
                    return true;
                }
            }
            let inside = inside || matches!(node.kind(), "call_expression" | "field_expression");
            stack.extend(named(node).into_iter().map(|child| (child, inside)));
        }
        false
    }

    /// `rc = send(f)`: a later test of `rc` decides about the call.
    fn remember(&mut self, target: Node<'t>, value: Node<'t>) {
        let name = self.text(target);
        if value.kind() == "call_expression" {
            self.pending.insert(name, value);
        } else {
            self.pending.remove(name);
        }
    }

    fn acquires(&self, node: Node<'t>) -> bool {
        let mut stack = vec![node];
        while let Some(node) = stack.pop() {
            if node.kind() == "assignment_expression" || self.lock(node).is_some() {
                return true;
            }
            stack.extend(named(node));
        }
        false
    }

    /// Runs `then` or `other` behind a test. What stands behind `&&` runs only if its left side
    /// holds, so a value acquired there is decided on its own.
    fn branch(
        &mut self,
        test: Node<'t>,
        then: &dyn Fn(&mut Self) -> Option<Vec<Op<'t>>>,
        other: &dyn Fn(&mut Self) -> Option<Vec<Op<'t>>>,
        ops: &mut Vec<Op<'t>>,
    ) -> Option<()> {
        let inner = self.bare(test);
        let fresh = self.fresh.clone();
        if inner.kind() == "binary_expression"
            && let Some(operator) = inner.child_by_field_name("operator")
            && matches!(operator.kind(), "&&" | "||")
            && let Some(right) = inner.child_by_field_name("right")
            && self.acquires(right)
        {
            let left = inner.child_by_field_name("left")?;
            let rest = |lower: &mut Self| {
                let mut ops = Vec::new();
                lower.branch(right, then, other, &mut ops)?;
                Some(ops)
            };
            return if operator.kind() == "&&" {
                self.branch(left, &rest, other, ops)
            } else {
                self.branch(left, then, &rest, ops)
            };
        }
        if inner.kind() != "identifier" {
            self.value(test, test, ops)?;
        }
        // `if (p != buffer) free(p)`: whose value it is depends on where it came from.
        if let Some(var) = self.compared(inner) {
            self.hand(var, (inner, false), ops);
        }
        // `s = load(in); if (failed(in))`: the test asks whether there is a value at all.
        if let Some((var, names)) = fresh
            && self.mentions(inner, &names)
        {
            self.hand(var, (inner, false), ops);
        }
        let (yes, no) = self.facts(test);
        let decided = self.decided(inner);
        // Ownership passes with success alone, so the side of a failure needs no proof of its own.
        let failure = self.failing(inner);
        let mut arms = [true, false].map(|side| {
            if failure == Some(side) {
                Vec::new()
            } else {
                self.sided(&decided, side)
            }
        });
        arms[0].extend(then(self)?);
        arms[1].extend(other(self)?);
        let [then, other] = arms;
        ops.push(Op::If {
            yes,
            no,
            then,
            other,
        });
        Some(())
    }

    /// The side of a test on which a call has surely failed: `rc < 0`, `f(p) != X_OK`. A bare
    /// number does not say which value is the good one.
    fn failing(&self, test: Node<'t>) -> Option<bool> {
        let test = self.bare(test);
        if test.kind() == "call_expression"
            && self.name(test).is_some_and(|name| HINTS.contains(&name))
        {
            return self.failing(*self.arguments(test).first()?);
        }
        if test.kind() != "binary_expression" {
            return None;
        }
        let left = test.child_by_field_name("left")?;
        let value = self.text(self.bare(test.child_by_field_name("right")?));
        let good = value.ends_with("OK") || value.ends_with("SUCCESS");
        let bad = is_failure(value) && value != "0";
        match test.child_by_field_name("operator")?.kind() {
            "&&" | "||" => self.failing(left),
            "!=" if good || bad => Some(good),
            "==" if good || bad => Some(bad),
            "<" if value == "0" => Some(true),
            ">=" if value == "0" => Some(false),
            _ => None,
        }
    }

    /// Hand-offs whose success this test decides: `if (send(f))`, `rc = send(f); if (rc)`.
    fn decided(&self, test: Node<'t>) -> Vec<usize> {
        let mut calls = Vec::new();
        let mut stack = vec![test];
        while let Some(node) = stack.pop() {
            match node.kind() {
                "call_expression" => calls.push(node),
                "identifier" => calls.extend(self.pending.get(self.text(node))),
                _ => {}
            }
            stack.extend(named(node));
        }
        let passes = self.out.passes.iter().enumerate();
        passes
            .filter(|(_, pass)| pass.1 && calls.contains(&pass.0))
            .map(|(at, _)| at)
            .collect()
    }

    /// The same hand-offs as seen from one side of the test. `if (own(p)) { free(p); return; }`
    /// releases what was refused and proves nothing about what was taken.
    fn sided(&mut self, decided: &[usize], side: bool) -> Vec<Op<'t>> {
        let mut ops = Vec::new();
        for &pass in decided {
            let next = self.out.passes.len();
            let at = *self.sides.entry((pass, side)).or_insert(next);
            if at == next {
                self.out.passes.push((self.out.passes[pass].0, true));
            }
            let vars = self.handed.get(&pass).cloned().unwrap_or_default();
            ops.extend(vars.into_iter().map(|var| Op::Pass(var, at)));
        }
        ops
    }

    fn block(&mut self, node: Node<'t>) -> Option<Vec<Op<'t>>> {
        self.within(|lower| {
            let mut ops = Vec::new();
            if node.kind() == "compound_statement" {
                for statement in named(node) {
                    lower.statement(statement, &mut ops)?;
                }
            } else {
                lower.statement(node, &mut ops)?;
            }
            Some(ops)
        })
    }

    /// `Closer closer(file);`: the arguments look like the types of parameters.
    fn construct(&mut self, object: Node<'t>, ops: &mut Vec<Op<'t>>) {
        let mut stack: Vec<_> = object
            .child_by_field_name("parameters")
            .into_iter()
            .collect();
        while let Some(node) = stack.pop() {
            let name = self.text(node);
            if matches!(node.kind(), "type_identifier" | "identifier") && self.keys.contains(name) {
                let var = self.var(name);
                self.hand(var, (object, false), ops);
            }
            stack.extend(named(node));
        }
    }

    /// A declaration with a value, which is evaluated before the name exists.
    fn bind(
        &mut self,
        node: Node<'t>,
        name: Node<'t>,
        value: Node<'t>,
        ops: &mut Vec<Op<'t>>,
    ) -> Option<()> {
        self.value(value, node, ops)?;
        self.declare(self.text(name));
        let value = self.bare(value);
        if !self.keys.contains(self.text(name)) {
            self.remember(name, value);
        } else if let Some(var) = self.followed(name)
            && creates(value)
            && self.gives(value)
        {
            self.acquire(var, node, Some(value), ops);
        }
        Some(())
    }

    fn statement(&mut self, node: Node<'t>, ops: &mut Vec<Op<'t>>) -> Option<()> {
        if node.kind() != "if_statement" {
            self.fresh = None;
        }
        match node.kind() {
            "compound_statement" => {
                let inner = self.block(node)?;
                ops.extend(inner);
            }
            "declaration" => {
                for part in named(node) {
                    let Some(name) = declared(part) else {
                        continue;
                    };
                    if part.kind() == "function_declarator" {
                        self.construct(part, ops);
                    }
                    let value = (part.kind() == "init_declarator")
                        .then(|| part.child_by_field_name("value"))
                        .flatten();
                    match value {
                        Some(value) => self.bind(part, name, value, ops)?,
                        None => {
                            self.declare(self.text(name));
                        }
                    }
                }
            }
            "expression_statement" => {
                let Some(inner) = named(node).first().copied() else {
                    return Some(());
                };
                self.value(inner, inner, ops)?;
                if self.bare(inner).kind() == "call_expression" {
                    if self.stops(self.bare(inner)) {
                        ops.push(Op::Stop);
                    }
                    self.assured(self.bare(inner), ops);
                }
            }
            "return_statement" | "co_return_statement" => self.exit(node, ops)?,
            "throw_statement" => {
                for value in named(node) {
                    self.value(value, node, ops)?;
                }
                ops.push(Op::Raise(node, ERROR));
            }
            "try_statement" => {
                self.guarded += 1;
                let body = self.block(node.child_by_field_name("body")?)?;
                self.guarded -= 1;
                let mut handlers = Vec::new();
                for clause in named(node) {
                    if clause.kind() == "catch_clause" {
                        handlers.push(Handler {
                            kinds: ERROR,
                            certain: true,
                            body: self.block(clause.child_by_field_name("body")?)?,
                        });
                    }
                }
                ops.push(Op::Try {
                    body,
                    handlers,
                    other: Vec::new(),
                    finally: Vec::new(),
                });
            }
            "for_range_loop" => {
                let list = node.child_by_field_name("right")?;
                self.value(list, node, ops)?;
                let body = self.within(|lower| {
                    let name = node.child_by_field_name("declarator").and_then(declared);
                    if let Some(name) = name {
                        lower.declare(lower.text(name));
                    }
                    lower.block(node.child_by_field_name("body")?)
                })?;
                ops.push(Op::Loop {
                    label: None,
                    endless: false,
                    body,
                    step: Vec::new(),
                });
            }
            "goto_statement" => self.jump(node, ops)?,
            "labeled_statement" => {
                for inner in named(node).into_iter().skip(1) {
                    self.statement(inner, ops)?;
                }
            }
            "break_statement" => ops.push(Op::Break(None)),
            "continue_statement" => ops.push(Op::Continue(None)),
            "if_statement" => {
                let test = node.child_by_field_name("condition")?;
                let then = node.child_by_field_name("consequence")?;
                let other = node.child_by_field_name("alternative");
                if let Some(first) = test.child_by_field_name("initializer") {
                    for part in named(first) {
                        self.statement(part, ops)?;
                    }
                }
                self.branch(
                    test,
                    &|lower| lower.block(then),
                    &|lower| match other {
                        // `else` with its statement.
                        Some(other) => lower.block(*named(other).last()?),
                        None => Some(Vec::new()),
                    },
                    ops,
                )?;
            }
            "while_statement" | "for_statement" | "do_statement" => {
                self.within(|lower| lower.repeat(node, ops))?;
            }
            "switch_statement" => self.within(|lower| lower.switch(node, ops))?,
            // Either side can be the one that is compiled.
            "preproc_if" | "preproc_ifdef" | "preproc_elif" | "preproc_elifdef" => {
                let skip: Vec<_> = ["condition", "name", "alternative"]
                    .iter()
                    .filter_map(|field| node.child_by_field_name(field))
                    .collect();
                let mut then = Vec::new();
                for part in named(node) {
                    if !skip.contains(&part) {
                        self.statement(part, &mut then)?;
                    }
                }
                let mut other = Vec::new();
                if let Some(alternative) = node.child_by_field_name("alternative") {
                    self.statement(alternative, &mut other)?;
                }
                ops.push(Op::Switch(vec![then, other]));
            }
            "preproc_else" => {
                for part in named(node) {
                    self.statement(part, ops)?;
                }
            }
            "case_statement" | "seh_try_statement" => return None,
            _ if node.kind().starts_with("preproc_") => {}
            _ => self.value(node, node, ops)?,
        }
        Some(())
    }

    /// `assert(p != NULL)`: what stands behind it runs only if the argument holds.
    fn assured(&mut self, call: Node<'t>, ops: &mut Vec<Op<'t>>) {
        let checks = self.name(call).is_some_and(|name| {
            words(name)
                .iter()
                .any(|word| CHECKS.contains(&word.as_str()))
        });
        if let (true, [test]) = (checks, &self.arguments(call)[..]) {
            let (yes, no) = self.facts(*test);
            ops.push(Op::If {
                yes,
                no,
                then: Vec::new(),
                other: vec![Op::Stop],
            });
        }
    }

    fn stops(&self, call: Node<'t>) -> bool {
        self.name(call).is_some_and(|name| {
            STOPS.contains(&name)
                || words(name)
                    .iter()
                    .any(|word| matches!(word.as_str(), "fatal" | "unreachable" | "die"))
        })
    }

    fn exit(&mut self, node: Node<'t>, ops: &mut Vec<Op<'t>>) -> Option<()> {
        let mut vars = Vec::new();
        for value in named(node) {
            self.value(value, node, ops)?;
            let mut stack = vec![value];
            while let Some(part) = stack.pop() {
                match part.kind() {
                    "call_expression"
                    | "binary_expression"
                    | "unary_expression"
                    | "field_expression"
                    | "subscript_expression"
                    | "pointer_expression" => {}
                    "conditional_expression" => {
                        stack.extend(part.child_by_field_name("consequence"));
                        stack.extend(part.child_by_field_name("alternative"));
                    }
                    "comma_expression" => stack.extend(part.child_by_field_name("right")),
                    "identifier" => vars.extend(self.followed(part)),
                    _ => stack.extend(named(part)),
                }
            }
        }
        ops.push(Op::Return {
            node: self.jump.unwrap_or(node),
            vars,
            flag: None,
        });
        Some(())
    }

    /// The statements from the label on, with this jump as the exit they lead to.
    fn jump(&mut self, node: Node<'t>, ops: &mut Vec<Op<'t>>) -> Option<()> {
        let label = self.text(node.child_by_field_name("label")?);
        let at = self.body.iter().position(|statement| {
            let mut statement = *statement;
            // `fail: out: free(p);`
            loop {
                if statement.kind() != "labeled_statement" {
                    return false;
                }
                let named_so = statement.child_by_field_name("label");
                if named_so.is_some_and(|name| self.text(name) == label) {
                    return true;
                }
                match named(statement).get(1) {
                    Some(inner) => statement = *inner,
                    None => return false,
                }
            }
        })?;
        let rest = self.body[at..].to_vec();
        // A jump back repeats what this walk has already passed.
        if rest.first()?.start_byte() < node.start_byte() {
            return None;
        }
        let outer = self.jump;
        self.jump.get_or_insert(node);
        let scopes = self.scopes.clone();
        let floor = self.floor.take();
        self.scopes.truncate(floor.unwrap_or(scopes.len()));
        for statement in rest {
            self.statement(statement, ops)?;
        }
        ops.push(Op::Return {
            node: self.jump?,
            vars: Vec::new(),
            flag: None,
        });
        self.scopes = scopes;
        self.floor = floor;
        self.jump = outer;
        Some(())
    }

    /// Reads an inner construct; its names end with it.
    fn within<T>(&mut self, read: impl FnOnce(&mut Self) -> Option<T>) -> Option<T> {
        let mark = self.scopes.len();
        let floor = self.floor;
        self.floor.get_or_insert(mark);
        let result = read(self)?;
        self.floor = floor;
        self.scopes.truncate(mark);
        Some(result)
    }

    fn repeat(&mut self, node: Node<'t>, ops: &mut Vec<Op<'t>>) -> Option<()> {
        if let Some(start) = node.child_by_field_name("initializer") {
            if start.kind() == "declaration" {
                self.statement(start, ops)?;
            } else {
                self.value(start, start, ops)?;
            }
        }
        let body = node.child_by_field_name("body")?;
        let test = node.child_by_field_name("condition");
        let forever = test.is_none_or(|test| {
            let text = self.text(self.bare(test));
            matches!(text, "1" | "true" | "TRUE")
        });
        let mut inner = Vec::new();
        let leave = |_: &mut Self| Some(vec![Op::Break(None)]);
        match test {
            Some(test) if node.kind() == "do_statement" => {
                inner = self.block(body)?;
                // `do { .. } while (0)` runs once.
                if self.text(self.bare(test)) == "0" {
                    inner.push(Op::Break(None));
                } else {
                    self.branch(test, &|_| Some(Vec::new()), &leave, &mut inner)?;
                }
            }
            Some(test) if !forever => {
                self.branch(test, &|lower| lower.block(body), &leave, &mut inner)?;
            }
            _ => inner = self.block(body)?,
        }
        let mut step = Vec::new();
        if let Some(update) = node.child_by_field_name("update") {
            self.value(update, update, &mut step)?;
        }
        ops.push(Op::Loop {
            label: None,
            endless: true,
            body: inner,
            step,
        });
        Some(())
    }

    fn switch(&mut self, node: Node<'t>, ops: &mut Vec<Op<'t>>) -> Option<()> {
        let test = node.child_by_field_name("condition")?;
        self.value(test, test, ops)?;
        let cases = named(node.child_by_field_name("body")?);
        let mut arms = Vec::new();
        let mut complete = false;
        for (at, case) in cases.iter().enumerate() {
            if case.kind() != "case_statement" {
                // Statements in front of the first case never run.
                continue;
            }
            complete |= case.child_by_field_name("value").is_none();
            let mut arm = Vec::new();
            // Without a jump at its end a case runs into the next one.
            for next in &cases[at..] {
                let value = next.child_by_field_name("value");
                let statements: Vec<_> = named(*next)
                    .into_iter()
                    .filter(|part| Some(*part) != value)
                    .collect();
                let ends = statements.last().is_some_and(|last| ends_flow(*last));
                for statement in statements {
                    self.statement(statement, &mut arm)?;
                }
                if ends {
                    break;
                }
            }
            arms.push(arm);
        }
        if !complete {
            arms.push(Vec::new());
        }
        ops.push(Op::Block(None, true, vec![Op::Switch(arms)]));
        Some(())
    }
}

fn ends_flow(statement: Node<'_>) -> bool {
    match statement.kind() {
        "break_statement" | "return_statement" | "goto_statement" | "continue_statement" => true,
        "compound_statement" => named(statement).last().is_some_and(|last| ends_flow(*last)),
        _ => false,
    }
}

/// The name behind the stars and brackets of a declarator.
fn declared(mut node: Node<'_>) -> Option<Node<'_>> {
    loop {
        node = match node.kind() {
            "identifier" => return Some(node),
            "init_declarator"
            | "pointer_declarator"
            | "array_declarator"
            | "attributed_declarator"
            | "reference_declarator"
            | "function_declarator"
            | "parenthesized_declarator" => node
                .child_by_field_name("declarator")
                .or_else(|| named(node).into_iter().next())?,
            _ => return None,
        };
    }
}
