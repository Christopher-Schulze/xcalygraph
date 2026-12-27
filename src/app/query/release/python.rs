//! Python: explicit release methods and context managers on a local name.

use super::{
    CANCEL, ERROR, Fact, Facts, Function, Handler, Known, NIL, Op, Operand, SET, Site, Var,
};
use tree_sitter::Node;

pub(super) const RELEASES: [&str; 10] = [
    "close",
    "aclose",
    "detach",
    "release",
    "disconnect",
    "shutdown",
    "cleanup",
    "destroy",
    "free",
    "dispose",
];
/// `with closing(x)` releases `x`. A bare `with x` proves no acquisition before it.
const CLOSING: [&str; 2] = ["closing", "aclosing"];
/// Calls that cannot fail in a way worth a separate exit.
const TOTAL: [&str; 9] = [
    "isinstance",
    "len",
    "id",
    "type",
    "bool",
    "callable",
    "hasattr",
    "print",
    "super",
];

struct Lower<'t> {
    source: &'t str,
    out: Function<'t>,
}

fn named(node: Node<'_>) -> Vec<Node<'_>> {
    node.named_children(&mut node.walk())
        .filter(|n| n.kind() != "comment")
        .collect()
}

fn root(mut node: Node<'_>) -> Option<Node<'_>> {
    while node.kind() == "attribute" {
        node = node.child_by_field_name("object")?;
    }
    (node.kind() == "identifier").then_some(node)
}

fn method<'t>(call: Node<'t>, source: &'t str) -> Option<(Node<'t>, &'t str)> {
    let function = call.child_by_field_name("function")?;
    if function.kind() != "attribute" {
        return None;
    }
    let name = &source[function.child_by_field_name("attribute")?.byte_range()];
    Some((function.child_by_field_name("object")?, name))
}

/// The function's own nodes, without nested definitions.
fn visit<'t>(body: Node<'t>, mut each: impl FnMut(Node<'t>)) {
    let mut stack = vec![body];
    while let Some(node) = stack.pop() {
        each(node);
        if !matches!(
            node.kind(),
            "function_definition" | "class_definition" | "lambda"
        ) {
            stack.extend(node.named_children(&mut node.walk()));
        }
    }
}

pub(super) fn lower<'t>(
    function: Node<'t>,
    source: &'t str,
    known: &'t Known,
) -> Option<Function<'t>> {
    let body = function.child_by_field_name("body")?;
    let text = |node: Node<'_>| &source[node.byte_range()];
    let mut keys: Vec<&str> = Vec::new();
    let mut shared = Vec::new();
    visit(body, |node| match node.kind() {
        "call" => {
            let released = match method(node, source) {
                Some((object, name)) if RELEASES.contains(&name) => Some(object),
                _ => node
                    .child_by_field_name("function")
                    .filter(|f| CLOSING.contains(&text(*f).rsplit('.').next().unwrap_or("")))
                    .and_then(|_| node.child_by_field_name("arguments")?.named_child(0)),
            };
            if let Some(object) = released
                && root(object).is_some()
                && !keys.contains(&text(object))
            {
                keys.push(text(object));
            }
        }
        "global_statement" | "nonlocal_statement" => {
            shared.extend(named(node).into_iter().map(text))
        }
        _ => {}
    });
    for Operand { name: key, .. } in &known.operands {
        if !keys.contains(&key.as_str()) {
            keys.push(key);
        }
    }
    keys.retain(|key| !shared.contains(&key.split('.').next().unwrap_or(key)));
    if keys.is_empty() {
        return None;
    }
    let mut lower = Lower {
        source,
        out: Function {
            keys,
            ..Function::default()
        },
    };
    let ops = lower.block(body)?;
    lower.out.body = ops;
    Some(lower.out)
}

impl<'t> Lower<'t> {
    fn text(&self, node: Node<'_>) -> &'t str {
        &self.source[node.byte_range()]
    }

    fn carried(&self, node: Node<'t>) -> Vec<Var> {
        if root(node).is_none() {
            return Vec::new();
        }
        let text = self.text(node);
        let carries = |key: &str| {
            key.strip_prefix(text)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('.'))
        };
        (0..self.out.keys.len())
            .filter(|&i| carries(self.out.keys[i]))
            .collect()
    }

    fn exact(&self, node: Node<'t>) -> Option<Var> {
        let text = self.text(node);
        self.out.keys.iter().position(|key| *key == text)
    }

