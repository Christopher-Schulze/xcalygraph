//! What a CommonJS file requires and exports, read from its tokens without running it. Both
//! extraction paths use this one reading, so they cannot disagree. Exports take the form of ES
//! re-exports: `module.exports = { run, stop: halt }` is `export { run, halt as stop }`.

use super::fast::lexer::{Lexer, Tok, Token};
use super::lang::typescript::DynamicName;
use crate::domain::facts::{Import, MODULE_VALUE, SourceIdentity, SourceIdentityKind, Symbol};
use crate::domain::hash::{FastMap, FastSet};
use crate::domain::name::Name;

/// `const run = require("./run")`.
struct Alias<'s> {
    name: &'s str,
    spec: &'s str,
    /// In a function, which loads the module when it runs.
    inner: bool,
    fixed: bool,
}

/// The value of an export, as far as the source names it.
#[derive(Clone, Copy)]
enum Value<'s> {
    Local(&'s str),
    Module(&'s str),
    Member(&'s str, &'s str),
    /// The function or class expression starting at this byte.
    Function(usize),
}

struct Export<'s> {
    key: &'s str,
    line: u32,
    /// `None` where the source shows no name for the value.
    value: Option<Value<'s>>,
}

#[derive(Default)]
pub(super) struct Modules<'s> {
    /// `const { run: start } = require("./run")`.
    pub names: Vec<DynamicName>,
    /// Name positions of `const run = require("./run")`: an import, no declaration.
    bound: Vec<usize>,
    exports: Vec<Export<'s>>,
    /// `module.exports = value` and its line.
    value: Option<(Value<'s>, u32)>,
    /// Names with one meaning in the whole file: a top-level `require` of this module.
    stable: Vec<(&'s str, &'s str)>,
}

/// Reads the text of the grammar path, which has no tokens of its own.
pub(super) fn read_source<'s>(path: &str, source: &'s [u8]) -> Modules<'s> {
    if !applies(path, source) && !wraps_imports(source) {
        return Modules::default();
    }
    let Ok(text) = std::str::from_utf8(source) else {
        return Modules::default();
    };
    let tokens: Vec<Token> = Lexer::new_ts(source).collect();
    read(path, text, &tokens)
}

fn applies(path: &str, source: &[u8]) -> bool {
    matches!(path.rsplit('.').next(), Some("js" | "cjs" | "jsx"))
        && [&b"require"[..], b"exports"]
            .iter()
            .any(|word| memchr::memmem::find(source, word).is_some())
}

/// Whether a function may do nothing but load a module: `() => import("./page")`.
fn wraps_imports(source: &[u8]) -> bool {
    [&b"=> import("[..], b"return import("]
        .iter()
        .any(|word| memchr::memmem::find(source, word).is_some())
}

pub(super) fn read<'s>(path: &str, source: &'s str, tokens: &[Token]) -> Modules<'s> {
    let requires = applies(path, source.as_bytes());
    let wraps = wraps_imports(source.as_bytes());
    if !requires && !wraps {
        return Modules::default();
    }
    let Some(reader) = Reader::new(source, tokens) else {
        return Modules::default();
    };
    let mut modules = match requires {
        true => reader.modules().unwrap_or_default(),
        false => Modules::default(),
    };
    if wraps {
        modules.names.extend(reader.loaded_names());
    }
    modules
}

/// The tokens without comments, the partner of each bracket and what the bracket is for.
struct Reader<'s> {
    source: &'s str,
    tokens: Vec<Token>,
    pair: Vec<usize>,
    depth: Vec<u32>,
    /// Inside parameters or the pattern of a declaration or assignment.
    binds: Vec<bool>,
    /// Inside the pattern of an assignment: the names existed before.
    assigned: Vec<bool>,
}

