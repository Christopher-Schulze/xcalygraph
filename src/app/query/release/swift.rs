//! Swift on the walk of Java: only a call behind `try` can throw, `defer` runs when its block ends,
//! and `guard let` and `if let` acquire on success alone.

use super::managed::{CALLS, Lower, bare, named};
use super::{ERROR, Fact, Handler, NIL, Op, SET};
use tree_sitter::Node;

/// One condition of `if`, `guard` or `while`: a test, or a name with its value.
#[derive(Clone, Copy)]
enum Condition<'t> {
    Test(Node<'t>),
    Bind(Node<'t>, Option<Node<'t>>),
}

fn conditions(statement: Node<'_>) -> Vec<Condition<'_>> {
    let mut found = Vec::new();
    let mut name = None;
    let mut cursor = statement.walk();
    let mut more = cursor.goto_first_child();
    while more {
        let node = cursor.node();
        match cursor.field_name() {
            Some("condition") if node.kind() == "value_binding_pattern" => {
                found.extend(name.take().map(|name| Condition::Bind(name, None)));
            }
            Some("bound_identifier") => name = Some(node),
            Some("condition") if node.is_named() => found.push(match name.take() {
                Some(name) => Condition::Bind(name, Some(node)),
                None => Condition::Test(node),
            }),
            _ => {}
        }
        more = cursor.goto_next_sibling();
    }
    found.extend(name.map(|name| Condition::Bind(name, None)));
    found
}

/// Names bound to other names: `if let file = file, let copy = other`.
pub(super) fn renamed(statement: Node<'_>) -> Vec<(Node<'_>, Node<'_>)> {
    if !matches!(
        statement.kind(),
        "if_statement" | "guard_statement" | "while_statement"
    ) {
        return Vec::new();
    }
    let bound = conditions(statement).into_iter();
    bound
        .filter_map(|condition| match condition {
            Condition::Bind(name, Some(value)) if value.kind() == "simple_identifier" => {
                Some((name, value))
            }
            _ => None,
        })
        .collect()
}

/// Names that a statement declares.
pub(super) fn declared(statement: Node<'_>) -> Vec<Node<'_>> {
    match statement.kind() {
        "property_declaration" => statement
            .child_by_field_name("name")
            .and_then(|pattern| pattern.child_by_field_name("bound_identifier"))
            .into_iter()
            .collect(),
        "if_statement" | "guard_statement" | "while_statement" => conditions(statement)
            .into_iter()
            .filter_map(|condition| match condition {
                Condition::Bind(name, Some(_)) => Some(name),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// The block of `defer { .. }`.
pub(super) fn deferred<'t>(node: Node<'t>, source: &str) -> Option<Node<'t>> {
    let parts = (node.kind() == "call_expression").then(|| named(node))?;
    let [name, suffix] = parts[..] else {
        return None;
    };
    (&source[name.byte_range()] == "defer").then(|| named(suffix).into_iter().next())?
}

/// The test that leads to `node` and whether it failed there.
pub(super) fn test<'s>(
    parent: Node<'_>,
    node: Node<'_>,
    source: &'s str,
) -> Option<(bool, &'s str)> {
    let word = match parent.kind() {
        "if_statement" => "if",
        "guard_statement" => "guard",
        "while_statement" => "while",
        _ => return None,
    };
    let parts: Vec<_> = parent.children(&mut parent.walk()).collect();
    let other = parts.iter().position(|part| part.kind() == "else");
    let at = parts.iter().position(|part| *part == node)?;
    let end = parts
        .iter()
        .find(|part| part.kind() == "{" || part.kind() == "else")?
        .start_byte();
    let text = source[parent.start_byte() + word.len()..end].trim();
    // `guard` has nothing but its other side.
    parent
        .child_by_field_name("condition")
        .filter(|first| node.start_byte() > first.start_byte())
        .map(|_| (other.is_some_and(|other| other < at), text))
}

impl<'t> Lower<'t, 't> {
    /// Events of a statement or expression; `witness` receives its value.
    pub(super) fn swift(
        &mut self,
        node: Node<'t>,
        witness: Node<'t>,
        ops: &mut Vec<Op<'t>>,
    ) -> Option<()> {
        match node.kind() {
            "simple_identifier" => {
                if let Some(var) = self.followed(node) {
                    self.pass(var, witness, ops);
                }
            }
            "statements" => {
                let inner = self.swift_block(node)?;
                ops.push(Op::Block(None, false, inner));
            }
            "call_expression" => {
                let outer = self.tried;
                self.call(node, ops)?;
                self.tried = outer;
                let name = named(node).first().map_or("", |name| self.text(*name));
                if matches!(
                    name,
                    "fatalError" | "preconditionFailure" | "exit" | "abort"
                ) {
                    ops.push(Op::Stop);
                }
            }
            "try_expression" => {
                let outer = self.tried;
                let propagates = named(node)
                    .first()
                    .is_some_and(|operator| self.text(*operator) == "try");
                // `XCTAssertEqual(try load(), 3)` catches what its argument throws.
                let argument = std::iter::successors(node.parent(), Node::parent)
                    .take_while(|parent| !matches!(parent.kind(), "statements" | "try_expression"))
                    .any(|parent| parent.kind() == "value_argument");
                self.tried = propagates && !argument || outer && argument;
                self.swift(node.child_by_field_name("expr")?, witness, ops)?;
                self.tried = outer;
            }
            "property_declaration" => {
                let name = declared(node).into_iter().next();
                let value = node.child_by_field_name("value");
                match (name, value) {
                    (Some(name), Some(value)) => {
                        self.declare(self.text(name));
                        // `UnsafeMutablePointer<Int>.allocate(capacity: 1)` is read as two
                        // comparisons.
                        let memory = self.text(value).starts_with("Unsafe")
                            && self.text(value).contains(">.allocate(");
                        match self.followed(name).filter(|_| memory) {
                            Some(var) => self.acquire(var, node, Some(value), ops),
                            None => self.assign(node, name, value, ops)?,
                        }
                    }
                    _ => {
                        if let Some(value) = value {
                            self.swift(value, node, ops)?;
                        }
                        if let Some(name) = name {
                            self.declare(self.text(name));
                        }
                    }
                }
            }
            "assignment" => {
                let target = node.child_by_field_name("target")?;
                let target = target.named_child(0).unwrap_or(target);
                let result = node.child_by_field_name("result")?;
                self.assign(node, target, result, ops)?;
            }
            "control_transfer_statement" => self.transfer(node, ops)?,
            "guard_statement" => {
                let other = named(node).into_iter().last();
                let other = other.filter(|other| other.kind() == "statements");
                self.decide(
                    &conditions(node),
                    &|_| Some(Vec::new()),
                    &|lower| other.map_or(Some(Vec::new()), |other| lower.swift_block(other)),
                    ops,
                )?;
            }
            "if_statement" => {
                let (scopes, aliases) = (self.scopes.len(), self.aliases.len());
                let parts: Vec<_> = named(node);
                let split = parts.iter().position(|part| part.kind() == "else");
                let split = split.unwrap_or(parts.len());
                let then = parts[..split]
                    .iter()
                    .rfind(|part| part.kind() == "statements")
                    .copied();
                let other = parts.get(split + 1).copied();
                let run = |part: Option<Node<'t>>| {
                    move |lower: &mut Self| match part {
                        Some(part) if part.kind() == "statements" => lower.swift_block(part),
                        Some(part) => {
                            let mut inner = Vec::new();
                            lower.swift(part, part, &mut inner)?;
                            Some(inner)
                        }
                        None => Some(Vec::new()),
                    }
                };
                self.decide(&conditions(node), &run(then), &run(other), ops)?;
                self.scopes.truncate(scopes);
                self.aliases.truncate(aliases);
            }
            "do_statement" => {
                let mut body = Vec::new();
                let mut handlers = Vec::new();
                for part in named(node) {
                    if part.kind() == "catch_block" {
                        let inner = named(part)
                            .into_iter()
                            .find(|part| part.kind() == "statements");
                        handlers.push(Handler {
                            kinds: ERROR,
                            certain: part.child_by_field_name("error").is_none(),
                            body: inner
                                .map_or(Some(Vec::new()), |inner| self.swift_block(inner))?,
                        });
                    } else {
                        self.swift(part, part, &mut body)?;
                    }
                }
                ops.push(Op::Try {
                    body,
                    handlers,
                    other: Vec::new(),
                    finally: Vec::new(),
                });
            }
            "switch_statement" => {
                self.swift(node.child_by_field_name("expr")?, node, ops)?;
                let entries: Vec<_> = named(node)
                    .into_iter()
                    .filter(|part| part.kind() == "switch_entry")
                    .collect();
                let mut arms = Vec::new();
                for at in 0..entries.len() {
                    let mut arm = Vec::new();
                    for entry in &entries[at..] {
                        let inner = named(*entry)
                            .into_iter()
                            .find(|part| part.kind() == "statements");
                        let Some(inner) = inner else { break };
                        arm.extend(self.swift_block(inner)?);
                        let last = named(inner).last().map_or("", |last| self.text(*last));
                        if last != "fallthrough" {
                            break;
                        }
                    }
                    arms.push(arm);
                }
                ops.push(Op::Block(None, true, vec![Op::Switch(arms)]));
            }
            "for_statement" | "while_statement" | "repeat_while_statement" => {
                self.swift_loop(node, None, ops)?;
            }
            "ternary_expression" => {
                for part in ["if_true", "if_false"] {
                    self.swift(node.child_by_field_name(part)?, witness, ops)?;
                }
            }
            // Reading a part or comparing hands nothing over.
            "navigation_expression"
            | "comparison_expression"
            | "equality_expression"
            | "infix_expression"
            | "conjunction_expression"
            | "disjunction_expression"
            | "prefix_expression"
            | "additive_expression"
            | "multiplicative_expression"
            | "range_expression" => {
                for part in named(node) {
                    if bare(part).kind() != "simple_identifier" {
                        self.swift(part, node, ops)?;
                    }
                }
            }
            "lambda_literal" | "function_declaration" | "class_declaration" => {
                self.captured(node, ops);
            }
            _ => {
                for part in named(node) {
                    self.swift(part, witness, ops)?;
                }
            }
        }
        Some(())
    }

    /// The statements of a block. What follows a `defer` runs under its protection.
    pub(super) fn swift_block(&mut self, block: Node<'t>) -> Option<Vec<Op<'t>>> {
        let (scopes, aliases) = (self.scopes.len(), self.aliases.len());
        let ops = self.swift_statements(&named(block));
        self.scopes.truncate(scopes);
        self.aliases.truncate(aliases);
        ops
    }

    fn swift_statements(&mut self, statements: &[Node<'t>]) -> Option<Vec<Op<'t>>> {
        let mut ops = Vec::new();
        let mut label = None;
        for (at, statement) in statements.iter().enumerate() {
            if statement.kind() == "statement_label" {
                label = Some(self.text(*statement).trim_end_matches(':').trim());
                continue;
            }
            if let Some(lambda) = deferred(*statement, self.source) {
                let mut finally = Vec::new();
                for part in named(lambda) {
                    finally.extend(self.swift_block(part)?);
                }
                ops.push(Op::Try {
                    body: self.swift_statements(&statements[at + 1..])?,
                    handlers: Vec::new(),
                    other: Vec::new(),
                    finally,
                });
                return Some(ops);
            }
            match (label.take(), statement.kind()) {
                (Some(label), "for_statement" | "while_statement" | "repeat_while_statement") => {
                    self.swift_loop(*statement, Some(label), &mut ops)?;
                }
                _ => self.swift(*statement, *statement, &mut ops)?,
            }
        }
        Some(ops)
    }

    fn transfer(&mut self, node: Node<'t>, ops: &mut Vec<Op<'t>>) -> Option<()> {
        let text = self.text(node);
        let result = node.child_by_field_name("result");
        if text.starts_with("break") {
            ops.push(Op::Break(result.map(|label| self.text(label))));
        } else if text.starts_with("continue") {
            ops.push(Op::Continue(result.map(|label| self.text(label))));
        } else if text.starts_with("throw") {
            for value in named(node).into_iter().skip(1) {
                self.swift(value, node, ops)?;
            }
            ops.push(Op::Raise(node, ERROR));
        } else {
            let mut vars = Vec::new();
            if let Some(value) = result {
                self.swift(value, node, ops)?;
                vars.extend(self.followed(value));
            }
            ops.push(Op::Return {
                node,
                vars,
                flag: None,
            });
        }
        Some(())
    }

    /// Runs `then` if every condition holds. The other side is read again for each of them.
    fn decide(
        &mut self,
        conditions: &[Condition<'t>],
        then: &dyn Fn(&mut Self) -> Option<Vec<Op<'t>>>,
        other: &dyn Fn(&mut Self) -> Option<Vec<Op<'t>>>,
        ops: &mut Vec<Op<'t>>,
    ) -> Option<()> {
        let Some((first, rest)) = conditions.split_first() else {
            ops.extend(then(self)?);
            return Some(());
        };
        let known = |var, value| vec![vec![Fact::Var(var, value)]];
        let unknown = vec![Vec::new()];
        let mut inner = Vec::new();
        let (yes, no) = match *first {
            Condition::Test(test) => {
                self.swift(test, test, ops)?;
                self.absent(test)
                    .map_or((unknown.clone(), unknown), |(var, absent)| {
                        let (yes, no) = if absent { (NIL, SET) } else { (SET, NIL) };
                        (known(var, yes), known(var, no))
                    })
            }
            Condition::Bind(name, value) => {
                let source = value.unwrap_or(name);
                match self.followed(source) {
                    // Another name for the same value.
                    Some(var) => {
                        self.aliases.push((self.text(name), var));
                        (known(var, SET), known(var, NIL))
                    }
                    None => {
                        self.swift(source, name, ops)?;
                        self.declare(self.text(name));
                        let call = Some(bare(source)).filter(|call| CALLS.contains(&call.kind()));
                        if let (Some(var), Some(call)) = (self.followed(name), call)
                            && !self.keeps(call)
                        {
                            self.acquire(var, call, Some(call), &mut inner);
                        }
                        (unknown.clone(), unknown)
                    }
                }
            }
        };
        let (scopes, aliases) = (self.scopes.len(), self.aliases.len());
        self.decide(rest, then, other, &mut inner)?;
        // The names of `guard` stay, those of a failed condition do not exist.
        let bound = (
            self.scopes.split_off(scopes),
            self.aliases.split_off(aliases),
        );
        let other = other(self)?;
        self.scopes.extend(bound.0);
        self.aliases.extend(bound.1);
        ops.push(Op::If {
            yes,
            no,
            then: inner,
            other,
        });
        Some(())
    }

    /// `file == nil` with the variable and whether the test holds without a value.
    fn absent(&mut self, test: Node<'t>) -> Option<(super::Var, bool)> {
        let test = bare(test);
        let right = test.child_by_field_name("rhs")?;
        let left = test.child_by_field_name("lhs")?;
        // `handle == INVALID_HANDLE_VALUE`
        if right.kind() != "nil_literal" && !super::c::is_failure(self.text(right)) {
            return None;
        }
        let between = self.source[left.end_byte()..right.start_byte()].trim();
        let var = self.followed(left)?;
        match between {
            "==" => Some((var, true)),
            "!=" => Some((var, false)),
            _ => None,
        }
    }

    fn swift_loop(
        &mut self,
        node: Node<'t>,
        label: Option<&'t str>,
        ops: &mut Vec<Op<'t>>,
    ) -> Option<()> {
        let (scopes, aliases) = (self.scopes.len(), self.aliases.len());
        let block = named(node)
            .into_iter()
            .rfind(|part| part.kind() == "statements");
        let run =
            |lower: &mut Self| block.map_or(Some(Vec::new()), |block| lower.swift_block(block));
        let leave = |_: &mut Self| Some(vec![Op::Break(None)]);
        let mut body = Vec::new();
        let mut endless = true;
        match node.kind() {
            "for_statement" => {
                self.swift(node.child_by_field_name("collection")?, node, ops)?;
                body = run(self)?;
                endless = false;
            }
            "repeat_while_statement" => {
                body = run(self)?;
                self.decide(&conditions(node), &|_| Some(Vec::new()), &leave, &mut body)?;
            }
            _ => {
                let tests = conditions(node);
                let forever =
                    matches!(&tests[..], [Condition::Test(test)] if self.text(*test) == "true");
                if forever {
                    body = run(self)?;
                } else {
                    self.decide(&tests, &run, &leave, &mut body)?;
                }
            }
        }
        self.scopes.truncate(scopes);
        self.aliases.truncate(aliases);
        ops.push(Op::Loop {
            label,
            endless,
            body,
            step: Vec::new(),
        });
        Some(())
    }
}
