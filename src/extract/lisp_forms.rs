//! Which lists of a Common Lisp file are calls. Data, bindings, lambda lists and slots look like
//! calls as well; the operator in front of a list tells what its parts are.

use super::engine::Parsed;
use crate::domain::facts::{self, NO_ARITY, Ref, RefKind};
use crate::domain::hash::{FastMap, FastSet};
use tree_sitter::Node;

/// Keeps the calls that the walk finds and adds `#'name`, `(mapcar 'name ..)` and
/// `(make-instance 'class)`.
pub(super) fn post_parse(source: &[u8], root: Node, parsed: &mut Parsed, _: bool) {
    let Ok(text) = std::str::from_utf8(source) else {
        return;
    };
    let renamed = format!("({}", super::lang::commonlisp::LOOP);
    for symbol in &mut parsed.facts.symbols {
        if symbol.signature.contains(&renamed) {
            symbol.signature = symbol.signature.replace(&renamed, "(loop").into();
        }
    }
    let mut walk = Walk {
        text,
        found: Vec::new(),
        local: Vec::new(),
    };
    walk.forms(root);
    let found: FastMap<u32, Use> = walk
        .found
        .into_iter()
        .map(|used| (used.byte, used))
        .collect();
    let refs = &mut parsed.facts.refs;
    refs.retain(|reference| {
        reference.kind != RefKind::Call
            || found
                .get(&reference.byte)
                .is_some_and(|used| used.kind == Kind::Call)
    });
    let known: FastSet<u32> = refs
        .iter()
        .filter(|reference| matches!(reference.kind, RefKind::Call | RefKind::Value))
        .map(|reference| reference.byte)
        .collect();
    let mut line_starts = vec![0usize];
    line_starts.extend(text.match_indices('\n').map(|(at, _)| at + 1));
    for used in found.into_values() {
        if known.contains(&used.byte) || super::lang::commonlisp::builtin(&used.name) {
            continue;
        }
        let byte = used.byte as usize;
        let scope = parsed
            .spans
            .iter()
            .enumerate()
            .filter(|(_, span)| (span.0..span.1).contains(&byte))
            .min_by_key(|(_, span)| span.1 - span.0)
            .map(|(at, _)| at as u32);
        refs.push(Ref {
            kind: RefKind::Call,
            qualifier: match used.kind {
                Kind::Class => Some(facts::LISP_CLASS.into()),
                Kind::Generic => Some(facts::LISP_DISPATCH.into()),
                Kind::Function => Some(
                    format!(
                        "{}{}",
                        facts::LISP_FUNCTION,
                        used.package.unwrap_or_default()
                    )
                    .into(),
                ),
                _ => used.package.map(|package| package.as_str().into()),
            },
            name: used.name.as_str().into(),
            scope,
            line: line_starts.partition_point(|&start| start <= byte) as u32,
            byte: used.byte,
            arity: NO_ARITY,
        });
    }
    refs.sort_by(|a, b| {
        (a.line, &a.name, a.kind, &a.qualifier, a.scope, a.byte).cmp(&(
            b.line,
            &b.name,
            b.kind,
            &b.qualifier,
            b.scope,
            b.byte,
        ))
    });
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Call,
    /// `#'name`, or `'name` where a function takes one.
    Function,
    /// `(make-instance 'class)`
    Class,
    /// `(defgeneric name ..)`, which runs one of its methods.
    Generic,
}

struct Use {
    byte: u32,
    name: String,
    package: Option<String>,
    kind: Kind,
}

struct Walk<'t> {
    text: &'t str,
    found: Vec<Use>,
    /// Functions of the `flet`, `labels` and `macrolet` around.
    local: Vec<String>,
}

