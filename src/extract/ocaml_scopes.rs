//! What a value name of an OCaml file means. The language decides it by the text alone: the last
//! binding in front of the use wins, where `open M` binds all names of `M`. `bind` notes for each
//! use which opened modules come first and which definition of the file stands behind them; the
//! resolver knows the modules of other files (`crate::resolve::ocaml`). The reader of the tokens
//! (`fast::ocaml`) and the walk over the syntax tree say what binds and what is used.

use super::constant_reads::Scopes;
use super::engine::Parsed;
use crate::domain::facts::{Coverage, NO_ARITY, Ref, RefKind, SourceIdentity, SourceIdentityKind};
use crate::domain::hash::{FastMap, FastSet};
use tree_sitter::Node;

/// What binds or uses a name, in the order in which it takes effect.
pub(super) enum Step<'t> {
    Enter,
    Leave,
    /// A parameter, a value that an expression binds, the parameter of a functor.
    Local(&'t str),
    /// A value of the file or of a module in it.
    Define(Place<'t>),
    /// `open Path`; no path stands for a module without a name.
    Open(Option<&'t str>),
    /// `include Path`, which only counts in a module that other files see.
    Include(Option<&'t str>, bool),
    /// The items up to its `Leave` belong to this module.
    Items(Place<'t>),
    /// A module whose items are known, behind them; the flag as for `include`.
    Module(Place<'t>, bool),
    /// `module M = Path`, also of a functor that is applied.
    Alias(&'t str, Option<&'t str>, bool),
    Value {
        name: &'t str,
        byte: usize,
        path: Option<&'t str>,
        called: bool,
    },
}

/// Where the symbol of a definition may start: at its statement, its binding or its name.
pub(super) struct Place<'t> {
    pub name: &'t str,
    pub starts: [usize; 3],
    pub line: u32,
}

/// What a name is bound to.
enum Target {
    /// A parameter or a value of an expression; for a module the parameter of a functor, whose type
    /// decides, no definition does.
    Local,
    /// A definition of the file by its place in the symbol table.
    Symbol(u32),
    /// A module with a body, by its place in the symbol table.
    Module(u32),
    /// `module M = Path`, also of a functor that is applied.
    Alias(String),
}

/// Adds two file-level identities. `OcamlDeclarations`, seen by other files: `V module name symbol`,
/// `M module name symbol`, `A module name reference` and `I module reference` (`include`) in the
/// order of the file, where the module is a symbol or `-` for the file, and `E environment parent
/// reference` for each `open`. `CallArguments`: `byte range base path` per use.
///
/// A reference is `from>to|base|Path.To`: the opens from one environment down to another one come
/// first, then the base, `#symbol`, `/` for a module of another file or `!` for something else.
/// Where the build chooses between definitions, all their symbols stand for one, `12,9`, with `?`
/// if a build can have none of them. A module that only some builds have has a `?` behind its
/// symbol or base.
pub(super) fn post_parse(source: &[u8], root: Node, parsed: &mut Parsed, _: bool) {
    let Ok(text) = std::str::from_utf8(source) else {
        return;
    };
    let mut walk = Walk {
        text,
        steps: Vec::new(),
        parts: Vec::new(),
        depth: 0,
        cut: false,
    };
    walk.items(root, true);
    walk.definitions(root);
    if walk.cut && parsed.facts.coverage == Coverage::Complete {
        parsed.facts.coverage = Coverage::MatchLimit;
    }
    bind(text, parsed, walk.steps, &walk.parts);
}

/// Applies the steps of a file to its facts. `parts` holds the start of each definition of several
/// names, `let rec f = .. and g = ..`, and the end of its first one.
pub(super) fn bind<'t>(
    text: &'t str,
    parsed: &mut Parsed,
    steps: Vec<Step<'t>>,
    parts: &[(usize, usize)],
) {
    part_bindings(text, parts, parsed);
    let mut names = Names::new(parsed);
    names.variants = Variants::new(text);
    names.text = text;
    for step in &steps {
        if let Step::Define(place) = step {
            names.own.extend(
                STANDARD
                    .iter()
                    .find(|name| **name == operator_text(place.name)),
            );
        }
    }
    for step in steps {
        names.step(step);
    }
    let (lines, uses) = (names.lines, names.uses);
    add_uses(text, &uses, parsed);
    let mut resolutions: Vec<String> = uses
        .iter()
        .map(|used| format!("{}\t{}", used.byte, used.reference))
        .collect();
    resolutions.sort_unstable();
    resolutions.dedup();
    let facts = &mut parsed.facts;
    let mut identities = facts
        .source_identities
        .take()
        .unwrap_or_default()
        .into_vec();
    for (kind, lines) in [
        (SourceIdentityKind::OcamlDeclarations, lines),
        (SourceIdentityKind::CallArguments, resolutions),
    ] {
        if !lines.is_empty() {
            identities.push(SourceIdentity {
                kind,
                index: 0,
                identity: lines.join("\n"),
            });
        }
    }
    identities.sort_by_key(|identity| (identity.kind, identity.index));
    if !identities.is_empty() {
        facts.source_identities = Some(identities.into_boxed_slice());
    }
}

/// `let rec f x = .. and g y = ..`: the node of the definition ends behind `g`, the function `f`
/// in front of `and`, so `g` stands beside `f`.
fn part_bindings(text: &str, parts: &[(usize, usize)], parsed: &mut Parsed) {
    if parts.is_empty() {
        return;
    }
    let firsts: FastMap<usize, usize> = parts.iter().copied().collect();
    let mut shortened: FastSet<u32> = FastSet::default();
    for (at, span) in parsed.spans.iter_mut().enumerate() {
        if let Some(&end) = firsts.get(&span.0)
            && end < span.1
        {
            let gone = text
                .get(end..span.1)
                .map_or(0, |rest| rest.matches('\n').count());
            span.1 = end;
            let symbol = &mut parsed.facts.symbols[at];
            symbol.end_line = symbol.end_line.saturating_sub(gone as u32).max(symbol.line);
            shortened.insert(at as u32);
        }
    }
    // The further names of `and first, second = 1, 2` have no span: they stand with the first.
    let placed = parsed.spans.len();
    let (known, further) = parsed
        .facts
        .symbols
        .split_at(placed.min(parsed.facts.symbols.len()));
    let first_of: Vec<Option<usize>> = further
        .iter()
        .map(|symbol| {
            known.iter().position(|first| {
                first.parent == symbol.parent && first.signature == symbol.signature
            })
        })
        .collect();
    for at in 0..known.len() {
        while let Some(parent) = parsed.facts.symbols[at].parent
            && shortened.contains(&parent)
            && parsed.spans[at].0 >= parsed.spans[parent as usize].1
        {
            parsed.facts.symbols[at].parent = parsed.facts.symbols[parent as usize].parent;
        }
    }
    for (index, first) in first_of.into_iter().enumerate() {
        if let Some(first) = first {
            parsed.facts.symbols[placed + index].parent = parsed.facts.symbols[first].parent;
        }
    }
}

/// Adds the uses that no grammar query captures, `{ run = go }` and `[ go ]`, and gives each one
/// the module path in front of it.
fn add_uses(text: &str, uses: &[Use], parsed: &mut Parsed) {
    let known: FastSet<u32> = parsed
        .facts
        .refs
        .iter()
        .filter(|reference| matches!(reference.kind, RefKind::Call | RefKind::Value))
        .map(|reference| reference.byte)
        .collect();
    let mut line_starts = vec![0usize];
    line_starts.extend(text.match_indices('\n').map(|(at, _)| at + 1));
    let scopes = Scopes::new(&parsed.spans);
    let mut added = false;
    for used in uses {
        if known.contains(&used.byte) || used.reference.starts_with("0>0|!") {
            continue;
        }
        let byte = used.byte as usize;
        let scope = scopes.at(byte);
        added = true;
        parsed.facts.refs.push(Ref {
            kind: if used.called {
                RefKind::Call
            } else {
                RefKind::Value
            },
            name: used.name.into(),
            qualifier: (!used.path.is_empty()).then(|| used.path.into()),
            scope,
            line: line_starts.partition_point(|&start| start <= byte) as u32,
            byte: used.byte,
            arity: NO_ARITY,
        });
    }
    if added {
        parsed.facts.refs.sort_by(|a, b| {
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
}

struct Use<'t> {
    byte: u32,
    name: &'t str,
    path: &'t str,
    called: bool,
    reference: String,
}

/// Operators that every file has. They count only if the file or an opened module defines them.
const STANDARD: [&str; 38] = [
    "+", "-", "*", "/", "=", "<", ">", "<=", ">=", "<>", "==", "!=", "&&", "||", "@", "^", "|>",
    "@@", "::", ":=", "<-", ",", "+.", "-.", "*.", "/.", "**", "~-", "~-.", "!", "mod", "land",
    "lor", "lxor", "lsl", "lsr", "asr", "or",
];

/// The parts of a file that the build chooses between: `[@@@ifge 4.13] .. [@@@else_] ..
/// [@@@endif]`, also with `[%%if ..]`.
#[derive(Default)]
struct Variants {
    /// In the order of their start.
    parts: Vec<Part>,
    /// Per choice the number of branches and whether one of them always holds.
    choices: Vec<(usize, bool)>,
}

struct Part {
    start: usize,
    end: usize,
    choice: usize,
    branch: usize,
    /// The part around this one.
    around: Option<usize>,
}

impl Variants {
    fn new(text: &str) -> Self {
        let mut variants = Self::default();
        if !text.contains("[@@@") && !text.contains("[%%") {
            return variants;
        }
        let part = |(choice, branch, start), end| Part {
            start,
            end,
            choice,
            branch,
            around: None,
        };
        let mut open: Vec<(usize, usize, usize)> = Vec::new();
        for at in brackets(text) {
            let rest = &text[at + 1..];
            let Some(rest) = rest.strip_prefix("@@@").or(rest.strip_prefix("%%")) else {
                continue;
            };
            let word = rest.trim_start();
            if word.starts_with("if") {
                open.push((variants.choices.len(), 0, at));
                variants.choices.push((1, false));
            } else if word.starts_with("el") {
                let Some(last) = open.last_mut() else {
                    continue;
                };
                variants.parts.push(part(*last, at));
                *last = (last.0, last.1 + 1, at);
                let known = &mut variants.choices[last.0];
                known.0 += 1;
                known.1 |= word.starts_with("else") && !word.starts_with("elseif");
            } else if word.starts_with("endif")
                && let Some(last) = open.pop()
            {
                variants.parts.push(part(last, at));
            }
        }
        let parts = &mut variants.parts;
        parts.sort_by_key(|part| part.start);
        let mut around: Vec<usize> = Vec::new();
        for index in 0..parts.len() {
            while around
                .last()
                .is_some_and(|&last| parts[last].end <= parts[index].start)
            {
                around.pop();
            }
            parts[index].around = around.last().copied();
            around.push(index);
        }
        variants
    }

    /// The choices around a place, each with its branch, the innermost first.
    fn around(&self, at: usize) -> impl Iterator<Item = (usize, usize)> + '_ {
        let mut next = self
            .parts
            .partition_point(|part| part.start <= at)
            .checked_sub(1);
        std::iter::from_fn(move || {
            while let Some(index) = next {
                let part = &self.parts[index];
                next = part.around;
                if at < part.end {
                    return Some((part.choice, part.branch));
                }
            }
            None
        })
    }

    /// Whether no build has both places.
    fn exclude(&self, one: usize, other: usize) -> bool {
        self.around(one).any(|(choice, branch)| {
            self.around(other)
                .any(|(same, next)| same == choice && next != branch)
        })
    }

    /// The choices around a definition that leave it open at another place, the innermost first.
    fn open(&self, definition: usize, at: usize) -> Vec<(usize, usize)> {
        self.around(definition)
            .filter(|part| !self.around(at).any(|other| other == *part))
            .collect()
    }
}

/// The places of `[` outside of comments and texts.
fn brackets(text: &str) -> Vec<usize> {
    let bytes = text.as_bytes();
    let byte = |at: usize| bytes.get(at).copied().unwrap_or_default();
    let mut found = Vec::new();
    let (mut at, mut comments) = (0, 0_usize);
    while at < bytes.len() {
        at = match bytes[at] {
            // `(*)` is an operator.
            b'(' if byte(at + 1) == b'*' && byte(at + 2) != b')' => {
                comments += 1;
                at + 2
            }
            b'*' if comments > 0 && byte(at + 1) == b')' => {
                comments -= 1;
                at + 2
            }
            b'"' => {
                let mut end = at + 1;
                while end < bytes.len() && bytes[end] != b'"' {
                    end += 1 + usize::from(bytes[end] == b'\\');
                }
                end + 1
            }
            // `'"'` and `'\\''`; `'a` is a type.
            b'\'' if byte(at + 1) == b'\\' => at + 3,
            b'\'' if byte(at + 2) == b'\'' => at + 3,
            // `{|text|}` and `{sql|text|sql}`
            b'{' => {
                let name = bytes[at + 1..]
                    .iter()
                    .take_while(|byte| byte.is_ascii_lowercase() || **byte == b'_')
                    .count();
                let open = at + 1 + name;
                if byte(open) == b'|' {
                    let close = format!("|{}}}", &text[at + 1..open]);
                    let end = text[open + 1..].find(&close);
                    end.map_or(text.len(), |end| open + 1 + end + close.len())
                } else {
                    at + 1
                }
            }
            b'[' if comments == 0 => {
                found.push(at);
                at + 1
            }
            _ => at + 1,
        };
    }
    found
}

/// Definitions of one name that a use can mean at most; behind them it is unknown.
const MOST_VARIANTS: usize = 8;

/// `from>to|base?|path`: the build may have something else than this module.
fn unsure(reference: &str) -> String {
    match reference.rsplit_once('|') {
        Some((front, path)) if !front.ends_with(['!', '?']) => format!("{front}?|{path}"),
        _ => reference.to_owned(),
    }
}

/// The place of what is bound outside of definitions.
const NOWHERE: usize = usize::MAX;

/// What was known in front of a scope.
struct Around {
    bound: usize,
    environment: u32,
    owner: Option<u32>,
    within: usize,
    opened: bool,
    /// The scope is one of an expression, not of the items of a module.
    expression: bool,
}

/// The names that are known at a place of the file.
struct Names<'t> {
    /// Definitions by the byte they start at and their name.
    places: FastMap<(usize, String), u32>,
    /// Names that `declared_names` adds, as in `let first, second = 1, 2`, by line: they have no
    /// span.
    named: FastMap<(u32, String), u32>,
    /// Operators of the language that the file defines. Those of other files count only where an
    /// expression opens a module: every sum behind `open Base` would be a use else.
    own: Vec<&'static str>,
    /// What is bound, with the environment it was bound in and the place of a definition.
    bound: Vec<(&'t str, Target, u32, usize)>,
    /// Places in `bound`, the last one counts.
    known: FastMap<&'t str, Vec<usize>>,
    /// What an `Enter` leaves behind.
    around: Vec<Around>,
    /// The items of a module follow, in a scope of their own.
    items: bool,
    /// An expression opens a module around the current place, `Money.(a + b)`.
    opened: bool,
    /// The module that the items belong to.
    owner: Option<u32>,
    /// Its place: what stands beside a definition in every build that has the module is no choice.
    within: usize,
    /// The current environment; 0 has no `open`.
    environment: u32,
    environments: u32,
    variants: Variants,
    text: &'t str,
    lines: Vec<String>,
    uses: Vec<Use<'t>>,
}

impl<'t> Names<'t> {
    fn new(parsed: &Parsed) -> Self {
        let symbols = &parsed.facts.symbols;
        let mut places = FastMap::default();
        for (at, (symbol, span)) in symbols.iter().zip(&parsed.spans).enumerate() {
            places
                .entry((span.0, symbol.name.to_string()))
                .or_insert(at as u32);
        }
        let named = symbols
            .iter()
            .enumerate()
            .skip(parsed.spans.len())
            .map(|(at, symbol)| ((symbol.line, symbol.name.to_string()), at as u32))
            .collect();
        Names {
            places,
            named,
            own: Vec::new(),
            bound: Vec::new(),
            known: FastMap::default(),
            around: Vec::new(),
            items: false,
            opened: false,
            owner: None,
            within: NOWHERE,
            environment: 0,
            environments: 1,
            variants: Variants::default(),
            text: "",
            lines: Vec::new(),
            uses: Vec::new(),
        }
    }

    fn push(&mut self, name: &'t str, target: Target) {
        self.push_at(name, target, NOWHERE);
    }

    fn push_at(&mut self, name: &'t str, target: Target, at: usize) {
        self.known.entry(name).or_default().push(self.bound.len());
        self.bound.push((name, target, self.environment, at));
    }

    /// The last binding of a name that a build can have at a place, with its environment and
    /// whether every build has it.
    fn find(&self, name: &str, at: usize) -> Option<(&Target, u32, bool)> {
        let known = self.known.get(name)?.iter().rev();
        let mut bound = known.map(|&index| &self.bound[index]);
        let (_, target, environment, place) =
            bound.find(|(.., place)| !self.variants.exclude(*place, at))?;
        let sure = self.variants.open(*place, at).is_empty();
        Some((target, *environment, sure))
    }

    /// The byte of a part of the text.
    fn byte_of(&self, part: &str) -> usize {
        let at = (part.as_ptr() as usize).wrapping_sub(self.text.as_ptr() as usize);
        if at < self.text.len() { at } else { NOWHERE }
    }

    /// A module for other files or places, which not every build has if it stands in a choice.
    fn stated(&self, reference: String, at: usize) -> String {
        if self.variants.around(at).next().is_some() {
            unsure(&reference)
        } else {
            reference
        }
    }

    /// The definitions that a value can mean at a place, the last one first, with the environment
    /// of that one: several where the build chooses, `?` if it can be none of them. Nothing for a
    /// local.
    fn definitions(&self, name: &str, at: usize) -> Option<(String, u32)> {
        let mut found: Option<(String, u32)> = None;
        // The branches that have a definition in every build.
        let mut covered: Vec<(usize, usize)> = Vec::new();
        let mut certain = false;
        for &index in self.known.get(name)?.iter().rev() {
            let (_, target, environment, place) = &self.bound[index];
            if self.variants.exclude(*place, at) {
                continue;
            }
            let Target::Symbol(symbol) = target else {
                break;
            };
            match &mut found {
                Some((symbols, _)) => symbols.push_str(&format!(",{symbol}")),
                None => found = Some((symbol.to_string(), *environment)),
            }
            certain = self.variants.open(*place, at).into_iter().all(|part| {
                if !covered.contains(&part) {
                    covered.push(part);
                }
                let (branches, always) = self.variants.choices[part.0];
                always && covered.iter().filter(|known| known.0 == part.0).count() == branches
            });
            if certain || covered.len() == MOST_VARIANTS {
                break;
            }
        }
        if !certain && let Some((symbols, _)) = &mut found {
            symbols.push_str(",?");
        }
        found
    }

    fn enter(&mut self) {
        self.around.push(Around {
            bound: self.bound.len(),
            environment: self.environment,
            owner: self.owner,
            within: self.within,
            opened: self.opened,
            expression: !std::mem::take(&mut self.items),
        });
    }

    fn step(&mut self, step: Step<'t>) {
        match step {
            Step::Enter => self.enter(),
            Step::Leave => {
                self.items = false;
                if let Some(around) = self.around.pop() {
                    for (name, ..) in self.bound.drain(around.bound..) {
                        if let Some(places) = self.known.get_mut(name) {
                            places.pop();
                        }
                    }
                    self.environment = around.environment;
                    self.owner = around.owner;
                    self.within = around.within;
                    self.opened = around.opened;
                }
            }
            Step::Local(name) => self.push(operator_text(name), Target::Local),
            Step::Define(place) => {
                let name = operator_text(place.name);
                let symbol = self.symbol(&place);
                let target = symbol.map_or(Target::Local, Target::Symbol);
                self.push_at(name, target, place.starts[0]);
                if let Some((symbols, _)) = self.definitions(name, self.within) {
                    self.lines
                        .push(format!("V\t{}\t{name}\t{symbols}", self.module()));
                }
            }
            Step::Open(path) => {
                let at = path.map_or(NOWHERE, |path| self.byte_of(path));
                let reference = self.stated(self.reference(path, at), at);
                self.open(&reference);
            }
            Step::Include(path, shown) => {
                let at = path.map_or(NOWHERE, |path| self.byte_of(path));
                let reference = self.stated(self.reference(path, at), at);
                if shown {
                    self.lines
                        .push(format!("I\t{}\t{reference}", self.module()));
                }
                self.open(&reference);
            }
            Step::Items(place) => {
                self.items = true;
                self.enter();
                self.items = true;
                self.owner = self.symbol(&place);
                self.within = place.starts[0];
            }
            Step::Module(place, shown) => {
                let symbol = self.symbol(&place);
                let at = place.starts[0];
                if let Some(symbol) = symbol.filter(|_| shown) {
                    let open = self.variants.around(at).next().is_some();
                    let mark = if open { "?" } else { "" };
                    self.lines.push(format!(
                        "M\t{}\t{}\t{symbol}{mark}",
                        self.module(),
                        place.name
                    ));
                }
                self.push_at(place.name, symbol.map_or(Target::Local, Target::Module), at);
            }
            Step::Alias(name, path, shown) => {
                let at = self.byte_of(name);
                let reference = self.reference(path, at);
                let target = if reference.ends_with("|!|") {
                    Target::Local
                } else {
                    if shown {
                        let stated = self.stated(reference.clone(), at);
                        self.lines
                            .push(format!("A\t{}\t{name}\t{stated}", self.module()));
                    }
                    Target::Alias(reference)
                };
                self.push_at(name, target, at);
            }
            Step::Value {
                name,
                byte,
                path,
                called,
            } => self.value(name, byte, path, called),
        }
    }

    /// The module around the current place in a line for other files.
    fn module(&self) -> String {
        self.owner.map_or("-".to_owned(), |at| format!("#{at}"))
    }

    fn symbol(&self, place: &Place) -> Option<u32> {
        let name = operator_text(place.name);
        let at = |start: &usize| self.places.get(&(*start, name.to_owned())).copied();
        place
            .starts
            .iter()
            .find_map(at)
            .or_else(|| self.named.get(&(place.line, name.to_owned())).copied())
    }

    fn open(&mut self, reference: &str) {
        let environment = self.environments;
        self.environments += 1;
        self.opened |= self.around.last().is_some_and(|around| around.expression);
        self.lines.push(format!(
            "E\t{environment}\t{}\t{reference}",
            self.environment
        ));
        self.environment = environment;
    }

    /// `from>to|base|Path` of a path of modules. The opens behind the module of the file that the
    /// path starts with come first.
    fn reference(&self, path: Option<&str>, at: usize) -> String {
        let Some(path) = path else {
            return "0>0|!|".to_owned();
        };
        let path = path.replace(char::is_whitespace, "");
        let head = path.split('.').next().unwrap_or_default();
        let (reference, sure) = match self.find(head, at) {
            Some((Target::Module(place), environment, sure)) => {
                let front = format!("{}>{environment}", self.environment);
                (format!("{front}|#{place}|{path}"), sure)
            }
            Some((Target::Alias(target), _, sure)) => {
                (format!("{target}{}", &path[head.len()..]), sure)
            }
            Some(_) => return "0>0|!|".to_owned(),
            None => (format!("{}>0|/|{path}", self.environment), true),
        };
        if sure { reference } else { unsure(&reference) }
    }

    /// Notes the use of the value `name`, behind a module path if it has one.
    fn value(&mut self, name: &'t str, byte: usize, path: Option<&'t str>, called: bool) {
        let name = operator_text(name);
        if name.is_empty() {
            return;
        }
        let reference = if path.is_some() {
            let reference = self.reference(path, byte);
            if reference.ends_with("|!|") {
                return;
            }
            reference
        } else {
            if STANDARD.contains(&name) && !self.own.contains(&name) && !self.opened {
                return;
            }
            let (base, end) = match (self.definitions(name, byte), self.find(name, byte)) {
                (Some((symbols, environment)), _) => (format!("#{symbols}"), environment),
                (None, Some((_, environment, _))) => ("!".to_owned(), environment),
                (None, None) => ("!".to_owned(), 0),
            };
            // `I64.(a + b)`: a module opened in between may define the operator.
            if STANDARD.contains(&name) && base == "!" && self.environment == end {
                return;
            }
            // What stands in some builds alone leaves the modules opened in front of it.
            if self.environment == end && !base.ends_with('?') {
                format!("0>0|{base}|")
            } else {
                format!("{}>{end}|{base}|", self.environment)
            }
        };
        self.uses.push(Use {
            byte: byte as u32,
            name,
            path: path.unwrap_or_default(),
            called,
            reference,
        });
    }
}

/// `>>=` of `( >>= )`.
fn operator_text(name: &str) -> &str {
    name.trim_start_matches('(').trim_end_matches(')').trim()
}

/// The definitions that hold several bindings, `type a = .. and b = ..`, with the kind of these.
pub(super) fn binding_kind(definition: &str) -> Option<&'static str> {
    Some(match definition {
        "value_definition" => "let_binding",
        "type_definition" => "type_binding",
        "module_definition" => "module_binding",
        "class_definition" => "class_binding",
        _ => return None,
    })
}

/// Names the steps of a syntax tree. Types, patterns and attributes hold no uses of values.
struct Walk<'t> {
    text: &'t str,
    steps: Vec<Step<'t>>,
    parts: Vec<(usize, usize)>,
    depth: usize,
    /// Something stands deeper than `MAX_DEPTH`.
    cut: bool,
}

/// No written source nests deeper; a generated one must not end the process.
const MAX_DEPTH: usize = 500;

impl<'t> Walk<'t> {
    fn deeper<T: Default>(&mut self, read: impl FnOnce(&mut Self) -> T) -> T {
        if self.depth == MAX_DEPTH {
            self.cut = true;
            return T::default();
        }
        self.depth += 1;
        let found = read(self);
        self.depth -= 1;
        found
    }

    fn of(&self, node: Node) -> &'t str {
        self.text.get(node.byte_range()).unwrap_or_default()
    }

    /// Notes every definition of several names.
    fn definitions(&mut self, root: Node) {
        let mut pending = vec![root];
        while let Some(node) = pending.pop() {
            let inner = children(node);
            if let Some(kind) = binding_kind(node.kind()) {
                let bindings: Vec<_> = inner
                    .iter()
                    .filter(|(child, _)| child.kind() == kind)
                    .collect();
                if bindings.len() > 1 {
                    self.parts
                        .push((node.start_byte(), bindings[0].0.end_byte()));
                }
            }
            pending.extend(inner.iter().map(|(child, _)| *child));
        }
    }

    /// The items of a file or `struct .. end`; `shown` ones can be named in other files.
    fn items(&mut self, node: Node, shown: bool) {
        for (item, field) in children(node) {
            if is_code(item, field) {
                self.item(item, shown);
            }
        }
    }

    fn item(&mut self, item: Node, shown: bool) {
        match item.kind() {
            "value_definition" => self.values(item, shown),
            // `val load : string -> t` of an interface.
            "external" | "value_specification" => {
                if let Some(name) = child(item, "value_name") {
                    self.define(item, item, name, shown);
                }
            }
            "open_module" => {
                let path = self.module(item.child_by_field_name("module"), shown);
                self.steps.push(Step::Open(path));
            }
            "include_module" => {
                let path = self.module(item.child_by_field_name("module"), shown);
                self.steps.push(Step::Include(path, shown));
            }
            "module_definition" => {
                for (binding, _) in children(item) {
                    self.module_binding(item, binding, shown);
                }
            }
            "class_definition" => {
                for (binding, _) in children(item) {
                    self.function(binding);
                }
            }
            "type_definition"
            | "exception_definition"
            | "module_type_definition"
            | "class_type_definition" => {}
            _ => self.expression(item),
        }
    }

    fn define(&mut self, item: Node, binding: Node, name: Node, shown: bool) {
        let text = self.of(name);
        self.steps.push(if shown {
            Step::Define(place(item, binding, name, text))
        } else {
            Step::Local(text)
        });
    }

    /// `let rec f x = .. and g y = ..`
    fn values(&mut self, item: Node, shown: bool) {
        let mut cursor = item.walk();
        let parts: Vec<Node> = item.children(&mut cursor).collect();
        let recursive = parts.iter().any(|part| part.kind() == "rec");
        let bindings: Vec<Node> = parts
            .iter()
            .copied()
            .filter(|part| part.kind() == "let_binding")
            .collect();
        if recursive {
            self.bind(item, &bindings, shown);
        }
        for part in &parts {
            match part.kind() {
                // `let* x = load ()` calls the operator.
                "let_operator" | "let_and_operator" => self.value(*part, None, true),
                "let_binding" => self.function(*part),
                _ => {}
            }
        }
        if !recursive {
            self.bind(item, &bindings, shown);
        }
    }

    fn bind(&mut self, item: Node, bindings: &[Node], shown: bool) {
        for binding in bindings {
            let Some(pattern) = binding.child_by_field_name("pattern") else {
                continue;
            };
            for name in names(pattern) {
                self.define(item, *binding, name, shown && name.kind() != "module_name");
            }
        }
    }

    /// Parameters and what stands behind them, in a scope of their own.
    fn function(&mut self, node: Node) {
        self.steps.push(Step::Enter);
        for (part, field) in children(node) {
            if part.kind() == "parameter" {
                self.parameter(part);
            } else {
                self.part(part, field);
            }
        }
        self.steps.push(Step::Leave);
    }

    fn module_binding(&mut self, item: Node, binding: Node, shown: bool) {
        let Some(name) = child(binding, "module_name") else {
            return;
        };
        let text = self.of(name);
        let body = binding.child_by_field_name("body");
        // The modules of an interface have a signature.
        let signature = binding
            .child_by_field_name("module_type")
            .filter(|part| body.is_none() && part.kind() == "signature");
        if signature.is_some() || body.is_some_and(is_structure) {
            self.steps
                .push(Step::Items(place(item, binding, name, text)));
            self.module_parameters(binding);
            match signature {
                Some(signature) => self.items(signature, true),
                None => {
                    self.module(body, true);
                }
            }
            self.steps.push(Step::Leave);
            self.steps
                .push(Step::Module(place(item, binding, name, text), shown));
        } else {
            let path = self.module(body, false);
            self.steps.push(Step::Alias(text, path, shown));
        }
    }

    fn module_parameters(&mut self, node: Node) {
        for (parameter, _) in children(node) {
            if parameter.kind() == "module_parameter"
                && let Some(name) = child(parameter, "module_name")
            {
                self.steps.push(Step::Local(self.of(name)));
            }
        }
    }

    /// The path of a module expression, `Fmt`, `Make (Int)`, `(M : S)`, behind the steps of what
    /// else it holds. The items of `struct .. end` are defined around it if they are `shown`.
    fn module(&mut self, node: Option<Node>, shown: bool) -> Option<&'t str> {
        self.deeper(|walk| walk.module_expression(node?, shown))
    }

    fn module_expression(&mut self, node: Node, shown: bool) -> Option<&'t str> {
        match node.kind() {
            "module_path" | "extended_module_path" => return Some(self.of(node)),
            "module_application" => {
                let path = self.module(node.child_by_field_name("functor"), false);
                self.module(node.child_by_field_name("argument"), false);
                return path;
            }
            "parenthesized_module_expression" | "typed_module_expression" => {
                let inner = children(node);
                return self.module(Some(inner.first()?.0), shown);
            }
            _ => {}
        }
        self.steps.push(Step::Enter);
        match node.kind() {
            "structure" => self.items(node, shown),
            "functor" => {
                self.module_parameters(node);
                self.module(node.child_by_field_name("body"), false);
            }
            _ => self.inside(node),
        }
        self.steps.push(Step::Leave);
        None
    }

    /// Notes the use of the value `name`, behind a module path if it has one.
    fn value(&mut self, name: Node, module: Option<Node>, called: bool) {
        self.steps.push(Step::Value {
            name: self.of(name),
            byte: name.start_byte(),
            path: module.map(|module| self.of(module)),
            called,
        });
    }

    fn locals(&mut self, pattern: Node) {
        for name in names(pattern) {
            self.steps.push(Step::Local(self.of(name)));
        }
    }

    /// `x`, `~label`, `?(limit = 10)`
    fn parameter(&mut self, node: Node) {
        if let Some(default) = node.child_by_field_name("default") {
            self.expression(default);
        }
        if let Some(pattern) = node.child_by_field_name("pattern") {
            self.locals(pattern);
        }
    }

    fn expression(&mut self, node: Node) {
        self.deeper(|walk| walk.expression_parts(node));
    }

    fn expression_parts(&mut self, node: Node) {
        match node.kind() {
            "value_path" => {
                let name =
                    child(node, "value_name").or_else(|| child(node, "parenthesized_operator"));
                if let Some(name) = name {
                    self.value(name, child(node, "module_path"), self.is_called(node));
                }
            }
            "let_expression" | "let_class_expression" | "let_open_class_expression" => {
                self.steps.push(Step::Enter);
                for (part, field) in children(node) {
                    if field == "body" {
                        self.expression(part);
                    } else {
                        self.item(part, false);
                    }
                }
                self.steps.push(Step::Leave);
            }
            "local_open_expression" => {
                self.steps.push(Step::Enter);
                let module = child(node, "module_path").map(|module| self.of(module));
                self.steps.push(Step::Open(module));
                if let Some(body) = node.child_by_field_name("expression") {
                    self.expression(body);
                }
                self.steps.push(Step::Leave);
            }
            "fun_expression" | "class_function" | "method_definition" => self.function(node),
            "match_case" => {
                self.steps.push(Step::Enter);
                if let Some(pattern) = node.child_by_field_name("pattern") {
                    self.locals(pattern);
                }
                self.inside(node);
                self.steps.push(Step::Leave);
            }
            "for_expression" => {
                self.steps.push(Step::Enter);
                for part in ["from", "to"] {
                    if let Some(part) = node.child_by_field_name(part) {
                        self.expression(part);
                    }
                }
                if let Some(name) = node.child_by_field_name("name") {
                    self.locals(name);
                }
                if let Some(body) = child(node, "do_clause") {
                    self.expression(body);
                }
                self.steps.push(Step::Leave);
            }
            "object_expression" => {
                self.steps.push(Step::Enter);
                for (part, field) in children(node) {
                    if field == "self" {
                        self.locals(part);
                        continue;
                    }
                    self.part(part, field);
                    let name = match part.kind() {
                        "instance_variable_definition" => child(part, "instance_variable_name"),
                        // `inherit row as super`
                        "inheritance_definition" => part.child_by_field_name("alias"),
                        _ => None,
                    };
                    if let Some(name) = name {
                        self.steps.push(Step::Local(self.of(name)));
                    }
                }
                self.steps.push(Step::Leave);
            }
            // `f ~limit` and `f ~(limit : int)` pass the value `limit`.
            "labeled_argument" => match node.child_by_field_name("expression") {
                Some(value) => self.expression(value),
                None => {
                    if let Some(label) = child(node, "label_name") {
                        self.value(label, None, false);
                    }
                }
            },
            // `{ limit }` as well.
            "field_expression" => match node.child_by_field_name("body") {
                Some(body) => self.expression(body),
                None => {
                    let name = child(node, "field_path").and_then(|path| child(path, "field_name"));
                    if let Some(name) = name {
                        self.value(name, None, false);
                    }
                }
            },
            "infix_expression" | "prefix_expression" => {
                for (part, field) in children(node) {
                    if field == "operator" {
                        self.value(part, None, true);
                    } else {
                        self.part(part, field);
                    }
                }
            }
            "package_expression" => {
                self.module(node.child_by_field_name("module"), false);
            }
            "attribute_payload" => {
                self.steps.push(Step::Enter);
                self.items(node, false);
                self.steps.push(Step::Leave);
            }
            _ => self.inside(node),
        }
    }

    fn inside(&mut self, node: Node) {
        for (part, field) in children(node) {
            self.part(part, field);
        }
    }

    fn part(&mut self, node: Node, field: &str) {
        if is_code(node, field) {
            self.expression(node);
        }
    }

    /// Whether the value is applied: `f x`, `x |> f`, `f @@ x`.
    fn is_called(&self, node: Node) -> bool {
        let Some(parent) = node.parent() else {
            return false;
        };
        let operator = parent.child_by_field_name("operator");
        let side = match (parent.kind(), operator.map(|operator| self.of(operator))) {
            ("application_expression", _) => "function",
            ("infix_expression", Some("|>")) => "right",
            ("infix_expression", Some("@@")) => "left",
            _ => return false,
        };
        parent.child_by_field_name(side) == Some(node)
    }
}

