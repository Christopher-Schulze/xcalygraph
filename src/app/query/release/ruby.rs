//! Ruby on the walk of Java: `ensure` is the finalizer, a block given to `open` releases by itself,
//! blocks of iterators run in place, and the last value of a method is what it returns.

use super::managed::{Lower, bare, named, parts};
use super::{ERROR, Fact, Facts, Handler, NIL, Op, SET, both, either};
use tree_sitter::Node;

/// Methods that run their block for each element.
const EACH: [&str; 12] = [
    "each",
    "each_with_index",
    "each_pair",
    "each_key",
    "each_value",
    "each_line",
    "each_slice",
    "reverse_each",
    "times",
    "upto",
    "downto",
    "step",
];
/// Methods that run their block once and at once.
const ONCE: [&str; 6] = ["synchronize", "tap", "then", "open", "chdir", "loop"];

impl<'t> Lower<'t, 't> {
    /// Events of a statement or expression; `witness` receives its value.
    pub(super) fn ruby(
        &mut self,
        node: Node<'t>,
        witness: Node<'t>,
        ops: &mut Vec<Op<'t>>,
    ) -> Option<()> {
        match node.kind() {
            "identifier" => {
                if let Some(var) = self.followed(node) {
                    self.pass(var, witness, ops);
                }
            }
            "call" => self.ruby_call(node, witness, ops)?,
            "assignment" => {
                let left = node.child_by_field_name("left")?;
                let right = node.child_by_field_name("right")?;
                if left.kind() == "identifier" {
                    // A local variable exists from its first assignment on.
                    let name = self.text(left);
                    if !self.scopes.iter().any(|(known, _)| *known == name) {
                        self.declare(name);
                    }
                    self.assign(node, left, right, ops)?;
                    // `@log = log = File.open(path)`, or the last value of the method.
                    if witness != node
                        && let Some(var) = self.followed(left)
                    {
                        self.pass(var, witness, ops);
                    }
                } else {
                    self.ruby(right, node, ops)?;
                    self.ruby_reads(left, ops)?;
                }
            }
            "operator_assignment" => {
                let left = node.child_by_field_name("left")?;
                // `log ||= File.open(path)` depends on what was there.
                if let Some(var) = self.followed(left) {
                    ops.push(Op::Clobber(var, node));
                }
                self.ruby(node.child_by_field_name("right")?, node, ops)?;
            }
            "return" => {
                let mut vars = Vec::new();
                for list in named(node) {
                    for value in named(list) {
                        self.ruby(value, node, ops)?;
                        vars.extend(self.followed(value));
                    }
                }
                ops.push(Op::Return {
                    node,
                    vars,
                    flag: None,
                });
            }
            "break" => ops.push(Op::Break(None)),
            "next" => ops.push(Op::Continue(None)),
            // The `begin` runs again with a new acquisition.
            "retry" => ops.push(Op::Stop),
            "redo" => return None,
            "if" | "unless" | "elsif" | "if_modifier" | "unless_modifier" | "conditional" => {
                let test = node.child_by_field_name("condition")?;
                let then = node
                    .child_by_field_name("consequence")
                    .or(node.child_by_field_name("body"));
                let other = node.child_by_field_name("alternative");
                self.ruby(test, test, ops)?;
                let (yes, no) = self.ruby_facts(test);
                let mut arms = [Vec::new(), Vec::new()];
                for (arm, part) in arms.iter_mut().zip([then, other]) {
                    if let Some(part) = part {
                        self.ruby(part, witness, arm)?;
                    }
                }
                let [then, other] = arms;
                let (yes, no) = if node.kind().starts_with("unless") {
                    (no, yes)
                } else {
                    (yes, no)
                };
                ops.push(Op::If {
                    yes,
                    no,
                    then,
                    other,
                });
            }
            "case" => {
                let mut arms = Vec::new();
                let mut complete = false;
                for part in named(node) {
                    let mut arm = Vec::new();
                    match part.kind() {
                        "when" => {
                            if let Some(body) = part.child_by_field_name("body") {
                                self.ruby(body, witness, &mut arm)?;
                            }
                        }
                        "else" => {
                            complete = true;
                            self.ruby(part, witness, &mut arm)?;
                        }
                        _ => {
                            self.ruby(part, part, ops)?;
                            continue;
                        }
                    }
                    arms.push(arm);
                }
                if !complete {
                    arms.push(Vec::new());
                }
                ops.push(Op::Switch(arms));
            }
            "while" | "until" | "while_modifier" | "until_modifier" => {
                let test = node.child_by_field_name("condition")?;
                let endless = self.text(test) == "true" && node.kind().starts_with("while");
                let mut inner = Vec::new();
                let part = node.child_by_field_name("body")?;
                self.ruby(part, part, &mut inner)?;
                let mut body = Vec::new();
                if endless {
                    body = inner;
                } else {
                    self.ruby(test, test, &mut body)?;
                    let (yes, no) = self.ruby_facts(test);
                    let (yes, no) = if node.kind().starts_with("until") {
                        (no, yes)
                    } else {
                        (yes, no)
                    };
                    body.push(Op::If {
                        yes,
                        no,
                        then: inner,
                        other: vec![Op::Break(None)],
                    });
                }
                ops.push(Op::Loop {
                    label: None,
                    endless: true,
                    body,
                    step: Vec::new(),
                });
            }
            "rescue_modifier" => {
                let mut body = Vec::new();
                let mut handler = Vec::new();
                self.ruby(node.child_by_field_name("body")?, witness, &mut body)?;
                self.ruby(node.child_by_field_name("handler")?, witness, &mut handler)?;
                ops.push(Op::Try {
                    body,
                    handlers: vec![Handler {
                        kinds: ERROR,
                        certain: true,
                        body: handler,
                    }],
                    other: Vec::new(),
                    finally: Vec::new(),
                });
            }
            "begin"
            | "body_statement"
            | "block_body"
            | "then"
            | "else"
            | "do"
            | "parenthesized_statements" => {
                let inner = self.ruby_body(node, witness)?;
                ops.extend(inner);
            }
            "yield" => {
                for list in named(node) {
                    self.ruby(list, node, ops)?;
                }
                ops.push(Op::Throw(node, ERROR));
            }
            "binary" => {
                let left = node.child_by_field_name("left")?;
                let right = node.child_by_field_name("right")?;
                let operator = node.child_by_field_name("operator")?.kind();
                let chooses = matches!(operator, "||" | "or");
                if chooses || bare(left).kind() != "identifier" {
                    self.ruby(left, if chooses { witness } else { node }, ops)?;
                }
                let mut then = Vec::new();
                if chooses || bare(right).kind() != "identifier" {
                    self.ruby(right, if chooses { witness } else { node }, &mut then)?;
                }
                if matches!(operator, "||" | "or" | "&&" | "and") {
                    let (yes, no) = self.ruby_facts(left);
                    let (yes, no) = if chooses { (no, yes) } else { (yes, no) };
                    ops.push(Op::If {
                        yes,
                        no,
                        then,
                        other: Vec::new(),
                    });
                } else {
                    ops.extend(then);
                }
            }
            "unary" | "element_reference" | "scope_resolution" | "range" => {
                self.ruby_reads(node, ops)?;
            }
            "block" | "do_block" | "lambda" | "method" | "singleton_method" | "class"
            | "module" => {
                self.captured(node, ops);
            }
            _ => {
                for part in named(node) {
                    self.ruby(part, witness, ops)?;
                }
            }
        }
        Some(())
    }

    /// Reading a part or comparing hands nothing over.
    fn ruby_reads(&mut self, node: Node<'t>, ops: &mut Vec<Op<'t>>) -> Option<()> {
        for part in named(node) {
            if bare(part).kind() != "identifier" {
                self.ruby(part, node, ops)?;
            }
        }
        Some(())
    }

    /// Statements with their `rescue`, `else` and `ensure`; the last one is the value.
    pub(super) fn ruby_body(&mut self, block: Node<'t>, witness: Node<'t>) -> Option<Vec<Op<'t>>> {
        let mut body = Vec::new();
        let mut handlers = Vec::new();
        let mut other = Vec::new();
        let mut finally = Vec::new();
        let parts = named(block);
        let plain = |part: &Node<'_>| !matches!(part.kind(), "rescue" | "else" | "ensure");
        let last = parts.iter().rposition(plain);
        for (at, part) in parts.iter().enumerate() {
            match part.kind() {
                "rescue" => {
                    let kinds = part
                        .child_by_field_name("exceptions")
                        .map_or("", |kinds| self.text(kinds));
                    let mut inner = Vec::new();
                    if let Some(body) = part.child_by_field_name("body") {
                        self.ruby(body, witness, &mut inner)?;
                    }
                    handlers.push(Handler {
                        kinds: ERROR,
                        certain: kinds.is_empty()
                            || kinds
                                .split(", ")
                                .any(|kind| matches!(kind, "StandardError" | "Exception")),
                        body: inner,
                    });
                }
                "else" => self.ruby(*part, witness, &mut other)?,
                "ensure" => finally = self.ruby_body(*part, *part)?,
                _ => {
                    let value = if Some(at) == last { witness } else { *part };
                    self.ruby(*part, value, &mut body)?;
                }
            }
        }
        if handlers.is_empty() && finally.is_empty() {
            body.extend(other);
            return Some(body);
        }
        Some(vec![Op::Try {
            body,
            handlers,
            other,
            finally,
        }])
    }

    fn ruby_call(
        &mut self,
        call: Node<'t>,
        witness: Node<'t>,
        ops: &mut Vec<Op<'t>>,
    ) -> Option<()> {
        let (receiver, name) = parts(call, self.source)?;
        if receiver.is_none() {
            match name {
                "raise" | "fail" => {
                    for argument in super::managed::arguments(call) {
                        self.ruby(argument, call, ops)?;
                    }
                    ops.push(Op::Raise(call, ERROR));
                    return Some(());
                }
                "exit" | "exit!" | "abort" => {
                    ops.push(Op::Stop);
                    return Some(());
                }
                // It leaves for a `catch` anywhere above.
                "throw" => return None,
                _ => {}
            }
        }
        let block = call.child_by_field_name("block");
        let each = EACH.contains(&name) || name == "loop" && receiver.is_none();
        let Some(block) = block.filter(|_| each || ONCE.contains(&name)) else {
            return self.call(call, ops);
        };
        if let Some(receiver) = receiver.filter(|receiver| bare(*receiver).kind() != "identifier") {
            self.ruby(receiver, call, ops)?;
        }
        for argument in super::managed::arguments(call) {
            self.ruby(argument, call, ops)?;
        }
        if name != "loop" {
            ops.push(Op::Throw(call, ERROR));
        }
        let scopes = self.scopes.len();
        let mut body = Vec::new();
        if let Some(part) = block.child_by_field_name("body") {
            self.ruby(part, witness, &mut body)?;
        }
        self.scopes.truncate(scopes);
        if !each {
            body.push(Op::Break(None));
        }
        ops.push(Op::Loop {
            label: None,
            endless: !each || name == "loop",
            body,
            step: Vec::new(),
        });
        Some(())
    }

    fn ruby_facts(&mut self, test: Node<'t>) -> (Facts, Facts) {
        let unknown = || (vec![Vec::new()], vec![Vec::new()]);
        let test = bare(test);
        let present = |var| {
            (
                vec![vec![Fact::Var(var, SET)]],
                vec![vec![Fact::Var(var, NIL)]],
            )
        };
        match test.kind() {
            "identifier" => self.followed(test).map_or_else(unknown, present),
            "assignment" => test
                .child_by_field_name("left")
                .and_then(|left| self.followed(left))
                .map_or_else(unknown, present),
            "unary" => {
                let inner = test.child_by_field_name("operand");
                let (yes, no) = inner.map_or_else(unknown, |inner| self.ruby_facts(inner));
                if self.text(test).starts_with(['!', 'n']) {
                    (no, yes)
                } else {
                    unknown()
                }
            }
            "call" => match parts(test, self.source) {
                Some((Some(receiver), "nil?")) => {
                    let (yes, no) = self.followed(receiver).map_or_else(unknown, present);
                    (no, yes)
                }
                _ => unknown(),
            },
            "binary" => {
                let field = |name| test.child_by_field_name(name);
                let (Some(left), Some(right), Some(operator)) =
                    (field("left"), field("right"), field("operator"))
                else {
                    return unknown();
                };
                match operator.kind() {
                    "&&" | "and" | "||" | "or" => {
                        let (yes, no) = self.ruby_facts(left);
                        let (yes2, no2) = self.ruby_facts(right);
                        if matches!(operator.kind(), "&&" | "and") {
                            (both(&yes, &yes2), either(no, no2))
                        } else {
                            (either(yes, yes2), both(&no, &no2))
                        }
                    }
                    "==" | "!=" if right.kind() == "nil" => {
                        let (yes, no) = self.followed(left).map_or_else(unknown, present);
                        if operator.kind() == "==" {
                            (no, yes)
                        } else {
                            (yes, no)
                        }
                    }
                    _ => unknown(),
                }
            }
            _ => unknown(),
        }
    }
}
