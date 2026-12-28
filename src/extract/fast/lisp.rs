//! Common Lisp reader over the tokens of `lisp_tokens`, with the facts of the tree-sitter engine
//! (`queries/commonlisp.scm`, the reads of `tree_reads` and the calls of `lisp_forms`), or `None`
//! for the engine. A form is the place of its first token; a table says where each one ends. Files
//! whose reader macros only their own code knows stay with the engine. The grammar knows no nested
//! comments, no `\` in symbols, not every `format` directive and only one shape of `defun`. The
//! differential oracle in this file proves parity.

use super::lexer::{Tok, Token};
use super::lisp_tokens;
use crate::domain::facts::{
    self, Coverage, EnvAccess, EnvRead, Facts, Import, NO_ARITY, NO_BYTE, Ref, RefKind, SymKind,
    Symbol,
};
use crate::domain::hash::{FastMap, FastSet};
use crate::domain::name::Name;
use crate::extract::constant_reads::{Reader, Role};
use crate::extract::engine::{self, Definition, FileContext, Hooks, Parsed};
use crate::extract::lisp_forms::{self, Form, Header, Named, Shape};

/// Extracts Common Lisp facts without a syntax tree, or returns `None` for the engine path.
pub fn extract(
    path: &str,
    source: &[u8],
    capture_identities: bool,
    capture_sql: bool,
    hooks: &Hooks,
) -> Option<Parsed> {
    if capture_identities {
        return None;
    }
    let text = std::str::from_utf8(source).ok()?;
    super::reader_starts();
    let toks = lisp_tokens::tokens(text);
    if let Some(bad) = toks.last().filter(|token| token.bad) {
        super::given_up(bad.start);
        return None;
    }
    let forms = match Forms::new(text, &toks) {
        Ok(forms) => forms,
        Err(at) => {
            super::given_up(at);
            return None;
        }
    };
    let mut skim = Skim {
        path,
        hooks,
        forms: &forms,
        defs: Vec::new(),
        refs: Vec::new(),
        inherited: FastSet::default(),
        named: FastSet::default(),
        imports: Vec::new(),
        envs: Vec::new(),
        package: None,
    };
    skim.lists();
    let named = std::mem::take(&mut skim.named);
    let mut parsed = skim.assemble();
    forms.reads(&named, &mut parsed);
    lisp_forms::judge(text, &forms.file(), &mut parsed);
    if capture_sql {
        crate::extract::sql::embedded_outside(text, super::comments(&toks), &mut parsed.facts);
    }
    Some(parsed)
}

/// Deeper nesting stays with the engine.
const MAX_DEPTH: usize = 400;

/// The forms of a file, each by the place of its first token among those that are no comments.
struct Forms<'a> {
    text: &'a str,
    toks: &'a [Token],
    sig: Vec<usize>,
    /// The place behind the form that starts at each place.
    behind: Vec<usize>,
}

/// A form that is not closed yet.
#[derive(Clone, Copy)]
enum Open {
    List(List),
    /// A mark and the number of forms that it takes in.
    Mark(usize, usize),
}

/// `(a b . c)`: where it starts, the forms in it, and how many had come at the point.
#[derive(Clone, Copy)]
struct List {
    start: usize,
    forms: usize,
    point: Option<usize>,
}

impl<'a> Forms<'a> {
    /// The byte where the brackets do not match is the error.
    fn new(text: &'a str, toks: &'a [Token]) -> Result<Self, u32> {
        let mut sig = Vec::with_capacity(toks.len());
        for (index, token) in toks.iter().enumerate() {
            if !matches!(token.kind, Tok::LineComment | Tok::BlockComment) {
                sig.push(index);
            }
        }
        let mut behind = vec![0; sig.len()];
        let mut open: Vec<Open> = Vec::new();
        let mut depth = 0;
        for (at, &index) in sig.iter().enumerate() {
            let token = &toks[index];
            let sign = &text[token.start as usize..token.end as usize];
            let mut start = at;
            let marked = matches!(open.last(), Some(Open::Mark(..)));
            match (token.kind, sign) {
                (Tok::Punct, "(") => {
                    depth += 1;
                    if depth > MAX_DEPTH {
                        return Err(token.start);
                    }
                    open.push(Open::List(List {
                        start: at,
                        forms: 0,
                        point: None,
                    }));
                    continue;
                }
                (Tok::Punct, ")") => match open.pop() {
                    Some(Open::List(list)) if list.point != Some(list.forms) => {
                        depth -= 1;
                        start = list.start;
                    }
                    _ => return Err(token.start),
                },
                (Tok::Punct, "#+" | "#-") => {
                    open.push(Open::Mark(at, 2));
                    continue;
                }
                (Tok::Regex, ".") => {
                    // One form follows it, and one or more stand in front.
                    match open.last_mut() {
                        Some(Open::List(list)) if list.forms > 0 && list.point.is_none() => {
                            list.point = Some(list.forms);
                        }
                        _ => return Err(token.start),
                    }
                    behind[at] = at + 1;
                    continue;
                }
                (Tok::Punct | Tok::Regex, _) => {
                    // The grammar takes these for a name and a form of its own.
                    if marked && matches!(sign, "#s" | "#S" | "#.") {
                        super::beyond_grammar();
                    }
                    open.push(Open::Mark(at, 1));
                    continue;
                }
                _ => {}
            }
            behind[start] = at + 1;
            // The marks in front of the form end with it.
            while let Some(&Open::Mark(mark, wanted)) = open.last() {
                open.pop();
                if wanted > 1 {
                    open.push(Open::Mark(mark, wanted - 1));
                    break;
                }
                behind[mark] = at + 1;
            }
            // A condition is no form of the list yet.
            if let Some(Open::List(list)) = open.last_mut() {
                if list.point.is_some_and(|point| list.forms > point) {
                    return Err(token.start);
                }
                list.forms += 1;
            }
        }
        if open.is_empty() {
            Ok(Forms {
                text,
                toks,
                sig,
                behind,
            })
        } else {
            Err(u32::MAX)
        }
    }

