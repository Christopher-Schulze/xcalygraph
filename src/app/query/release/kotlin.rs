//! Kotlin on the walk of Java: branches, `try` and jumps are expressions, and scope functions such
//! as `let` and `synchronized` run their lambda in place. `use` releases its receiver.

use super::managed::{Lower, bare, named};
use super::{ERROR, Handler, NIL, Op, SET};
use super::{Fact, Var};
use tree_sitter::Node;

/// Functions that run their lambda once and at once.
const INLINE: [&str; 9] = [
    "synchronized",
    "withLock",
    "run",
    "with",
    "let",
    "also",
    "apply",
    "use",
    "runCatching",
];

/// The statements of a function: `{ .. }`, `= withContext(io) { .. }` or `= expression`.
pub(super) fn body(function: Node<'_>) -> Option<Node<'_>> {
    let body = function
        .named_children(&mut function.walk())
        .find(|part| part.kind() == "function_body")?;
    let inner = named(body).into_iter().last()?;
    Some(lambda(inner).unwrap_or(inner))
}

/// The lambda behind the arguments of a call.
pub(super) fn lambda(call: Node<'_>) -> Option<Node<'_>> {
    let last = (call.kind() == "call_expression").then(|| named(call).into_iter().last())??;
    (last.kind() == "annotated_lambda").then(|| named(last).into_iter().last())?
}

/// `it` of `file?.let { it.close() }` is the file.
pub(super) fn subject<'t>(name: Node<'t>, source: &str) -> Node<'t> {
    if &source[name.byte_range()] != "it" {
        return name;
    }
    let lambda = std::iter::successors(name.parent(), Node::parent)
        .find(|parent| parent.kind() == "lambda_literal");
    lambda
        .and_then(|lambda| lambda.parent()?.parent())
        .and_then(|call| named(call).into_iter().next())
        .filter(|function| function.kind() == "navigation_expression")
        .and_then(|function| named(function).into_iter().next())
        .map(bare)
        .filter(|receiver| receiver.kind() == "identifier")
        .unwrap_or(name)
}

