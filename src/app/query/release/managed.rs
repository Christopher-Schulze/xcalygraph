//! Java, C#, Kotlin, Swift and Ruby: a method of the resource releases it (`in.close()`), or a helper
//! that names it
//! (`closeQuietly(in)`). `try (..)`, `using` and `lock` release by themselves and are no
//! obligation of the function. Any call can throw.

use super::{
    ERROR, Fact, Facts, Function, Handler, Known, NIL, Op, Operand, SET, Site, Var, both, either,
};
use crate::domain::filetype::FileType;
use std::collections::{HashMap, HashSet};
use tree_sitter::Node;

pub(super) const RELEASES: [&str; 19] = [
    "close",
    "Close",
    "CloseAsync",
    "dispose",
    "Dispose",
    "DisposeAsync",
    "release",
    "Release",
    "disconnect",
    "Disconnect",
    "destroy",
    "shutdown",
    "shutdownNow",
    "unlock",
    "recycle",
    "deallocate",
    "close!",
    "unlink",
    "use",
];
/// Helpers that take the resource: `closeQuietly(in)`, `JdbcUtils.closeStatement(s)`.
const HELPERS: [&str; 4] = ["close", "Close", "dispose", "Dispose"];
/// Functions of C that Swift calls directly.
const FREES: [&str; 5] = ["free", "fclose", "closedir", "munmap", "freeaddrinfo"];
/// Methods that take and give back a lock.
const LOCKS: [(&str, &str); 7] = [
    ("lock", "unlock"),
    ("acquire", "release"),
    ("EnterReadLock", "ExitReadLock"),
    ("EnterWriteLock", "ExitWriteLock"),
    ("WaitOne", "ReleaseMutex"),
    ("Wait", "Release"),
    ("WaitAsync", "Release"),
];
/// Elements of a store that stay in it.
const LOOKUPS: [&str; 12] = [
    "get",
    "peek",
    "find",
    "getOrDefault",
    "computeIfAbsent",
    "First",
    "FirstOrDefault",
    "Single",
    "SingleOrDefault",
    "Find",
    "Peek",
    "GetValueOrDefault",
];
/// A getter gives a part of its object, except where it opens something.
const OPENED: [&str; 6] = [
    "Connection",
    "Stream",
    "Reader",
    "Writer",
    "Channel",
    "ConnectionAsync",
];
/// Streams over memory: nothing is lost if they stay open.
const COLLECTIONS: [&str; 5] = ["List", "Map", "Set", "Queue", "Deque"];
const MEMORY: [&str; 6] = [
    "ByteArray",
    "CharArray",
    "CharSequence",
    "Memory",
    "StringReader",
    "StringWriter",
];
/// Methods without an argument that can end the object in their own way: `writer.rollback()`.
const ENDS: [&str; 14] = [
    "rollback",
    "abort",
    "stop",
    "cancel",
    "finish",
    "end",
    "complete",
    "quit",
    "terminate",
    "free",
    "Stop",
    "Abort",
    "Cancel",
    "Complete",
];
/// Methods that keep their argument.
const STORES: [&str; 14] = [
    "add", "put", "set", "push", "offer", "register", "addLast", "addFirst", "Add", "Push",
    "Enqueue", "Register", "TryAdd", "Set",
];
pub(super) const CALLS: [&str; 5] = [
    "call",
    "call_expression",
    "method_invocation",
    "invocation_expression",
    "object_creation_expression",
];
/// Calls that build or read plain values: an exception there is no exit to plan for.
const PLAIN: [&str; 20] = [
    "append",
    "Append",
    "toString",
    "ToString",
    "println",
    "WriteLine",
    "currentTimeMillis",
    "nanoTime",
    "elapsedRealtime",
    "equals",
    "Equals",
    "isEmpty",
    "size",
    "length",
    "listOf",
    "mapOf",
    "setOf",
    "buildString",
    "toByte",
    "toByteArray",
];
/// Code that runs at a time this walk does not know.
const LATER: [&str; 13] = [
    "do_block",
    "lambda",
    "method",
    "singleton_method",
    "lambda_literal",
    "object_literal",
    "anonymous_function",
    "function_declaration",
    "lambda_expression",
    "anonymous_method_expression",
    "local_function_statement",
    "class_body",
    "class_declaration",
];