    fn tok(&self, at: usize) -> Option<&'a Token> {
        self.sig.get(at).map(|&index| &self.toks[index])
    }

    fn slice(&self, token: &Token) -> &'a str {
        self.text
            .get(token.start as usize..token.end as usize)
            .unwrap_or_default()
    }

    fn written(&self, at: usize) -> &'a str {
        self.tok(at).map_or("", |token| self.slice(token))
    }

    fn kind(&self, at: usize) -> Option<Tok> {
        self.tok(at).map(|token| token.kind)
    }

    fn byte_of(&self, at: usize) -> usize {
        self.tok(at)
            .map_or(self.text.len(), |token| token.start as usize)
    }

    fn line_of(&self, at: usize) -> u32 {
        self.tok(at).map_or(0, |token| token.line)
    }

    /// Where the form ends in the text.
    fn end_of(&self, at: usize) -> usize {
        self.tok(self.behind[at] - 1)
            .map_or(self.text.len(), |token| token.end as usize)
    }

    fn is_open(&self, at: usize) -> bool {
        self.kind(at) == Some(Tok::Punct) && self.written(at) == "("
    }

    /// A symbol without a package in front of it; `nil` and `cl` have kinds of their own.
    fn is_plain(&self, at: usize) -> bool {
        let word = self.written(at);
        self.kind(at) == Some(Tok::Word) && !word.contains(':') && word != "nil" && word != "cl"
    }

    fn is_keyword(&self, at: usize, word: &str) -> bool {
        self.kind(at) == Some(Tok::Rune) && self.written(at).eq_ignore_ascii_case(word)
    }

    /// The places of the parts of a list as they are written, marks and conditions included.
    fn inside(&self, list: usize) -> Vec<usize> {
        let end = self.behind[list] - 1;
        let mut found = Vec::new();
        let mut at = list + 1;
        while at < end {
            if self.kind(at) != Some(Tok::Regex) || self.written(at) != "." {
                found.push(at);
            }
            at = self.behind[at];
        }
        found
    }

    /// The form behind reader conditions and marks that say nothing about it.
    fn meant(&self, mut at: usize) -> usize {
        loop {
            match self.kind(at) {
                Some(Tok::Regex) => at += 1,
                Some(Tok::Punct) if matches!(self.written(at), "#+" | "#-") => {
                    at = self.behind[at + 1];
                }
                _ => return at,
            }
        }
    }

    fn place(&self, at: usize) -> Place<'_, 'a> {
        Place {
            forms: self,
            at: self.meant(at),
        }
    }

    /// The forms of the file.
    fn file(&self) -> Vec<Place<'_, 'a>> {
        let mut found = Vec::new();
        let mut at = 0;
        while at < self.sig.len() {
            found.push(self.place(at));
            at = self.behind[at];
        }
        // `#+#.(sb-ext:find 'threads)` runs while the file is read, wherever it stands.
        for at in 0..self.sig.len() {
            let conditional =
                self.kind(at) == Some(Tok::Punct) && matches!(self.written(at), "#+" | "#-");
            if conditional && self.kind(at + 1) == Some(Tok::Regex) && self.written(at + 1) == "#."
            {
                found.push(self.place(at + 2));
            }
        }
        found
    }

    /// No comment stands between two tokens that follow each other.
    fn adjoins(&self, at: usize) -> bool {
        match (self.sig.get(at), self.sig.get(at + 1)) {
            (Some(first), Some(second)) => first + 1 == *second,
            _ => false,
        }
    }
}

/// A form for the walk of `lisp_forms`.
#[derive(Clone, Copy)]
struct Place<'r, 'a> {
    forms: &'r Forms<'a>,
    at: usize,
}

impl<'a> Form<'a> for Place<'_, 'a> {
    fn shape(self) -> Shape {
        match self.forms.kind(self.at) {
            Some(Tok::Word) if self.written() != "nil" => Shape::Symbol,
            Some(Tok::Punct) => match self.written() {
                "(" => Shape::List,
                "'" => Shape::Quote,
                "#'" => Shape::Function,
                "`" | "," | ",@" | ",." => Shape::Other,
                _ => Shape::Atom,
            },
            _ => Shape::Atom,
        }
    }

    fn written(self) -> &'a str {
        self.forms.written(self.at)
    }

    fn name(self) -> Option<Named<'a>> {
        let word = self.written();
        if self.shape() != Shape::Symbol || word == "cl" {
            return None;
        }
        let byte = self.forms.byte_of(self.at);
        let (package, name) = split_package(word);
        Some(Named {
            package,
            name,
            byte: byte + word.len() - name.len(),
        })
    }

    fn parts(self) -> Vec<Self> {
        let forms = self.forms;
        match self.shape() {
            Shape::List => {
                let inside = forms.inside(self.at);
                inside.into_iter().map(|at| forms.place(at)).collect()
            }
            Shape::Quote | Shape::Function | Shape::Other => vec![forms.place(self.at + 1)],
            Shape::Symbol | Shape::Atom => Vec::new(),
        }
    }

    fn header(self) -> Option<Header<Self>> {
        let word = self.forms.written(self.at + 1);
        let keyword = defines(word)?;
        let mut parts = self.parts();
        parts.remove(0);
        let named = keyword != "lambda";
        let name = parts.first().copied().filter(|_| named);
        let from = usize::from(named);
        // Qualifiers stand between the name and the parameters.
        let first = parts
            .iter()
            .skip(from)
            .position(|part| !matches!(part.shape(), Shape::Symbol | Shape::Atom) || is_nil(*part));
        let unquoted = name.is_some_and(|name| name.shape() == Shape::Other);
        let at = first.map(|at| at + from).filter(|&at| {
            matches!(parts[at].shape(), Shape::List | Shape::Other) || is_nil(parts[at])
        });
        if at.is_none() && !unquoted {
            return None;
        }
        Some(Header {
            generic: name.filter(|_| keyword == "defgeneric"),
            lambda_list: at.map(|at| parts[at]),
            body: parts.split_off(at.map_or(from, |at| at + 1)),
        })
    }
}

