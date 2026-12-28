//! Which lists of a Common Lisp file are calls. Data, bindings, lambda lists and slots look like
//! calls as well; the operator in front of a list tells what its parts are. The walk knows no
//! syntax tree: `Form` is what it asks a tree or the tokens of `fast::lisp` for.

use super::engine::Parsed;
use super::found_refs::{self, Found};
use crate::domain::facts::{self, Coverage, RefKind};
use crate::domain::hash::FastMap;
use tree_sitter::Node;

/// What a form is, as far as the walk needs to know.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Shape {
    List,
    /// `'form`
    Quote,
    /// `#'form`
    Function,
    /// `name`, `package:name`
    Symbol,
    /// Holds no call: a number, a text, a keyword, `#(a b)`, `#S(row :a 1)`.
    Atom,
    /// `` `form ``, `,form` and the like: what is inside counts.
    Other,
}

/// `package:name` with the place of the name.
pub(super) struct Named<'t> {
    pub package: Option<&'t str>,
    pub name: &'t str,
    pub byte: usize,
}

/// `(defun name (x) ..)`, also `lambda` and methods.
pub(super) struct Header<F> {
    /// The name behind `defgeneric`.
    pub generic: Option<F>,
    pub lambda_list: Option<F>,
    pub body: Vec<F>,
}

pub(super) trait Form<'t>: Copy {
    fn shape(self) -> Shape;
    fn written(self) -> &'t str;
    fn name(self) -> Option<Named<'t>>;
    /// The parts of a list, or the form behind a mark, without comments and reader conditions.
    fn parts(self) -> Vec<Self>;
    fn header(self) -> Option<Header<Self>>;
}

/// A node of the syntax tree.
#[derive(Clone, Copy)]
struct Part<'n, 't> {
    node: Node<'n>,
    text: &'t str,
}

impl<'n, 't> Part<'n, 't> {
    fn field(self, name: &str) -> Option<Self> {
        let node = self.node.child_by_field_name(name)?;
        Some(Part { node, ..self })
    }
}

impl<'t> Form<'t> for Part<'_, 't> {
    fn shape(self) -> Shape {
        match self.node.kind() {
            "list_lit" => Shape::List,
            "quoting_lit" => Shape::Quote,
            "var_quoting_lit" => Shape::Function,
            "sym_lit" | "package_lit" => Shape::Symbol,
            "kwd_lit" | "str_lit" | "num_lit" | "nil_lit" | "vec_lit" => Shape::Atom,
            _ => Shape::Other,
        }
    }

    fn written(self) -> &'t str {
        self.text.get(self.node.byte_range()).unwrap_or_default()
    }

    fn name(self) -> Option<Named<'t>> {
        let (package, symbol) = match self.node.kind() {
            "sym_lit" => (None, self),
            "package_lit" => (
                self.field("package").map(Self::written),
                self.field("symbol")?,
            ),
            _ => return None,
        };
        Some(Named {
            package,
            name: symbol.written(),
            byte: symbol.node.start_byte(),
        })
    }

    fn parts(self) -> Vec<Self> {
        let mut found: Vec<Self> = Vec::new();
        if self.shape() == Shape::Atom {
            return found;
        }
        let mut cursor = self.node.walk();
        for child in self.node.named_children(&mut cursor) {
            if child.kind().contains("comment") {
                continue;
            }
            let mut part = Part {
                node: child,
                ..self
            };
            // `#+sbcl (load)` is the form behind the condition.
            while part.node.kind() == "include_reader_macro"
                && let Some(target) = part.field("target")
            {
                part = target;
            }
            // `#S(row :a 1)` is a name `S` and a list for the grammar.
            let start = part.node.start_byte();
            if part.node.kind() == "list_lit"
                && found.last().is_some_and(|last| {
                    last.node.end_byte() == start && matches!(last.written(), "S" | "s")
                })
                && start > 1
                && self.text.as_bytes()[start - 2] == b'#'
            {
                found.pop();
                continue;
            }
            found.push(part);
        }
        found
    }

    fn header(self) -> Option<Header<Self>> {
        let mut cursor = self.node.walk();
        let node = self
            .node
            .named_children(&mut cursor)
            .find(|child| child.kind() == "defun")?;
        let definition = Part { node, ..self };
        let mut body = definition.parts();
        let at = body
            .iter()
            .position(|part| part.node.kind() == "defun_header")?;
        let header = body.remove(at);
        let keyword = header.field("keyword").map(Self::written);
        let generic = keyword.is_some_and(|keyword| keyword.eq_ignore_ascii_case("defgeneric"));
        let mut lambda_list = header.field("lambda_list");
        // `(defun ,name (x) ..)`: the grammar takes the parameters for the body.
        if lambda_list.is_none() {
            let list = body.iter().position(|part| part.shape() == Shape::List);
            let between = |at: &usize| {
                body[..*at]
                    .iter()
                    .all(|part| matches!(part.shape(), Shape::Symbol | Shape::Atom))
            };
            lambda_list = list.filter(between).map(|at| body.remove(at));
        }
        Some(Header {
            generic: header.field("function_name").filter(|_| generic),
            lambda_list,
            body,
        })
    }
}