pub(super) struct Lower<'s, 't> {
    pub(super) source: &'s str,
    kotlin: bool,
    swift: bool,
    ruby: bool,
    /// The expression stands behind `try`, without which nothing throws in Swift.
    pub(super) tried: bool,
    /// Second names of a variable: `guard let file = file`.
    pub(super) aliases: Vec<(&'s str, Var)>,
    keys: HashSet<&'s str>,
    /// Operands that the function unlocks, with the method that does.
    locks: HashSet<(&'s str, &'static str)>,
    vars: HashMap<(usize, &'s str), Var>,
    pub(super) scopes: Vec<(&'s str, usize)>,
    decls: usize,
    out: Function<'t>,
}

pub(super) fn named(node: Node<'_>) -> Vec<Node<'_>> {
    node.named_children(&mut node.walk())
        .filter(|n| !n.kind().contains("comment"))
        .collect()
}

/// `closeQuietly`, but not `closed` or `disposed(by: bag)`.
fn is_helper(name: &str) -> bool {
    HELPERS.iter().any(|helper| {
        name.strip_prefix(helper)
            .is_some_and(|rest| !rest.starts_with(|next: char| next.is_ascii_lowercase()))
    })
}

fn is_name(node: Node<'_>) -> bool {
    matches!(node.kind(), "identifier" | "simple_identifier")
}

/// `(Reader) (await open())` is still what `open` gives.
pub(super) fn bare(mut node: Node<'_>) -> Node<'_> {
    loop {
        let inner = match node.kind() {
            "parenthesized_expression" | "await_expression" | "argument" | "value_argument" => {
                named(node).into_iter().last()
            }
            "cast_expression" => node.child_by_field_name("value"),
            // `file as Stream`, `file!!`
            "as_expression" => node
                .child_by_field_name("left")
                .or(node.child_by_field_name("expr")),
            "try_expression" => node.child_by_field_name("expr"),
            "unary_expression" if node.child(1).is_some_and(|op| op.kind() == "!!") => {
                node.child_by_field_name("argument")
            }
            // `file!` of C#
            "postfix_unary_expression" | "postfix_expression"
                if node.child(1).is_some_and(|op| op.kind() == "!") =>
            {
                node.named_child(0)
            }
            _ => None,
        };
        match inner {
            Some(inner) => node = inner,
            None => return node,
        }
    }
}

/// Receiver and name of a call: `in.close()`, `s?.Dispose()`, `open(p)`, `new Reader(in)`.
pub(super) fn parts<'t>(call: Node<'t>, source: &'t str) -> Option<(Option<Node<'t>>, &'t str)> {
    let text = |node: Node<'_>| &source[node.byte_range()];
    match call.kind() {
        "method_invocation" => Some((
            call.child_by_field_name("object"),
            text(call.child_by_field_name("name")?),
        )),
        "object_creation_expression" => Some((None, text(call.child_by_field_name("type")?))),
        "call" => Some((
            call.child_by_field_name("receiver"),
            text(call.child_by_field_name("method")?),
        )),
        "call_expression" => {
            let mut function = named(call).into_iter().next()?;
            if function.kind() == "call_expression" {
                function = named(function).into_iter().next()?;
            }
            // The grammar reads `!register(file)` as a call of `!register`.
            if function.kind() == "unary_expression" {
                function = function.child_by_field_name("argument")?;
            }
            // `file.close` of Swift has its name in a suffix.
            if let Some(suffix) = function.child_by_field_name("suffix") {
                let name = suffix.child_by_field_name("suffix")?;
                return Some((function.child_by_field_name("target"), text(name)));
            }
            if function.kind() != "navigation_expression" {
                return Some((None, text(function)));
            }
            let parts = named(function);
            Some((parts.first().copied(), text(*parts.last()?)))
        }
        "invocation_expression" => {
            let function = call.child_by_field_name("function")?;
            match function.kind() {
                "member_access_expression" => Some((
                    function.child_by_field_name("expression"),
                    text(function.child_by_field_name("name")?),
                )),
                "conditional_access_expression" => {
                    let member = named(function).into_iter().last()?;
                    Some((
                        function.child_by_field_name("condition"),
                        text(member.child_by_field_name("name")?),
                    ))
                }
                _ => Some((None, text(function))),
            }
        }
        _ => None,
    }
}

pub(super) fn arguments(call: Node<'_>) -> Vec<Node<'_>> {
    // `open(path) { .. }` of Kotlin is a call of a call.
    let parts = (call.kind() == "call_expression").then(|| named(call));
    let list = parts.and_then(|parts| {
        let inner = parts.first().copied();
        let list = parts
            .into_iter()
            .flat_map(|part| {
                if part.kind() == "call_suffix" {
                    named(part)
                } else {
                    vec![part]
                }
            })
            .find(|part| part.kind() == "value_arguments");
        match (list, inner) {
            (None, Some(inner)) if inner.kind() == "call_expression" => named(inner)
                .into_iter()
                .find(|part| part.kind() == "value_arguments"),
            (list, _) => list,
        }
    });
    call.child_by_field_name("arguments")
        .or(list)
        .map_or(Vec::new(), named)
}

/// The value of a declarator: C# has no field for it.
fn initial(declarator: Node<'_>) -> Option<Node<'_>> {
    declarator.child_by_field_name("value").or_else(|| {
        named(declarator)
            .into_iter()
            .skip(1)
            .find(|part| !part.kind().contains("argument_list"))
    })
}

pub(super) fn lower<'t>(
    function: Node<'t>,
    source: &'t str,
    known: &'t Known,
    language: FileType,
) -> Option<Function<'t>> {
    let (kotlin, swift) = (language == FileType::Kotlin, language == FileType::Swift);
    let body = if kotlin {
        super::kotlin::body(function)?
    } else {
        function.child_by_field_name("body")?
    };
    let mut lower = Lower {
        source,
        kotlin,
        swift,
        ruby: language == FileType::Ruby,
        tried: false,
        aliases: Vec::new(),
        keys: HashSet::new(),
        locks: HashSet::new(),
        vars: HashMap::new(),
        scopes: Vec::new(),
        decls: 0,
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
    lower.out.body = if kotlin {
        lower.sequence(body, body)?
    } else if language == FileType::Ruby {
        lower.ruby_body(body, body)?
    } else if swift {
        let mut ops = Vec::new();
        for part in named(body) {
            ops.extend(lower.swift_block(part)?);
        }
        ops
    } else {
        lower.block(body)?
    };
    Some(lower.out)
}

impl<'t> Lower<'t, 't> {
    pub(super) fn text(&self, node: Node<'_>) -> &'t str {
        &self.source[node.byte_range()]
    }

    fn contract(&mut self, body: Node<'t>) {
        let mut local = HashSet::new();
        let mut renamed = Vec::new();
        // Locks that some call takes only perhaps: `gate.tryLock()`, `gate.lock(before: limit)`.
        let mut refusable = HashSet::new();
        let mut stack = vec![(body, false)];
        while let Some((node, scoped)) = stack.pop() {
            // The lambda of `synchronized(gate) { .. }` belongs to the function.
            if LATER.contains(&node.kind()) && !(self.kotlin && node.kind() == "lambda_literal") {
                continue;
            }
            if self.ruby && node.kind() == "assignment" {
                let left = node.child_by_field_name("left");
                local.extend(
                    left.filter(|left| is_name(*left))
                        .map(|left| self.text(left)),
                );
            }
            if self.swift {
                stack.extend(super::swift::deferred(node, self.source).map(|block| {
                    let inner = named(block).into_iter().next();
                    (inner.unwrap_or(block), scoped)
                }));
                let names = super::swift::declared(node).into_iter();
                local.extend(names.map(|name| self.text(name)));
                renamed.extend(super::swift::renamed(node));
            }
            if node.kind() == "property_declaration"
                && let Some(name) = named(node)
                    .into_iter()
                    .find(|part| part.kind() == "variable_declaration")
            {
                local.extend(named(name).first().map(|name| self.text(*name)));
            }
            for operand in self.released(node) {
                self.keys.insert(self.text(operand));
            }
            match self.lock(node) {
                Some((operand, method, false)) => {
                    self.locks.insert((operand, method));
                }
                Some(_) => {}
                None => {
                    if let Some((Some(receiver), name)) = parts(node, self.source)
                        && (name.starts_with("try") || LOCKS.iter().any(|(take, _)| *take == name))
                    {
                        refusable.insert(self.text(receiver));
                    }
                }
            }
            // A number, a flag or a text holds nothing.
            let plain = node.parent().is_some_and(|parent| {
                parent.child_by_field_name("type").is_some_and(|kind| {
                    matches!(
                        kind.kind(),
                        "integral_type"
                            | "floating_point_type"
                            | "boolean_type"
                            | "predefined_type"
                    ) || self.text(kind) == "String"
                })
            });
            if node.kind() == "variable_declarator" && !scoped && !plain {
                local.extend(node.child_by_field_name("name").map(|name| self.text(name)));
            }
            // `using var file = Open(path);`
            let scoped = match node.kind() {
                "using_statement" | "resource_specification" => true,
                "local_declaration_statement" => {
                    let text = self.text(node);
                    text.starts_with("using") || text.starts_with("await using")
                }
                "block" => false,
                _ => scoped,
            };
            let children = named(node);
            stack.extend(children.into_iter().map(|child| (child, scoped)));
        }
        self.locks
            .retain(|(operand, _)| !refusable.contains(operand));
        for (name, value) in renamed {
            if self.keys.contains(self.text(name)) {
                self.keys.insert(self.text(value));
            }
        }
        self.keys.retain(|name| local.contains(name));
    }

    /// The variables that a call gives back.
    fn released(&self, call: Node<'t>) -> Vec<Node<'t>> {
        let Some((receiver, name)) = parts(call, self.source) else {
            return Vec::new();
        };
        let identifier = |node: Node<'t>| is_name(node).then_some(node);
        let whose = |node| {
            if self.kotlin {
                super::kotlin::subject(node, self.source)
            } else {
                node
            }
        };
        if let Some(receiver) = receiver.map(bare).and_then(identifier).map(whose)
            && RELEASES.contains(&name)
            // A record of Ruby is destroyed in its table.
            && !(self.ruby && name == "destroy")
            && (name != "use" || super::kotlin::lambda(call).is_some())
        {
            return vec![receiver];
        }
        let frees = self.swift && receiver.is_none() && FREES.contains(&name);
        if frees || is_helper(name) {
            // `closeNodeScope(node, true)` closes something else.
            let all: Option<Vec<_>> = arguments(call)
                .into_iter()
                .map(bare)
                .map(identifier)
                .collect();
            return all.unwrap_or_default();
        }
        Vec::new()
    }

    /// The operand of a lock, the method that gives it back and whether this call takes it.
    fn lock(&self, call: Node<'t>) -> Option<(&'t str, &'static str, bool)> {
        let (receiver, name) = parts(call, self.source)?;
        let receiver = receiver?;
        // `Monitor.Enter(gate)`
        if self.text(receiver) == "Monitor" && matches!(name, "Enter" | "Exit") {
            let operand = *arguments(call).first()?;
            return Some((self.text(operand), "Exit", name == "Enter"));
        }
        let taken = arguments(call).is_empty() && self.statement_of(call);
        let (_, back) = LOCKS
            .iter()
            .find(|(take, back)| taken && *take == name || *back == name)?;
        Some((self.text(receiver), back, *back != name))
    }

    /// Nobody reads the result, so the lock was not refused.
    fn statement_of(&self, call: Node<'_>) -> bool {
        let mut parent = call.parent();
        while let Some(node) = parent.filter(|node| node.kind() == "await_expression") {
            parent = node.parent();
        }
        // Kotlin has no node around an expression that stands alone.
        parent.is_some_and(|node| {
            matches!(
                node.kind(),
                "expression_statement"
                    | "block"
                    | "lambda_literal"
                    | "statements"
                    | "body_statement"
                    | "block_body"
                    | "begin"
                    | "then"
                    | "else"
                    | "ensure"
                    | "do"
            )
        })
    }

    pub(super) fn declare(&mut self, name: &'t str) {
        self.decls += 1;
        self.scopes.push((name, self.decls));
    }

    fn variable(&mut self, decl: usize, name: &'t str) -> Var {
        let next = self.vars.len();
        let var = *self.vars.entry((decl, name)).or_insert(next);
        if var == self.out.keys.len() {
            self.out.keys.push(name);
        }
        var
    }

    pub(super) fn followed(&mut self, node: Node<'t>) -> Option<Var> {
        let node = bare(node);
        let name = self.text(node);
        if !is_name(node) {
            return None;
        }
        if let Some((_, var)) = self.aliases.iter().rev().find(|(known, _)| *known == name) {
            return Some(*var);
        }
        if !self.keys.contains(name) {
            return None;
        }
        let scope = self.scopes.iter().rev().find(|(known, _)| *known == name);
        let decl = scope.map(|(_, decl)| *decl)?;
        Some(self.variable(decl, name))
    }

    pub(super) fn pass(&mut self, var: Var, witness: Node<'t>, ops: &mut Vec<Op<'t>>) {
        let borrows = self.borrows(witness);
        self.hand(var, (witness, borrows), ops);
    }

    fn hand(&mut self, var: Var, pass: (Node<'t>, bool), ops: &mut Vec<Op<'t>>) {
        let at = self.out.passes.iter().position(|known| *known == pass);
        let at = at.unwrap_or_else(|| {
            self.out.passes.push(pass);
            self.out.passes.len() - 1
        });
        ops.push(Op::Pass(var, at));
    }

    /// `use(in)` only reads, `r = wrap(in)` and `new Reader(in)` can own it from there on.
    fn borrows(&self, call: Node<'t>) -> bool {
        let Some((_, name)) = parts(call, self.source) else {
            return false;
        };
        if call.kind() == "object_creation_expression" || STORES.contains(&name) {
            return false;
        }
        let mut parent = call.parent();
        while let Some(node) = parent.filter(|node| {
            matches!(
                node.kind(),
                "parenthesized_expression" | "await_expression" | "cast_expression"
            )
        }) {
            parent = node.parent();
        }
        // `if (!register(in)) in.close()`: with success it belongs to the register.
        let tested = std::iter::successors(Some(call), Node::parent)
            .take_while(|node| !node.kind().ends_with("statement") && node.kind() != "block")
            .any(|node| {
                node.parent()
                    .is_some_and(|parent| parent.child_by_field_name("condition") == Some(node))
            });
        !tested
            && parent.is_none_or(|node| {
                !matches!(
                    node.kind(),
                    "variable_declarator"
                        | "assignment_expression"
                        | "return_statement"
                        | "property_declaration"
                        | "assignment"
                        | "return_expression"
                        | "return"
                )
            })
    }

    fn value(&mut self, node: Node<'t>, witness: Node<'t>, ops: &mut Vec<Op<'t>>) -> Option<()> {
        if self.kotlin {
            return self.kotlin(node, witness, None, ops);
        }
        if self.swift {
            return self.swift(node, witness, ops);
        }
        if self.ruby {
            return self.ruby(node, witness, ops);
        }
        match node.kind() {
            "identifier" => {
                if let Some(var) = self.followed(node) {
                    self.pass(var, witness, ops);
                }
            }
            kind if CALLS.contains(&kind) => self.call(node, ops)?,
            kind if LATER.contains(&kind) => self.captured(node, ops),
            "assignment_expression" => {
                let left = node.child_by_field_name("left")?;
                let right = node.child_by_field_name("right")?;
                self.assign(node, left, right, ops)?;
            }
            // Reading a part or comparing hands nothing over.
            "field_access"
            | "member_access_expression"
            | "conditional_access_expression"
            | "binary_expression"
            | "unary_expression"
            | "prefix_unary_expression"
            | "postfix_unary_expression"
            | "is_pattern_expression"
            | "instanceof_expression"
            | "element_access_expression"
            | "array_access" => {
                for part in named(node) {
                    if bare(part).kind() != "identifier" {
                        self.value(part, node, ops)?;
                    }
                }
            }
            "await_expression" => {
                self.value(node.named_child(0)?, witness, ops)?;
                // An awaited call has its own exception.
                if !CALLS.contains(&bare(node).kind()) {
                    ops.push(Op::Throw(node, ERROR));
                }
            }
            _ => {
                for part in named(node) {
                    self.value(part, witness, ops)?;
                }
            }
        }
        Some(())
    }

    pub(super) fn captured(&mut self, inner: Node<'t>, ops: &mut Vec<Op<'t>>) {
        let mut stack = named(inner);
        while let Some(node) = stack.pop() {
            if let Some(var) = self.followed(node) {
                self.pass(var, inner, ops);
            }
            stack.extend(named(node));
        }
    }

    pub(super) fn call(&mut self, call: Node<'t>, ops: &mut Vec<Op<'t>>) -> Option<()> {
        if let Some((operand, method, takes)) = self.lock(call)
            && self.locks.contains(&(operand, method))
        {
            // Apart from every declared variable.
            let var = self.variable(usize::MAX, operand);
            if takes {
                ops.push(Op::Throw(call, ERROR));
                self.acquire(var, call, None, ops);
            } else {
                ops.push(Op::Release(var, call));
            }
            return Some(());
        }
        let released: Vec<Var> = self
            .released(call)
            .into_iter()
            .filter_map(|operand| self.followed(operand))
            .collect();
        let (receiver, name) = parts(call, self.source)?;
        if let Some(receiver) = receiver {
            let ends = ENDS.contains(&name) && arguments(call).is_empty() || is_helper(name);
            if !is_name(bare(receiver)) {
                self.value(receiver, call, ops)?;
            } else if let Some(var) = self.followed(receiver).filter(|_| ends)
                && !released.contains(&var)
            {
                self.hand(var, (call, false), ops);
            }
        }
        for argument in arguments(call) {
            if released.is_empty() || !is_name(bare(argument)) {
                self.value(argument, call, ops)?;
            }
        }
        // An anonymous class behind `new Listener() { .. }`, a lambda behind `launch { .. }`.
        let suffix = named(call)
            .into_iter()
            .find(|part| part.kind() == "call_suffix");
        for part in named(suffix.unwrap_or(call)) {
            if LATER.contains(&part.kind()) || part.kind() == "annotated_lambda" {
                self.captured(part, ops);
            }
        }
        for var in released {
            ops.push(Op::Release(var, call));
        }
        if if self.swift {
            self.tried
        } else {
            !self.harmless(call)
        } {
            ops.push(Op::Throw(call, ERROR));
        }
        Some(())
    }

    /// `new Object()`, `new Latch(1)`, `LOG.info(..)`: nobody plans for an exception here.
    fn harmless(&self, call: Node<'t>) -> bool {
        let built = parts(call, self.source).is_some_and(|(_, name)| {
            self.kotlin && name.starts_with(|first: char| first.is_ascii_uppercase())
        });
        if call.kind() == "object_creation_expression" || built {
            return arguments(call)
                .into_iter()
                .all(|argument| bare(argument).kind().ends_with("literal"));
        }
        let (receiver, name) = parts(call, self.source).unwrap_or((None, ""));
        PLAIN.contains(&name)
            // `block_given?`
            || name.ends_with('?')
            || receiver.is_some_and(|receiver| {
                let name = self.text(receiver).trim_start_matches('_');
                name.eq_ignore_ascii_case("log") || name.eq_ignore_ascii_case("logger")
            })
    }

    pub(super) fn acquire(
        &mut self,
        var: Var,
        node: Node<'t>,
        call: Option<Node<'t>>,
        ops: &mut Vec<Op<'t>>,
    ) {
        let owner = call
            .and_then(|call| parts(call, self.source))
            .and_then(|(receiver, _)| receiver);
        // `Files.open(path)` names a class.
        let part = owner.is_some_and(|owner| {
            let name = self.text(owner);
            !name.starts_with(|first: char| first.is_ascii_uppercase())
        });
        let from: Vec<Var> = call
            .map_or(Vec::new(), arguments)
            .into_iter()
            .chain(owner)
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
                part,
            });
            sites.len() - 1
        });
        ops.push(Op::Acquire(at));
    }

    pub(super) fn assign(
        &mut self,
        node: Node<'t>,
        target: Node<'t>,
        value: Node<'t>,
        ops: &mut Vec<Op<'t>>,
    ) -> Option<()> {
        self.value(value, node, ops)?;
        let Some(var) = self.followed(target) else {
            if !is_name(target) {
                self.value(target, node, ops)?;
            }
            return Some(());
        };
        // `open(path) ?: return`
        let mut made = bare(value);
        if self.kotlin
            && made.kind() == "binary_expression"
            && made
                .child_by_field_name("operator")
                .is_some_and(|operator| operator.kind() == "?:")
            && let Some(left) = made.child_by_field_name("left")
        {
            made = bare(left);
        }
        let call = Some(made).filter(|value| CALLS.contains(&value.kind()));
        let name = self.text(target);
        // `in = new Buffered(in)` keeps one responsibility under one name, `b = b.with(x)` too.
        let continues = call.is_some_and(|call| {
            let mut receiver = parts(call, self.source).and_then(|(receiver, _)| receiver);
            while let Some(inner) = receiver.filter(|node| CALLS.contains(&node.kind())) {
                receiver = parts(inner, self.source).and_then(|(receiver, _)| receiver);
            }
            receiver.is_some_and(|receiver| self.text(receiver) == name)
                || arguments(call)
                    .into_iter()
                    .any(|argument| self.text(bare(argument)) == name)
        });
        if continues {
            return Some(());
        }
        if call.is_some_and(|call| !self.keeps(call)) {
            self.acquire(var, node, call, ops);
        } else {
            ops.push(Op::Clobber(var, node));
        }
        Some(())
    }

    /// The result stays with its owner, or nothing is lost with it.
    pub(super) fn keeps(&self, call: Node<'t>) -> bool {
        // `File.open(path) { |file| .. }` closes it, `StringIO.new` is memory.
        if self.ruby {
            let owner = call
                .child_by_field_name("receiver")
                .map_or("", |owner| self.text(owner));
            // Another method can give what it closes itself later: `io = start_server`.
            let creates = ["new", "open", "accept", "connect", "create"];
            let made = parts(call, self.source)
                .is_some_and(|(_, name)| creates.iter().any(|word| name.contains(word)));
            if !made
                || call.child_by_field_name("block").is_some()
                || matches!(owner, "StringIO" | "Array" | "Hash" | "Set" | "String")
            {
                return true;
            }
        }
        let name = parts(call, self.source).map(|(_, name)| name);
        name.is_some_and(|name| {
            // Kotlin builds an object without `new`.
            let class = name.starts_with(|first: char| first.is_ascii_uppercase());
            if call.kind() == "object_creation_expression" || (self.kotlin || self.swift) && class {
                let class = name.split('<').next().unwrap_or(name);
                // A file handle of Swift closes itself.
                return self.swift && class == "FileHandle"
                    || MEMORY.iter().any(|memory| class.starts_with(memory))
                    || COLLECTIONS.iter().any(|kind| class.ends_with(kind));
            }
            let getter = name.starts_with("get") || name.starts_with("Get");
            LOOKUPS.contains(&name) || getter && !OPENED.iter().any(|opened| name.ends_with(opened))
        })
    }

    fn is_null(&self, node: Node<'_>) -> bool {
        node.kind() == "null_literal" || self.text(node) == "null"
    }

    pub(super) fn facts(&mut self, test: Node<'t>) -> (Facts, Facts) {
        let unknown = || (vec![Vec::new()], vec![Vec::new()]);
        let test = bare(test);
        let field = |name| test.child_by_field_name(name);
        let present = |var| {
            (
                vec![vec![Fact::Var(var, SET)]],
                vec![vec![Fact::Var(var, NIL)]],
            )
        };
        match test.kind() {
            "unary_expression" | "prefix_unary_expression" if self.text(test).starts_with('!') => {
                let inner = named(test).into_iter().last();
                let (yes, no) = inner.map_or_else(unknown, |inner| self.facts(inner));
                (no, yes)
            }
            "binary_expression" => {
                let (Some(left), Some(right), Some(operator)) =
                    (field("left"), field("right"), field("operator"))
                else {
                    return unknown();
                };
                match operator.kind() {
                    "&&" | "||" => {
                        let (yes, no) = self.facts(left);
                        let (yes2, no2) = self.facts(right);
                        if operator.kind() == "&&" {
                            (both(&yes, &yes2), either(no, no2))
                        } else {
                            (either(yes, yes2), both(&no, &no2))
                        }
                    }
                    "==" | "!=" | "===" | "!==" => {
                        let (value, other) = if self.is_null(left) {
                            (right, left)
                        } else {
                            (left, right)
                        };
                        // `(line = in.next()) != null`
                        let value = bare(value);
                        let value = value.child_by_field_name("left").unwrap_or(value);
                        let Some(var) = self.followed(value) else {
                            return unknown();
                        };
                        if !self.is_null(other) {
                            return unknown();
                        }
                        let (yes, no) = present(var);
                        if operator.kind().starts_with('=') {
                            (no, yes)
                        } else {
                            (yes, no)
                        }
                    }
                    _ => unknown(),
                }
            }
            "is_pattern_expression" => {
                let pattern = field("pattern").map_or("", |pattern| self.text(pattern));
                let var = field("expression").and_then(|value| self.followed(value));
                match (var, pattern) {
                    (Some(var), "null") => {
                        let (yes, no) = present(var);
                        (no, yes)
                    }
                    (Some(var), "not null" | "{ }" | "{}") => present(var),
                    _ => unknown(),
                }
            }
            _ => unknown(),
        }
    }

    fn block(&mut self, node: Node<'t>) -> Option<Vec<Op<'t>>> {
        let mark = self.scopes.len();
        let mut ops = Vec::new();
        if matches!(node.kind(), "block" | "constructor_body") {
            for statement in named(node) {
                self.statement(statement, None, &mut ops)?;
            }
        } else {
            self.statement(node, None, &mut ops)?;
        }
        self.scopes.truncate(mark);
        Some(ops)
    }

    fn declarators(&mut self, node: Node<'t>, ops: &mut Vec<Op<'t>>) -> Option<()> {
        for part in named(node) {
            match part.kind() {
                "variable_declaration" => self.declarators(part, ops)?,
                "variable_declarator" => {
                    let name = part.child_by_field_name("name")?;
                    if let Some(value) = initial(part) {
                        // The value is evaluated before the name exists.
                        self.declare(self.text(name));
                        self.assign(part, name, value, ops)?;
                    } else {
                        self.declare(self.text(name));
                    }
                }
                _ => {}
            }
        }
        Some(())
    }

    fn statement(
        &mut self,
        node: Node<'t>,
        label: Option<&'t str>,
        ops: &mut Vec<Op<'t>>,
    ) -> Option<()> {
        match node.kind() {
            "block" => {
                let inner = self.block(node)?;
                ops.push(Op::Block(label, false, inner));
            }
            "labeled_statement" => {
                let parts = named(node);
                let name = self.text(*parts.first()?);
                self.statement(*parts.last()?, Some(name), ops)?;
            }
            "local_variable_declaration" | "local_declaration_statement" => {
                self.declarators(node, ops)?;
            }
            "expression_statement" => {
                for inner in named(node) {
                    self.value(inner, inner, ops)?;
                    if matches!(
                        parts(bare(inner), self.source),
                        Some((Some(owner), "exit" | "Exit"))
                            if matches!(self.text(owner), "System" | "Environment")
                    ) {
                        ops.push(Op::Stop);
                    }
                }
            }
            "return_statement" => {
                let mut vars = Vec::new();
                for value in named(node) {
                    self.value(value, node, ops)?;
                    let mut stack = vec![value];
                    while let Some(part) = stack.pop().map(bare) {
                        match part.kind() {
                            "identifier" => vars.extend(self.followed(part)),
                            "conditional_expression" | "ternary_expression" => {
                                stack.extend(named(part).into_iter().skip(1));
                            }
                            _ => {}
                        }
                    }
                }
                ops.push(Op::Return {
                    node,
                    vars,
                    flag: None,
                });
            }
            "throw_statement" => {
                for value in named(node) {
                    self.value(value, node, ops)?;
                }
                ops.push(Op::Raise(node, ERROR));
            }
            "break_statement" => {
                ops.push(Op::Break(
                    named(node).first().map(|label| self.text(*label)),
                ));
            }
            "continue_statement" => {
                ops.push(Op::Continue(
                    named(node).first().map(|label| self.text(*label)),
                ));
            }
            "if_statement" => {
                let test = node.child_by_field_name("condition")?;
                self.value(test, test, ops)?;
                let (yes, no) = self.facts(test);
                let then = self.block(node.child_by_field_name("consequence")?)?;
                let other = match node.child_by_field_name("alternative") {
                    Some(other) => self.block(other)?,
                    None => Vec::new(),
                };
                ops.push(Op::If {
                    yes,
                    no,
                    then,
                    other,
                });
            }
            "while_statement" | "do_statement" | "for_statement" => {
                self.repeat(node, label, ops)?;
            }
            "enhanced_for_statement" | "foreach_statement" => {
                let list = node
                    .child_by_field_name("value")
                    .or(node.child_by_field_name("right"))?;
                self.value(list, node, ops)?;
                let mark = self.scopes.len();
                let element = node
                    .child_by_field_name("name")
                    .or(node.child_by_field_name("left"));
                if let Some(element) = element.filter(|element| element.kind() == "identifier") {
                    self.declare(self.text(element));
                }
                let body = self.block(node.child_by_field_name("body")?)?;
                self.scopes.truncate(mark);
                ops.push(Op::Loop {
                    label,
                    endless: false,
                    body,
                    step: Vec::new(),
                });
            }
            "switch_expression" | "switch_statement" => self.switch(node, label, ops)?,
            "try_statement" | "try_with_resources_statement" => self.guarded(node, ops)?,
            "using_statement"
            | "lock_statement"
            | "synchronized_statement"
            | "checked_statement"
            | "fixed_statement"
            | "unsafe_statement" => {
                let mark = self.scopes.len();
                let mut inner = Vec::new();
                for part in named(node) {
                    match part.kind() {
                        "block" => inner.extend(self.block(part)?),
                        "variable_declaration" => self.declarators(part, &mut inner)?,
                        _ if part.kind().ends_with("_statement") => {
                            self.statement(part, None, &mut inner)?;
                        }
                        _ => self.value(part, node, &mut inner)?,
                    }
                }
                self.scopes.truncate(mark);
                ops.push(Op::Block(label, false, inner));
            }
            "goto_statement" => return None,
            _ => self.value(node, node, ops)?,
        }
        Some(())
    }

    fn guarded(&mut self, node: Node<'t>, ops: &mut Vec<Op<'t>>) -> Option<()> {
        let mark = self.scopes.len();
        let mut body = Vec::new();
        if let Some(resources) = node.child_by_field_name("resources") {
            for resource in named(resources) {
                if let Some(value) = resource.child_by_field_name("value") {
                    self.value(value, resource, &mut body)?;
                }
                if let Some(name) = resource.child_by_field_name("name") {
                    self.declare(self.text(name));
                }
            }
        }
        body.extend(self.block(node.child_by_field_name("body")?)?);
        self.scopes.truncate(mark);
        let mut handlers = Vec::new();
        let mut finally = Vec::new();
        for part in named(node) {
            match part.kind() {
                "catch_clause" => {
                    let declared = named(part).into_iter().find(|inner| {
                        matches!(inner.kind(), "catch_formal_parameter" | "catch_declaration")
                    });
                    let kinds = declared.map_or("", |declared| self.text(declared));
                    let filtered = named(part)
                        .iter()
                        .any(|inner| inner.kind() == "catch_filter_clause");
                    let certain = !filtered
                        && (kinds.is_empty()
                            || kinds
                                .split(|ch: char| !ch.is_alphanumeric())
                                .any(|word| matches!(word, "Throwable" | "Exception")));
                    handlers.push(Handler {
                        kinds: ERROR,
                        certain,
                        body: self.block(part.child_by_field_name("body")?)?,
                    });
                }
                "finally_clause" => finally = self.block(*named(part).last()?)?,
                _ => {}
            }
        }
        ops.push(Op::Try {
            body,
            handlers,
            other: Vec::new(),
            finally,
        });
        Some(())
    }

    fn repeat(
        &mut self,
        node: Node<'t>,
        label: Option<&'t str>,
        ops: &mut Vec<Op<'t>>,
    ) -> Option<()> {
        let mark = self.scopes.len();
        let field = |names: [&str; 2]| names.iter().find_map(|name| node.child_by_field_name(name));
        if let Some(start) = field(["init", "initializer"]) {
            if matches!(
                start.kind(),
                "local_variable_declaration" | "variable_declaration"
            ) {
                self.declarators(start, ops)?;
            } else {
                self.value(start, start, ops)?;
            }
        }
        let test = node.child_by_field_name("condition");
        let endless = test.is_none_or(|test| self.text(bare(test)) == "true");
        let mut body = Vec::new();
        let inner = node.child_by_field_name("body")?;
        let leave = vec![Op::Break(None)];
        match test.filter(|_| !endless) {
            Some(test) if node.kind() == "do_statement" => {
                body = self.block(inner)?;
                self.value(test, test, &mut body)?;
                let (yes, no) = self.facts(test);
                body.push(Op::If {
                    yes,
                    no,
                    then: Vec::new(),
                    other: leave,
                });
            }
            Some(test) => {
                self.value(test, test, &mut body)?;
                let (yes, no) = self.facts(test);
                let then = self.block(inner)?;
                body.push(Op::If {
                    yes,
                    no,
                    then,
                    other: leave,
                });
            }
            None => body = self.block(inner)?,
        }
        let mut step = Vec::new();
        if let Some(update) = field(["update", "increment"]) {
            self.value(update, update, &mut step)?;
        }
        self.scopes.truncate(mark);
        ops.push(Op::Loop {
            label,
            endless: true,
            body,
            step,
        });
        Some(())
    }

    fn switch(
        &mut self,
        node: Node<'t>,
        label: Option<&'t str>,
        ops: &mut Vec<Op<'t>>,
    ) -> Option<()> {
        let value = node
            .child_by_field_name("condition")
            .or(node.child_by_field_name("value"))?;
        self.value(value, value, ops)?;
        let mark = self.scopes.len();
        let groups = named(node.child_by_field_name("body")?);
        let complete = groups
            .iter()
            .any(|group| self.text(*group).trim_start().starts_with("default"));
        let mut arms = if complete {
            Vec::new()
        } else {
            vec![Vec::new()]
        };
        for (at, group) in groups.iter().enumerate() {
            let mut arm = Vec::new();
            // Only the old form of Java runs from one group into the next.
            let falls = group.kind() == "switch_block_statement_group";
            for next in &groups[at..] {
                for part in named(*next) {
                    let kind = part.kind();
                    if kind == "block"
                        || kind.ends_with("_statement")
                        || kind.ends_with("_declaration")
                        || kind == "switch_expression"
                    {
                        self.statement(part, None, &mut arm)?;
                    }
                }
                let ends = matches!(
                    arm.last(),
                    Some(Op::Break(_) | Op::Return { .. } | Op::Raise(..) | Op::Continue(_))
                );
                if ends || !falls {
                    break;
                }
            }
            arms.push(arm);
        }
        self.scopes.truncate(mark);
        ops.push(Op::Block(label, true, vec![Op::Switch(arms)]));
        Some(())
    }
}