fn is_nil(place: Place) -> bool {
    place.written().eq_ignore_ascii_case("nil")
}

fn is_digit_or_sign(ch: char) -> bool {
    ch.is_ascii_digit() || matches!(ch, '+' | '-')
}

/// `package` and `name` of `package:name` and `package::name`.
fn split_package(word: &str) -> (Option<&str>, &str) {
    match word.split_once(':') {
        Some((package, name)) => (Some(package), name.strip_prefix(':').unwrap_or(name)),
        None => (None, word),
    }
}

/// The operator without the package of the language.
fn operator(word: &str) -> String {
    let (package, name) = split_package(word);
    let own = package.is_none_or(|package| {
        ["cl", "common-lisp"]
            .iter()
            .any(|own| package.eq_ignore_ascii_case(own))
    });
    let known = if own { name } else { word };
    known.to_ascii_lowercase()
}

/// Operators that have a name, parameters and a body.
fn defines(word: &str) -> Option<&'static str> {
    let word = operator(word);
    ["defun", "defmacro", "defgeneric", "defmethod", "lambda"]
        .into_iter()
        .find(|known| *known == word)
}

struct RawDef<'a> {
    start: usize,
    end: usize,
    name: &'a str,
    kind: SymKind,
    line: u32,
    /// The place in front of which the comments stand that describe it.
    above: usize,
}

struct RawRef<'a> {
    kind: RefKind,
    name: &'a str,
    qualifier: Option<&'a str>,
    byte: usize,
    line: u32,
}

struct Skim<'r, 'a> {
    path: &'a str,
    hooks: &'a Hooks,
    forms: &'r Forms<'a>,
    defs: Vec<RawDef<'a>>,
    refs: Vec<RawRef<'a>>,
    /// Places of parents, which are no calls.
    inherited: FastSet<usize>,
    /// Places of names and qualifiers behind `defun`, which read nothing.
    named: FastSet<usize>,
    imports: Vec<Import>,
    /// Name of a variable of the environment and the list that reads it.
    envs: Vec<(&'a str, usize)>,
    package: Option<&'a str>,
}

// ---- lists ----

impl<'a> Skim<'_, 'a> {
    fn lists(&mut self) {
        for at in 0..self.forms.sig.len() {
            match self.forms.kind(at) {
                Some(Tok::Punct) => match self.forms.written(at) {
                    "(" => self.list(at),
                    "#c" | "#C" => self.complex(at),
                    // The grammar reads `S` and a list, or a number and a list.
                    "#s" | "#S" => super::beyond_grammar_at(self.forms.byte_of(at) + 1),
                    mark if mark.len() > 1 && mark[1..].bytes().all(|b| b.is_ascii_digit()) => {
                        super::beyond_grammar();
                    }
                    _ => {}
                },
                // `#.name` is `.name` for the grammar, and any other form stands beside the mark.
                Some(Tok::Regex) if self.forms.written(at) == "#." => {
                    if self.forms.kind(at + 1) == Some(Tok::Word) {
                        super::beyond_grammar_at(self.forms.byte_of(at + 1));
                    } else if !self.forms.is_open(at + 1) {
                        super::beyond_grammar();
                    }
                }
                _ => {}
            }
        }
    }

    /// `#C(1 2)`
    fn complex(&self, at: usize) {
        let parts = self.forms.inside(at + 1);
        let numbers = parts.iter().filter(|part| {
            self.forms.kind(**part) == Some(Tok::Number)
                && self.forms.written(**part).starts_with(is_digit_or_sign)
        });
        if parts.len() != 2 || numbers.count() != 2 {
            super::beyond_grammar();
        }
    }

    /// What a list defines, loads or calls by the query of the grammar.
    fn list(&mut self, at: usize) {
        let forms = self.forms;
        let parts = forms.inside(at);
        let Some(&head) = parts.first() else { return };
        let word = forms.written(head);
        if forms.is_keyword(head, ":file") {
            if let Some(&file) = parts
                .get(1)
                .filter(|&&file| forms.kind(file) == Some(Tok::Str))
            {
                self.import(at, forms.written(file), None);
                self.uncommented(at, &parts, 2);
            }
            return;
        }
        if forms.kind(head) == Some(Tok::Number)
            && word.trim_start_matches(['+', '-']).starts_with('.')
        {
            // `(.5 1)` calls `.5` for the grammar.
            super::beyond_grammar_at(forms.byte_of(head));
        }
        if forms.kind(head) != Some(Tok::Word) || matches!(word, "nil" | "cl") {
            return;
        }
        let name = operator(word);
        match name.as_str() {
            "loop" => super::beyond_grammar(),
            "defun" | "defmacro" | "defgeneric" | "defmethod" | "lambda" => {
                self.definition(at, &name, &parts);
                return;
            }
            "defclass" | "define-condition" => self.class(at, &parts),
            "defstruct" => self.structure(at, &parts),
            "defvar" | "defparameter" | "defconstant" => {
                if let Some(&name) = parts.get(1).filter(|&&name| forms.is_plain(name)) {
                    self.define(at, forms.written(name), SymKind::Var);
                }
            }
            "in-package" => self.enter(&parts),
            "defpackage" | "uiop:define-package" => self.uses(&parts),
            _ => {}
        }
        let known = matches!(
            name.as_str(),
            "defclass"
                | "define-condition"
                | "defstruct"
                | "defvar"
                | "defparameter"
                | "defconstant"
                | "in-package"
                | "defpackage"
                | "uiop:define-package"
        );
        if known {
            self.uncommented(at, &parts, 4);
            if word.len() != name.len() {
                // `cl:defclass`
                super::beyond_grammar();
            }
        }
        self.call(head, &parts);
        self.environment(at, word, &parts);
    }