    fn pass(&mut self, node: Node<'t>, witness: Node<'t>, ops: &mut Vec<Op<'t>>) {
        let vars = self.carried(node);
        if vars.is_empty() {
            return;
        }
        let at = self.out.passes.iter().position(|p| p.0 == witness);
        let at = at.unwrap_or_else(|| {
            // A bound result such as `reader = wrap(raw)` can own the value now.
            let mut parent = witness.parent();
            while let Some(node) = parent.filter(|p| p.kind() == "await") {
                parent = node.parent();
            }
            let stores = method(witness, self.source).is_some_and(|(_, name)| {
                matches!(
                    name,
                    "append"
                        | "appendleft"
                        | "add"
                        | "put"
                        | "put_nowait"
                        | "insert"
                        | "extend"
                        | "setdefault"
                        | "register"
                        | "push"
                )
            });
            let borrows = !stores
                && matches!(
                    witness.kind(),
                    "call" | "yield" | "lambda" | "function_definition"
                )
                && parent.is_none_or(|p| !matches!(p.kind(), "assignment" | "return_statement"));
            self.out.passes.push((witness, borrows));
            self.out.passes.len() - 1
        });
        ops.extend(vars.into_iter().map(|var| Op::Pass(var, at)));
    }

    fn value(&mut self, node: Node<'t>, witness: Node<'t>, ops: &mut Vec<Op<'t>>) -> Option<()> {
        match node.kind() {
            "identifier" => self.pass(node, witness, ops),
            "attribute" => {
                let object = node.child_by_field_name("object")?;
                let name = self.text(node.child_by_field_name("attribute")?);
                if RELEASES.contains(&name) {
                    self.pass(object, witness, ops);
                } else if root(node).is_some() {
                    self.pass(node, witness, ops);
                } else {
                    self.value(object, witness, ops)?;
                }
            }
            "call" => self.call(node, false, ops)?,
            "await" => {
                let inner = *named(node).first()?;
                if inner.kind() == "call" {
                    self.call(inner, true, ops)?;
                } else {
                    self.value(inner, node, ops)?;
                    ops.push(Op::Throw(node, ERROR | CANCEL));
                }
            }
            "yield" => {
                for child in named(node) {
                    self.value(child, node, ops)?;
                }
                ops.push(Op::Throw(node, ERROR | CANCEL));
            }
            "lambda" => self.captured(node, ops),
            "keyword_argument" => {
                self.value(node.child_by_field_name("value")?, witness, ops)?;
            }
            "comparison_operator" | "not_operator" | "boolean_operator" => {
                for child in named(node) {
                    if root(child).is_none() {
                        self.value(child, witness, ops)?;
                    }
                }
            }
            "string" | "integer" | "none" | "true" | "false" => {}
            _ => {
                for child in named(node) {
                    self.value(child, witness, ops)?;
                }
            }
        }
        Some(())
    }

    fn captured(&mut self, inner: Node<'t>, ops: &mut Vec<Op<'t>>) {
        let mut stack = named(inner);
        while let Some(node) = stack.pop() {
            if node.kind() == "identifier" {
                self.pass(node, inner, ops);
            } else {
                stack.extend(named(node));
            }
        }
    }

    fn call(&mut self, call: Node<'t>, awaited: bool, ops: &mut Vec<Op<'t>>) -> Option<()> {
        let function = call.child_by_field_name("function")?;
        let mut released = None;
        if let Some((object, name)) = method(call, self.source) {
            if RELEASES.contains(&name) {
                released = self.exact(object);
            }
            if released.is_none() {
                if root(object).is_none() {
                    self.value(object, call, ops)?;
                } else if self.exact(object).is_none() {
                    // A method can release an attribute of its object.
                    self.pass(object, call, ops);
                }
            }
        } else if function.kind() != "identifier" {
            self.value(function, call, ops)?;
        }
        for argument in named(call.child_by_field_name("arguments")?) {
            self.value(argument, call, ops)?;
        }
        if let Some(var) = released {
            // Attempted, not proved complete. A failure can still skip what follows.
            ops.push(Op::Release(var, call));
        }
        if !(function.kind() == "identifier" && TOTAL.contains(&self.text(function))) {
            ops.push(Op::Throw(
                call,
                if awaited { ERROR | CANCEL } else { ERROR },
            ));
        }
        Some(())
    }