impl<'s> Reader<'s> {
    fn new(source: &'s str, tokens: &[Token]) -> Option<Self> {
        let tokens: Vec<Token> = tokens
            .iter()
            .filter(|token| !matches!(token.kind, Tok::LineComment | Tok::BlockComment))
            .copied()
            .collect();
        if tokens.iter().any(|token| token.bad) {
            return None;
        }
        let mut reader = Self {
            source,
            pair: vec![0; tokens.len()],
            depth: vec![0; tokens.len()],
            binds: vec![false; tokens.len()],
            assigned: vec![false; tokens.len()],
            tokens,
        };
        let mut open: Vec<usize> = Vec::new();
        for at in 0..reader.tokens.len() {
            let bracket = reader.bracket(at);
            if matches!(bracket, b')' | b']' | b'}') {
                let opener = open.pop()?;
                reader.pair[opener] = at;
                reader.pair[at] = opener;
            }
            reader.depth[at] = u32::try_from(open.len()).ok()?;
            let template = reader.tokens[at].kind == Tok::RawStr && reader.text(at).ends_with("${");
            if matches!(bracket, b'(' | b'[' | b'{') || template {
                open.push(at);
            }
        }
        if !open.is_empty() {
            return None;
        }
        let mut end = 0;
        let mut assigned = false;
        for at in 0..reader.tokens.len() {
            if at >= end
                && matches!(reader.bracket(at), b'(' | b'[' | b'{')
                && reader.opens_binding(at)
            {
                end = reader.pair[at];
                assigned = reader.text(at) != "("
                    && !matches!(reader.before(at), "let" | "const" | "var" | ",");
            }
            reader.binds[at] = at < end;
            reader.assigned[at] = at < end && assigned;
        }
        Some(reader)
    }

    /// The byte of a punctuation token, zero for any other.
    fn bracket(&self, at: usize) -> u8 {
        let token = &self.tokens[at];
        let first = self.source.as_bytes().get(token.start as usize);
        first
            .copied()
            .filter(|_| token.kind == Tok::Punct)
            .unwrap_or_default()
    }