    /// The query finds nothing behind a comment.
    fn uncommented(&self, at: usize, parts: &[usize], count: usize) {
        let forms = self.forms;
        let gap = |part: &usize| *part > at && !forms.adjoins(part - 1);
        if parts.iter().take(count).any(gap) {
            super::beyond_grammar();
        }
    }

    fn call(&mut self, head: usize, parts: &[usize]) {
        let forms = self.forms;
        let (package, name) = split_package(forms.written(head));
        // `(rows :initarg :rows)` is a slot, `(cl:car x)` has no package for the query.
        let slot = package.is_none()
            && parts.get(1).is_some_and(|&next| {
                [
                    ":initarg",
                    ":initform",
                    ":accessor",
                    ":reader",
                    ":writer",
                    ":allocation",
                    ":documentation",
                ]
                .iter()
                .any(|word| forms.is_keyword(next, word))
            });
        if slot || package == Some("cl") || self.inherited.contains(&head) {
            return;
        }
        let word = forms.written(head);
        self.refs.push(RawRef {
            kind: RefKind::Call,
            name,
            qualifier: package,
            byte: forms.byte_of(head) + word.len() - name.len(),
            line: forms.line_of(head),
        });
    }

    fn define(&mut self, at: usize, name: &'a str, kind: SymKind) {
        self.defs.push(RawDef {
            start: self.forms.byte_of(at),
            end: self.forms.end_of(at),
            name,
            kind,
            line: self.forms.line_of(at),
            above: self.above(at),
        });
    }

    /// The first token of what holds nothing but this form on its line: `` `(defun ..) ``.
    fn above(&self, mut at: usize) -> usize {
        let forms = self.forms;
        let line = forms.line_of(at);
        let mut end = forms.behind[at];
        while at > 0 && forms.adjoins(at - 1) && forms.line_of(at - 1) == line {
            let before = forms.written(at - 1);
            let mark = matches!(before, "'" | "`" | "," | ",@" | "#'" | "#");
            let list =
                forms.is_open(at - 1) && forms.behind[at - 1] == end + 1 && forms.adjoins(end - 1);
            if forms.kind(at - 1) != Some(Tok::Punct) || !(mark || list) {
                break;
            }
            at -= 1;
            end += usize::from(list);
        }
        at
    }

    /// `(defun name (x) ..)`, `(defmethod (setf name) :after (value row) ..)`, `(lambda (x) ..)`
    fn definition(&mut self, at: usize, keyword: &str, parts: &[usize]) {
        let forms = self.forms;
        let written = forms.written(parts[0]);
        self.named.insert(parts[0]);
        let is_list = |at: usize| forms.is_open(at);
        let unquoted = |at: usize| forms.kind(at) == Some(Tok::Punct) && forms.written(at) == ",";
        // The one shape that the grammar knows.
        let name = parts.get(1).copied();
        let from = if keyword == "lambda" { 1 } else { 2 };
        let spliced = name.is_some_and(|name| matches!(forms.written(name), "," | ",@"));
        let next = parts.get(from).copied();
        let qualifier = keyword != "lambda"
            && next.is_some_and(|at| match forms.kind(at) {
                Some(Tok::Word) => forms.is_plain(at),
                Some(Tok::Rune) => !forms.text[..forms.byte_of(at)].ends_with('#'),
                Some(Tok::Number) => true,
                _ => false,
            });
        let list = if qualifier {
            parts.get(from + 1).copied()
        } else {
            next
        };
        let fits =
            keyword != "lambda" && spliced || list.is_some_and(|at| is_list(at) || unquoted(at));
        let conditional = name.is_some_and(|name| matches!(forms.written(name), "#+" | "#-"));
        if written != keyword || !fits || conditional {
            super::beyond_grammar();
        }
        if forms.place(at).header().is_none() {
            return;
        }
        let Some(name) = name.filter(|_| keyword != "lambda") else {
            return;
        };
        // `(defun package:name ..)` names a part of the package for the reads.
        if !forms.written(name).contains(':') {
            self.named.insert(name);
        }
        if let Some(qualifier) = next.filter(|_| qualifier && !spliced) {
            self.named.insert(qualifier);
        }
        let kind = if keyword == "defmacro" {
            SymKind::Macro
        } else {
            SymKind::Fn
        };
        if forms.kind(name) == Some(Tok::Word) && forms.written(name) != "nil" {
            self.define(at, forms.written(name), kind);
        } else if is_list(name) && keyword != "defmacro" {
            // `(setf name)`
            let inner = forms.inside(name);
            if let [setf, name_of, ..] = inner.as_slice()
                && forms.written(*setf).eq_ignore_ascii_case("setf")
                && forms.is_plain(*name_of)
            {
                let text = forms.text;
                let whole = &text[forms.byte_of(name)..forms.end_of(name)];
                self.define(at, whole, kind);
            }
        }
    }