impl<'t> Lower<'t, 't> {
    /// Events of a statement or expression; `witness` receives its value.
    pub(super) fn kotlin(
        &mut self,
        node: Node<'t>,
        witness: Node<'t>,
        label: Option<&'t str>,
        ops: &mut Vec<Op<'t>>,
    ) -> Option<()> {
        match node.kind() {
            "identifier" => match self.text(node) {
                "break" => ops.push(Op::Break(None)),
                "continue" => ops.push(Op::Continue(None)),
                _ => {
                    if let Some(var) = self.followed(node) {
                        self.pass(var, witness, ops);
                    }
                }
            },
            // `break@outer`
            "labeled_expression" => {
                let target = named(node).get(1).map(|target| self.text(*target));
                let text = self.text(node);
                if text.starts_with("break@") {
                    ops.push(Op::Break(target));
                } else if text.starts_with("continue@") {
                    ops.push(Op::Continue(target));
                } else {
                    return None;
                }
            }
            "block" | "lambda_literal" => {
                let inner = self.sequence(node, witness)?;
                ops.push(Op::Block(None, false, inner));
            }
            "call_expression" => self.kotlin_call(node, ops)?,
            "property_declaration" => {
                let parts = named(node);
                let at = parts.iter().position(|part| {
                    matches!(
                        part.kind(),
                        "variable_declaration" | "multi_variable_declaration"
                    )
                })?;
                let names: Vec<_> = if parts[at].kind() == "variable_declaration" {
                    vec![*named(parts[at]).first()?]
                } else {
                    let all = named(parts[at]).into_iter();
                    all.filter_map(|part| named(part).first().copied())
                        .collect()
                };
                let value = parts.get(at + 1).filter(|value| {
                    !matches!(value.kind(), "property_delegate" | "getter" | "setter")
                });
                match (&names[..], value) {
                    ([name], Some(value)) => {
                        self.declare(self.text(*name));
                        self.assign(node, *name, *value, ops)?;
                    }
                    _ => {
                        if let Some(value) = value {
                            self.kotlin(*value, node, None, ops)?;
                        }
                        for name in names {
                            self.declare(self.text(name));
                        }
                    }
                }
            }
            "assignment" => {
                let left = node.child_by_field_name("left")?;
                let right = node.child_by_field_name("right")?;
                self.assign(node, left, right, ops)?;
            }
            "return_expression" => {
                let mut vars = Vec::new();
                let label = node.child_by_field_name("label");
                for value in named(node).into_iter().filter(|part| Some(*part) != label) {
                    self.kotlin(value, node, None, ops)?;
                    let mut stack = vec![value];
                    while let Some(part) = stack.pop().map(bare) {
                        match part.kind() {
                            "identifier" => vars.extend(self.followed(part)),
                            "if_expression" => stack.extend(named(part).into_iter().skip(1)),
                            "block" => stack.extend(named(part).into_iter().last()),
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
            "throw_expression" => {
                for value in named(node) {
                    self.kotlin(value, node, None, ops)?;
                }
                ops.push(Op::Raise(node, ERROR));
            }
            "if_expression" => {
                let test = node.child_by_field_name("condition")?;
                self.kotlin(test, test, None, ops)?;
                let (yes, no) = self.facts(test);
                let mut arms = Vec::new();
                for arm in named(node).into_iter().filter(|part| *part != test) {
                    let mut inner = Vec::new();
                    self.kotlin(arm, witness, None, &mut inner)?;
                    arms.push(inner);
                }
                let mut arms = arms.into_iter();
                let first = arms.next().unwrap_or_default();
                // `if (closed) else open()` leaves the first arm out.
                let turned = arms.len() == 0
                    && self.source[test.end_byte()..node.end_byte()]
                        .trim_start_matches([')', ' ', ';', '\n'])
                        .starts_with("else");
                let (then, other) = if turned {
                    (Vec::new(), first)
                } else {
                    (first, arms.next().unwrap_or_default())
                };
                ops.push(Op::If {
                    yes,
                    no,
                    then,
                    other,
                });
            }
            "when_expression" => self.when(node, witness, ops)?,
            "try_expression" => {
                let mut body = Vec::new();
                let mut handlers = Vec::new();
                let mut finally = Vec::new();
                for part in named(node) {
                    match part.kind() {
                        "catch_block" => {
                            let kind = named(part)
                                .get(1)
                                .map_or("", |kind| self.text(*kind))
                                .to_owned();
                            let mut inner = Vec::new();
                            self.kotlin(*named(part).last()?, witness, None, &mut inner)?;
                            handlers.push(Handler {
                                kinds: ERROR,
                                certain: matches!(kind.as_str(), "Throwable" | "Exception"),
                                body: inner,
                            });
                        }
                        "finally_block" => {
                            self.kotlin(*named(part).last()?, part, None, &mut finally)?;
                        }
                        _ => self.kotlin(part, witness, None, &mut body)?,
                    }
                }
                ops.push(Op::Try {
                    body,
                    handlers,
                    other: Vec::new(),
                    finally,
                });
            }
            "for_statement" | "while_statement" | "do_while_statement" => {
                self.kotlin_loop(node, label, ops)?;
            }
            "binary_expression" => {
                let left = node.child_by_field_name("left")?;
                let right = node.child_by_field_name("right")?;
                let operator = node.child_by_field_name("operator").map(|op| op.kind());
                let elvis = operator == Some("?:");
                if bare(left).kind() != "identifier" || elvis {
                    self.kotlin(left, if elvis { witness } else { node }, None, ops)?;
                }
                if matches!(operator, Some("?:" | "&&" | "||")) {
                    let mut then = Vec::new();
                    if elvis || bare(right).kind() != "identifier" {
                        self.kotlin(right, witness, None, &mut then)?;
                    }
                    // `file ?: return`
                    let var = self.followed(left).filter(|_| elvis);
                    let fact = |value| {
                        let known = var.map(|var: Var| Fact::Var(var, value));
                        vec![known.into_iter().collect()]
                    };
                    ops.push(Op::If {
                        yes: fact(NIL),
                        no: fact(SET),
                        then,
                        other: Vec::new(),
                    });
                } else if bare(right).kind() != "identifier" {
                    self.kotlin(right, node, None, ops)?;
                }
            }
            "navigation_expression"
            | "unary_expression"
            | "is_expression"
            | "in_expression"
            | "index_expression"
            | "range_expression" => {
                for part in named(node) {
                    if bare(part).kind() != "identifier" {
                        self.kotlin(part, node, None, ops)?;
                    }
                }
            }
            "object_literal"
            | "annotated_lambda"
            | "anonymous_function"
            | "function_declaration"
            | "class_declaration"
            | "object_declaration" => self.captured(node, ops),
            _ => {
                for part in named(node) {
                    self.kotlin(part, witness, None, ops)?;
                }
            }
        }
        Some(())
    }

    /// The statements of a block; the last one is its value.
    pub(super) fn sequence(&mut self, block: Node<'t>, witness: Node<'t>) -> Option<Vec<Op<'t>>> {
        let mark = self.scopes.len();
        let mut ops = Vec::new();
        let parts = named(block);
        for (at, part) in parts.iter().enumerate() {
            if part.kind() == "lambda_parameters" {
                continue;
            }
            let last = at + 1 == parts.len();
            self.kotlin(*part, if last { witness } else { *part }, None, &mut ops)?;
        }
        self.scopes.truncate(mark);
        Some(ops)
    }

    fn kotlin_call(&mut self, call: Node<'t>, ops: &mut Vec<Op<'t>>) -> Option<()> {
        let (receiver, name) = super::managed::parts(call, self.source)?;
        let Some(lambda) = lambda(call).filter(|lambda| {
            let mut stack = vec![*lambda];
            while let Some(node) = stack.pop() {
                // `return@let` ends the lambda alone.
                if node.kind() == "return_expression" && node.child_by_field_name("label").is_some()
                {
                    return false;
                }
                stack.extend(named(node));
            }
            INLINE.contains(&name)
        }) else {
            return self.call(call, ops);
        };
        for argument in super::managed::arguments(call) {
            self.kotlin(argument, call, None, ops)?;
        }
        let used = receiver.map(bare).and_then(|receiver| {
            if receiver.kind() != "identifier" {
                return None;
            }
            self.followed(receiver)
        });
        if let Some(receiver) = receiver.filter(|receiver| bare(*receiver).kind() != "identifier") {
            self.kotlin(receiver, call, None, ops)?;
        }
        let mut inner = self.sequence(lambda, lambda)?;
        if name == "use" {
            // It closes the receiver whatever the lambda does.
            let close: Vec<_> = used.map(|var| Op::Release(var, call)).into_iter().collect();
            ops.push(Op::Try {
                body: inner,
                handlers: Vec::new(),
                other: Vec::new(),
                finally: close,
            });
            return Some(());
        }
        if name == "runCatching" {
            inner = vec![Op::Try {
                body: inner,
                handlers: vec![Handler {
                    kinds: ERROR,
                    certain: true,
                    body: Vec::new(),
                }],
                other: Vec::new(),
                finally: Vec::new(),
            }];
        }
        let safe = named(call)
            .first()
            .is_some_and(|function| self.text(*function).ends_with(&format!("?.{name}")));
        match used.filter(|_| safe) {
            Some(var) => ops.push(Op::If {
                yes: vec![vec![Fact::Var(var, SET)]],
                no: vec![vec![Fact::Var(var, NIL)]],
                then: inner,
                other: Vec::new(),
            }),
            None if safe => ops.push(Op::Switch(vec![inner, Vec::new()])),
            None => ops.push(Op::Block(None, false, inner)),
        }
        Some(())
    }

    fn when(&mut self, node: Node<'t>, witness: Node<'t>, ops: &mut Vec<Op<'t>>) -> Option<()> {
        let mut arms = Vec::new();
        let mut complete = false;
        for part in named(node) {
            if part.kind() != "when_entry" {
                self.kotlin(part, part, None, ops)?;
                continue;
            }
            let tests: Vec<_> = part
                .children_by_field_name("condition", &mut part.walk())
                .collect();
            complete |= tests.is_empty();
            let mut arm = Vec::new();
            for inner in named(part) {
                if !tests.contains(&inner) {
                    self.kotlin(inner, witness, None, &mut arm)?;
                }
            }
            arms.push(arm);
        }
        if !complete {
            arms.push(Vec::new());
        }
        ops.push(Op::Switch(arms));
        Some(())
    }

    fn kotlin_loop(
        &mut self,
        node: Node<'t>,
        label: Option<&'t str>,
        ops: &mut Vec<Op<'t>>,
    ) -> Option<()> {
        let mark = self.scopes.len();
        let mut parts = named(node);
        let mut label = label;
        parts.retain(|part| {
            if part.kind() == "label" {
                label = Some(self.text(*part).trim_end_matches('@'));
            }
            part.kind() != "label"
        });
        let mut body = Vec::new();
        let mut endless = false;
        if let Some(test) = node.child_by_field_name("condition") {
            parts.retain(|part| *part != test);
            endless = self.text(test) == "true";
            let mut inner = Vec::new();
            for part in parts {
                self.kotlin(part, part, None, &mut inner)?;
            }
            let (yes, no) = self.facts(test);
            let mut check = Vec::new();
            self.kotlin(test, test, None, &mut check)?;
            let first = node.kind() == "do_while_statement";
            if first {
                body.append(&mut inner);
            }
            if endless {
                body.append(&mut inner);
            } else {
                body.append(&mut check);
                body.push(Op::If {
                    yes,
                    no,
                    then: inner,
                    other: vec![Op::Break(None)],
                });
                endless = true;
            }
        } else {
            let last = parts.pop().filter(|part| part.kind() == "block");
            for part in parts {
                if part.kind() == "variable_declaration" {
                    self.declare(self.text(*named(part).first()?));
                } else {
                    self.kotlin(part, node, None, ops)?;
                }
            }
            if let Some(last) = last {
                self.kotlin(last, last, None, &mut body)?;
            }
        }
        self.scopes.truncate(mark);
        ops.push(Op::Loop {
            label,
            endless,
            body,
            step: Vec::new(),
        });
        Some(())
    }
}