/// Keeps the calls that the walk finds and adds `#'name`, `(mapcar 'name ..)` and
/// `(make-instance 'class)`.
pub(super) fn post_parse(source: &[u8], root: Node, parsed: &mut Parsed, _: bool) {
    let Ok(text) = std::str::from_utf8(source) else {
        return;
    };
    let file = Part { node: root, text };
    judge(text, &file.parts(), parsed);
}

/// Judges the calls of a file by its forms.
pub(super) fn judge<'t, F: Form<'t>>(text: &'t str, forms: &[F], parsed: &mut Parsed) {
    let renamed = format!("({}", super::lang::commonlisp::LOOP);
    for symbol in &mut parsed.facts.symbols {
        if symbol.signature.contains(&renamed) {
            symbol.signature = symbol.signature.replace(&renamed, "(loop").into();
        }
    }
    let mut walk = Walk {
        found: Vec::new(),
        local: Vec::new(),
        depth: 0,
        cut: false,
    };
    walk.all(forms);
    if walk.cut && parsed.facts.coverage == Coverage::Complete {
        parsed.facts.coverage = Coverage::MatchLimit;
    }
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
    let found = found
        .into_values()
        .filter(|used| !super::lang::commonlisp::builtin(used.name))
        .map(|used| Found {
            byte: used.byte,
            qualifier: match used.kind {
                Kind::Class => Some(facts::LISP_CLASS.to_owned()),
                Kind::Generic => Some(facts::LISP_DISPATCH.to_owned()),
                Kind::Function => Some(format!(
                    "{}{}",
                    facts::LISP_FUNCTION,
                    used.package.unwrap_or_default()
                )),
                Kind::Call => used.package.map(str::to_owned),
            },
            name: used.name.to_owned(),
            kind: RefKind::Call,
        })
        .collect();
    found_refs::add(text, found, parsed);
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

struct Use<'t> {
    byte: u32,
    name: &'t str,
    package: Option<&'t str>,
    kind: Kind,
}

struct Walk<'t> {
    found: Vec<Use<'t>>,
    /// Functions of the `flet`, `labels` and `macrolet` around.
    local: Vec<&'t str>,
    depth: usize,
    /// A form stands deeper than `MAX_DEPTH`.
    cut: bool,
}