    fn text(&self, at: usize) -> &'s str {
        self.tokens.get(at).map_or("", |token| {
            &self.source[token.start as usize..token.end as usize]
        })
    }

    fn before(&self, at: usize) -> &'s str {
        at.checked_sub(1).map_or("", |at| self.text(at))
    }

    fn opens_binding(&self, at: usize) -> bool {
        let after = self.pair[at] + 1;
        match self.text(at) {
            "(" => {
                self.follows(after, "=>")
                    || self.text(after) == "{"
                        && !matches!(self.before(at), "if" | "while" | "for" | "switch" | "with")
            }
            "{" | "[" => {
                matches!(self.before(at), "let" | "const" | "var")
                    || self.assigns(after)
                    || matches!(self.text(after), "of" | "in")
            }
            _ => false,
        }
    }

    fn follows(&self, at: usize, operator: &str) -> bool {
        self.tokens
            .get(at)
            .is_some_and(|token| self.source[token.start as usize..].starts_with(operator))
    }

    /// `=`, but neither a comparison nor an arrow.
    fn assigns(&self, at: usize) -> bool {
        self.text(at) == "=" && !self.follows(at, "==") && !self.follows(at, "=>")
    }

    /// `=`, `+=`, `++` and their like.
    fn writes(&self, at: usize) -> bool {
        const COMPOUND: [&str; 17] = [
            "++", "--", "+=", "-=", "*=", "/=", "%=", "&=", "|=", "^=", "**=", "<<=", ">>=",
            ">>>=", "&&=", "||=", "??=",
        ];
        self.assigns(at) || COMPOUND.iter().any(|operator| self.follows(at, operator))
    }

    fn updated(&self, at: usize) -> bool {
        at >= 2
            && matches!(self.before(at), "+" | "-")
            && self.text(at - 2) == self.before(at)
            && self.tokens[at - 2].end == self.tokens[at - 1].start
    }

    /// A word that names a variable: no property, no key.
    fn is_variable(&self, at: usize) -> bool {
        if self.tokens[at].kind != Tok::Word {
            return false;
        }
        let member = self.before(at) == "." && !(at >= 2 && self.text(at - 2) == ".");
        let key = self.text(at + 1) == ":" && matches!(self.before(at), "{" | ",");
        !member && !key
    }

    /// Whether the variable at `at` gets a value or a new meaning here.
    fn is_bound(&self, at: usize) -> bool {
        self.binds[at]
            || self.writes(at + 1)
            || self.updated(at)
            || self.follows(at + 1, "=>")
            || matches!(self.text(at + 1), "of" | "in") && self.before(at) == "("
            || matches!(
                self.before(at),
                "let" | "const" | "var" | "function" | "class"
            )
            || self.before(at) == "*" && at >= 2 && self.text(at - 2) == "function"
    }

    /// Whether the expression before `at` ends there.
    fn ends(&self, at: usize) -> bool {
        let Some(token) = self.tokens.get(at) else {
            return true;
        };
        let text = self.text(at);
        matches!(text, ";" | "}")
            || at > 0
                && token.line > self.tokens[at - 1].line
                && !matches!(token.kind, Tok::RawStr)
                && !matches!(text, "in" | "instanceof")
                && (token.kind != Tok::Punct || matches!(text, "{" | "@" | "#" | "!" | "~"))
    }

    /// `"text"` without escapes.
    fn literal(&self, at: usize) -> Option<&'s str> {
        let text = self.text(at);
        (matches!(self.tokens.get(at)?.kind, Tok::Str | Tok::Rune) && !text.contains('\\'))
            .then(|| text.get(1..text.len().checked_sub(1)?))?
    }

    /// `require("spec")` at `at` and the position behind it.
    fn required(&self, at: usize) -> Option<(&'s str, usize)> {
        if self.text(at) != "require" || self.text(at + 1) != "(" {
            return None;
        }
        let spec = self.literal(at + 2)?;
        (self.text(at + 3) == ")").then_some((spec, at + 4))
    }

    /// The value at `at` and the position behind it.
    fn value(&self, at: usize) -> Option<(Value<'s>, usize)> {
        if let Some((spec, after)) = self.required(at) {
            if self.text(after) == "." && self.tokens.get(after + 1)?.kind == Tok::Word {
                return Some((Value::Member(spec, self.text(after + 1)), after + 2));
            }
            return Some((Value::Module(spec), after));
        }
        let literal = matches!(
            self.text(at),
            "true" | "false" | "null" | "undefined" | "this" | "super" | "new" | "async"
        );
        (self.tokens.get(at)?.kind == Tok::Word && !literal)
            .then(|| (Value::Local(self.text(at)), at + 1))
    }

    /// Whether a top-level statement can start at `at`.
    fn starts_statement(&self, at: usize) -> bool {
        if self.depth[at] != 0 {
            return false;
        }
        match self.before(at) {
            "" | ";" | "}" => true,
            _ if self.tokens[at].line == self.tokens[at - 1].line => false,
            "=" | "," | "." | "?" | ":" | "&" | "|" | "else" | "do" => false,
            ")" => !matches!(
                self.before(self.pair[at - 1]),
                "if" | "while" | "for" | "with"
            ),
            _ => true,
        }
    }

    /// Whether the brace at `open` is the body of a class or an object literal.
    fn holds_members(&self, open: usize) -> bool {
        const HEADER: usize = 24;
        if self.text(open) != "{" {
            return false;
        }
        if matches!(
            self.before(open),
            "=" | "(" | "," | ":" | "[" | "?" | "|" | "&" | "return" | "default"
        ) {
            return true;
        }
        (open.saturating_sub(HEADER)..open)
            .rev()
            .take_while(|&at| !matches!(self.text(at), ";" | "{" | "}"))
            .any(|at| self.text(at) == "class" && self.before(at) != ".")
    }

    fn modules(&self) -> Option<Modules<'s>> {
        let mut found = Modules::default();
        let mut aliases: Vec<Alias<'s>> = Vec::new();
        // `eval` can change what the file exports and every name but a constant.
        let mut evaluates = false;
        let mut open: Vec<usize> = Vec::new();
        // `require = require("esm")(module)`: what stands before is loaded already.
        let mut replaced = false;
        for at in 0..self.tokens.len() {
            let word = self.text(at);
            match word {
                // `${` of a template closes with a brace as well.
                _ if self.tokens[at].kind == Tok::RawStr && word.ends_with("${") => open.push(at),
                "(" | "[" | "{" => open.push(at),
                ")" | "]" | "}" => {
                    open.pop();
                }
                _ => {}
            }
            if self.tokens[at].kind == Tok::Word
                && matches!(word, "eval" | "with" | "import" | "export" | "require")
            {
                if !self.is_variable(at) {
                    continue;
                }
                let next = self.text(at + 1);
                match word {
                    "eval" => evaluates = true,
                    "with" if next == "(" => {
                        // `with(alias, build) {` declares a method in a class or an object.
                        if !open.last().is_some_and(|&open| self.holds_members(open)) {
                            return None;
                        }
                    }
                    "import" if self.starts_statement(at) && !matches!(next, "(" | ".") => {
                        return None;
                    }
                    "export" if self.starts_statement(at) => return None,
                    "require"
                        if next == "="
                            && !self.binds[at]
                            && !matches!(self.before(at), "let" | "const" | "var") =>
                    {
                        replaced = true;
                    }
                    // A `require` of the file's own loads what it likes.
                    "require"
                        if self.binds[at]
                            || self.before(at) == "function"
                            || !matches!(next, "(" | ".") && self.before(at) != "typeof" =>
                    {
                        return None;
                    }
                    _ => {}
                }
            }
            if !replaced
                && let Some((spec, after)) = self.required(at)
                && self.assigns(at.wrapping_sub(1))
                && at >= 3
            {
                self.required_names(at - 2, spec, after, &mut found, &mut aliases);
            }
        }
        found.bound.sort_unstable();
        aliases.retain(|alias| alias.fixed || !evaluates);
        found.stable = self.stable(&aliases);
        if !evaluates {
            self.exports(&mut found);
        }
        Some(found)
    }

    /// `const { render } = await load()` with `const load = () => import("./page")`.
    fn loaded_names(&self) -> Vec<DynamicName> {
        let mut loaders: FastMap<&str, (&str, usize)> = FastMap::default();
        for at in 0..self.tokens.len() {
            if let Some((name, spec)) = self.loader(at) {
                loaders.insert(name, (spec, 0));
            }
        }
        if loaders.is_empty() {
            return Vec::new();
        }
        for at in 0..self.tokens.len() {
            if self.is_variable(at)
                && let Some((_, meanings)) = loaders.get_mut(self.text(at))
            {
                *meanings += usize::from(self.is_bound(at));
            }
        }
        let mut found = Modules::default();
        let mut whole = Vec::new();
        for at in 3..self.tokens.len() {
            if self.text(at) == "await"
                && self.assigns(at - 1)
                && self.text(at + 2) == "("
                && self.text(at + 3) == ")"
                && let Some(&(spec, 1)) = loaders.get(self.text(at + 1))
            {
                let known = found.bound.len();
                self.required_names(at - 2, spec, at + 4, &mut found, &mut Vec::new());
                if found.bound.len() > known {
                    whole.push(DynamicName {
                        spec: spec.into(),
                        name: "*".into(),
                        alias: Some(self.text(at - 2).into()),
                        byte: self.tokens[at - 2].start as usize,
                        line: self.tokens[at - 2].line,
                    });
                }
            }
        }
        found.names.extend(whole);
        found.names
    }

    /// Name and module of the function without parameters around the `import` at `at`.
    fn loader(&self, at: usize) -> Option<(&'s str, &'s str)> {
        if self.text(at) != "import" || self.text(at + 1) != "(" || self.text(at + 3) != ")" {
            return None;
        }
        let spec = self.literal(at + 2)?;
        let empty = |close: usize| self.text(close) == ")" && self.before(close) == "(";
        if self.before(at) == ">" {
            // `const load = async () => import(..)`
            let close = at.checked_sub(3)?;
            let mut sign = close.checked_sub(2)?;
            if self.text(sign) == "async" {
                sign = sign.checked_sub(1)?;
            }
            let name = sign.checked_sub(1)?;
            let whole = empty(close)
                && self.follows(close + 1, "=>")
                && self.assigns(sign)
                && self.before(name) == "const"
                && (self.ends(at + 4) || self.text(at + 4) == ",");
            return whole.then(|| (self.text(name), spec));
        }
        // `function load() { return import(..) }`
        let brace = at.checked_sub(2)?;
        let name = brace.checked_sub(3)?;
        let whole = self.before(at) == "return"
            && self.text(brace) == "{"
            && empty(brace - 1)
            && self.before(name) == "function"
            && self.pair[brace] <= at + 5;
        whole.then(|| (self.text(name), spec))
    }

    /// The names that the declarator ending at `last` binds to the module `spec`.
    fn required_names(
        &self,
        last: usize,
        spec: &'s str,
        after: usize,
        found: &mut Modules<'s>,
        aliases: &mut Vec<Alias<'s>>,
    ) {
        let declares = |at: usize| matches!(self.before(at), "let" | "const" | "var" | ",");
        let member = self.text(after) == ".";
        let after = if member { after + 2 } else { after };
        if !self.ends(after) && self.text(after) != "," {
            return;
        }
        if self.tokens[last].kind == Tok::Word && declares(last) {
            found.bound.push(self.tokens[last].start as usize);
            // `if (small) { var run = require("./small"); }` holds behind the block, or does not.
            let inner = self.depth[last] > 0;
            if !member && !(inner && self.before(last) == "var") {
                aliases.push(Alias {
                    name: self.text(last),
                    spec,
                    inner,
                    fixed: self.before(last) == "const",
                });
            }
            return;
        }
        if self.text(last) != "}" || member {
            return;
        }
        let open = self.pair[last];
        if !declares(open) {
            return;
        }
        let mut at = open + 1;
        while at < last {
            let name = at;
            let end = self.next_member(at, last);
            at = end + 1;
            if self.tokens[name].kind != Tok::Word {
                continue;
            }
            let bound = match self.text(name + 1) {
                ":" => name + 2,
                "," | "}" | "=" => name,
                _ => continue,
            };
            let whole = bound + 1 == end || self.text(bound + 1) == "=";
            if self.tokens[bound].kind == Tok::Word && whole {
                found.names.push(DynamicName {
                    spec: spec.into(),
                    name: self.text(name).into(),
                    alias: (bound != name).then(|| self.text(bound).into()),
                    byte: self.tokens[bound].start as usize,
                    line: self.tokens[bound].line,
                });
            }
        }
    }

    /// The comma that ends the member at `at`, or `end`.
    fn next_member(&self, mut at: usize, end: usize) -> usize {
        while at < end && self.text(at) != "," {
            at = self.pair[at].max(at) + 1;
        }
        at.min(end)
    }

    /// Whether a function or block gives the name at `at` a meaning of its own: `(run) => ..`.
    /// It hides the module there and nowhere else.
    fn is_inner(&self, at: usize) -> bool {
        if self.binds[at] {
            let pattern = (0..=at)
                .rev()
                .find(|&open| self.pair[open] > at && self.bracket(open) != 0);
            let top = pattern.is_some_and(|open| {
                self.depth[open] == 0 && matches!(self.before(open), "let" | "const" | "var" | ",")
            });
            return !self.assigned[at] && !top;
        }
        self.follows(at + 1, "=>")
            || self.depth[at] > 0
                && (matches!(
                    self.before(at),
                    "let" | "const" | "var" | "function" | "class"
                ) || self.before(at) == "*")
    }

    /// The aliases of a module that nothing in the file gives another value. A function that loads
    /// the module itself is the only one that knows the name, or all of them load the same.
    fn stable(&self, aliases: &[Alias<'s>]) -> Vec<(&'s str, &'s str)> {
        // Other values of the name and meanings of it in functions.
        let mut meanings: FastMap<&str, (usize, usize)> =
            aliases.iter().map(|alias| (alias.name, (0, 0))).collect();
        if meanings.is_empty() {
            return Vec::new();
        }
        for at in 0..self.tokens.len() {
            if self.tokens[at].kind == Tok::Word
                && let Some(count) = meanings.get_mut(self.text(at))
                && self.is_variable(at)
                && self.is_bound(at)
            {
                if self.is_inner(at) {
                    count.1 += 1;
                } else {
                    count.0 += 1;
                }
            }
        }
        let only = |alias: &&Alias<'s>| {
            let (outer, inner) = meanings.get(alias.name).copied().unwrap_or_default();
            let mut named = aliases.iter().filter(|other| other.name == alias.name);
            let loads = named.clone().count();
            if alias.inner {
                outer == 0 && inner == loads && named.all(|other| other.spec == alias.spec)
            } else {
                outer == 1
            }
        };
        let stable = aliases.iter().filter(only);
        stable.map(|alias| (alias.name, alias.spec)).collect()
    }

    /// Reads `module.exports = ..`, `module.exports.key = ..` and `exports.key = ..`.
    fn exports(&self, found: &mut Modules<'s>) {
        // `exports` leads out of the file until `module.exports` gets another value.
        let mut linked = true;
        let mut replaced = false;
        let mut exports: Vec<Export<'s>> = Vec::new();
        let mut value = None;
        let mut statement_end = 0;
        for at in 0..self.tokens.len() {
            if !matches!(self.text(at), "module" | "exports") || !self.is_variable(at) {
                continue;
            }
            let whole = self.whole_target(at);
            if at < statement_end {
                continue;
            }
            if self.text(at) == "module" && whole.is_none() && !self.reads_module(at) {
                return;
            }
            let mut target = match (self.text(at), whole) {
                ("module", Some(after)) => after,
                ("module", None) => continue,
                _ => at + 1,
            };
            let key = (self.text(target) == "."
                && self
                    .tokens
                    .get(target + 1)
                    .is_some_and(|token| token.kind == Tok::Word))
            .then(|| target + 1);
            if let Some(key) = key {
                if self.assigns(key + 1) && self.starts_statement(at) {
                    let visible = whole.is_some() || linked;
                    if visible {
                        let value = self.value(key + 2);
                        exports.push(Export {
                            key: self.text(key),
                            line: self.tokens[key].line,
                            value: value.filter(|&(_, end)| self.ends(end)).map(|it| it.0),
                        });
                    }
                }
                continue;
            }
            let written = self.writes(target)
                || self.updated(at)
                || self.binds[at]
                || matches!(self.before(at), "delete" | "function")
                || matches!(self.text(target), "of" | "in");
            if !written {
                continue;
            }
            if !self.assigns(target) || !self.starts_statement(at) {
                return;
            }
            // `exports = module.exports = value` in either order.
            let mut names_module = whole.is_some();
            let mut names_exports = whole.is_none();
            loop {
                target += 1;
                let next = self.whole_target(target);
                let after = match (self.text(target), next) {
                    ("exports", _) => target + 1,
                    (_, Some(after)) => after,
                    _ => break,
                };
                if !self.assigns(after) {
                    break;
                }
                names_module |= next.is_some();
                names_exports |= next.is_none();
                target = after;
            }
            statement_end = target;
            linked = names_module && names_exports;
            if !names_module {
                continue;
            }
            if replaced {
                return;
            }
            replaced = true;
            exports.clear();
            let Some(line) = self.tokens.get(target).map(|token| token.line) else {
                return;
            };
            if self.text(target) == "{" && self.ends(self.pair[target] + 1) {
                self.members(target, &mut exports);
                statement_end = self.pair[target];
            } else if matches!(self.text(target), "function" | "class") {
                value = Some((Value::Function(self.tokens[target].start as usize), line));
            } else if let Some((written, after)) = self.value(target)
                && self.ends(after)
                && self.is_unwritten(written)
            {
                value = Some((written, line));
            }
        }
        // The last assignment of a key counts.
        let mut keys: FastSet<&str> = FastSet::default();
        exports.reverse();
        exports.retain(|export| export.key == "*" || keys.insert(export.key));
        exports.reverse();
        found.exports = exports;
        found.value = value;
    }

    /// The position behind `module.exports` at `at`.
    fn whole_target(&self, at: usize) -> Option<usize> {
        (self.text(at) == "module" && self.text(at + 1) == "." && self.text(at + 2) == "exports")
            .then_some(at + 3)
    }

    /// `module.id`, `require.main === module` and `typeof module` leave the exports alone.
    fn reads_module(&self, at: usize) -> bool {
        let compared = |at: usize| self.text(at) == "=" && self.text(at + 1) == "=";
        !self.is_bound(at)
            && (self.text(at + 1) == "."
                || self.before(at) == "typeof"
                || compared(at + 1)
                || self.follows(at + 1, "!=")
                || at >= 2 && compared(at - 2))
    }

    /// A local name keeps its declared meaning.
    fn is_unwritten(&self, value: Value) -> bool {
        let Value::Local(name) = value else {
            return true;
        };
        let declared = |at: usize| matches!(self.before(at), "let" | "const" | "var" | ",");
        !(0..self.tokens.len()).any(|at| {
            self.text(at) == name
                && self.is_variable(at)
                && (self.assigned[at]
                    || self.updated(at)
                    || !self.binds[at]
                        && !declared(at)
                        && (self.writes(at + 1)
                            || matches!(self.text(at + 1), "of" | "in") && self.before(at) == "("))
        })
    }

    /// The members of the exported object that opens at `open`.
    fn members(&self, open: usize, exports: &mut Vec<Export<'s>>) {
        let close = self.pair[open];
        let mut at = open + 1;
        while at < close {
            let start = at;
            let end = self.next_member(at, close);
            at = end + 1;
            if self.text(start) == "." {
                // `...require("./all")` adds names, any other spread can replace the ones before.
                match self.required(start + 3) {
                    Some((spec, after)) if after == end => exports.push(Export {
                        key: "*",
                        line: self.tokens[start].line,
                        value: Some(Value::Module(spec)),
                    }),
                    _ => exports.clear(),
                }
                continue;
            }
            let key = match self.tokens[start].kind {
                Tok::Word => self.text(start),
                Tok::Str | Tok::Rune => self.literal(start).unwrap_or_default(),
                _ => {
                    exports.clear();
                    continue;
                }
            };
            let value = if start + 1 == end {
                Some((Value::Local(key), end))
            } else if self.text(start + 1) == ":" {
                self.value(start + 2)
            } else {
                None
            };
            if !key.is_empty() {
                exports.push(Export {
                    key,
                    line: self.tokens[start].line,
                    value: value.filter(|&(_, after)| after == end).map(|it| it.0),
                });
            }
        }
    }
}

