//! Go: explicit release methods, lock pairs and returned cleanup functions.

use super::{
    CLEANUPS, Fact, Facts, Flag, Function, Known, NIL, Op, Operand, SET, Site, Status, Var, both,
    either,
};
use std::collections::{HashMap, HashSet};
use tree_sitter::Node;

pub(super) const RELEASES: [&str; 8] = [
    "Close", "Release", "Unlock", "RUnlock", "Rollback", "Commit", "Free", "Destroy",
];

/// Nothing known on either branch.
fn unknown() -> (Facts, Facts) {
    (vec![Vec::new()], vec![Vec::new()])
}

struct Lower<'s, 't> {
    source: &'s str,
    /// Released operands by root name: `resp` has `resp.Body`.
    keys: HashMap<&'s str, Vec<&'s str>>,
    /// Operands with a release other than an unlock. A lock is acquired by its call alone.
    owned: HashSet<&'s str>,
    vars: HashMap<(usize, &'s str), Var>,
    flags: HashMap<usize, Flag>,
    scopes: Vec<(&'s str, usize)>,
    /// Names declared outside the function body.
    outer: HashMap<&'s str, usize>,
    decls: usize,
    /// Named results. A bare return hands them over.
    results: Vec<(&'s str, usize)>,
    result: Option<(usize, usize)>,
    slot: Option<(usize, usize)>,
    out: Function<'t>,
}

fn named(node: Node<'_>) -> Vec<Node<'_>> {
    node.named_children(&mut node.walk())
        .filter(|n| n.kind() != "comment")
        .collect()
}

/// `s.conn.mu`, without calls or indexes.
fn chain(mut node: Node<'_>) -> Option<Node<'_>> {
    while node.kind() == "selector_expression" {
        node = node.child_by_field_name("operand")?;
    }
    (node.kind() == "identifier").then_some(node)
}

fn release_operand<'s, 't>(call: Node<'t>, source: &'s str) -> Option<(Node<'t>, &'s str)> {
    let function = call.child_by_field_name("function")?;
    if function.kind() != "selector_expression" {
        return None;
    }
    let method = &source[function.child_by_field_name("field")?.byte_range()];
    Some((function.child_by_field_name("operand")?, method))
}

/// Exported or package-private spelling.
fn is_release(method: &str) -> bool {
    RELEASES.iter().any(|name| {
        name.len() == method.len()
            && method.is_char_boundary(1)
            && name[1..] == method[1..]
            && name[..1].eq_ignore_ascii_case(&method[..1])
    })
}

fn unlocks(method: &str) -> bool {
    matches!(method, "Unlock" | "RUnlock" | "unlock" | "rUnlock")
}

fn locks(method: &str) -> bool {
    matches!(method, "Lock" | "RLock" | "lock" | "rLock")
}

fn deferred(call: Node<'_>) -> bool {
    call.parent().is_some_and(|p| p.kind() == "defer_statement") && no_arguments(call)
}

fn no_arguments(call: Node<'_>) -> bool {
    call.child_by_field_name("arguments")
        .is_some_and(|list| list.named_child_count() == 0)
}

pub(super) fn lower<'t>(
    function: Node<'t>,
    source: &'t str,
    known: &'t Known,
) -> Option<Function<'t>> {
    let body = function.child_by_field_name("body")?;
    let mut keys: HashMap<&str, Vec<&str>> = HashMap::new();
    let mut called = HashSet::new();
    let mut owned = HashSet::new();
    let mut bound = HashSet::new();
    let mut stack = vec![body];
    while let Some(node) = stack.pop() {
        match node.kind() {
            "goto_statement" | "fallthrough_statement" => return None,
            "call_expression" => {
                if let Some((operand, method)) = release_operand(node, source) {
                    if (is_release(method) || deferred(node))
                        && let Some(root) = chain(operand)
                    {
                        let list = keys.entry(&source[root.byte_range()]).or_default();
                        let key = &source[operand.byte_range()];
                        if !list.contains(&key) {
                            list.push(key);
                        }
                        if !unlocks(method) {
                            owned.insert(key);
                        }
                    }
                } else if no_arguments(node)
                    && let Some(id) = node.child_by_field_name("function")
                    && id.kind() == "identifier"
                {
                    // Any function value can be called; a deferred call or its
                    // name makes it the cleanup of what was returned with it.
                    let name = &source[id.byte_range()];
                    if deferred(node) || CLEANUPS.contains(&name) {
                        called.insert(name);
                    }
                }
            }
            "short_var_declaration" | "assignment_statement" => {
                if let (Some(left), Some(right)) = (
                    node.child_by_field_name("left"),
                    node.child_by_field_name("right"),
                ) && right.named_child_count() == 1
                    && right.named_child(0)?.kind() == "call_expression"
                {
                    for id in named(left) {
                        if id.kind() == "identifier" {
                            bound.insert(&source[id.byte_range()]);
                        }
                    }
                }
            }
            _ => {}
        }
        stack.extend(node.named_children(&mut node.walk()));
    }
    for name in called.intersection(&bound) {
        keys.entry(name).or_default().push(name);
        owned.insert(name);
    }
    for Operand {
        name: key, lock, ..
    } in &known.operands
    {
        let list = keys
            .entry(key.split('.').next().unwrap_or(key))
            .or_default();
        if !list.contains(&key.as_str()) {
            list.push(key);
        }
        if !lock {
            owned.insert(key.as_str());
        }
    }
    if keys.is_empty() {
        return None;
    }
    let mut lower = Lower {
        source,
        keys,
        owned,
        vars: HashMap::new(),
        flags: HashMap::new(),
        scopes: Vec::new(),
        outer: HashMap::new(),
        decls: 0,
        results: Vec::new(),
        result: None,
        slot: None,
        out: Function::default(),
    };
    lower.results(function)?;
    // Results and the outermost body share one scope: `:=` there reuses a result.
    let mut ops = Vec::new();
    lower.statements(body, &mut ops)?;
    lower.out.body = ops;
    Some(lower.out)
}

impl<'t> Lower<'t, 't> {
    fn text(&self, node: Node<'_>) -> &'t str {
        &self.source[node.byte_range()]
    }

    fn results(&mut self, function: Node<'t>) -> Option<()> {
        let Some(results) = function.child_by_field_name("result") else {
            return Some(());
        };
        if results.kind() != "parameter_list" {
            if self.text(results) == "error" {
                self.slot = Some((0, 1));
            }
            return Some(());
        }
        let mut count = 0;
        for parameter in named(results) {
            let names: Vec<_> = parameter
                .children_by_field_name("name", &mut parameter.walk())
                .collect();
            let error = self.text(parameter.child_by_field_name("type")?) == "error";
            if error {
                self.slot = Some((count, 0));
            }
            for name in &names {
                let decl = self.declare(self.text(*name));
                self.results.push((self.text(*name), decl));
                if error && names.len() == 1 {
                    self.result = Some((decl, count));
                    self.flag(decl);
                }
            }
            count += names.len().max(1);
        }
        if let Some(slot) = &mut self.slot {
            slot.1 = count;
        }
        Some(())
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

    fn var(&mut self, root: &'t str, key: &'t str) -> Var {
        let decl = self.resolve(root);
        let next = self.vars.len();
        let var = *self.vars.entry((decl, key)).or_insert(next);
        if var == self.out.keys.len() {
            self.out.keys.push(key);
        }
        var
    }

    fn flag(&mut self, decl: usize) -> Flag {
        let next = self.flags.len();
        let flag = *self.flags.entry(decl).or_insert(next);
        self.out.flags = self.flags.len();
        flag
    }

    /// Variables whose resource travels with this value: `resp` carries `resp.Body`.
    fn carried(&mut self, node: Node<'t>) -> Vec<Var> {
        let Some(root) = chain(node) else {
            return Vec::new();
        };
        let (root, text) = (self.text(root), self.text(node));
        let Some(keys) = self.keys.get(root).cloned() else {
            return Vec::new();
        };
        keys.into_iter()
            .filter(|key| {
                key.strip_prefix(text)
                    .is_some_and(|rest| rest.is_empty() || rest.starts_with('.'))
            })
            .map(|key| self.var(root, key))
            .collect()
    }

    fn pass(&mut self, node: Node<'t>, witness: Node<'t>, ops: &mut Vec<Op<'t>>) {
        let vars = self.carried(node);
        if vars.is_empty() {
            return;
        }
        let at = self.out.passes.iter().position(|p| p.0 == witness);
        let at = at.unwrap_or_else(|| {
            let borrows = self.borrows(witness);
            self.out.passes.push((witness, borrows));
            self.out.passes.len() - 1
        });
        ops.extend(vars.into_iter().map(|var| Op::Pass(var, at)));
    }

    // `f, err := wrap(conn)` can move the connection into `f`; `err = send(conn)` cannot.
    fn borrows(&self, witness: Node<'_>) -> bool {
        if !matches!(witness.kind(), "call_expression" | "func_literal") {
            return false;
        }
        let Some(list) = witness.parent() else {
            return false;
        };
        if list.kind() == "argument_list" {
            return true;
        }
        let Some(left) = list.parent().and_then(|p| p.child_by_field_name("left")) else {
            return matches!(list.kind(), "expression_statement" | "defer_statement");
        };
        let targets = named(left);
        let status = targets
            .last()
            .is_some_and(|t| self.text(*t).contains("err"));
        match targets[..] {
            [] => false,
            [_] => status,
            [ref values @ .., _] => status && values.iter().all(|t| self.text(*t) == "_"),
        }
    }

    /// Events of one expression in evaluation order. `witness` receives handed values.
    fn value(&mut self, node: Node<'t>, witness: Node<'t>, ops: &mut Vec<Op<'t>>) -> Option<()> {
        match node.kind() {
            "identifier" | "selector_expression" if chain(node).is_some() => {
                // `t.Cleanup(f.Close)` hands over the release itself.
                let release = node
                    .child_by_field_name("field")
                    .is_some_and(|field| is_release(self.text(field)));
                let whole = if release {
                    node.child_by_field_name("operand")?
                } else {
                    node
                };
                self.pass(whole, witness, ops);
            }
            "selector_expression" => {
                self.value(node.child_by_field_name("operand")?, witness, ops)?;
            }
            "call_expression" => self.call(node, ops)?,
            "func_literal" => self.captured(node, ops),
            "binary_expression" => {
                for side in ["left", "right"] {
                    let side = node.child_by_field_name(side)?;
                    if chain(side).is_none() {
                        self.value(side, witness, ops)?;
                    }
                }
            }
            "keyed_element" => {
                self.value(*named(node).last()?, witness, ops)?;
            }
            _ => {
                for child in named(node) {
                    self.value(child, witness, ops)?;
                }
            }
        }
        Some(())
    }

    // A closure can release or keep the value at a time this walk does not know.
    fn captured(&mut self, literal: Node<'t>, ops: &mut Vec<Op<'t>>) {
        let mut stack = vec![literal];
        while let Some(node) = stack.pop() {
            if node.kind() == "identifier" {
                let name = self.text(node);
                if self.keys.contains_key(name) {
                    self.pass(node, literal, ops);
                }
            }
            stack.extend(node.named_children(&mut node.walk()));
        }
    }

    fn released(&mut self, call: Node<'t>) -> Option<Var> {
        if let Some((operand, method)) = release_operand(call, self.source) {
            let root = self.text(chain(operand)?);
            return (is_release(method)
                || deferred(call) && self.owned.contains(self.text(operand)))
            .then(|| self.var(root, self.text(operand)));
        }
        let id = call.child_by_field_name("function")?;
        let name = self.text(id);
        (id.kind() == "identifier"
            && no_arguments(call)
            && self.keys.get(name).is_some_and(|keys| keys.contains(&name)))
        .then(|| self.var(name, name))
    }

    fn call(&mut self, call: Node<'t>, ops: &mut Vec<Op<'t>>) -> Option<()> {
        let function = call.child_by_field_name("function")?;
        let locked = release_operand(call, self.source).and_then(|(operand, method)| {
            let root = self.text(chain(operand)?);
            let key = self.text(operand);
            (locks(method) && no_arguments(call) && self.keys.get(root)?.contains(&key))
                .then_some((root, key))
        });
        let released = self.released(call);
        if locked.is_none() && released.is_none() {
            if function.kind() == "selector_expression" {
                let operand = function.child_by_field_name("operand")?;
                if let Some(root) = chain(operand) {
                    // A method can release a field of its receiver, never the
                    // receiver itself under a name listed above.
                    let text = self.text(operand);
                    let root = self.text(root);
                    if self
                        .keys
                        .get(root)
                        .is_some_and(|keys| !keys.contains(&text))
                    {
                        self.pass(operand, call, ops);
                    }
                } else {
                    self.value(operand, call, ops)?;
                }
            } else if function.kind() != "identifier" {
                self.value(function, call, ops)?;
            }
        }
        if let Some(arguments) = call.child_by_field_name("arguments") {
            for argument in named(arguments) {
                self.value(argument, call, ops)?;
            }
        }
        if let Some((root, key)) = locked {
            let var = self.var(root, key);
            self.acquire(var, call, None, ops);
        } else if let Some(var) = released {
            ops.push(Op::Release(var, call));
        }
        Some(())
    }

    fn acquire(&mut self, var: Var, node: Node<'t>, flag: Option<Flag>, ops: &mut Vec<Op<'t>>) {
        let call = match node.child_by_field_name("right") {
            Some(list) => list.named_child(0),
            None => node
                .child_by_field_name("value")
                .and_then(|list| list.named_child(0)),
        };
        let mut from = Vec::new();
        if let Some(arguments) = call.and_then(|c| c.child_by_field_name("arguments")) {
            for argument in named(arguments) {
                from.extend(self.carried(argument));
            }
        }
        let sites = &mut self.out.sites;
        let at = sites.iter().position(|s| s.var == var && s.node == node);
        let at = at.unwrap_or_else(|| {
            let lock = node.kind() == "call_expression";
            sites.push(Site {
                var,
                node,
                flag,
                lock,
                from,
                part: false,
            });
            sites.len() - 1
        });
        ops.push(Op::Acquire(at));
    }

    fn assign(
        &mut self,
        node: Node<'t>,
        left: &[Node<'t>],
        right: &[Node<'t>],
        declares: bool,
        ops: &mut Vec<Op<'t>>,
    ) -> Option<()> {
        for value in right {
            self.value(*value, node, ops)?;
        }
        let call = matches!(right, [one] if one.kind() == "call_expression");
        // `new(T)` and conversions produce a value, not a resource.
        let plain = call
            && right[0]
                .child_by_field_name("function")
                .is_none_or(|f| f.kind() == "parenthesized_expression" || self.text(f) == "new");
        let mut targets = Vec::new();
        let floor = self.scope_floor();
        for id in left {
            if id.kind() != "identifier" {
                targets.push(None);
                continue;
            }
            let name = self.text(*id);
            if name == "_" {
                targets.push(None);
                continue;
            }
            // `:=` reuses a name of the same scope.
            let fresh = declares && !self.scopes[floor..].iter().any(|(n, _)| *n == name);
            let decl = if fresh {
                self.declare(name)
            } else {
                self.resolve(name)
            };
            targets.push(Some((name, decl)));
        }
        // The last error-like result, or the last one: `f, errno := open()`.
        let status = (call && targets.len() > 1)
            .then(|| {
                let error = |t: &Option<(&str, usize)>| t.is_some_and(|(n, _)| n.contains("err"));
                targets.iter().rposition(error).unwrap_or(targets.len() - 1)
            })
            .and_then(|at| Some((at, targets[at]?)))
            .filter(|(_, (name, _))| !self.keys.contains_key(name))
            .map(|(at, (name, decl))| (at, name, self.flag(decl)));
        // A comma-ok result is a lookup in a store that keeps the value.
        let lookup = status.is_some_and(|(_, name, _)| matches!(name, "ok" | "found" | "exists"));
        for (i, target) in targets.iter().enumerate() {
            if let Some((name, decl)) = target
                && call
                && name.contains("err")
            {
                self.flag(*decl);
            }
            if let Some((_, decl)) = target
                && let Some(&flag) = self.flags.get(decl)
            {
                let nil = !call && right.get(i).is_some_and(|v| v.kind() == "nil");
                // `err = wrap(err)` keeps nil by convention; `fmt.Errorf` never returns it.
                let arguments = right
                    .first()
                    .and_then(|c| c.child_by_field_name("arguments"));
                let derived = arguments
                    .filter(|_| call && targets.len() == 1)
                    .map(|list| named(list))
                    .and_then(|list| list.into_iter().find_map(|a| self.status(a)));
                ops.push(match derived {
                    _ if nil => Op::SetFlag(flag, NIL),
                    Some(from) if from != flag => Op::CopyFlag(flag, from),
                    Some(_) => continue,
                    None => Op::SetFlag(flag, NIL | SET),
                });
            }
        }
        for (i, target) in targets.iter().enumerate() {
            let Some((name, _)) = *target else {
                continue;
            };
            for key in self.keys.get(name).cloned().unwrap_or_default() {
                let var = self.var(name, key);
                if call && !declares && self.continues(right[0], name) {
                    continue;
                }
                if call
                    && !plain
                    && !lookup
                    && status.is_none_or(|(at, ..)| at != i)
                    && self.owned.contains(key)
                {
                    self.acquire(var, node, status.map(|(_, _, flag)| flag), ops);
                } else {
                    ops.push(Op::Clobber(var, node));
                }
            }
        }
        Some(())
    }

    // `w = wrap(w)` and `tx = tx.Where(...)` keep one responsibility under one name.
    fn continues(&self, call: Node<'t>, name: &str) -> bool {
        let arguments = call
            .child_by_field_name("arguments")
            .map_or(Vec::new(), named);
        self.receiver(call) == Some(name) || arguments.iter().any(|a| self.text(*a) == name)
    }

    fn receiver(&self, mut node: Node<'t>) -> Option<&'t str> {
        loop {
            node = match node.kind() {
                "call_expression" => node.child_by_field_name("function")?,
                "selector_expression" => node.child_by_field_name("operand")?,
                "identifier" => return Some(self.text(node)),
                _ => return None,
            };
        }
    }

    fn scope_floor(&self) -> usize {
        self.scopes
            .iter()
            .rposition(|(name, _)| name.is_empty())
            .map_or(0, |at| at + 1)
    }

    fn open_scope(&mut self) -> usize {
        self.scopes.push(("", 0));
        self.scopes.len() - 1
    }

    fn status(&mut self, node: Node<'t>) -> Option<Flag> {
        if node.kind() != "identifier" {
            return None;
        }
        let decl = self.resolve(self.text(node));
        self.flags.get(&decl).copied()
    }

    fn facts(&mut self, test: Node<'t>) -> (Facts, Facts) {
        let field = |name| test.child_by_field_name(name);
        let states = |flag| {
            (
                vec![vec![Fact::Flag(flag, NIL)]],
                vec![vec![Fact::Flag(flag, SET)]],
            )
        };
        match test.kind() {
            "parenthesized_expression" => {
                test.named_child(0).map_or_else(unknown, |t| self.facts(t))
            }
            "unary_expression" if self.text(test).starts_with('!') => {
                let (yes, no) = field("operand").map_or_else(unknown, |t| self.facts(t));
                (no, yes)
            }
            // `errors.Is(err, X)` and `os.IsNotExist(err)` hold for an error only.
            "call_expression" => {
                let flag = field("arguments")
                    .and_then(|list| list.named_child(0))
                    .and_then(|first| self.status(first));
                flag.map_or_else(unknown, |flag| (states(flag).1, vec![Vec::new()]))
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
                    ">" if self.text(right) == "0" && self.text(left).starts_with("len(") => {
                        let flag = left
                            .child_by_field_name("arguments")
                            .and_then(|list| list.named_child(0))
                            .and_then(|first| self.status(first));
                        flag.map_or_else(unknown, |flag| {
                            let (nil, set) = states(flag);
                            (set, nil)
                        })
                    }
                    "==" | "!=" => {
                        let vars = if right.kind() == "nil" {
                            self.carried(left)
                        } else {
                            Vec::new()
                        };
                        let (same, other) = if !vars.is_empty() {
                            let facts =
                                |value| vec![vars.iter().map(|v| Fact::Var(*v, value)).collect()];
                            (facts(NIL), facts(SET))
                        } else if let Some(flag) = self.status(left) {
                            let (nil, set) = states(flag);
                            if right.kind() == "nil" || self.text(right) == "0" {
                                (nil, set)
                            } else {
                                // Equal to some error value, so not nil.
                                (set, vec![Vec::new()])
                            }
                        } else {
                            return unknown();
                        };
                        if operator.kind() == "==" {
                            (same, other)
                        } else {
                            (other, same)
                        }
                    }
                    _ => unknown(),
                }
            }
            _ => unknown(),
        }
    }

    fn block(&mut self, node: Node<'t>) -> Option<Vec<Op<'t>>> {
        let mark = self.open_scope();
        let mut ops = Vec::new();
        self.statements(node, &mut ops)?;
        self.scopes.truncate(mark);
        Some(ops)
    }

    fn statements(&mut self, node: Node<'t>, ops: &mut Vec<Op<'t>>) -> Option<()> {
        for list in named(node) {
            if list.kind() == "statement_list" {
                for statement in named(list) {
                    self.statement(statement, None, ops)?;
                }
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
                let label = self.text(node.child_by_field_name("label")?);
                if let Some(inner) = named(node).get(1) {
                    self.statement(*inner, Some(label), ops)?;
                }
            }
            "short_var_declaration" | "assignment_statement" => {
                let left = named(node.child_by_field_name("left")?);
                let right = named(node.child_by_field_name("right")?);
                self.assign(
                    node,
                    &left,
                    &right,
                    node.kind() == "short_var_declaration",
                    ops,
                )?;
            }
            "var_declaration" | "var_spec_list" => {
                for spec in named(node) {
                    self.statement(spec, None, ops)?;
                }
            }
            "var_spec" => {
                let left: Vec<_> = node
                    .children_by_field_name("name", &mut node.walk())
                    .filter(|n| n.is_named())
                    .collect();
                let right = node.child_by_field_name("value").map_or(Vec::new(), named);
                self.assign(node, &left, &right, true, ops)?;
            }
            "return_statement" => self.exit(node, ops)?,
            "break_statement" => {
                ops.push(Op::Break(node.named_child(0).map(|label| self.text(label))))
            }
            "continue_statement" => ops.push(Op::Continue(
                node.named_child(0).map(|label| self.text(label)),
            )),
            "defer_statement" => self.defer(node, ops)?,
            "go_statement" => {
                self.value(*named(node).first()?, node, ops)?;
            }
            "if_statement" => {
                let mark = self.open_scope();
                if let Some(init) = node.child_by_field_name("initializer") {
                    self.statement(init, None, ops)?;
                }
                let test = node.child_by_field_name("condition")?;
                self.value(test, test, ops)?;
                let (yes, no) = self.facts(test);
                let then = self.block(node.child_by_field_name("consequence")?)?;
                let mut other = Vec::new();
                if let Some(alternative) = node.child_by_field_name("alternative") {
                    self.statement(alternative, None, &mut other)?;
                }
                self.scopes.truncate(mark);
                ops.push(Op::If {
                    yes,
                    no,
                    then,
                    other,
                });
            }
            "for_statement" => self.repeat(node, label, ops)?,
            "expression_switch_statement" | "type_switch_statement" | "select_statement" => {
                self.switch(node, label, ops)?;
            }
            "expression_statement" => {
                let inner = *named(node).first()?;
                self.value(inner, inner, ops)?;
                if inner.kind() == "call_expression" && self.stops(inner) {
                    ops.push(Op::Stop);
                }
            }
            "send_statement" => {
                self.value(node.child_by_field_name("value")?, node, ops)?;
            }
            "const_declaration" | "type_declaration" | "empty_statement" | "inc_statement"
            | "dec_statement" => {}
            _ => {
                for child in named(node) {
                    self.value(child, node, ops)?;
                }
            }
        }
        Some(())
    }

    // A panic runs deferred calls, but no path continues behind these calls.
    fn stops(&self, call: Node<'_>) -> bool {
        let Some(function) = call.child_by_field_name("function") else {
            return false;
        };
        let text = self.text(function);
        text == "panic"
            || matches!(text, "os.Exit" | "runtime.Goexit")
            || text.rsplit_once('.').is_some_and(|(_, method)| {
                matches!(
                    method,
                    "Fatal"
                        | "Fatalf"
                        | "Fatalln"
                        | "FailNow"
                        | "Skip"
                        | "Skipf"
                        | "SkipNow"
                        | "Panic"
                        | "Panicf"
                        | "Panicln"
                )
            })
    }

    fn exit(&mut self, node: Node<'t>, ops: &mut Vec<Op<'t>>) -> Option<()> {
        let values = named(node).first().map_or(Vec::new(), |list| named(*list));
        let mut vars = Vec::new();
        for value in &values {
            // Calls inside the result receive the value first; the rest leaves the frame.
            self.value(*value, node, ops)?;
            if let Some((operand, _)) = release_operand(*value, self.source)
                && self.released(*value).is_none()
            {
                self.pass(operand, node, ops);
            }
            let mut stack = vec![*value];
            while let Some(part) = stack.pop() {
                match part.kind() {
                    "call_expression" | "func_literal" | "binary_expression" => {}
                    "identifier" | "selector_expression" => vars.extend(self.carried(part)),
                    _ => stack.extend(named(part)),
                }
            }
        }
        if values.is_empty() {
            for (name, decl) in self.results.clone() {
                for key in self.keys.get(name).cloned().unwrap_or_default() {
                    if self.resolve(name) == decl {
                        vars.push(self.var(name, key));
                    }
                }
            }
        }
        let flag = self.result.and_then(|(decl, slot)| {
            let flag = *self.flags.get(&decl)?;
            if values.len() != self.slot?.1 {
                return (!values.is_empty()).then_some((flag, Status::Known(NIL | SET)));
            }
            let value = *values.get(slot)?;
            let state = match value.kind() {
                "nil" => Status::Known(NIL),
                "call_expression"
                    if value
                        .child_by_field_name("function")
                        .is_some_and(|f| matches!(self.text(f), "errors.New" | "fmt.Errorf")) =>
                {
                    Status::Known(SET)
                }
                "identifier" if self.resolve(self.text(value)) == decl => return None,
                _ => self
                    .status(value)
                    .map_or(Status::Known(NIL | SET), Status::Copy),
            };
            Some((flag, state))
        });
        ops.push(Op::Return { node, vars, flag });
        Some(())
    }

    fn defer(&mut self, node: Node<'t>, ops: &mut Vec<Op<'t>>) -> Option<()> {
        let call = *named(node).first()?;
        if let Some(var) = self.released(call) {
            let method = release_operand(call, self.source).map_or("", |(_, method)| method);
            if unlocks(method) {
                // The receiver is the lock itself: an acquisition below counts too.
                self.defer_block(vec![Op::Release(var, call)], ops);
            }
            ops.push(Op::Defer(var));
            return Some(());
        }
        if let Some((operand, method)) = release_operand(call, self.source)
            && locks(method)
        {
            if let Some(root) = chain(operand) {
                let var = self.var(self.text(root), self.text(operand));
                self.out.lent.push(var);
            }
            return Some(());
        }
        if let Some(literal) = call.child_by_field_name("function")
            && literal.kind() == "func_literal"
            && no_arguments(call)
        {
            let body = self.block(literal.child_by_field_name("body")?)?;
            self.defer_block(body, ops);
            return Some(());
        }
        self.value(call, call, ops)
    }

    fn defer_block(&mut self, body: Vec<Op<'t>>, ops: &mut Vec<Op<'t>>) {
        ops.push(Op::DeferBlock(self.out.defers, body));
        self.out.defers += 1;
    }

    fn repeat(
        &mut self,
        node: Node<'t>,
        label: Option<&'t str>,
        ops: &mut Vec<Op<'t>>,
    ) -> Option<()> {
        let mark = self.open_scope();
        let mut body = Vec::new();
        let mut step = Vec::new();
        let mut endless = true;
        let mut leave = Vec::new();
        for part in named(node) {
            match part.kind() {
                "block" => {}
                "for_clause" => {
                    if let Some(init) = part.child_by_field_name("initializer") {
                        self.statement(init, None, ops)?;
                    }
                    if let Some(test) = part.child_by_field_name("condition") {
                        endless = false;
                        self.value(test, test, &mut body)?;
                    }
                    if let Some(update) = part.child_by_field_name("update") {
                        self.statement(update, None, &mut step)?;
                    }
                }
                "range_clause" => {
                    endless = false;
                    self.value(part.child_by_field_name("right")?, part, ops)?;
                    if let Some(left) = part.child_by_field_name("left") {
                        let declares = self.source[left.end_byte()..part.end_byte()]
                            .trim_start()
                            .starts_with(":=");
                        self.assign(part, &named(left), &[], declares, &mut body)?;
                    }
                }
                _ => {
                    endless = false;
                    self.value(part, part, &mut body)?;
                    let (yes, no) = self.facts(part);
                    leave.push((yes, no));
                }
            }
        }
        let inner = self.block(node.child_by_field_name("body")?)?;
        if let Some((yes, no)) = leave.pop() {
            endless = true;
            body.push(Op::If {
                yes,
                no,
                then: inner,
                other: vec![Op::Break(None)],
            });
        } else {
            body.extend(inner);
        }
        self.scopes.truncate(mark);
        ops.push(Op::Loop {
            label,
            endless,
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
        let mark = self.open_scope();
        if let Some(init) = node.child_by_field_name("initializer") {
            self.statement(init, None, ops)?;
        }
        if let Some(value) = node.child_by_field_name("value") {
            self.value(value, value, ops)?;
        }
        let tagless = node.kind() == "expression_switch_statement"
            && node.child_by_field_name("value").is_none();
        let mut arms = Vec::new();
        let mut complete = node.kind() == "select_statement";
        // `switch { case err != nil: ... }` refutes each earlier test.
        let mut refuted = vec![Vec::new()];
        for case in named(node) {
            let mut arm = Vec::new();
            let inner = self.open_scope();
            let mut facts = vec![Vec::new()];
            match case.kind() {
                "default_case" => complete = true,
                "expression_case" => {
                    let values = named(case.child_by_field_name("value")?);
                    if tagless && let [test] = values[..] {
                        self.value(test, test, &mut arm)?;
                        let (yes, no) = self.facts(test);
                        facts = both(&refuted, &yes);
                        refuted = both(&refuted, &no);
                    }
                }
                "communication_case" => {
                    let step = case.child_by_field_name("communication")?;
                    if step.kind() == "receive_statement" {
                        if let Some(left) = step.child_by_field_name("left") {
                            self.assign(step, &named(left), &[], true, &mut arm)?;
                        }
                    } else {
                        self.statement(step, None, &mut arm)?;
                    }
                }
                "type_case" => {}
                _ => {
                    self.scopes.truncate(inner);
                    continue;
                }
            }
            self.statements(case, &mut arm)?;
            self.scopes.truncate(inner);
            arms.push(vec![Op::If {
                yes: facts,
                no: Vec::new(),
                then: arm,
                other: Vec::new(),
            }]);
        }
        if !complete {
            arms.push(vec![Op::If {
                yes: refuted,
                no: Vec::new(),
                then: Vec::new(),
                other: Vec::new(),
            }]);
        }
        self.scopes.truncate(mark);
        ops.push(Op::Block(label, true, vec![Op::Switch(arms)]));
        Some(())
    }
}