/// Functions that take a function; `'name` stands for one there.
const TAKES_FUNCTION: [&str; 45] = [
    "funcall",
    "apply",
    "mapcar",
    "mapc",
    "mapcan",
    "mapcon",
    "maplist",
    "mapl",
    "map",
    "map-into",
    "maphash",
    "some",
    "every",
    "notany",
    "notevery",
    "reduce",
    "sort",
    "stable-sort",
    "merge",
    "find",
    "find-if",
    "find-if-not",
    "position",
    "position-if",
    "position-if-not",
    "count",
    "count-if",
    "count-if-not",
    "remove",
    "remove-if",
    "remove-if-not",
    "delete",
    "delete-if",
    "delete-if-not",
    "remove-duplicates",
    "delete-duplicates",
    "member",
    "member-if",
    "assoc",
    "assoc-if",
    "search",
    "mismatch",
    "substitute-if",
    "complement",
    "make-thread",
];

impl<'t> Walk<'t> {
    fn of(&self, node: Node) -> &'t str {
        self.text.get(node.byte_range()).unwrap_or_default()
    }

    /// The parts of a list without comments and reader conditions.
    fn parts<'n>(&self, node: Node<'n>) -> Vec<Node<'n>> {
        let mut cursor = node.walk();
        node.named_children(&mut cursor)
            .filter(|child| !child.kind().contains("comment"))
            .map(|child| {
                // `#+sbcl (load)` is the form behind the condition.
                if child.kind() == "include_reader_macro" {
                    child.child_by_field_name("target").unwrap_or(child)
                } else {
                    child
                }
            })
            .collect()
    }

    fn forms(&mut self, node: Node) {
        for part in self.parts(node) {
            self.form(part);
        }
    }

    fn all(&mut self, parts: &[Node]) {
        for part in parts {
            self.form(*part);
        }
    }

    fn form(&mut self, node: Node) {
        match node.kind() {
            "list_lit" => self.list(node),
            "defun" => self.definition(node),
            // Data, except for what a template fills in.
            "quoting_lit" => {}
            "var_quoting_lit" => {
                for part in self.parts(node) {
                    if part.kind() == "list_lit" {
                        self.form(part);
                    } else {
                        self.name(part, Kind::Function);
                    }
                }
            }
            "sym_lit" | "kwd_lit" | "package_lit" | "str_lit" | "num_lit" | "nil_lit" => {}
            _ => self.forms(node),
        }
    }

    /// Notes a function name.
    fn name(&mut self, node: Node, kind: Kind) {
        let (package, symbol) = match node.kind() {
            "sym_lit" => (None, node),
            "package_lit" => {
                let Some(symbol) = node.child_by_field_name("symbol") else {
                    return;
                };
                let package = node
                    .child_by_field_name("package")
                    .map(|package| self.of(package).to_owned());
                (package, symbol)
            }
            _ => return,
        };
        let name = self.of(symbol);
        let hidden = package.is_none()
            && self
                .local
                .iter()
                .any(|local| local.eq_ignore_ascii_case(name));
        if name.is_empty() || hidden || name.starts_with(['&', ':']) {
            return;
        }
        self.found.push(Use {
            byte: symbol.start_byte() as u32,
            name: name.to_owned(),
            package,
            kind,
        });
    }

    /// `(defun f (x &optional (y (init))) ..)`, also `lambda` and methods.
    fn definition(&mut self, node: Node) {
        let parts = self.parts(node);
        for part in &parts {
            if part.kind() == "defun_header" {
                let keyword = part
                    .child_by_field_name("keyword")
                    .map(|keyword| self.of(keyword));
                if keyword.is_some_and(|keyword| keyword.eq_ignore_ascii_case("defgeneric"))
                    && let Some(name) = part.child_by_field_name("function_name")
                {
                    self.name(name, Kind::Generic);
                }
                if let Some(list) = part.child_by_field_name("lambda_list") {
                    self.lambda_list(list);
                }
            } else {
                self.form(*part);
            }
        }
    }

    /// The initial values of `(x &optional (y (init)) &key ((:name z) (init)))`.
    fn lambda_list(&mut self, list: Node) {
        for part in self.parts(list) {
            if part.kind() == "list_lit" {
                let inner = self.parts(part);
                self.all(inner.get(1..).unwrap_or_default());
            }
        }
    }

    /// `((x (load)) y (z 1))`: the value behind each name.
    fn bindings(&mut self, list: Option<&Node>) {
        let Some(list) = list else { return };
        for part in self.parts(*list) {
            if part.kind() == "list_lit" {
                let inner = self.parts(part);
                self.all(inner.get(1..).unwrap_or_default());
            }
        }
    }

    /// `((name (x) ..) ..)` of `flet` and `labels`.
    fn local_functions(&mut self, list: Option<&Node>, recursive: bool) {
        let Some(list) = list else { return };
        let functions: Vec<Vec<Node>> = self
            .parts(*list)
            .into_iter()
            .map(|part| self.parts(part))
            .collect();
        let names: Vec<String> = functions
            .iter()
            .filter_map(|parts| parts.first())
            .map(|name| self.of(*name).to_owned())
            .collect();
        if recursive {
            self.local.extend(names.iter().cloned());
        }
        for parts in &functions {
            if let Some(list) = parts.get(1) {
                self.lambda_list(*list);
            }
            self.all(parts.get(2..).unwrap_or_default());
        }
        if !recursive {
            self.local.extend(names);
        }
    }

    fn list(&mut self, node: Node) {
        let parts = self.parts(node);
        let Some(&head) = parts.first() else { return };
        if !matches!(head.kind(), "sym_lit" | "package_lit") {
            // `(defun ..)`, `(loop ..)` and `((lambda (x) ..) 1)` are nodes of their own.
            self.all(&parts);
            return;
        }
        let written = self.of(head);
        let operator = written
            .rsplit(':')
            .next()
            .unwrap_or(written)
            .to_ascii_lowercase();
        let rest = parts.get(1..).unwrap_or_default();
        let from = |at: usize| rest.get(at..).unwrap_or_default();
        if operator == super::lang::commonlisp::LOOP {
            self.loop_clauses(rest);
            return;
        }
        self.name(head, Kind::Call);
        match operator.as_str() {
            "quote" | "declare" | "declaim" | "proclaim" | "in-package" | "defpackage"
            | "define-package" | "defsystem" | "deftype" | "go" => {}
            "function" => {
                if let Some(name) = rest.first() {
                    self.name(*name, Kind::Function);
                }
            }
            "let" | "let*" | "symbol-macrolet" | "prog" | "prog*" | "when-let" | "if-let"
            | "when-let*" | "with-unique-names" => {
                // `(when-let (row (find-row)) ..)` binds one name without a list around it.
                let single = rest.first().map(|list| self.parts(*list)).filter(|parts| {
                    parts.len() == 2
                        && parts[0].kind() == "sym_lit"
                        && parts[1].kind() == "list_lit"
                        && operator.ends_with("-let")
                });
                if let Some(parts) = single {
                    self.form(parts[1]);
                    self.all(from(1));
                    return;
                }
                self.bindings(rest.first());
                self.all(from(1));
            }
            "flet" | "labels" | "macrolet" => {
                let depth = self.local.len();
                self.local_functions(rest.first(), operator == "labels");
                self.all(from(1));
                self.local.truncate(depth);
            }
            "destructuring-bind" => {
                if let Some(list) = rest.first() {
                    self.lambda_list(*list);
                }
                self.all(from(1));
            }
            "multiple-value-bind" | "with-slots" | "with-accessors" => self.all(from(1)),
            "dolist" | "dotimes" | "do-symbols" | "do-external-symbols" | "do-all-symbols" => {
                if let Some(first) = rest.first() {
                    let inner = self.parts(*first);
                    self.all(inner.get(1..).unwrap_or_default());
                }
                self.all(from(1));
            }
            "do" | "do*" => {
                self.bindings(rest.first());
                if let Some(end) = rest.get(1) {
                    self.forms(*end);
                }
                self.all(from(2));
            }
            "case" | "ecase" | "ccase" | "typecase" | "etypecase" | "ctypecase" => {
                self.all(rest.get(..1).unwrap_or_default());
                for clause in from(1) {
                    let inner = self.parts(*clause);
                    self.all(inner.get(1..).unwrap_or_default());
                }
            }
            "cond" => {
                for clause in rest {
                    self.forms(*clause);
                }
            }
            "handler-case" | "restart-case" => {
                self.all(rest.get(..1).unwrap_or_default());
                for clause in from(1) {
                    let inner = self.parts(*clause);
                    if let Some(list) = inner.get(1).filter(|list| list.kind() == "list_lit") {
                        self.lambda_list(*list);
                    }
                    self.all(inner.get(2..).unwrap_or_default());
                }
            }
            "handler-bind" | "restart-bind" => {
                self.bindings(rest.first());
                self.all(from(1));
            }
            "the" | "eval-when" | "block" | "return-from" | "defvar" | "defparameter"
            | "defconstant" | "check-type" => self.all(from(1)),
            "defclass" | "define-condition" => {
                if let Some(slots) = rest.get(2) {
                    for slot in self.parts(*slots) {
                        self.options(slot);
                    }
                }
                for option in from(3) {
                    let inner = self.parts(*option);
                    self.all(inner.get(1..).unwrap_or_default());
                }
            }
            "defstruct" => self.bindings_of(from(1)),
            "make-instance" | "make-condition" | "change-class" | "find-class" => {
                for part in rest
                    .iter()
                    .take(2)
                    .filter(|part| part.kind() == "quoting_lit")
                {
                    if let Some(name) = self.parts(*part).first() {
                        self.name(*name, Kind::Class);
                    }
                }
                self.all(rest);
            }
            "error" | "signal" | "warn" | "cerror" => {
                if let Some(first) = rest.iter().find(|part| part.kind() == "quoting_lit")
                    && let Some(name) = self.parts(*first).first()
                {
                    self.name(*name, Kind::Class);
                }
                self.all(rest);
            }
            _ => {
                if TAKES_FUNCTION.contains(&operator.as_str()) {
                    for part in rest.iter().filter(|part| part.kind() == "quoting_lit") {
                        if let Some(name) = self.parts(*part).first() {
                            self.name(*name, Kind::Function);
                        }
                    }
                }
                self.unknown_macro(&operator, rest);
            }
        }
    }

    /// `(loop for (key . value) in (rows) collect (load key))`: a list behind `for` holds names.
    fn loop_clauses(&mut self, rest: &[Node]) {
        let mut names = false;
        for part in rest {
            if part.kind() == "sym_lit" {
                let word = self.of(*part).to_ascii_lowercase();
                names = matches!(word.as_str(), "for" | "as" | "with" | "and" | "of-type");
            } else {
                if !(names && part.kind() == "list_lit") {
                    self.form(*part);
                }
                names = false;
            }
        }
    }

    /// `(with-stream (in (open-it)) ..)`, `(do-rows (row rows) ..)` and `(define-page show (x) ..)`
    /// name something in their first list; `(with-lock ((lock-of x)) ..)` holds a form.
    fn unknown_macro(&mut self, operator: &str, rest: &[Node]) {
        let binds = ["with-", "do-", "def"]
            .iter()
            .any(|start| operator.starts_with(start));
        let first = rest
            .iter()
            .position(|part| part.kind() == "list_lit")
            .filter(|&at| binds && at < 2);
        for (at, part) in rest.iter().enumerate() {
            if Some(at) != first {
                self.form(*part);
                continue;
            }
            let inner = self.parts(*part);
            let named = inner
                .first()
                .is_some_and(|first| matches!(first.kind(), "sym_lit" | "package_lit"));
            if named {
                self.all(&inner[1..]);
            } else {
                for part in inner {
                    // `((row (next)) ..)` binds, `((lock-of x))` is a form.
                    self.form(part);
                }
            }
        }
    }

    fn bindings_of(&mut self, slots: &[Node]) {
        for slot in slots.iter().filter(|slot| slot.kind() == "list_lit") {
            let inner = self.parts(*slot);
            self.all(inner.get(1..).unwrap_or_default());
        }
    }

    /// `(name :initarg :name :initform (make-name))`: the values behind the options.
    fn options(&mut self, slot: Node) {
        if slot.kind() == "list_lit" {
            let inner = self.parts(slot);
            self.all(inner.get(1..).unwrap_or_default());
        }
    }
}