    fn assign(&mut self, node: Node<'t>, ops: &mut Vec<Op<'t>>) -> Option<()> {
        let left = node.child_by_field_name("left")?;
        let Some(right) = node.child_by_field_name("right") else {
            return Some(());
        };
        if right.kind() == "assignment" {
            self.assign(right, ops)?;
        } else {
            self.value(right, node, ops)?;
        }
        let call = right.kind() == "call"
            || right.kind() == "await" && named(right).first().is_some_and(|n| n.kind() == "call");
        // `x = x.bind()` or `x = wrap(x)` continues the same instance.
        let mut receiver = right;
        while let Some(next) = match receiver.kind() {
            "await" => receiver.named_child(0),
            "call" => receiver.child_by_field_name("function"),
            "attribute" => receiver.child_by_field_name("object"),
            _ => None,
        } {
            receiver = next;
        }
        let own: Vec<_> = right
            .child_by_field_name("arguments")
            .map_or(Vec::new(), named)
            .into_iter()
            .map(|argument| self.text(argument))
            .collect();
        let targets = match left.kind() {
            "pattern_list" | "tuple_pattern" | "list_pattern" => named(left),
            _ => vec![left],
        };
        for target in targets {
            if target.kind() != "identifier" {
                continue;
            }
            for var in self.carried(target) {
                let name = self.text(target);
                if call && (self.text(receiver) == name || own.contains(&name)) {
                    continue;
                }
                if call {
                    self.acquire(var, node, right, ops);
                } else {
                    ops.push(Op::Clobber(var, node));
                }
            }
        }
        Some(())
    }

    fn acquire(&mut self, var: Var, node: Node<'t>, value: Node<'t>, ops: &mut Vec<Op<'t>>) {
        let known = self
            .out
            .sites
            .iter()
            .position(|s| s.var == var && s.node == node);
        let at = known.unwrap_or_else(|| {
            let mut call = value;
            while let Some(inner) = call.named_child(0).filter(|_| call.kind() == "await") {
                call = inner;
            }
            let arguments = call
                .child_by_field_name("arguments")
                .map_or(Vec::new(), named);
            let from = arguments
                .into_iter()
                .flat_map(|a| self.carried(a.child_by_field_name("value").unwrap_or(a)))
                .collect();
            self.out.sites.push(Site {
                var,
                node,
                flag: None,
                lock: false,
                from,
                part: false,
            });
            self.out.sites.len() - 1
        });
        ops.push(Op::Acquire(at));
    }