fn place<'t>(item: Node, binding: Node, name: Node, text: &'t str) -> Place<'t> {
    Place {
        name: text,
        starts: [item.start_byte(), binding.start_byte(), name.start_byte()],
        line: item.start_position().row as u32 + 1,
    }
}

/// Whether a part of an expression or a module is no type and no pattern.
fn is_code(node: Node, field: &str) -> bool {
    let kind = node.kind();
    let names = [
        "type",
        "coercion",
        "module_type",
        "class_type",
        "pattern",
        "self",
        "alias",
        "field",
    ];
    !(names.contains(&field) || kind.ends_with("_type") || kind.ends_with("_pattern"))
}

/// The names and the modules that a pattern binds, the last one first.
fn names(pattern: Node<'_>) -> Vec<Node<'_>> {
    let mut found = Vec::new();
    let mut pending = vec![pattern];
    while let Some(node) = pending.pop() {
        match node.kind() {
            "value_pattern" | "value_name" | "parenthesized_operator" => found.push(node),
            // `(module M : S)`
            "package_pattern" => found.extend(child(node, "module_name")),
            // `{ name; size = n }`, `~name, ~size:n`
            "field_pattern" => match node.child_by_field_name("pattern") {
                Some(pattern) => pending.push(pattern),
                None => {
                    let path = child(node, "field_path");
                    found.extend(path.and_then(|path| child(path, "field_name")));
                }
            },
            "labeled_tuple_element_pattern" | "labeled_tuple_element_binding_pattern" => {
                match node.child_by_field_name("pattern") {
                    Some(pattern) => pending.push(pattern),
                    None => found.extend(child(node, "label_name")),
                }
            }
            kind if kind.ends_with("_path") || kind.contains("extension") => {}
            _ => {
                let parts = children(node);
                let written = parts.iter().filter(|(_, field)| *field != "type");
                pending.extend(written.map(|(part, _)| *part));
            }
        }
    }
    found
}

/// The named parts of a node with their fields, without comments and attributes.
fn children<'t>(node: Node<'t>) -> Vec<(Node<'t>, &'t str)> {
    let mut found = Vec::new();
    let mut cursor = node.walk();
    let mut more = cursor.goto_first_child();
    while more {
        let part = cursor.node();
        let kind = part.kind();
        let said = kind == "comment" || kind == "line_number_directive" || kind == "attribute";
        if part.is_named() && !said && !kind.ends_with("_attribute") {
            found.push((part, cursor.field_name().unwrap_or_default()));
        }
        more = cursor.goto_next_sibling();
    }
    found
}