    /// `(defclass row (base) ((size :accessor row-size)))`
    fn class(&mut self, at: usize, parts: &[usize]) {
        let forms = self.forms;
        let Some(&name) = parts.get(1).filter(|&&name| forms.is_plain(name)) else {
            return;
        };
        self.define(at, forms.written(name), SymKind::Class);
        let Some(&parents) = parts.get(2).filter(|&&list| forms.is_open(list)) else {
            return;
        };
        for parent in forms.inside(parents) {
            if forms.is_plain(parent) {
                self.inherited.insert(parent);
                self.refs.push(RawRef {
                    kind: RefKind::Inherit,
                    name: forms.written(parent),
                    qualifier: None,
                    byte: forms.byte_of(parent),
                    line: forms.line_of(parent),
                });
            }
        }
        let Some(&slots) = parts.get(3).filter(|&&list| forms.is_open(list)) else {
            return;
        };
        for slot in forms.inside(slots) {
            if !forms.is_open(slot) {
                continue;
            }
            let options = forms.inside(slot);
            self.uncommented(slot, &options, options.len());
            // The last function of a slot counts, as for the query.
            let function = options.windows(2).rev().find(|pair| {
                (forms.is_keyword(pair[0], ":accessor") || forms.is_keyword(pair[0], ":reader"))
                    && forms.is_plain(pair[1])
            });
            if let Some(pair) = function {
                self.define(slot, forms.written(pair[1]), SymKind::Method);
            }
        }
    }

    /// `(defstruct row a b)`, `(defstruct (row (:include base)) a)`
    fn structure(&mut self, at: usize, parts: &[usize]) {
        let forms = self.forms;
        let Some(&second) = parts.get(1) else { return };
        let name = if forms.is_open(second) {
            forms.inside(second).first().copied()
        } else {
            Some(second)
        };
        if let Some(name) = name.filter(|&name| forms.is_plain(name)) {
            self.define(at, forms.written(name), SymKind::Struct);
        }
    }

    /// `(in-package :rows)`; the first one names the package of the file.
    fn enter(&mut self, parts: &[usize]) {
        let forms = self.forms;
        let known = parts.get(1).filter(|&&name| {
            forms.is_plain(name) || matches!(forms.kind(name), Some(Tok::Rune | Tok::Str))
        });
        if let (Some(&name), None) = (known, self.package) {
            self.package = Some(forms.written(name));
        }
    }

    /// `(:use :cl :util)` in `(defpackage :rows ..)`
    fn uses(&mut self, parts: &[usize]) {
        let forms = self.forms;
        let Some(&package) = parts.get(1).filter(|&&name| {
            forms.is_plain(name) || matches!(forms.kind(name), Some(Tok::Rune | Tok::Str))
        }) else {
            return;
        };
        for &option in parts
            .iter()
            .skip(2)
            .filter(|&&option| forms.is_open(option))
        {
            let used = forms.inside(option);
            if !used
                .first()
                .is_some_and(|&word| forms.is_keyword(word, ":use"))
            {
                continue;
            }
            self.uncommented(option, &used, 1);
            for &name in used.iter().skip(1) {
                if forms.kind(name) == Some(Tok::Rune) {
                    let path = forms.written(name).trim_start_matches(':');
                    self.import(name, path, Some(forms.written(package)));
                }
            }
        }
    }

    fn import(&mut self, at: usize, path: &str, alias: Option<&str>) {
        self.imports.push(Import {
            spec: engine::unquote(path).into(),
            alias: alias.map(Name::from),
            line: self.forms.line_of(at),
            ..Import::default()
        });
    }

    /// `(uiop:getenv "HOME")`
    fn environment(&mut self, at: usize, word: &str, parts: &[usize]) {
        let forms = self.forms;
        let (package, name) = split_package(word);
        let system = package.is_some_and(|package| {
            ["uiop", "sb-ext", "sb-posix"]
                .iter()
                .any(|known| package.eq_ignore_ascii_case(known))
        });
        let reads = ["getenv", "posix-getenv"]
            .iter()
            .any(|known| name.eq_ignore_ascii_case(known));
        if system
            && reads
            && let Some(&variable) = parts.get(1)
            && forms.kind(variable) == Some(Tok::Str)
        {
            self.envs.push((forms.written(variable), at));
        }
    }
}

// ---- facts ----

impl<'a> Forms<'a> {
    /// Adds the reads of variables and constants, which take the spelling of their declaration.
    fn reads(&self, named: &FastSet<usize>, parsed: &mut Parsed) {
        let spellings: FastMap<String, String> = parsed
            .facts
            .symbols
            .iter()
            .filter(|symbol| matches!(symbol.kind(), SymKind::Var | SymKind::Const))
            .map(|symbol| (symbol.name.to_ascii_lowercase(), symbol.name.to_string()))
            .collect();
        let mut reader = Reader::new(&parsed.spans, &parsed.facts);
        for at in 0..self.sig.len() {
            let word = self.written(at);
            let quoted = at
                .checked_sub(1)
                .is_some_and(|before| matches!(self.written(before), "'" | "#'"));
            if self.kind(at) != Some(Tok::Word)
                || quoted && !word.contains(':')
                || matches!(word, "nil" | "cl")
                || named.contains(&at)
            {
                continue;
            }
            let (package, name) = split_package(word);
            let start = (self.byte_of(at) + word.len() - name.len()) as u32;
            let spelled = spellings
                .get(&name.to_ascii_lowercase())
                .map_or(name, String::as_str);
            if !reader.matters(spelled) {
                continue;
            }
            match package {
                Some("cl") => {}
                Some(package) => {
                    reader.member(package, spelled, start, self.line_of(at));
                }
                None => reader.note(Role::Read, start, spelled, self.line_of(at)),
            }
        }
        let found = reader.finish(false);
        found.apply(&mut parsed.facts);
    }