/// No written source nests deeper; a generated one must not end the process.
const MAX_DEPTH: usize = 500;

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
    fn forms<F: Form<'t>>(&mut self, node: F) {
        self.all(&node.parts());
    }

    fn all<F: Form<'t>>(&mut self, parts: &[F]) {
        for part in parts {
            self.form(*part);
        }
    }

    fn form<F: Form<'t>>(&mut self, node: F) {
        if self.depth == MAX_DEPTH {
            self.cut = true;
            return;
        }
        self.depth += 1;
        self.form_parts(node);
        self.depth -= 1;
    }

    fn form_parts<F: Form<'t>>(&mut self, node: F) {
        match node.shape() {
            Shape::List => self.list(node),
            // Data, except for what a template fills in.
            Shape::Quote | Shape::Symbol | Shape::Atom => {}
            Shape::Function => {
                for part in node.parts() {
                    if part.shape() == Shape::List {
                        self.form(part);
                    } else {
                        self.name(part, Kind::Function);
                    }
                }
            }
            Shape::Other => self.forms(node),
        }
    }

    /// Notes a function name.
    fn name<F: Form<'t>>(&mut self, node: F, kind: Kind) {
        let Some(named) = node.name() else {
            return;
        };
        let name = named.name;
        let hidden = named.package.is_none()
            && self
                .local
                .iter()
                .any(|local| local.eq_ignore_ascii_case(name));
        if name.is_empty() || hidden || name.starts_with(['&', ':']) {
            return;
        }
        self.found.push(Use {
            byte: named.byte as u32,
            name,
            package: named.package,
            kind,
        });
    }

    /// `(defun f (x &optional (y (init))) ..)`, also `lambda` and methods.
    fn definition<F: Form<'t>>(&mut self, header: Header<F>) {
        if let Some(name) = header.generic {
            self.name(name, Kind::Generic);
        }
        if let Some(list) = header.lambda_list {
            self.lambda_list(list);
        }
        self.all(&header.body);
    }

    /// The initial values of `(x &optional (y (init)) &key ((:name z) (init)))`.
    fn lambda_list<F: Form<'t>>(&mut self, list: F) {
        // `(defun name ,(parameters) ..)` of a template.
        if list.shape() == Shape::Other {
            self.form(list);
            return;
        }
        for part in list.parts() {
            match part.shape() {
                Shape::List => {
                    let inner = part.parts();
                    self.all(inner.get(1..).unwrap_or_default());
                }
                // `(&key ,@(parameters))`
                Shape::Other => self.form(part),
                _ => {}
            }
        }
    }

    /// `((x (load)) y (z 1))`: the value behind each name.
    fn bindings<F: Form<'t>>(&mut self, list: Option<&F>) {
        let Some(list) = list else { return };
        for part in list.parts() {
            if part.shape() == Shape::List {
                let inner = part.parts();
                self.all(inner.get(1..).unwrap_or_default());
            }
        }
    }

    /// `((name (x) ..) ..)` of `flet` and `labels`.
    fn local_functions<F: Form<'t>>(&mut self, list: Option<&F>, recursive: bool) {
        let Some(list) = list else { return };
        let functions: Vec<Vec<F>> = list.parts().into_iter().map(F::parts).collect();
        let names: Vec<&'t str> = functions
            .iter()
            .filter_map(|parts| parts.first())
            .map(|name| name.written())
            .collect();
        if recursive {
            self.local.extend(names.iter().copied());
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

    fn list<F: Form<'t>>(&mut self, node: F) {
        if let Some(header) = node.header() {
            self.definition(header);
            return;
        }
        let parts = node.parts();
        let Some(&head) = parts.first() else { return };
        if head.shape() != Shape::Symbol {
            // `(cl:loop ..)` is a node of its own, `((lambda (x) ..) 1)` calls a function.
            self.all(&parts);
            return;
        }
        let written = head.written();
        let operator = written
            .rsplit(':')
            .next()
            .unwrap_or(written)
            .to_ascii_lowercase();
        let rest = parts.get(1..).unwrap_or_default();
        let from = |at: usize| rest.get(at..).unwrap_or_default();
        if operator == super::lang::commonlisp::LOOP || operator == "loop" {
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
                let single = rest.first().map(|list| list.parts()).unwrap_or_default();
                if let [name, value] = single.as_slice()
                    && is_name(*name)
                    && value.shape() == Shape::List
                    && operator.ends_with("-let")
                {
                    self.form(*value);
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
                    let inner = first.parts();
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
                    let inner = clause.parts();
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
                    let inner = clause.parts();
                    if let Some(list) = inner.get(1).filter(|list| list.shape() == Shape::List) {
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
                    for slot in slots.parts() {
                        self.options(slot);
                    }
                }
                for option in from(3) {
                    let inner = option.parts();
                    self.all(inner.get(1..).unwrap_or_default());
                }
            }
            "defstruct" => self.bindings_of(from(1)),
            "make-instance" | "make-condition" | "change-class" | "find-class" => {
                for part in rest
                    .iter()
                    .take(2)
                    .filter(|part| part.shape() == Shape::Quote)
                {
                    if let Some(name) = part.parts().first() {
                        self.name(*name, Kind::Class);
                    }
                }
                self.all(rest);
            }
            "error" | "signal" | "warn" | "cerror" => {
                if let Some(first) = rest.iter().find(|part| part.shape() == Shape::Quote)
                    && let Some(name) = first.parts().first()
                {
                    self.name(*name, Kind::Class);
                }
                self.all(rest);
            }
            _ => {
                if TAKES_FUNCTION.contains(&operator.as_str()) {
                    for part in rest.iter().filter(|part| part.shape() == Shape::Quote) {
                        if let Some(name) = part.parts().first() {
                            self.name(*name, Kind::Function);
                        }
                    }
                }
                self.unknown_macro(&operator, rest);
            }
        }
    }

    /// `(loop for (key . value) in (rows) collect (load key))`: a list behind `for` holds names.
    fn loop_clauses<F: Form<'t>>(&mut self, rest: &[F]) {
        let mut names = false;
        for part in rest {
            if is_name(*part) {
                let word = part.written().to_ascii_lowercase();
                names = matches!(word.as_str(), "for" | "as" | "with" | "and" | "of-type");
            } else {
                if !(names && part.shape() == Shape::List) {
                    self.form(*part);
                }
                names = false;
            }
        }
    }

    /// `(with-stream (in (open-it)) ..)`, `(do-rows (row rows) ..)` and `(define-page show (x) ..)`
    /// name something in their first list; `(with-lock ((lock-of x)) ..)` holds a form.
    fn unknown_macro<F: Form<'t>>(&mut self, operator: &str, rest: &[F]) {
        let binds = ["with-", "do-", "def"]
            .iter()
            .any(|start| operator.starts_with(start));
        let first = rest
            .iter()
            .position(|part| part.shape() == Shape::List)
            .filter(|&at| binds && at < 2);
        for (at, part) in rest.iter().enumerate() {
            if Some(at) != first {
                self.form(*part);
                continue;
            }
            let inner = part.parts();
            let named = inner
                .first()
                .is_some_and(|first| first.shape() == Shape::Symbol);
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

    fn bindings_of<F: Form<'t>>(&mut self, slots: &[F]) {
        for slot in slots.iter().filter(|slot| slot.shape() == Shape::List) {
            let inner = slot.parts();
            self.all(inner.get(1..).unwrap_or_default());
        }
    }

    /// `(name :initarg :name :initform (make-name))`: the values behind the options.
    fn options<F: Form<'t>>(&mut self, slot: F) {
        if slot.shape() == Shape::List {
            let inner = slot.parts();
            self.all(inner.get(1..).unwrap_or_default());
        }
    }
}

/// A name without a package in front of it.
fn is_name<'t, F: Form<'t>>(form: F) -> bool {
    form.name().is_some_and(|named| named.package.is_none())
}