    fn facts(&self, test: Node<'t>) -> (Facts, Facts) {
        let unknown = || (vec![Vec::new()], vec![Vec::new()]);
        let states = |node: Node<'t>| {
            let vars = self.carried(node);
            let facts = |value| vec![vars.iter().map(|v| Fact::Var(*v, value)).collect()];
            (facts(SET), facts(NIL))
        };
        match test.kind() {
            "parenthesized_expression" => {
                test.named_child(0).map_or_else(unknown, |t| self.facts(t))
            }
            "identifier" | "attribute" => states(test),
            "not_operator" => {
                let inner = test.child_by_field_name("argument");
                let (yes, no) = inner.map_or_else(unknown, |t| self.facts(t));
                (no, yes)
            }
            "comparison_operator" => {
                let sides = named(test);
                let operator = test
                    .child_by_field_name("operators")
                    .map_or("", |n| self.text(n));
                match sides[..] {
                    [left, right] if right.kind() == "none" => {
                        let (set, nil) = states(left);
                        match operator {
                            "is" | "==" => (nil, set),
                            "is not" | "!=" => (set, nil),
                            _ => unknown(),
                        }
                    }
                    _ => unknown(),
                }
            }
            "boolean_operator" => {
                let (Some(left), Some(right), Some(operator)) = (
                    test.child_by_field_name("left"),
                    test.child_by_field_name("right"),
                    test.child_by_field_name("operator"),
                ) else {
                    return unknown();
                };
                let (yes, no) = self.facts(left);
                let (yes2, no2) = self.facts(right);
                if operator.kind() == "and" {
                    (super::both(&yes, &yes2), super::either(no, no2))
                } else {
                    (super::either(yes, yes2), super::both(&no, &no2))
                }
            }
            _ => unknown(),
        }
    }

    fn block(&mut self, node: Node<'t>) -> Option<Vec<Op<'t>>> {
        let mut ops = Vec::new();
        for statement in named(node) {
            self.statement(statement, &mut ops)?;
        }
        Some(ops)
    }

    fn statement(&mut self, node: Node<'t>, ops: &mut Vec<Op<'t>>) -> Option<()> {
        match node.kind() {
            "expression_statement" => {
                for inner in named(node) {
                    if inner.kind() == "assignment" {
                        self.assign(inner, ops)?;
                    } else {
                        self.value(inner, inner, ops)?;
                    }
                }
            }
            "return_statement" => {
                let mut vars = Vec::new();
                for value in named(node) {
                    self.value(value, node, ops)?;
                    if let Some((object, _)) = method(value, self.source) {
                        self.pass(object, node, ops);
                    }
                    let mut stack = vec![value];
                    while let Some(part) = stack.pop() {
                        match part.kind() {
                            "identifier" | "attribute" => vars.extend(self.carried(part)),
                            "tuple"
                            | "expression_list"
                            | "list"
                            | "dictionary"
                            | "pair"
                            | "parenthesized_expression"
                            | "conditional_expression" => {
                                stack.extend(named(part));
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
            "raise_statement" => {
                for value in named(node) {
                    let inner = value.child_by_field_name("arguments");
                    for part in inner.map_or(Vec::new(), named) {
                        self.value(part, node, ops)?;
                    }
                }
                // A bare raise passes on whatever its handler caught.
                let kinds = match named(node).first() {
                    None => ERROR | CANCEL,
                    Some(value) => {
                        let class = value.child_by_field_name("function").unwrap_or(*value);
                        self.matched(&[class]).0
                    }
                };
                ops.push(Op::Raise(node, kinds));
            }
            "if_statement" => {
                let mut clauses = vec![(
                    node.child_by_field_name("condition"),
                    node.child_by_field_name("consequence")?,
                )];
                for clause in node.children_by_field_name("alternative", &mut node.walk()) {
                    clauses.push(match clause.kind() {
                        "elif_clause" => (
                            clause.child_by_field_name("condition"),
                            clause.child_by_field_name("consequence")?,
                        ),
                        _ => (None, clause.child_by_field_name("body")?),
                    });
                }
                let mut rest = Vec::new();
                for (test, body) in clauses.into_iter().rev() {
                    let then = self.block(body)?;
                    let Some(test) = test else {
                        rest = then;
                        continue;
                    };
                    let mut before = Vec::new();
                    self.value(test, test, &mut before)?;
                    let (yes, no) = self.facts(test);
                    before.push(Op::If {
                        yes,
                        no,
                        then,
                        other: rest,
                    });
                    rest = before;
                }
                ops.extend(rest);
            }
            "while_statement" => {
                let test = node.child_by_field_name("condition")?;
                let endless = matches!(self.text(test), "True" | "1");
                let mut body = Vec::new();
                self.value(test, test, &mut body)?;
                let inner = self.block(node.child_by_field_name("body")?)?;
                if endless {
                    body.extend(inner);
                } else {
                    let (yes, no) = self.facts(test);
                    body.push(Op::If {
                        yes,
                        no,
                        then: inner,
                        other: vec![Op::Break(None)],
                    });
                }
                self.repeat(node, true, body, ops)?;
            }
            "for_statement" => {
                self.value(node.child_by_field_name("right")?, node, ops)?;
                let mut body = Vec::new();
                if node.child(0).is_some_and(|n| n.kind() == "async") {
                    body.push(Op::Throw(node, ERROR | CANCEL));
                }
                let left = node.child_by_field_name("left")?;
                let targets = if left.kind() == "identifier" {
                    vec![left]
                } else {
                    named(left)
                };
                for target in targets {
                    body.extend(
                        self.carried(target)
                            .into_iter()
                            .map(|var| Op::Clobber(var, node)),
                    );
                }
                body.extend(self.block(node.child_by_field_name("body")?)?);
                self.repeat(node, false, body, ops)?;
            }
            "with_statement" => self.with(node, ops)?,
            "try_statement" => self.protect(node, ops)?,
            "match_statement" => {
                let mut arms = vec![Vec::new()];
                for case in named(node.child_by_field_name("body")?) {
                    if case.kind() == "case_clause" {
                        arms.push(self.block(case.child_by_field_name("consequence")?)?);
                    }
                }
                ops.push(Op::Switch(arms));
            }
            "break_statement" => ops.push(Op::Break(None)),
            "continue_statement" => ops.push(Op::Continue(None)),
            "function_definition" | "class_definition" | "decorated_definition" => {
                self.captured(node, ops);
            }
            "delete_statement" => {
                for name in named(node) {
                    ops.extend(
                        self.carried(name)
                            .into_iter()
                            .map(|var| Op::Clobber(var, node)),
                    );
                }
            }
            "pass_statement" | "import_statement" | "import_from_statement" => {}
            _ => {
                for child in named(node) {
                    self.value(child, node, ops)?;
                }
            }
        }
        Some(())
    }

    fn repeat(
        &mut self,
        node: Node<'t>,
        endless: bool,
        body: Vec<Op<'t>>,
        ops: &mut Vec<Op<'t>>,
    ) -> Option<()> {
        ops.push(Op::Loop {
            label: None,
            endless,
            body,
            step: Vec::new(),
        });
        if let Some(rest) = node.child_by_field_name("alternative") {
            // A break skips it.
            let then = self.block(rest.child_by_field_name("body")?)?;
            ops.push(Op::Switch(vec![then, Vec::new()]));
        }
        Some(())
    }

    fn with(&mut self, node: Node<'t>, ops: &mut Vec<Op<'t>>) -> Option<()> {
        let mut released = Vec::new();
        let mut handlers = Vec::new();
        let waits = node.child(0).is_some_and(|n| n.kind() == "async");
        for item in named(node)
            .into_iter()
            .filter(|n| n.kind() == "with_clause")
            .flat_map(named)
        {
            let mut value = item.child_by_field_name("value")?;
            let mut alias = None;
            if value.kind() == "as_pattern" {
                alias = value
                    .child_by_field_name("alias")
                    .and_then(|a| a.named_child(0));
                value = value.named_child(0)?;
            }
            let mut manager = value;
            let function = value
                .child_by_field_name("function")
                .map_or("", |f| self.text(f));
            let name = function.rsplit('.').next().unwrap_or("");
            if CLOSING.contains(&name)
                && let Some(inner) = value
                    .child_by_field_name("arguments")
                    .and_then(|a| a.named_child(0))
            {
                manager = inner;
            }
            if let Some(var) = self.exact(manager) {
                released.push(Op::Release(var, value));
            } else {
                self.value(value, value, ops)?;
            }
            if name == "suppress" {
                let types = value
                    .child_by_field_name("arguments")
                    .map_or(Vec::new(), named);
                let (kinds, certain) = self.matched(&types);
                handlers.push(Handler {
                    kinds,
                    certain,
                    body: Vec::new(),
                });
            }
            if let Some(alias) = alias {
                ops.extend(
                    self.carried(alias)
                        .into_iter()
                        .map(|var| Op::Clobber(var, node)),
                );
            }
        }
        if waits {
            ops.push(Op::Throw(node, ERROR | CANCEL));
        }
        let body = self.block(node.child_by_field_name("body")?)?;
        if released.is_empty() && handlers.is_empty() {
            ops.extend(body);
        } else {
            ops.push(Op::Try {
                body,
                handlers,
                other: Vec::new(),
                finally: released,
            });
        }
        Some(())
    }

    /// Kinds that the exception types cover, and whether they cover them completely.
    fn matched(&self, types: &[Node<'t>]) -> (u8, bool) {
        if types.is_empty() {
            return (ERROR | CANCEL, true);
        }
        let mut kinds = 0;
        let mut certain = false;
        let mut stack = types.to_vec();
        while let Some(node) = stack.pop() {
            match node.kind() {
                "tuple" | "parenthesized_expression" => stack.extend(named(node)),
                "as_pattern" => stack.extend(node.named_child(0)),
                _ => match self.text(node).rsplit('.').next().unwrap_or("") {
                    "BaseException" => return (ERROR | CANCEL, true),
                    "Exception" => {
                        kinds |= ERROR;
                        certain = true;
                    }
                    "CancelledError" | "GeneratorExit" | "KeyboardInterrupt" | "SystemExit" => {
                        kinds |= CANCEL;
                    }
                    _ => kinds |= ERROR,
                },
            }
        }
        (kinds, certain && kinds == ERROR)
    }

    fn protect(&mut self, node: Node<'t>, ops: &mut Vec<Op<'t>>) -> Option<()> {
        let body = self.block(node.child_by_field_name("body")?)?;
        let mut handlers = Vec::new();
        let mut other = Vec::new();
        let mut finally = Vec::new();
        for clause in named(node) {
            let suite = named(clause).into_iter().rfind(|n| n.kind() == "block");
            match clause.kind() {
                "except_clause" | "except_group_clause" => {
                    let types: Vec<_> = named(clause)
                        .into_iter()
                        .filter(|n| n.kind() != "block")
                        .collect();
                    let (kinds, certain) = self.matched(&types[..types.len().min(1)]);
                    handlers.push(Handler {
                        kinds,
                        certain,
                        body: self.block(suite?)?,
                    });
                }
                "else_clause" => other = self.block(suite?)?,
                "finally_clause" => finally = self.block(suite?)?,
                _ => {}
            }
        }
        ops.push(Op::Try {
            body,
            handlers,
            other,
            finally,
        });
        Some(())
    }
}