    /// The comments directly above a definition, as the engine takes them. A comment up to the end
    /// of its line reaches into the next one for the grammar.
    fn doc(&self, def: &RawDef, line_at: impl Fn(usize) -> u32) -> String {
        let mut expected = self.line_of(def.above);
        let mut lines: Vec<String> = Vec::new();
        for token in self.toks[..self.sig[def.above]].iter().rev() {
            let (start, end) = (token.start as usize, token.end as usize);
            let end_line = match token.kind {
                Tok::LineComment => token.line + u32::from(end < self.text.len()),
                Tok::BlockComment => line_at(end - 1),
                // `(a . (defun ..))`
                Tok::Regex if self.slice(token) == "." => continue,
                _ => break,
            };
            if end_line + 1 < expected {
                break;
            }
            let comment = self.slice(token);
            let shebang = start == 0 && comment.starts_with("#!");
            if !shebang && !engine::trails_code(self.text.as_bytes(), start, end_line, expected) {
                lines.push(super::strip_comment(comment));
            }
            expected = token.line;
        }
        lines.reverse();
        facts::first_sentence(&lines.join(" "))
    }

    /// The comments that open the file.
    fn file_doc(&self) -> String {
        let lines: Vec<String> = self
            .toks
            .iter()
            .take_while(|token| matches!(token.kind, Tok::LineComment | Tok::BlockComment))
            .map(|token| self.slice(token))
            .filter(|comment| !comment.starts_with("#!"))
            .map(super::strip_comment)
            .collect();
        facts::clip_space(&lines.join(" "), 400)
    }

    fn header(&self, def: &RawDef) -> String {
        let whole = self.text.get(def.start..def.end).unwrap_or_default();
        let raw = whole.split(['{', '\n']).next().unwrap_or_default();
        let written = engine::tidy_brackets(&facts::normalize_space(raw));
        let written = written
            .trim_end_matches(|ch: char| ch == '{' || ch == ';' || ch.is_whitespace())
            .trim_end_matches(" =");
        facts::clip(&engine::compact_parameters(written, def.name, 160), 160)
    }
}

