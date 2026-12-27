//! TypeScript and JavaScript: explicit release methods and returned cleanup functions.
//! `using` declarations release themselves and are no obligation of the function.

use super::{
    CANCEL, CLEANUPS, ERROR, Fact, Facts, Function, Handler, Known, NIL, Op, Operand, SET, Site,
    Var, both, either,
};
use std::ops::Range;
use tree_sitter::Node;

pub(super) const RELEASES: [&str; 9] = [
    "close",
    "release",
    "destroy",
    "dispose",
    "disconnect",
    "terminate",
    "unlock",
    "unsubscribe",
    "releaseLock",
];

const FUNCTIONS: [&str; 7] = [
    "function_declaration",
    "function_expression",
    "generator_function",
    "generator_function_declaration",
    "arrow_function",
    "method_definition",
    "class_body",
];

struct Lower<'t> {
    source: &'t str,
    /// Released operands with the variable they start from.
    paths: Vec<&'t str>,
    /// Block of every local declaration: equal names in other blocks are other variables.
    scopes: Vec<(&'t str, Range<usize>)>,
    /// Scope of each variable, parallel to `out.keys`.
    vars: Vec<Option<usize>>,
    out: Function<'t>,
}

fn named(node: Node<'_>) -> Vec<Node<'_>> {
    node.named_children(&mut node.walk())
        .filter(|n| n.kind() != "comment")
        .collect()
}

/// `(await x)!` and `x as T` are still `x`.
fn plain(mut node: Node<'_>) -> Node<'_> {
    while matches!(
        node.kind(),
        "parenthesized_expression"
            | "non_null_expression"
            | "as_expression"
            | "satisfies_expression"
    ) {
        let Some(inner) = node.named_child(0) else {
            break;
        };
        node = inner;
    }
    node
}

fn root(mut node: Node<'_>) -> Option<Node<'_>> {
    while node.kind() == "member_expression" {
        node = node.child_by_field_name("object")?;
    }
    matches!(node.kind(), "identifier" | "shorthand_property_identifier").then_some(node)
}

fn method<'t>(call: Node<'t>, source: &'t str) -> Option<(Node<'t>, &'t str)> {
    let function = call.child_by_field_name("function")?;
    if function.kind() != "member_expression" {
        return None;
    }
    let name = &source[function.child_by_field_name("property")?.byte_range()];
    Some((plain(function.child_by_field_name("object")?), name))
}

fn no_arguments(call: Node<'_>) -> bool {
    call.child_by_field_name("arguments")
        .is_some_and(|list| list.named_child_count() == 0)
}

/// Names bound by a declaration or assignment target.
fn targets(node: Node<'_>) -> Vec<Node<'_>> {
    match node.kind() {
        "identifier" | "shorthand_property_identifier_pattern" => vec![node],
        "object_pattern" | "array_pattern" => named(node).into_iter().flat_map(targets).collect(),
        "pair_pattern" => node
            .child_by_field_name("value")
            .map_or(Vec::new(), targets),
        "object_assignment_pattern" | "assignment_pattern" => {
            node.child_by_field_name("left").map_or(Vec::new(), targets)
        }
        _ => Vec::new(),
    }
}

pub(super) fn lower<'t>(
    function: Node<'t>,
    source: &'t str,
    known: &'t Known,
) -> Option<Function<'t>> {
    let body = function.child_by_field_name("body")?;
    if body.kind() != "statement_block" {
        return None;
    }
    let text = |node: Node<'_>| &source[node.byte_range()];
    let mut paths: Vec<&str> = Vec::new();
    let mut scopes = Vec::new();
    let mut stack = vec![body];
    while let Some(node) = stack.pop() {
        match node.kind() {
            "call_expression" => {
                let released = match method(node, source) {
                    Some((object, name)) => RELEASES.contains(&name).then_some(object),
                    None => node
                        .child_by_field_name("function")
                        .filter(|f| no_arguments(node) && CLEANUPS.contains(&text(*f))),
                };
                if let Some(object) = released.filter(|n| root(*n).is_some())
                    && !paths.contains(&text(object))
                {
                    paths.push(text(object));
                }
            }
            "variable_declarator" => {
                let declaration = node.parent()?;
                let block = if declaration.kind() == "variable_declaration" {
                    body
                } else {
                    declaration.parent()?
                };
                for name in node.child_by_field_name("name").map_or(Vec::new(), targets) {
                    scopes.push((text(name), block.byte_range()));
                }
            }
            _ => {}
        }
        if !FUNCTIONS.contains(&node.kind()) {
            stack.extend(node.named_children(&mut node.walk()));
        }
    }
    for Operand { name: path, .. } in &known.operands {
        if !paths.contains(&path.as_str()) {
            paths.push(path);
        }
    }
    if paths.is_empty() {
        return None;
    }
    let mut lower = Lower {
        source,
        paths,
        scopes,
        vars: Vec::new(),
        out: Function::default(),
    };
    lower.out.body = lower.block(body)?;
    Some(lower.out)
}

impl<'t> Lower<'t> {
    fn text(&self, node: Node<'_>) -> &'t str {
        &self.source[node.byte_range()]
    }

    fn var(&mut self, root: Node<'t>, key: &'t str) -> Var {
        let name = self.text(root);
        let at = root.start_byte();
        let scope = (0..self.scopes.len())
            .filter(|&i| self.scopes[i].0 == name && self.scopes[i].1.contains(&at))
            .min_by_key(|&i| self.scopes[i].1.len());
        let known =
            (0..self.vars.len()).find(|&v| self.vars[v] == scope && self.out.keys[v] == key);
        known.unwrap_or_else(|| {
            self.vars.push(scope);
            self.out.keys.push(key);
            self.vars.len() - 1
        })
    }

    fn carried(&mut self, node: Node<'t>) -> Vec<Var> {
        let node = plain(node);
        let start = if node.kind() == "shorthand_property_identifier_pattern" {
            Some(node)
        } else {
            root(node)
        };
        let Some(start) = start else {
            return Vec::new();
        };
        let text = self.text(node);
        let mut vars = Vec::new();
        for i in 0..self.paths.len() {
            let path = self.paths[i];
            if path
                .strip_prefix(text)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('.'))
            {
                vars.push(self.var(start, path));
            }
        }
        vars
    }

    fn exact(&mut self, node: Node<'t>) -> Option<Var> {
        let path = self.text(node);
        let start = root(node)?;
        self.paths.contains(&path).then(|| self.var(start, path))
    }

    fn pass(&mut self, node: Node<'t>, witness: Node<'t>, ops: &mut Vec<Op<'t>>) {
        let vars = self.carried(node);
        if vars.is_empty() {
            return;
        }
        let at = self.out.passes.iter().position(|p| p.0 == witness);
        let at = at.unwrap_or_else(|| {
            let mut parent = witness.parent();
            while let Some(node) = parent.filter(|p| p.kind() == "await_expression") {
                parent = node.parent();
            }
            let stores = method(witness, self.source)
                .is_some_and(|(_, name)| matches!(name, "push" | "unshift" | "set" | "add"));
            let borrows = !stores
                && witness.kind() != "new_expression"
                && matches!(witness.kind(), "call_expression" | "yield_expression")
                && parent.is_none_or(|p| {
                    !matches!(
                        p.kind(),
                        "variable_declarator"
                            | "assignment_expression"
                            | "return_statement"
                            | "pair"
                    )
                });
            self.out.passes.push((witness, borrows));
            self.out.passes.len() - 1
        });
        ops.extend(vars.into_iter().map(|var| Op::Pass(var, at)));
    }

    fn value(&mut self, node: Node<'t>, witness: Node<'t>, ops: &mut Vec<Op<'t>>) -> Option<()> {
        match node.kind() {
            "identifier" | "shorthand_property_identifier" => self.pass(node, witness, ops),
            "member_expression" => {
                let object = node.child_by_field_name("object")?;
                let name = self.text(node.child_by_field_name("property")?);
                if RELEASES.contains(&name) {
                    self.pass(object, witness, ops);
                } else if root(node).is_some() {
                    self.pass(node, witness, ops);
                } else {
                    self.value(object, witness, ops)?;
                }
            }
            "call_expression" => self.call(node, ops)?,
            "new_expression" => {
                for argument in node
                    .child_by_field_name("arguments")
                    .map_or(Vec::new(), named)
                {
                    self.value(argument, node, ops)?;
                }
                ops.push(Op::Throw(node, ERROR));
            }
            "yield_expression" => {
                for child in named(node) {
                    self.value(child, node, ops)?;
                }
                ops.push(Op::Throw(node, ERROR | CANCEL));
            }
            "await_expression" => {
                let inner = *named(node).first()?;
                self.value(inner, node, ops)?;
                if plain(inner).kind() != "call_expression" {
                    ops.push(Op::Throw(node, ERROR));
                }
            }
            "assignment_expression" => self.assign(node, "left", "right", ops)?,
            "pair" => self.value(node.child_by_field_name("value")?, witness, ops)?,
            "unary_expression" | "binary_expression" => {
                for child in named(node) {
                    if root(plain(child)).is_none() {
                        self.value(child, witness, ops)?;
                    }
                }
            }
            kind if FUNCTIONS.contains(&kind) => self.captured(node, ops),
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
            if matches!(node.kind(), "identifier" | "shorthand_property_identifier") {
                self.pass(node, inner, ops);
            } else {
                stack.extend(named(node));
            }
        }
    }

    fn call(&mut self, call: Node<'t>, ops: &mut Vec<Op<'t>>) -> Option<()> {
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
                    // A method can release a property of its object.
                    self.pass(object, call, ops);
                }
            }
        } else if function.kind() == "identifier" {
            if no_arguments(call) && CLEANUPS.contains(&self.text(function)) {
                released = self.exact(function);
            }
        } else {
            self.value(function, call, ops)?;
        }
        let arguments = call.child_by_field_name("arguments")?;
        for argument in named(arguments) {
            self.value(argument, call, ops)?;
        }
        if let Some(var) = released {
            // Attempted, not proved complete. A failure can still skip what follows.
            ops.push(Op::Release(var, call));
        }
        ops.push(Op::Throw(call, ERROR));
        Some(())
    }

    fn assign(
        &mut self,
        node: Node<'t>,
        left: &str,
        right: &str,
        ops: &mut Vec<Op<'t>>,
    ) -> Option<()> {
        let left = node.child_by_field_name(left)?;
        let Some(right) = node.child_by_field_name(right) else {
            return Some(());
        };
        self.value(right, node, ops)?;
        let mut call = plain(right);
        while call.kind() == "await_expression" {
            call = plain(call.named_child(0)?);
        }
        // Taking an element out of a store acquires nothing by itself.
        let taken = method(call, self.source)
            .is_some_and(|(_, name)| matches!(name, "shift" | "pop" | "get" | "find" | "at"));
        let acquires = !taken && matches!(call.kind(), "call_expression" | "new_expression");
        let mut receiver = call;
        while let Some(next) = match receiver.kind() {
            "call_expression" => receiver.child_by_field_name("function"),
            "member_expression" => receiver.child_by_field_name("object"),
            _ => None,
        } {
            receiver = plain(next);
        }
        let arguments = call
            .child_by_field_name("arguments")
            .map_or(Vec::new(), named);
        for target in targets(left) {
            let name = self.text(target);
            // `x = x.pipe(y)` or `x = wrap(x)` continues the same instance.
            let continues =
                self.text(receiver) == name || arguments.iter().any(|a| self.text(*a) == name);
            for var in self.carried(target) {
                if !acquires {
                    ops.push(Op::Clobber(var, node));
                } else if !continues || node.kind() == "variable_declarator" {
                    let known = self
                        .out
                        .sites
                        .iter()
                        .position(|s| s.var == var && s.node == node);
                    let at = known.unwrap_or_else(|| {
                        let from = arguments.iter().flat_map(|a| self.carried(*a)).collect();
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
                    // `const sub = source.subscribe(() => sub.unsubscribe())`
                    let mut own = Vec::new();
                    self.captured(right, &mut own);
                    ops.extend(
                        own.into_iter()
                            .filter(|op| matches!(op, Op::Pass(v, _) if *v == var)),
                    );
                }
            }
        }
        Some(())
    }

    fn facts(&mut self, test: Node<'t>) -> (Facts, Facts) {
        let unknown = || (vec![Vec::new()], vec![Vec::new()]);
        let test = plain(test);
        match test.kind() {
            "identifier" | "member_expression" => self.states(test),
            "unary_expression" if self.text(test).starts_with('!') => {
                let inner = test.child_by_field_name("argument");
                let (yes, no) = inner.map_or_else(unknown, |t| self.facts(t));
                (no, yes)
            }
            "binary_expression" => {
                let (Some(left), Some(right), Some(operator)) = (
                    test.child_by_field_name("left"),
                    test.child_by_field_name("right"),
                    test.child_by_field_name("operator"),
                ) else {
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
                    "==" | "===" | "!=" | "!==" if matches!(right.kind(), "null" | "undefined") => {
                        let (set, nil) = self.states(plain(left));
                        if operator.kind().starts_with('=') {
                            (nil, set)
                        } else {
                            (set, nil)
                        }
                    }
                    _ => unknown(),
                }
            }
            _ => unknown(),
        }
    }

    fn states(&mut self, node: Node<'t>) -> (Facts, Facts) {
        let vars = self.carried(node);
        let facts = |value| vec![vars.iter().map(|v| Fact::Var(*v, value)).collect()];
        (facts(SET), facts(NIL))
    }

    fn block(&mut self, node: Node<'t>) -> Option<Vec<Op<'t>>> {
        let mut ops = Vec::new();
        if node.kind() == "statement_block" {
            for statement in named(node) {
                self.statement(statement, None, &mut ops)?;
            }
        } else {
            self.statement(node, None, &mut ops)?;
        }
        Some(ops)
    }

    fn statement(
        &mut self,
        node: Node<'t>,
        label: Option<&'t str>,
        ops: &mut Vec<Op<'t>>,
    ) -> Option<()> {
        match node.kind() {
            "statement_block" => {
                let inner = self.block(node)?;
                ops.push(Op::Block(label, false, inner));
            }
            "labeled_statement" => {
                let label = self.text(node.child_by_field_name("label")?);
                self.statement(node.child_by_field_name("body")?, Some(label), ops)?;
            }
            "lexical_declaration" | "variable_declaration" => {
                for part in named(node) {
                    if part.kind() == "variable_declarator" {
                        self.assign(part, "name", "value", ops)?;
                    }
                }
            }
            "return_statement" => {
                let mut vars = Vec::new();
                for value in named(node) {
                    self.value(value, node, ops)?;
                    if let Some((object, _)) = method(plain(value), self.source) {
                        self.pass(object, node, ops);
                    }
                    let mut stack = vec![value];
                    while let Some(part) = stack.pop() {
                        let part = plain(part);
                        match part.kind() {
                            "identifier"
                            | "member_expression"
                            | "shorthand_property_identifier" => {
                                vars.extend(self.carried(part));
                            }
                            "object" | "array" | "pair" | "spread_element"
                            | "ternary_expression" => {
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
            "throw_statement" => {
                for value in named(node) {
                    self.value(value, node, ops)?;
                }
                ops.push(Op::Raise(node, ERROR));
            }
            "if_statement" => {
                let test = node.child_by_field_name("condition")?;
                self.value(test, test, ops)?;
                let (yes, no) = self.facts(test);
                let then = self.block(node.child_by_field_name("consequence")?)?;
                let other = match node.child_by_field_name("alternative") {
                    Some(clause) => self.block(*named(clause).first()?)?,
                    None => Vec::new(),
                };
                ops.push(Op::If {
                    yes,
                    no,
                    then,
                    other,
                });
            }
            "while_statement" => {
                let test = node.child_by_field_name("condition")?;
                let endless = matches!(self.text(plain(test)), "true" | "1");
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
                ops.push(Op::Loop {
                    label,
                    endless: true,
                    body,
                    step: Vec::new(),
                });
            }
            "do_statement" => {
                let test = node.child_by_field_name("condition")?;
                let body = self.block(node.child_by_field_name("body")?)?;
                let mut step = Vec::new();
                self.value(test, test, &mut step)?;
                // One pass happens for sure; the loop covers further ones.
                ops.push(Op::Loop {
                    label,
                    endless: false,
                    body,
                    step,
                });
            }
            "for_statement" => {
                let start = node.child_by_field_name("initializer")?;
                self.statement(start, None, ops)?;
                let mut body = Vec::new();
                let test = node
                    .child_by_field_name("condition")
                    .filter(|t| t.is_named() && t.kind() != "empty_statement");
                if let Some(test) = test {
                    self.value(test, test, &mut body)?;
                }
                body.extend(self.block(node.child_by_field_name("body")?)?);
                let mut step = Vec::new();
                if let Some(update) = node.child_by_field_name("increment") {
                    self.value(update, update, &mut step)?;
                }
                ops.push(Op::Loop {
                    label,
                    endless: test.is_none(),
                    body,
                    step,
                });
            }
            "for_in_statement" => {
                self.value(node.child_by_field_name("right")?, node, ops)?;
                let mut body = Vec::new();
                if self.text(node).starts_with("for await") {
                    body.push(Op::Throw(node, ERROR));
                }
                for target in node.child_by_field_name("left").map_or(Vec::new(), targets) {
                    let vars = self.carried(target);
                    body.extend(vars.into_iter().map(|var| Op::Clobber(var, node)));
                }
                body.extend(self.block(node.child_by_field_name("body")?)?);
                ops.push(Op::Loop {
                    label,
                    endless: false,
                    body,
                    step: Vec::new(),
                });
            }
            "switch_statement" => self.switch(node, label, ops)?,
            "try_statement" => {
                let body = self.block(node.child_by_field_name("body")?)?;
                let mut handlers = Vec::new();
                if let Some(clause) = node.child_by_field_name("handler") {
                    // The end of a generator runs `finally` alone.
                    handlers.push(Handler {
                        kinds: ERROR,
                        certain: true,
                        body: self.block(clause.child_by_field_name("body")?)?,
                    });
                }
                let finally = match node.child_by_field_name("finalizer") {
                    Some(clause) => self.block(clause.child_by_field_name("body")?)?,
                    None => Vec::new(),
                };
                ops.push(Op::Try {
                    body,
                    handlers,
                    other: Vec::new(),
                    finally,
                });
            }
            "break_statement" | "continue_statement" => {
                let label = node.child_by_field_name("label").map(|l| self.text(l));
                ops.push(if node.kind() == "break_statement" {
                    Op::Break(label)
                } else {
                    Op::Continue(label)
                });
            }
            "function_declaration" | "generator_function_declaration" | "class_declaration" => {
                self.captured(node, ops);
            }
            "expression_statement" => {
                let inner = *named(node).first()?;
                self.value(inner, inner, ops)?;
                if self.text(inner).starts_with("process.exit(") {
                    ops.push(Op::Stop);
                }
            }
            _ => {
                for child in named(node) {
                    self.value(child, node, ops)?;
                }
            }
        }
        Some(())
    }

    fn switch(
        &mut self,
        node: Node<'t>,
        label: Option<&'t str>,
        ops: &mut Vec<Op<'t>>,
    ) -> Option<()> {
        let value = node.child_by_field_name("value")?;
        self.value(value, value, ops)?;
        let cases = named(node.child_by_field_name("body")?);
        let complete = cases.iter().any(|case| case.kind() == "switch_default");
        let mut arms = if complete {
            Vec::new()
        } else {
            vec![Vec::new()]
        };
        for (i, _) in cases.iter().enumerate() {
            let mut arm = Vec::new();
            // Fall through until a statement leaves the arm.
            'arm: for case in &cases[i..] {
                for statement in case.children_by_field_name("body", &mut case.walk()) {
                    self.statement(statement, None, &mut arm)?;
                    if matches!(
                        arm.last(),
                        Some(Op::Break(_) | Op::Return { .. } | Op::Raise(..) | Op::Continue(_))
                    ) {
                        break 'arm;
                    }
                }
            }
            arms.push(arm);
        }
        ops.push(Op::Block(label, true, vec![Op::Switch(arms)]));
        Some(())
    }
}