impl Export<'_> {
    fn import(&self) -> Option<Import> {
        let (spec, name) = match self.value? {
            Value::Local(name) => ("", name),
            Value::Module(spec) if self.key == "*" => (spec, "*"),
            Value::Module(spec) => (spec, MODULE_VALUE),
            Value::Member(spec, name) => (spec, name),
            Value::Function(_) => ("", self.key),
        };
        Some(Import {
            spec: spec.into(),
            alias: (name != self.key).then(|| self.key.into()),
            names: vec![name.into()],
            line: self.line,
            reexport: true,
            type_only: false,
        })
    }
}

impl Modules<'_> {
    /// Whether the name at this byte stands for a required module.
    pub(super) fn binds(&self, byte: usize) -> bool {
        self.bound.binary_search(&byte).is_ok()
    }

    /// Adds the exports to the finished facts of the file.
    pub(super) fn finish(
        self,
        symbols: &mut [Symbol],
        imports: &mut Vec<Import>,
        identities: &mut Vec<SourceIdentity>,
    ) {
        for (index, import) in imports.iter().enumerate() {
            let stable = import.names.is_empty()
                && import.alias.is_some_and(|alias| {
                    let binding = (alias.as_str(), import.spec.as_str());
                    self.stable.contains(&binding)
                });
            if stable && let Ok(index) = u32::try_from(index) {
                identities.push(SourceIdentity {
                    kind: SourceIdentityKind::CommonJsRequire,
                    index,
                    identity: "unshadowed".to_owned(),
                });
            }
        }
        let forwarded = self.value.and_then(|(value, line)| {
            matches!(value, Value::Member(..)).then_some(Export {
                key: MODULE_VALUE,
                line,
                value: Some(value),
            })
        });
        imports.extend(
            self.exports
                .iter()
                .chain(&forwarded)
                .filter_map(Export::import),
        );
        let identity = match self.value {
            Some((Value::Local(name), _)) => Some(format!("local:{name}")),
            Some((Value::Module(spec), line)) => {
                imports.push(Import {
                    spec: spec.into(),
                    names: vec![Name::from("*")],
                    line,
                    reexport: true,
                    ..Import::default()
                });
                Some(format!("module:{spec}"))
            }
            Some((Value::Function(start), _)) => {
                let prefix = format!("js-expression:{start}:");
                let function = identities.iter().find(|identity| {
                    identity.kind == SourceIdentityKind::Symbol
                        && identity.identity.starts_with(&prefix)
                });
                function.map(|identity| {
                    symbols[identity.index as usize].parent = None;
                    format!("expression:{}", identity.index)
                })
            }
            Some((Value::Member(..), _)) | None => None,
        };
        identities.extend(identity.map(|identity| SourceIdentity {
            kind: SourceIdentityKind::CommonJsExport,
            index: 0,
            identity,
        }));
    }
}