fn child<'t>(node: Node<'t>, kind: &str) -> Option<Node<'t>> {
    let mut cursor = node.walk();
    node.named_children(&mut cursor)
        .find(|child| child.kind() == kind)
}

/// `struct .. end`, also behind type constraints and in brackets.
fn is_structure(body: Node) -> bool {
    match body.kind() {
        "structure" => true,
        "parenthesized_module_expression" | "typed_module_expression" => children(body)
            .first()
            .is_some_and(|inner| is_structure(inner.0)),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SOURCE: &str = "open Import\nmodule A = Foo.Bar\nmodule F (X : S) = struct\n  include X\n  let rec f ?(a = 1) ~b { c; d = e } = f a b c e\nend\nmodule M = F (Int)\nlet ( >>= ) x f = f x\nlet a, b = 1, 2 and g = M.f\nlet h = function Some a -> A.(a >>= g) | None -> let open! List in b\nlet () = go ~b { b }\n";

    fn read(source: &str) -> Option<Vec<String>> {
        let mut parser = tree_sitter::Parser::new();
        parser
            .set_language(&tree_sitter_ocaml::LANGUAGE_OCAML.into())
            .ok()?;
        let tree = parser.parse(source, None)?;
        let mut walk = Walk {
            text: source,
            steps: Vec::new(),
            parts: Vec::new(),
            depth: 0,
            cut: false,
        };
        walk.items(tree.root_node(), true);
        let mut names = Names::new(&Parsed::default());
        for step in walk.steps {
            names.step(step);
        }
        let uses = names.uses.iter();
        let uses = uses.map(|used| format!("{} {}", used.name, used.reference));
        Some(names.lines.iter().cloned().chain(uses).collect())
    }

    #[test]
    fn a_choice_of_the_build_leaves_its_definitions() {
        let source = "let a = 0\n[@@@ifge 4.13]\nlet a = 1\nlet b = a\n[@@@else_]\nlet a = 2\nlet b = a\n[@@@endif]\nlet c = a\n[%%if x]\nlet c = 3\n[%%endif]\nlet d = c\n";
        let at = |text: &str, from: usize| source[from..].find(text).map(|at| at + from);
        let mut names = Names::new(&Parsed::default());
        names.variants = Variants::new(source);
        let mut from = 0;
        for (symbol, text) in ["let a = 0", "let a = 1", "let a = 2"].iter().enumerate() {
            from = at(text, from).unwrap_or(from);
            names.push_at("a", Target::Symbol(symbol as u32), from);
        }
        for (symbol, text) in ["let c = a", "let c = 3"].iter().enumerate() {
            from = at(text, from).unwrap_or(from);
            names.push_at("c", Target::Symbol(symbol as u32), from);
        }
        for (text, name, expected) in [
            ("let c = a", "a", "2,1"),
            ("let d = c", "c", "1,0"),
            ("let b = a\n[@@@else_]", "a", "1"),
            ("let b = a\n[@@@endif]", "a", "2"),
        ] {
            let place = at(text, 0).unwrap_or_default();
            let found = names.definitions(name, place).map(|found| found.0);
            assert_eq!(found.as_deref(), Some(expected), "{text}");
        }
        for text in [
            "[@@@endif]",
            "[@@@else_]",
            "[%%if",
            "[@@@if a] [@@@if b] [@@@endif]",
        ] {
            assert!(Variants::new(text).parts.len() < 2, "{text}");
        }
        // Comments and texts choose nothing.
        for (text, parts) in [
            ("[@@@if a] (* (* [@@@endif] *) *) [@@@else_] [@@@endif]", 2),
            ("[@@@if a] \"\\\"[@@@endif]\" '\"' [@@@endif]", 1),
            ("[@@@if a] {|[@@@endif]|} {q|[@@@endif]|}|q} [@@@endif]", 1),
            ("( *) '\\'' (*) [@@@if a] [@@@endif]", 1),
        ] {
            assert_eq!(Variants::new(text).parts.len(), parts, "{text}");
        }
    }

    #[test]
    fn a_choice_inside_of_a_branch_leaves_the_branch_open() {
        let source = "let a = 0\n[@@@if x]\n[@@@if y]\nlet a = 1\n[@@@endif]\n[@@@else_]\nlet a = 2\n[@@@endif]\nlet b = a\n[%%if z]\nlet c = 3\n[%%endif]\nlet d = c\n";
        let mut names = Names::new(&Parsed::default());
        names.variants = Variants::new(source);
        for (symbol, text) in ["let a = 0", "let a = 1", "let a = 2", "let c = 3"]
            .into_iter()
            .enumerate()
        {
            let name = &text[4..5];
            let at = source.find(text).unwrap_or(NOWHERE);
            names.push_at(name, Target::Symbol(symbol as u32), at);
        }
        for (text, name, expected) in [("let b = a", "a", "2,1,0"), ("let d = c", "c", "3,?")] {
            let place = source.find(text).unwrap_or_default();
            let found = names.definitions(name, place).map(|found| found.0);
            assert_eq!(found.as_deref(), Some(expected), "{text}");
        }
    }

    #[test]
    fn opens_and_locals_are_told_apart() {
        let found = read(SOURCE).unwrap_or_default();
        for expected in [
            "E\t1\t0\t0>0|/|Import",
            "A\t-\tA\t1>0|/|Foo.Bar",
            "f 0>0|!|",
            "e 0>0|!|",
            "a 0>0|!|",
        ] {
            assert!(
                found.iter().any(|line| line == expected),
                "{expected} in {found:#?}"
            );
        }
    }

    /// Parameters, names in functors and in `let open struct .. end` stay where they are bound.
    #[test]
    fn names_end_with_their_scope() {
        let source = "module F = functor (X : S) -> struct let row = 1 end\nclass c size = object method m limit = size + limit end\nlet a = row <> size\nlet b = let open struct let page = 1 end in page\n";
        let found = read(source).unwrap_or_default();
        let expected = [
            "size 0>0|!|",
            "limit 0>0|!|",
            "row 0>0|!|",
            "size 0>0|!|",
            "page 1>0|!|",
        ];
        let uses: Vec<&String> = found.iter().filter(|line| line.contains(' ')).collect();
        assert_eq!(uses, expected, "{found:#?}");
        assert!(
            !found.iter().any(|line| line.starts_with('V')),
            "{found:#?}"
        );
    }

    #[test]
    fn cut_and_changed_sources_end() {
        let proof = crate::extract::proven::Proof::of_this_test();
        if proof.holds() {
            return;
        }
        for (at, _) in SOURCE.char_indices() {
            for changed in [
                SOURCE[..at].to_owned(),
                SOURCE[at..].to_owned(),
                format!("{} struct ( {}", &SOURCE[..at], &SOURCE[at..]),
                format!("{} let rec {}", &SOURCE[..at], &SOURCE[at..]),
            ] {
                assert!(read(&changed).is_some(), "{changed}");
            }
        }
        proof.keep();
    }
}