impl Skim<'_, '_> {
    fn assemble(mut self) -> Parsed {
        self.defs
            .sort_by_key(|def| (def.start, std::cmp::Reverse(def.end)));
        let text = self.forms.text;
        let mut line_starts: Vec<usize> = vec![0];
        line_starts.extend(memchr::memchr_iter(b'\n', text.as_bytes()).map(|at| at + 1));
        let line_at = |byte: usize| line_starts.partition_point(|&start| start <= byte) as u32;
        let spans: Vec<(usize, usize)> = self.defs.iter().map(|def| (def.start, def.end)).collect();
        let package = self.package.map(|name| engine::unquote(name).to_owned());
        let context = FileContext {
            path: self.path,
            package: package.as_deref(),
        };
        let mut symbols: Vec<Symbol> = Vec::with_capacity(self.defs.len());
        let mut around: Vec<usize> = Vec::new();
        for (index, def) in self.defs.iter().enumerate() {
            while around.last().is_some_and(|&top| spans[top].1 <= def.start) {
                around.pop();
            }
            let parent = around.last().copied();
            around.push(index);
            let class = parent.filter(|&at| symbols[at].kind().is_type());
            let kind = if def.kind == SymKind::Fn && class.is_some() {
                SymKind::Method
            } else {
                def.kind
            };
            let owner = class
                .filter(|_| kind == SymKind::Method)
                .map_or_else(String::new, |at| symbols[at].name.to_string());
            let definition = Definition {
                node_kind: "",
                kind,
                name: def.name,
                text: text.get(def.start..def.end).unwrap_or_default(),
                decorations: "",
                test_declaration: false,
                inherited: 0,
                parent: parent.map(|at| (symbols[at].kind(), symbols[at].exported)),
                in_trait_impl: false,
                export_wrapper: false,
            };
            let exported = (self.hooks.exported)(&definition);
            let flags = (self.hooks.flags)(&definition, &context);
            symbols.push(Symbol {
                kind: Some(kind),
                name: def.name.into(),
                parent: parent.and_then(|at| u32::try_from(at).ok()),
                owner: owner.into(),
                line: def.line,
                end_line: line_at(def.end.saturating_sub(1).max(def.start)),
                signature: self.forms.header(def).into(),
                doc: self.forms.doc(def, line_at).into(),
                exported,
                flags,
                ..Symbol::default()
            });
        }
        let scope_of = |byte: usize| -> Option<u32> {
            let mut candidate = spans
                .partition_point(|&(start, _)| start <= byte)
                .checked_sub(1)?;
            while byte >= spans[candidate].1 {
                candidate = symbols[candidate].parent? as usize;
            }
            u32::try_from(candidate).ok()
        };
        let functions: FastSet<&str> = symbols
            .iter()
            .filter(|symbol| symbol.kind() == SymKind::Fn)
            .map(|symbol| symbol.name.as_str())
            .collect();
        let mut refs: Vec<Ref> = Vec::with_capacity(self.refs.len());
        for raw in &self.refs {
            let known = raw.qualifier.is_none() && (self.hooks.builtin)(raw.name);
            if known && !functions.contains(raw.name) {
                continue;
            }
            refs.push(Ref {
                kind: raw.kind,
                name: raw.name.into(),
                qualifier: raw.qualifier.map(Name::from),
                scope: scope_of(raw.byte),
                line: raw.line,
                byte: u32::try_from(raw.byte).unwrap_or(NO_BYTE),
                arity: if raw.kind == RefKind::Inherit {
                    0
                } else {
                    NO_ARITY
                },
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
        let mut envs: Vec<EnvRead> = self
            .envs
            .iter()
            .map(|&(name, at)| {
                let byte = self.forms.byte_of(at);
                EnvRead {
                    name: engine::unquote(name).to_owned(),
                    scope: scope_of(byte),
                    line: line_at(byte),
                    access: EnvAccess::Read,
                }
            })
            .filter(|read| !read.name.is_empty())
            .collect();
        envs.sort_by(|a, b| {
            (a.line, &a.name, a.scope, a.access).cmp(&(b.line, &b.name, b.scope, b.access))
        });
        let mut imports = std::mem::take(&mut self.imports);
        engine::sort_imports(&mut imports);
        Parsed {
            facts: Facts {
                doc: self.forms.file_doc(),
                package,
                symbols,
                imports,
                refs,
                envs,
                coverage: Coverage::Complete,
                ..Facts::default()
            },
            spans,
            identities: Vec::new(),
            incomplete: false,
        }
    }
}

#[cfg(all(test, feature = "lang-commonlisp"))]
mod differential_oracle {
    use super::super::support::{first_difference, mutations_agree, probe};
    use crate::domain::facts::{RefKind, SymKind};
    use crate::domain::filetype::FileType;
    use crate::extract::engine::{self, Parsed};
    use crate::extract::lang::commonlisp;
    use std::path::{Path, PathBuf};

    /// The dispatch renames `loop` for both paths.
    fn masked(source: &[u8]) -> Vec<u8> {
        commonlisp::mask(source).unwrap_or_else(|| source.to_vec())
    }

    /// The engine side of the oracle with the passes that the dispatch gives a Lisp file.
    fn engine_parsed(path: &str, source: &[u8]) -> Result<Parsed, String> {
        let (pack, language, query) =
            crate::extract::lang::lookup_for_source(FileType::Lisp, path, Some(source))
                .ok_or("no Lisp pack")?;
        let reads = crate::extract::tree_reads::hook(FileType::Lisp).ok_or("no reads of Lisp")?;
        let post_parse = [
            reads,
            crate::extract::lisp_forms::post_parse,
            crate::extract::sql::post_parse,
        ];
        Ok(engine::extract_with_post_parse(
            &language,
            query,
            &pack.hooks,
            path,
            source,
            false,
            &post_parse,
        ))
    }

    fn read(path: &str, source: &[u8]) -> Result<Option<Parsed>, String> {
        let (pack, _, _) =
            crate::extract::lang::lookup_for_source(FileType::Lisp, path, Some(source))
                .ok_or("no Lisp pack")?;
        Ok(super::extract(
            path,
            &masked(source),
            false,
            true,
            &pack.hooks,
        ))
    }

    /// Ok(true) when the reader produced identical facts, Ok(false) when it gave the file up.
    fn check(path: &str, source: &[u8]) -> Result<bool, String> {
        let Some(fast) = read(path, source)? else {
            return Ok(false);
        };
        match first_difference(&fast, &engine_parsed(path, &masked(source))?) {
            None => Ok(true),
            Some(difference) => Err(format!("{path}: {difference}")),
        }
    }

    const FIXTURES: &[(&str, &str)] = &[
        ("empty.lisp", ""),
        (
            "functions.lisp",
            ";;; Rows.\n#| All. |#\n(in-package :rows)\n;; Limits. Twice.\n(defvar *limit* 10) ; of all\n\n(defun load-rows (path &key (limit *LIMIT*) ((:size s) (size-of path)))\n  \"Loads.\"\n  (mapcar #'parse (read-rows path)) (sort rows 'less) (cl:list limit s))\n",
        ),
        (
            "classes.lisp",
            "(defclass row (base) ((id :accessor row-id :initform (next)) (n :reader row-n) x)\n  (:documentation \"x\"))\n(define-condition gone (error) ())\n(defstruct (point (:include row)) (x (init)) y)\n(make-instance 'row) (error 'gone)\n",
        ),
        (
            "generics.lisp",
            "(defgeneric size (x) (:method ((x row)) (tell x)))\n(defmethod size :after ((x table)) (log-it x))\n(defmethod (setf size) (v (x row)) v)\n(defconstant +max+ 5) (f +max+ pkg:+max+ '+max+)\n",
        ),
        (
            "macros.lisp",
            "(defmacro with-row ((r path) &body b)\n  `(let ((,r (open-row ,path))) ,@b))\n(defmacro define-row (name) `(defun ,name (x) (run x)))\n(with-row (r (path-of x)) (use r))\n#+sbcl (defun a () (sb-ext:run)) #-(or a b) (b)\n",
        ),
        (
            "forms.lisp",
            "(cond ((ready x) (go-on)) (t nil))\n(case (kind x) (:a (one)))\n(flet ((h (x) (deep x))) (h 1))\n(handler-case (run) (gone (c) (report c)))\n(do ((i 0 (next i))) ((done i)) (use i))\n(dolist (x (all)) (use x))\n",
        ),
        (
            "loops.lisp",
            "(loop for (a . b) in (rows) when (ready a) collect (parse b))\n(let ((x (f)) y) (declare (type (or a b) x)) (g x y))\n",
        ),
        (
            "atoms.lisp",
            "(f #(foo (bar 1)) #S(row :a 1) #C(1 2) #\\a #\\( #x1F |a b| 1/2 .5)\n'(a (b)) #'(lambda (x) (g x)) (a . b)\n(format t \"~a ~2,'0d~%~:[x~]\" 1) #.(h)\n",
        ),
        (
            "system.asd",
            "(defpackage #:rows (:use #:cl :util) (:export #:load))\n(asdf:defsystem \"rows\" :components ((:file \"a\") (:file \"b\")))\n(uiop:getenv \"HOME\")\n(q \"SELECT id FROM rows\") ; \"SELECT id FROM none\"\n",
        ),
        (
            "documents.lisp",
            "; a\n`(defun f () 1)\n\n\n; far\n\n\n(defclass a () ((x :accessor a-x)\n  ; b\n  (y :accessor a-y)))\n",
        ),
    ];

    const GIVEN_UP: &[(&str, &str)] = &[
        ("x.lisp", "(a"),
        ("x.lisp", "a)"),
        ("x.lisp", "(a ')"),
        ("x.lisp", "\"a"),
        ("x.lisp", "(a #+b)"),
        ("x.lisp", "#| a"),
        ("x.lisp", "#{a}"),
    ];

    #[test]
    fn fixtures_match_engine() -> Result<(), String> {
        for (path, source) in FIXTURES {
            if !check(path, source.as_bytes())? {
                return Err(format!("given up:\n{source}"));
            }
        }
        for (path, source) in GIVEN_UP {
            if check(path, source.as_bytes())? {
                return Err(format!("read:\n{source}"));
            }
        }
        Ok(())
    }

    #[test]
    fn mutations_never_differ() -> Result<(), String> {
        mutations_agree(FIXTURES, b"()'\";=<.,:-|~#`{", check)
    }

    /// Forms that the grammar rejects or reads in another way still give their facts.
    #[test]
    fn forms_beyond_the_grammar_are_read() -> Result<(), String> {
        for source in [
            "(DEFUN f (x) (g x))",
            "(cl:defun f (x) (g x))",
            "(defun f nil (g))",
            "(defun f ; name\n (x) #| a #| b |# c |# (g x))",
            "#|| a ||# (defun f () (g \"~=a\"))",
            "(defun f (x) (g \"~10:*\" #\\  x\\ y))",
            "(defun f (x) (g x '(defun)))",
            "(defun f (&aux |a b|c) (loop :for x :in y) (g '#1=(a . #1#)))",
            "(defmethod f :a :b (x) (g x))",
            "(defun f (x) ( loop for y in x collect (g y)))",
        ] {
            let parsed = read("a.lisp", source.as_bytes())?.ok_or("given up")?;
            let facts = &parsed.facts;
            let known: Vec<(SymKind, &str)> = facts
                .symbols
                .iter()
                .map(|symbol| (symbol.kind(), symbol.name.as_str()))
                .collect();
            let calls: Vec<&str> = facts
                .refs
                .iter()
                .filter(|reference| reference.kind == RefKind::Call)
                .map(|reference| reference.name.as_str())
                .collect();
            if known != [(SymKind::Fn, "f")] || calls != ["g"] {
                return Err(format!("{source}: {known:?} {calls:?}"));
            }
        }
        Ok(())
    }

    /// The elements of a vector and the parameters of a generated function are no calls.
    #[test]
    fn data_is_never_called() -> Result<(), String> {
        for source in [
            "(run #(foo (bar 1)) #S(row :a (b)))",
            "(run `(defun ,name (x y) nil))",
        ] {
            let parsed = read("a.lisp", source.as_bytes())?.ok_or("given up")?;
            let calls: Vec<&str> = parsed
                .facts
                .refs
                .iter()
                .filter(|reference| reference.kind == RefKind::Call)
                .map(|reference| reference.name.as_str())
                .collect();
            if calls != ["run"] || !check("a.lisp", source.as_bytes())? {
                return Err(format!("{source}: {calls:?}"));
            }
        }
        Ok(())
    }

    /// Hunchentoot.
    const ROOT: &str = ".cache/corpus-snapshots/82a505a41fec089cc6981b2b4aa07cb0c071d5ba558bea49fdb12ecc31476685/source/source";

    fn collect(folder: &Path, files: &mut Vec<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(folder) else {
            return;
        };
        for path in entries.flatten().map(|entry| entry.path()) {
            if path.is_dir() {
                collect(&path, files);
            } else if path
                .extension()
                .is_some_and(|extension| extension == "lisp" || extension == "asd")
            {
                files.push(path);
            }
        }
    }

    /// Every UTF-8 file is read, with the facts of the engine wherever the grammar takes it.
    #[test]
    #[ignore = "needs the local corpus snapshots; run with --ignored"]
    fn corpus_matches_engine() -> Result<(), String> {
        let mut files = Vec::new();
        collect(Path::new(ROOT), &mut files);
        if files.is_empty() {
            return Err("no Common Lisp corpus files".to_owned());
        }
        files.sort();
        let (mut identical, mut foreign) = (0, 0);
        for path in &files {
            let name = path.to_string_lossy();
            let source = std::fs::read(path).map_err(|error| error.to_string())?;
            if std::str::from_utf8(&source).is_err() {
                foreign += 1;
            } else if check(&name, &source)? {
                identical += 1;
            } else {
                return Err(format!("given up: {name}"));
            }
        }
        eprintln!("corpus identical={identical} not UTF-8={foreign}");
        Ok(())
    }

    #[test]
    #[ignore = "measures the projects under READER_PROBE_ROOT; run with --ignored"]
    fn probe_projects() {
        probe("lisp", check);
        probe("asd", check);
    }
}
