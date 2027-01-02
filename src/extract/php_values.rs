//! PHP values without a native type: documented types (`@param`, `@return`, `@var`, `@property`),
//! results of calls (`$row = $this->load()`), elements of a collection (`foreach ($rows as $row)`,
//! `$rows[0]`), `catch`, `instanceof` and properties set in a constructor.

mod handed;

use super::constant_reads::Scopes;
use super::engine::Spans;
use super::fast::lexer::{Lexer, Tok, Token};
use super::token_text::TokenText;
use crate::domain::facts::{
    self, Binding, Facts, FieldName, Fields, NO_ARITY, NO_BYTE, Ref, RefKind, SourceIdentity,
    SourceIdentityKind, SymKind,
};
use crate::domain::hash::{FastMap, FastSet};
use crate::domain::name::Name;
use std::ops::Range;

struct Words<'t> {
    inner: TokenText<'t>,
    /// The other bracket of each bracket, found once.
    partners: Vec<Option<u32>>,
    /// Where the expression ends that goes on at each token.
    ends: Vec<u32>,
    /// The `:` that ends the first branch of a `? :` there.
    colons: Vec<u32>,
}

const NO_COLON: u32 = u32::MAX;

impl<'t> std::ops::Deref for Words<'t> {
    type Target = TokenText<'t>;

    fn deref(&self) -> &TokenText<'t> {
        &self.inner
    }
}

impl<'t> Words<'t> {
    fn new(text: &'t str, tokens: Vec<Token>) -> Self {
        let inner = TokenText::new(text, tokens);
        let mut partners = vec![None; inner.tokens.len()];
        let mut open: Vec<usize> = Vec::new();
        for at in 0..partners.len() {
            match inner.at(at) {
                "(" | "[" | "{" => open.push(at),
                ")" | "]" | "}" => {
                    if let Some(start) = open.pop() {
                        partners[start] = u32::try_from(at).ok();
                        partners[at] = u32::try_from(start).ok();
                    }
                }
                _ => {}
            }
        }
        let mut words = Words {
            inner,
            partners,
            ends: Vec::new(),
            colons: Vec::new(),
        };
        words.ends = words.expression_ends();
        words.colons = words.next_colons();
        words
    }

    fn partner(&self, bracket: usize) -> Option<usize> {
        let partner = self.partners.get(bracket).copied().flatten()?;
        Some(partner as usize)
    }

    /// Index behind the bracket group that starts at `open`.
    fn behind(&self, open: usize) -> Option<usize> {
        let close = self.partner(open).filter(|&close| close > open)?;
        Some(close + 1)
    }

    /// The bracket that the one at `close` closes.
    fn opening(&self, close: usize) -> Option<usize> {
        self.partner(close).filter(|&open| open < close)
    }
}

/// A documentation comment in front of the token `next`.
struct Doc<'t> {
    text: &'t str,
    next: usize,
}

/// Binding type of `$row = $row ?? new Row()`: the value before or an object of the class behind it.
const KEPT_OR: char = '|';
/// In front of the classes that a failed check excludes: `!Row`.
const NO_CLASS: char = '!';

/// Functions of PHP that give one item of a list, and those that give a list of the same items.
const ONE_ITEM: [&str; 6] = [
    "array_pop",
    "array_shift",
    "current",
    "end",
    "next",
    "reset",
];
const SAME_ITEMS: [&str; 7] = [
    "array_filter",
    "array_merge",
    "array_reverse",
    "array_slice",
    "array_unique",
    "array_values",
    "iterator_to_array",
];

/// Element types by what holds them: `$rows` of a function, `rows` of a class, `rows()`.
type Elements = FastMap<(Option<u32>, String), Option<String>>;

/// A name whose class a check states, and where that holds.
struct Check {
    /// Behind the name, so that an assignment inside of the check comes before it.
    place: u32,
    line: u32,
    /// `$row`, `$this.row`
    name: String,
    /// `Row`, `Row|Cell`
    class: String,
    holds: Vec<Range<u32>>,
}

/// Checks that still hold: their place among the bindings and the blocks around them.
#[derive(Default)]
struct OpenChecks {
    depth: usize,
    checks: Vec<(usize, usize)>,
    /// How many checks there may be before those that ended are looked for again.
    most: usize,
    /// The blocks around each loop and its first byte.
    loops: Vec<(usize, u32)>,
}

impl OpenChecks {
    fn add(&mut self, check: Option<Check>, scopes: &Scopes<'_>, found: &mut Vec<Binding>) {
        const FEWEST: usize = 16;
        let Some(check) = check else {
            return;
        };
        if self.checks.len() >= self.most.max(FEWEST) {
            let ended = |range: &Range<u32>| range.end <= check.place;
            self.checks
                .retain(|&(index, _)| !found[index].visibility.as_ref().is_none_or(ended));
            self.most = self.checks.len() * 2;
        }
        for range in check.holds {
            self.checks.push((found.len(), self.depth));
            found.push(Binding {
                scope: scopes.at(check.place as usize),
                name: check.name.as_str().into(),
                type_name: check.class.as_str().into(),
                line: check.line,
                visibility: Some(range),
                value_byte: check.place,
                declared: true,
            });
        }
    }

    /// The `}` at `byte` ends what was checked inside of its block.
    fn close(&mut self, byte: u32, found: &mut [Binding]) {
        self.depth = self.depth.saturating_sub(1);
        self.end_within(self.depth + 1, byte, found);
    }

    /// `case` at `byte` ends what was checked at this depth or deeper.
    fn end_within(&mut self, depth: usize, byte: u32, found: &mut [Binding]) {
        let depth = depth.saturating_sub(1);
        while self
            .loops
            .last()
            .is_some_and(|&(around, _)| around >= depth)
        {
            self.loops.pop();
        }
        self.checks.retain(|&(index, inside)| {
            let Some(range) = found[index].visibility.as_mut() else {
                return false;
            };
            if inside > depth {
                range.end = range.end.min(byte);
            }
            range.end > byte
        });
    }

    /// Whether a field of `name` is checked.
    fn has_field(&self, name: &str, found: &[Binding]) -> bool {
        self.checks.iter().any(|&(index, _)| {
            let field = found[index].name.strip_prefix(name);
            field.is_some_and(|rest| rest.starts_with('.'))
        })
    }

    /// What the code at `byte` does to a name ends the checks of the name or of its fields.
    fn touched(&mut self, byte: u32, touch: &Touch, found: &mut [Binding]) {
        let loops = &self.loops;
        self.checks.retain(|&(index, _)| {
            let check = &mut found[index];
            let rest = check.name.strip_prefix(touch.name.as_str());
            let hit = match rest {
                Some("") => !touch.fields,
                Some(rest) => rest.starts_with('.'),
                None => false,
            };
            match check.visibility.as_mut() {
                Some(range) if hit && range.contains(&byte) => {
                    // The next round of a loop starts with what this one leaves behind.
                    let round = loops
                        .iter()
                        .map(|&(_, start)| start)
                        .find(|&start| start > range.start && !touch.leaves);
                    if touch.bound && rest == Some("") && round.is_none() {
                        // The binding of the new value hides the check where it holds.
                        return true;
                    }
                    range.end = range.end.min(round.unwrap_or(touch.end));
                    false
                }
                _ => true,
            }
        });
    }

    /// The function at `byte` runs later, when a field may hold something else.
    fn deferred(&mut self, byte: u32, found: &mut [Binding]) {
        self.checks.retain(|&(index, _)| {
            let check = &mut found[index];
            let field = check.name.contains('.');
            match check.visibility.as_mut() {
                Some(range) if field && range.contains(&byte) => {
                    range.end = byte;
                    false
                }
                _ => true,
            }
        });
    }
}

/// A name that gets a new value, or whose fields a call may change.
struct Touch {
    name: String,
    fields: bool,
    /// A binding states the new value.
    bound: bool,
    /// The code leaves the function with it.
    leaves: bool,
    /// The byte from which it counts.
    end: u32,
}

/// A block of code in braces.
struct Block {
    open: usize,
    close: usize,
    looped: bool,
    switched: bool,
    /// The `:` of the branch of a `switch` that is read, and the next `case` or the end.
    branch: Option<(usize, usize)>,
}

/// Names that get a value nobody states, by the place of their `$`.
struct Renewed {
    names: Vec<usize>,
    /// Up to here the names were checked.
    end: u32,
    /// From here on they hold the new value.
    from: u32,
    /// `foreach` gives it.
    looped: bool,
}

/// A function with its own names: a method, a closure, an arrow function or a function in another.
struct Function<'t> {
    /// From its parameters to its end.
    bytes: Range<u32>,
    parameters: Range<u32>,
    /// `fn (..) => ..` sees the names around it.
    arrow: bool,
    around: Option<usize>,
    captured: Vec<&'t str>,
    scope: Option<u32>,
    line: u32,
    /// The index has it as a symbol, so its names have a scope.
    named: bool,
}

/// What joins an operand to those in front of it, and the bracket around all of them.
struct Before {
    open: Option<usize>,
    and: bool,
    or: bool,
}

pub(super) fn add(source: &str, spans: &Spans, facts: &mut Facts) {
    let mut tokens: Vec<Token> = Vec::new();
    let mut docs: Vec<Doc<'_>> = Vec::new();
    for token in lex(source) {
        match token.kind {
            Tok::LineComment => {}
            Tok::BlockComment => {
                let text = &source[token.start as usize..token.end as usize];
                if text.starts_with("/**") {
                    docs.push(Doc {
                        text,
                        next: tokens.len(),
                    });
                }
            }
            _ => tokens.push(token),
        }
    }
    let words = Words::new(source, tokens);
    let scopes = Scopes::new(spans);
    let mut elements = Elements::default();
    let mut found = words.documented(&docs, &scopes, spans, facts, &mut elements);
    words.filled(&scopes, facts, &mut elements);
    words.given_back(&scopes, facts, &mut elements);
    let untyped = words.untyped(&scopes, facts, &found);
    words.properties(&scopes, facts, &mut elements, &untyped);
    words.bind_untyped(&untyped, &scopes, &mut found);
    share_items(facts, &elements);
    // Behind the last class without a name: `self` in it is not the class around it.
    let mut nameless = 0;
    let mut open = OpenChecks::default();
    let mut renewed: Vec<Binding> = Vec::new();
    let mut blocks: Vec<Block> = Vec::new();
    for at in 0..words.tokens.len() {
        if let Some(new) = words.renewed(at) {
            let (holds, leaves) = words.lasting(&blocks, new.from);
            let leaves = leaves && words.stands_alone(at);
            // In front of what a comment on the statement says: `/** @var Row $a */ foreach`.
            let place = match open.loops.last() {
                Some(&(_, start)) if new.looped => start,
                _ => words.tokens[at].start,
            };
            for dollar in new.names {
                let (name, end) = words.place(dollar);
                let touch = Touch {
                    name,
                    fields: false,
                    bound: true,
                    leaves,
                    end: new.end,
                };
                open.touched(words.tokens[dollar].start, &touch, &mut found);
                if end == dollar + 2 {
                    if let Some(part) = words.part(at, dollar, &scopes, facts, &elements) {
                        // A value of its own, no check of the one before.
                        for range in &holds {
                            let range = std::slice::from_ref(range);
                            let place = range[0].start;
                            found.extend(words.valued(&scopes, dollar, place, &part, range));
                        }
                        continue;
                    }
                    let unknown = facts::HIDING_BINDING;
                    renewed.extend(words.valued(&scopes, dollar, place, unknown, &holds));
                }
            }
        }
        match words.at(at) {
            "for" | "foreach" | "while" | "do" => {
                open.loops.push((open.depth, words.tokens[at].start));
            }
            // `if (..):` up to `else:`, `elseif (..):` or `endif`
            ":" if words.opens(at) => open.depth += 1,
            "endif" | "endfor" | "endforeach" | "endwhile" | "endswitch" => {
                open.close(words.tokens[at].start, &mut found);
            }
            "else" | "elseif" if words.continues(at) => {
                open.close(words.tokens[at].start, &mut found);
            }
            "case" | "default" if words.at(at + 1) != "=" && words.stands_alone(at) => {
                if let Some(block) = blocks.last_mut().filter(|block| block.switched) {
                    block.branch = words.branch(at, block.close);
                }
                open.end_within(open.depth, words.tokens[at].start, &mut found);
            }
            "function" | "fn" => open.deferred(words.tokens[at].start, &mut found),
            "self" | "static" | "parent" if !open.checks.is_empty() => {
                if let Some(touch) = words.own_call(at) {
                    open.touched(words.tokens[at].start, &touch, &mut found);
                }
            }
            _ => {}
        }
        match words.at(at) {
            // `$row ??= new Row();`
            "$" if words.is_word(at + 1)
                && words.at(at + 2) == "?"
                && words.at(at + 3) == "?"
                && words.at(at + 4) == "="
                && words.made(at + 5).is_some() =>
            {
                let from = words.start(words.expression_end(at + 5));
                let (holds, _) = words.lasting(&blocks, from);
                let class = words.made(at + 5).unwrap_or_default();
                let written = format!("{KEPT_OR}{class}");
                let place = words.tokens[at].start;
                found.extend(words.valued(&scopes, at, place, &written, &holds));
            }
            "$" if words.is_word(at + 1) => {
                let kept = words.is_set(at).then(|| words.kept(at)).flatten();
                if matches!(kept, Some(None)) {
                    continue;
                }
                let value = match kept {
                    None => words
                        .item(at, &scopes, facts, &elements)
                        .or_else(|| words.assignment(at, &scopes)),
                    Some(_) => None,
                };
                let followed = |value: &Binding| {
                    let path = value.type_name.strip_prefix(facts::TYPEOF_PREFIX);
                    path.and_then(|path| path.strip_suffix(facts::STEP_ITEM))
                        .is_some_and(|path| !path.trim_end_matches('.').contains('.'))
                };
                let (value, item) = match value {
                    Some(value) if followed(&value) => (None, Some(value)),
                    value => (value, None),
                };
                let (mut holds, mut leaves) = (Vec::new(), false);
                if value.is_none() && words.is_set(at) {
                    let from = words.start(words.expression_end(at + 3));
                    (holds, leaves) = words.lasting(&blocks, from);
                }
                if !open.checks.is_empty()
                    && let Some(mut touch) = words.touched(at, |name| open.has_field(name, &found))
                {
                    touch.leaves = leaves && words.stands_alone(at);
                    open.touched(words.tokens[at].start, &touch, &mut found);
                }
                let place = words.tokens[at.saturating_sub(1)].start;
                match kept.flatten() {
                    Some(other) => {
                        let written = format!("{KEPT_OR}{other}");
                        found.extend(words.valued(&scopes, at, place, &written, &holds));
                    }
                    None => match item {
                        // `$row = $rows[0];`: the resolver looks for what the list holds.
                        Some(item) => {
                            found.extend(words.valued(&scopes, at, place, &item.type_name, &holds));
                        }
                        None => {
                            let unknown = facts::HIDING_BINDING;
                            renewed.extend(words.valued(&scopes, at, place, unknown, &holds));
                        }
                    },
                }
                found.extend(value);
            }
            "{" => {
                open.depth += 1;
                blocks.push(words.block(at));
            }
            "}" => {
                open.close(words.tokens[at].start, &mut found);
                blocks.pop();
            }
            "new" => {
                if let Some(end) = words.nameless(at) {
                    nameless = nameless.max(end);
                } else if at >= nameless {
                    let made = words.own_object(at + 1, &scopes, facts);
                    facts.refs.extend(made);
                }
            }
            "foreach" if words.at(at + 1) == "(" => {
                found.extend(words.each(at + 2, &scopes, facts, &elements));
            }
            "catch" if words.at(at + 1) == "(" => {
                if let Some((written, end)) = words.written_type(at + 2)
                    && words.at(end) == "$"
                {
                    found.push(words.named(&scopes, end, written, true));
                }
            }
            _ if words.at(at + 1) == "(" && words.takes_list(at).is_some() => {
                found.extend(words.handed(at, &scopes, facts, &elements));
            }
            "instanceof" => {
                for check in words.tested(at) {
                    open.add(Some(check), &scopes, &mut found);
                }
            }
            "assertInstanceOf" if words.at(at + 1) == "(" => {
                open.add(words.asserted(at), &scopes, &mut found);
            }
            _ => {}
        }
    }
    words.indexed(&scopes, facts, &elements, &mut found);
    words.long_chains(facts);
    let place = |binding: &Binding| (binding.name, binding.line, binding.scope);
    let mut known: FastSet<_> = facts.bindings.iter().map(place).collect();
    for binding in found {
        // A check stands beside the parameter or the assignment of its line.
        if known.insert(place(&binding)) || binding.visibility.is_some() {
            facts.bindings.push(binding);
        }
    }
    words.unions(facts);
    words.keep_apart(&scopes, facts, renewed);
    words.hold_behind(facts);
    words.hand_over(&untyped, facts);
}

/// The tokens of PHP: the lexer of C-like languages without the `# comments`, which it does not
/// know.
pub(super) fn lex(source: &str) -> Vec<Token> {
    let bytes = source.as_bytes();
    let mut tokens: Vec<Token> = Vec::new();
    let (mut from, mut line) = (0, 0);
    'code: loop {
        for mut token in Lexer::new(&bytes[from..]) {
            let start = from + token.start as usize;
            token.start = start as u32;
            token.end += from as u32;
            token.line += line;
            if bytes[start] == b'#' && bytes.get(start + 1) != Some(&b'[') {
                let Some(end) = memchr::memchr(b'\n', &bytes[start..]) else {
                    break 'code;
                };
                from = start + end;
                line = token.line - 1;
                continue 'code;
            }
            tokens.push(token);
        }
        break;
    }
    tokens
}

/// Names that the code writes out: `\App\Row::MAX`, `Models\Row::all()` behind `use App\Models;`.
/// Each reference gets the full name, which starts with a backslash; one that ends with a
/// backslash is the namespace of the name of the reference.
pub(super) fn qualified(source: &str, spans: &Spans, facts: &mut Facts) {
    if !source.contains('\\') {
        return;
    }
    let tokens = lex(source)
        .into_iter()
        .filter(|token| !matches!(token.kind, Tok::LineComment | Tok::BlockComment))
        .collect();
    let words = Words::new(source, tokens);
    words.qualified(&Scopes::new(spans), facts);
    words.whole_types(source, facts);
}

impl Words<'_> {
    /// What a path starts with that is not rooted; nothing in a file of several namespaces.
    fn space_of(&self, first: &str, spaces: usize, facts: &Facts) -> Option<String> {
        let import = facts
            .imports
            .iter()
            .find(|import| match import.alias.as_deref() {
                Some(alias) => alias == first,
                None => import.names.iter().any(|known| **known == *first),
            });
        let package = facts.package.as_deref().unwrap_or("");
        let (space, name) = match import {
            Some(import) => (
                &*import.spec,
                import.names.first().map_or(first, |name| name),
            ),
            None if spaces > 1 => return None,
            None if first == "namespace" => (package, ""),
            None => (package, first),
        };
        Some(
            [space, name]
                .into_iter()
                .filter(|part| !part.is_empty())
                .collect::<Vec<_>>()
                .join("\\"),
        )
    }

    fn spaces(&self) -> usize {
        (0..self.tokens.len())
            .filter(|&at| self.at(at) == "namespace" && self.is_word(at + 1))
            .count()
    }

    /// `$parser = new Parser\Php7()` and `@var Parser\Php7`: the readers of types keep `Php7`, which
    /// alone means nothing here. It gets its full name where the file writes only one path to it.
    fn whole_types(&self, source: &str, facts: &mut Facts) {
        let spaces = self.spaces();
        let mut full: FastMap<&str, Option<String>> = FastMap::default();
        let part = |ch: char| ch.is_alphanumeric() || matches!(ch, '_' | '\\');
        for token in lex(source) {
            if matches!(token.kind, Tok::Str | Tok::RawStr) {
                continue;
            }
            if matches!(token.kind, Tok::LineComment | Tok::BlockComment) {
                let text = &source[token.start as usize..token.end as usize];
                for path in text
                    .split(|ch| !part(ch))
                    .filter(|path| path.contains('\\'))
                {
                    self.whole_type(path, spaces, facts, &mut full);
                }
            }
        }
        let mut at = 0;
        while at < self.tokens.len() {
            let first = at;
            while self.is_word(at)
                && self.at(at + 1) == "\\"
                && self.is_word(at + 2)
                && self.joined(at)
            {
                at += 2;
            }
            let before = first.checked_sub(1).map_or("", |before| self.at(before));
            if at > first && !matches!(before, "\\" | "namespace") {
                let path =
                    &self.text[self.tokens[first].start as usize..self.tokens[at].end as usize];
                self.whole_type(path, spaces, facts, &mut full);
            } else if at == first
                && self.is_word(at)
                && !matches!(before, "\\" | ">" | ":" | "function" | "const" | "$")
            {
                // `Php7` by itself is the one of this namespace.
                full.insert(self.at(at), None);
            }
            at += 1;
        }
        full.retain(|_, path| path.is_some());
        if full.is_empty() {
            return;
        }
        let whole = |written: &str| -> Option<String> {
            let (mark, class) = match written.strip_prefix('?') {
                Some(class) => ("?", class),
                None => ("", written),
            };
            Some(format!("{mark}{}", full.get(class)?.as_deref()?))
        };
        for binding in &mut facts.bindings {
            let written = binding.type_name.as_str();
            if written.contains('|') {
                let parts = written.split('|');
                let parts = parts.map(|part| whole(part).unwrap_or_else(|| part.to_owned()));
                binding.type_name = parts.collect::<Vec<_>>().join("|").into();
            } else if let Some(class) = whole(written) {
                binding.type_name = class.into();
            }
        }
        for field in facts.fields.iter_mut().flat_map(|field| &mut field.types) {
            if let Some(class) = whole(field) {
                *field = class;
            }
        }
    }

    fn whole_type<'s>(
        &self,
        path: &'s str,
        spaces: usize,
        facts: &Facts,
        full: &mut FastMap<&'s str, Option<String>>,
    ) {
        let Some((first, rest)) = path.split_once('\\') else {
            return;
        };
        let Some((_, last)) = path.rsplit_once('\\') else {
            return;
        };
        if first.is_empty() || last.is_empty() {
            return;
        }
        let imported = facts.imports.iter().any(|import| match &import.alias {
            Some(alias) => alias.as_str() == last,
            None => import.names.iter().any(|known| **known == *last),
        });
        let class = self
            .space_of(first, spaces, facts)
            .map(|space| format!("\\{space}\\{rest}"));
        full.insert(path, class.clone());
        let class = class.filter(|_| !imported);
        full.entry(last)
            .and_modify(|known| {
                if *known != class {
                    *known = None;
                }
            })
            .or_insert(class);
    }

    fn qualified(&self, scopes: &Scopes<'_>, facts: &mut Facts) {
        let spaces = self.spaces();
        // By the place of the name, and of the member behind its `::`.
        let mut names: FastMap<u32, String> = FastMap::default();
        let mut members: FastMap<u32, String> = FastMap::default();
        let mut written: FastMap<&str, String> = FastMap::default();
        let read: FastSet<u32> = facts.refs.iter().map(|reference| reference.byte).collect();
        // `$x instanceof \App\Row`, `\App\Row::$count`: uses that no other reader states.
        let mut added: Vec<Ref> = Vec::new();
        let mut at = 0;
        while at < self.tokens.len() {
            let start = at;
            let rooted = self.at(at) == "\\";
            at += usize::from(rooted);
            if !self.is_word(at) {
                at = start + 1;
                continue;
            }
            let first = at;
            while self.at(at + 1) == "\\" && self.is_word(at + 2) && self.joined(at) {
                at += 2;
            }
            let last = at;
            at += 1;
            // `use Traits\Date;` in the body of a class takes a trait.
            let in_class = scopes
                .at(self.tokens[start].start as usize)
                .is_some_and(|scope| facts.symbols[scope as usize].kind().is_type());
            let declares = start.checked_sub(1).is_some_and(|before| {
                matches!(self.at(before), "namespace" | "function" | "const")
                    || self.at(before) == "use" && !in_class
            });
            if last == first && !rooted || declares {
                continue;
            }
            let path =
                &self.text[self.tokens[first].start as usize..self.tokens[last].end as usize];
            let full = if rooted {
                format!("\\{path}")
            } else {
                let Some(space) = self.space_of(self.at(first), spaces, facts) else {
                    continue;
                };
                let full = format!("\\{space}{}", &path[self.at(first).len()..]);
                written.insert(path, full.clone());
                full
            };
            let name = self.at(last);
            names.insert(
                self.tokens[last].start,
                full[..full.len() - name.len()].to_owned(),
            );
            let known = self.at(last + 1) == "(" || read.contains(&self.tokens[last].start);
            let space = names[&self.tokens[last].start].clone();
            if self.at(last + 1) == ":" && self.at(last + 2) == ":" {
                let member = last + 3 + usize::from(self.at(last + 3) == "$");
                if let Some(member) = self.tokens.get(member) {
                    members.insert(member.start, full);
                }
            }
            if !known {
                added.push(Ref {
                    kind: RefKind::Type,
                    name: name.into(),
                    qualifier: Some(space.into()),
                    scope: scopes.at(self.tokens[last].start as usize),
                    line: self.tokens[last].line,
                    arity: NO_ARITY,
                    byte: self.tokens[last].start,
                });
            }
        }
        for reference in &mut facts.refs {
            let Some(qualifier) = reference.qualifier.as_deref() else {
                if let Some(space) = names.get(&reference.byte) {
                    reference.qualifier = Some(space.as_str().into());
                }
                continue;
            };
            let head = qualifier
                .find(|ch: char| !(ch.is_alphanumeric() || matches!(ch, '_' | '\\')))
                .unwrap_or(qualifier.len());
            if let Some(full) = written.get(&qualifier[..head]) {
                reference.qualifier = Some(format!("{full}{}", &qualifier[head..]).into());
            } else if head == qualifier.len()
                && let Some(full) = members.get(&reference.byte)
            {
                reference.qualifier = Some(full.as_str().into());
            }
        }
        facts.refs.extend(added);
    }
}

/// `Row` of `?\Shop\Row`, `Row|null` and `Row<int>`; nothing for a union, an array or a scalar.
fn class_of(written: &str) -> Option<String> {
    let mut classes = parts(written, '|')
        .into_iter()
        .filter(|part| *part != "null");
    let one = classes.next()?;
    if classes.next().is_some() {
        return None;
    }
    let one = one.trim_start_matches('?');
    let name = one.split('<').next()?;
    if name.ends_with(']') || name.contains(['(', '{', '&', '$']) && name != "$this" {
        return None;
    }
    let last = name.rsplit('\\').next()?;
    let known = matches!(
        last,
        "" | "array"
            | "list"
            | "iterable"
            | "int"
            | "string"
            | "bool"
            | "float"
            | "mixed"
            | "callable"
            | "object"
            | "void"
            | "never"
            | "true"
            | "false"
            | "null"
            | "resource"
            | "scalar"
            | "T"
            | "class-string"
    );
    // `\Shop\Row` says which `Row`.
    (!known).then(|| if name.starts_with('\\') { name } else { last }.to_owned())
}

/// Whether a documented class can say more than the class in the code.
fn narrows(class: &str, native: &Binding) -> bool {
    let is_class = |name: &str| name.starts_with(|ch: char| ch.is_ascii_uppercase() || ch == '\\');
    let last = |name: &str| name.rsplit('\\').next().unwrap_or_default().to_owned();
    let written = native.type_name.as_str();
    native.value_byte < u32::MAX - 2
        && is_class(class)
        && is_class(written)
        && last(class) != last(written)
}

/// Whether a statement with this first word ends the run of its block.
fn leaves(word: &str) -> bool {
    matches!(
        word,
        "return" | "throw" | "continue" | "break" | "exit" | "die"
    )
}

/// `Row` of `Row[]`, `array<string, Row>`, `list<Row>` and `Collection<int, Row>`.
fn element_of(written: &str) -> Option<String> {
    let mut found = parts(written, '|').into_iter().filter_map(|part| {
        let part = part.trim_start_matches('?');
        if let Some(element) = part.strip_suffix("[]") {
            return class_of(element.trim_start_matches('(').trim_end_matches(')'));
        }
        let (_, arguments) = part.strip_suffix('>')?.split_once('<')?;
        class_of(parts(arguments, ',').last()?.trim())
    });
    let element = found.next()?;
    found.all(|other| other == element).then_some(element)
}

/// The text between the separators outside of brackets.
fn parts(written: &str, separator: char) -> Vec<&str> {
    let (mut depth, mut start, mut found) = (0_i32, 0, Vec::new());
    for (at, ch) in written.char_indices() {
        match ch {
            '<' | '(' | '{' | '[' => depth += 1,
            '>' | ')' | '}' | ']' => depth -= 1,
            _ if ch == separator && depth == 0 => {
                found.push(written[start..at].trim());
                start = at + 1;
            }
            _ => {}
        }
    }
    found.push(written[start..].trim());
    found
}

/// The type at the start of a documentation line: spaces inside of brackets belong to it.
fn documented_type(line: &str) -> (&str, &str) {
    let mut depth = 0_i32;
    for (at, ch) in line.char_indices() {
        match ch {
            '<' | '(' | '{' | '[' => depth += 1,
            '>' | ')' | '}' | ']' => depth -= 1,
            _ if ch.is_whitespace() && depth <= 0 => return (&line[..at], line[at..].trim_start()),
            _ => {}
        }
    }
    (line, "")
}

/// The type or call that a path stands for.
fn type_of(path: &str) -> Option<String> {
    if path == "$this" {
        return None;
    }
    if path.ends_with("()") {
        return Some(path.to_owned());
    }
    Some(format!("{}{path}", facts::TYPEOF_PREFIX))
}

impl Words<'_> {
    /// What the comments state, as bindings, fields and element types.
    fn documented(
        &self,
        docs: &[Doc<'_>],
        scopes: &Scopes<'_>,
        spans: &Spans,
        facts: &mut Facts,
        elements: &mut Elements,
    ) -> Vec<Binding> {
        let mut found = Vec::new();
        for doc in docs {
            let Some(next) = self.tokens.get(doc.next) else {
                continue;
            };
            // The function, class or property behind the comment, its attributes aside.
            let mut at = doc.next;
            while self.at(at) == "#" && self.at(at + 1) == "[" {
                let Some(end) = self.behind(at + 1) else {
                    break;
                };
                at = end;
            }
            let start = self.tokens.get(at).map_or(next.start, |token| token.start) as usize;
            let mut head = at;
            while matches!(
                self.at(head),
                "public"
                    | "protected"
                    | "private"
                    | "static"
                    | "final"
                    | "abstract"
                    | "readonly"
                    | "var"
            ) {
                head += 1;
            }
            let declared = spans
                .iter()
                .position(|&(first, _)| first == start || first == next.start as usize)
                .and_then(|symbol| u32::try_from(symbol).ok());
            let around = scopes.at(start);
            let class = around.filter(|&scope| facts.symbols[scope as usize].kind().is_type());
            for line in doc.text.lines() {
                let line = line
                    .trim_start_matches(|ch: char| ch.is_whitespace() || ch == '*' || ch == '/');
                let line = line.trim_end_matches("*/").trim_end();
                let Some((tag, rest)) = line.split_once(char::is_whitespace) else {
                    continue;
                };
                let tag = tag
                    .trim_start_matches("@phpstan-")
                    .trim_start_matches("@psalm-");
                let (written, rest) = documented_type(rest.trim_start());
                let variable = rest.split_whitespace().next().unwrap_or_default();
                let variable = variable.trim_start_matches(['&', '.']);
                let is_variable = variable.starts_with('$');
                match tag.trim_start_matches('@') {
                    // `@method static Query where(string $name)` of a class
                    "method" => {
                        let is_name = |text: &str| {
                            text.split('(').next().is_some_and(|name| {
                                !name.is_empty()
                                    && name
                                        .bytes()
                                        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
                            })
                        };
                        let (written, name) = match written {
                            "static"
                                if !rest
                                    .split_whitespace()
                                    .next()
                                    .is_some_and(|word| word.contains('(')) =>
                            {
                                documented_type(rest)
                            }
                            _ => (written, rest),
                        };
                        let gives = match written {
                            "$this" | "static" | "self" => Some("$this".to_owned()),
                            _ => class_of(written),
                        };
                        let class = declared
                            .filter(|&class| facts.symbols[class as usize].kind().is_type());
                        if let (Some(class), Some(gives), true) = (class, gives, is_name(name))
                            && let Some((name, _)) = name.split_once('(')
                        {
                            let key = (Some(class), format!("{DOCUMENTED}{name}()"));
                            elements.insert(key, Some(gives));
                        }
                    }
                    "param" if is_variable && self.at(head) == "function" => {
                        let Some(function) = declared else {
                            continue;
                        };
                        if let Some(element) = element_of(written) {
                            elements.insert((declared, variable.to_owned()), Some(element));
                        }
                        let line = facts.symbols[function as usize].line;
                        let native = facts.bindings.iter().find(|known| {
                            known.scope == declared
                                && known.name == variable
                                && known.line <= line + 40
                                && !matches!(
                                    known.type_name.as_str(),
                                    "array" | "iterable" | "mixed" | "object" | "static"
                                )
                        });
                        let Some(class) = class_of(written) else {
                            continue;
                        };
                        // `@param Row $node` of `Node $node`: the resolver takes the narrower one.
                        let (line, visibility, value_byte) = match native {
                            None => (line, None, NO_BYTE),
                            Some(native) if narrows(&class, native) => (
                                native.line,
                                Some(native.value_byte + 2..u32::MAX),
                                native.value_byte + 1,
                            ),
                            Some(_) => continue,
                        };
                        found.push(Binding {
                            scope: declared,
                            name: variable.into(),
                            type_name: class.into(),
                            line,
                            visibility,
                            value_byte,
                            declared: false,
                        });
                    }
                    "return" if self.at(head) == "function" => {
                        let Some(function) = declared else {
                            continue;
                        };
                        let symbol = &facts.symbols[function as usize];
                        if let Some(element) = element_of(written) {
                            if symbol.parent.is_none() {
                                elements.insert((declared, "()".to_owned()), Some(element.clone()));
                            }
                            elements
                                .entry((symbol.parent, format!("{}()", symbol.name)))
                                .or_insert(Some(element));
                        }
                        let native = facts.bindings.iter().any(|known| {
                            known.scope == declared
                                && known.name.is_empty()
                                && !matches!(
                                    known.type_name.as_str(),
                                    "array" | "iterable" | "mixed" | "object"
                                )
                        });
                        if !native && let Some(class) = class_of(written) {
                            let line = symbol.line;
                            facts
                                .bindings
                                .retain(|known| known.scope != declared || !known.name.is_empty());
                            facts.bindings.push(Binding {
                                scope: declared,
                                name: String::new().into(),
                                type_name: if class == "$this" {
                                    "static".into()
                                } else {
                                    class.into()
                                },
                                line,
                                visibility: None,
                                value_byte: NO_BYTE,
                                declared: true,
                            });
                        }
                    }
                    "var" => {
                        // `/** @var Row $row */` in code, or the type of the property behind it.
                        let property = (head..head + 8)
                            .take_while(|&index| !matches!(self.at(index), ";" | "=" | "("))
                            .find(|&index| self.at(index) == "$");
                        if let Some(class) = class {
                            let Some(property) = property else {
                                continue;
                            };
                            let name = self.at(property + 1);
                            if let Some(element) = element_of(written) {
                                elements.insert((Some(class), name.to_owned()), Some(element));
                            }
                            if let Some(written) = class_of(written) {
                                set_field(facts, class, name, written);
                            }
                        } else {
                            let name = if is_variable {
                                variable.to_owned()
                            } else if property == Some(head) {
                                format!("${}", self.at(head + 1))
                            } else {
                                continue;
                            };
                            if let Some(element) = element_of(written) {
                                elements.insert((around, name.clone()), Some(element));
                            }
                            if let Some(written) = class_of(written) {
                                found.push(Binding {
                                    scope: around,
                                    name: name.into(),
                                    type_name: written.into(),
                                    line: next.line,
                                    visibility: None,
                                    // Behind the value that the statement gives it.
                                    value_byte: next.end,
                                    declared: false,
                                });
                            }
                        }
                    }
                    "property" | "property-read" | "property-write" if is_variable => {
                        let Some(class) = declared else {
                            continue;
                        };
                        if let Some(element) = element_of(written) {
                            elements.insert((Some(class), variable[1..].to_owned()), Some(element));
                        }
                        if let Some(written) = class_of(written) {
                            set_field(facts, class, &variable[1..], written);
                        }
                    }
                    _ => {}
                }
            }
        }
        found
    }

    /// `$this->rows = new Rows()` and `$this->rows = $rows` with a typed parameter, for a property
    /// that states no type.
    fn properties(
        &self,
        scopes: &Scopes<'_>,
        facts: &mut Facts,
        elements: &mut Elements,
        untyped: &[handed::Untyped],
    ) {
        // `private Row $row;` holds rows, whatever gives them.
        let stated: FastSet<(u32, String)> = facts
            .fields
            .iter()
            .flat_map(|group| {
                let typed = group.names.iter().zip(&group.types);
                typed
                    .filter(|(_, kind)| !kind.is_empty())
                    .filter_map(|(name, _)| Some((group.owner, name.text()?.to_owned())))
            })
            .collect();
        for at in 0..self.tokens.len() {
            if self.at(at) != "$"
                || self.at(at + 1) != "this"
                || self.at(at + 2) != "-"
                || self.at(at + 3) != ">"
                || !self.is_word(at + 4)
                || self.at(at + 5) != "="
                || matches!(self.at(at + 6), "=" | ">")
            {
                continue;
            }
            let Some(method) = scopes.at(self.tokens[at].start as usize) else {
                continue;
            };
            let Some(class) = facts.symbols[method as usize].parent else {
                continue;
            };
            let written = if self.at(at + 6) == "new" {
                self.path(at + 6)
                    .filter(|(path, end)| self.at(*end) == ";" && !path.contains(['.', '(']))
                    .map(|(path, _)| path)
            } else if self.at(at + 6) == "$" && self.at(at + 8) == ";" {
                let name = format!("${}", self.at(at + 7));
                facts
                    .bindings
                    .iter()
                    .find(|known| known.scope == Some(method) && known.name == name.as_str())
                    .map(|known| known.type_name.to_string())
                    .filter(|written| class_of(written).is_some() && !written.contains([':', '(']))
                    .or_else(|| self.handed_property(untyped, method, self.at(at + 7)))
            } else {
                None
            };
            if let Some(written) = written {
                set_field(facts, class, self.at(at + 4), written);
            } else if self.at(at + 6) != "null"
                && !stated.contains(&(class, self.at(at + 4).to_owned()))
            {
                // Something else may stand in the property as well.
                let name = format!("{}{}", facts::UNSURE_PROPERTY, self.at(at + 4));
                elements.insert((Some(class), name), Some("?".to_owned()));
            }
        }
    }

    /// `$row =` at `at`, but not `self::$row =`.
    fn is_set(&self, at: usize) -> bool {
        self.at(at + 2) == "="
            && !matches!(self.at(at + 3), "=" | ">")
            && !(at > 1 && self.at(at - 1) == ":" && self.at(at - 2) == ":")
    }

    /// The name at `dollar` has a new value in the ranges `holds`. `place` stands in front of any
    /// value that another reader knows for the same statement.
    fn valued(
        &self,
        scopes: &Scopes<'_>,
        dollar: usize,
        place: u32,
        written: &str,
        holds: &[Range<u32>],
    ) -> Vec<Binding> {
        let value = |range: &Range<u32>| Binding {
            scope: scopes.at(self.tokens[dollar].start as usize),
            name: format!("${}", self.at(dollar + 1)).into(),
            type_name: written.into(),
            line: self.tokens[dollar].line,
            visibility: Some(range.clone()),
            value_byte: place,
            declared: false,
        };
        holds.iter().map(value).collect()
    }

    /// What `$row = ..` at `at` leaves of the value before. `Some(None)`: all of it, for `clone
    /// $row` and for `null`, on which no call runs. `Some(class)`: that or an object of the class,
    /// for `$row ?? new Row()`, `$row ?: ..` and `$x ? $row : ..`.
    fn kept(&self, at: usize) -> Option<Option<String>> {
        let (from, end) = (at + 3, self.expression_end(at + 3));
        let is_null = |part: &Range<usize>| {
            part.len() == 1 && self.at(part.start).eq_ignore_ascii_case("null")
        };
        let is_same = |part: &Range<usize>| {
            part.len() == 2
                && self.at(part.start) == "$"
                && self.at(part.start + 1) == self.at(at + 1)
        };
        if is_null(&(from..end)) || self.at(from) == "clone" && is_same(&(from + 1..end)) {
            return Some(None);
        }
        let mut question = from;
        while question < end && (self.at(question) != "?" || self.at(question + 1) == "-") {
            question = match self.at(question) {
                "(" | "[" | "{" => self.behind(question)?,
                _ => question + 1,
            };
        }
        let (one, other) = match self.at(question + 1) {
            _ if question >= end => return None,
            "?" | ":" => (from..question, question + 2..end),
            _ => {
                let colon = self.other_branch(question + 1)?;
                (question + 1..colon, colon + 1..end)
            }
        };
        let other = match (is_same(&one), is_same(&other)) {
            (true, true) => return Some(None),
            (true, false) => other,
            (false, true) => one,
            (false, false) => return None,
        };
        if is_null(&other) || self.at(other.start) == "throw" {
            return Some(None);
        }
        let made = (self.at(other.start) == "new")
            .then(|| self.written_type(other.start + 1))
            .flatten()
            .filter(|&(_, behind)| {
                behind == other.end
                    || self.at(behind) == "(" && self.behind(behind) == Some(other.end)
            });
        Some(Some(made.map(|(class, _)| class).unwrap_or_default()))
    }

    /// The block that starts at `open`; one without an end reaches to the end of the file.
    fn block(&self, open: usize) -> Block {
        let word = open
            .checked_sub(1)
            .map_or("", |before| match self.at(before) {
                ")" => self
                    .opening(before)
                    .and_then(|open| open.checked_sub(1))
                    .map_or("", |head| self.at(head)),
                word => word,
            });
        Block {
            open,
            close: self.partner(open).unwrap_or(self.tokens.len()),
            looped: matches!(word, "for" | "foreach" | "while" | "do"),
            switched: word == "switch",
            branch: None,
        }
    }

    /// The `:` or `;` behind the `case` at `at`, and the next `case` or the end of the `switch`.
    fn branch(&self, at: usize, close: usize) -> Option<(usize, usize)> {
        let mut label = None;
        let mut next = at + 1;
        while next < close {
            match self.at(next) {
                "(" | "[" | "{" => {
                    next = self.behind(next)?;
                    continue;
                }
                ":" if self.at(next + 1) == ":" => next += 1,
                ":" | ";" if label.is_none() => label = Some(next),
                "case" => break,
                "default" if self.at(next + 1) != "=" => break,
                _ => {}
            }
            next += 1;
        }
        Some((label?, next.min(close)))
    }

    /// Where a value given at the byte `from` inside of `blocks` is still there, and whether the
    /// function ends with it before the next round of a loop. A block that leaves takes the value
    /// along, `break` and `continue` carry it behind the loop, and the other branches of an `if`
    /// never see it.
    fn lasting(&self, blocks: &[Block], mut from: u32) -> (Vec<Range<u32>>, bool) {
        let mut holds = Vec::new();
        let (mut inner, mut looped) = (blocks.len(), false);
        while let Some(index) = inner.checked_sub(1) {
            let block = &blocks[index];
            inner = index;
            let whole = (block.open, block.close);
            for (open, close) in block.branch.into_iter().chain([whole]) {
                let last = (open..close.saturating_sub(1))
                    .rev()
                    .find(|&at| at == open || matches!(self.at(at), ";" | "{" | "}"));
                let word = last.map_or("", |last| self.at(last + 1));
                let next = self.at(close + 1);
                if matches!(next, "catch" | "finally") {
                    continue;
                }
                match word {
                    "return" | "throw" | "exit" | "die" => {
                        holds.push(from..self.start(close));
                        return (holds, !looped);
                    }
                    "break" | "continue" => {
                        holds.push(from..self.start(close));
                        let around = blocks[..=index].iter().rposition(|around| {
                            around.looped || around.switched && word == "break"
                        });
                        let Some(around) = around else {
                            return (holds, false);
                        };
                        from = self.start(blocks[around].close);
                        looped = true;
                        inner = around;
                        break;
                    }
                    _ if matches!(next, "else" | "elseif") && close == block.close => {
                        holds.push(from..self.start(close));
                        from = self.start(self.last_branch(close));
                    }
                    _ => {}
                }
            }
            looped |= block.looped;
        }
        holds.push(from..u32::MAX);
        (holds, false)
    }

    /// The `}` of the last branch of the `if` with a branch that ends at `close`.
    fn last_branch(&self, close: usize) -> usize {
        let mut last = close;
        loop {
            let mut next = match self.at(last + 1) {
                "else" => last + 2 + usize::from(self.at(last + 2) == "if"),
                "elseif" => last + 2,
                _ => return last,
            };
            if self.at(next) == "(" {
                next = self.behind(next).unwrap_or(self.tokens.len());
            }
            match self.partner(next).filter(|_| self.at(next) == "{") {
                Some(close) => last = close,
                None => return last,
            }
        }
    }

    /// Whether the `:` at `at` opens a block that `endif`, `endforeach` and the like end.
    fn opens(&self, at: usize) -> bool {
        let Some(before) = at.checked_sub(1) else {
            return false;
        };
        let head = match self.at(before) {
            "else" => return true,
            ")" => self.opening(before).and_then(|open| open.checked_sub(1)),
            _ => None,
        };
        head.is_some_and(|head| {
            // `function for(): array`
            (head == 0 || self.at(head - 1) != "function")
                && matches!(
                    self.at(head),
                    "if" | "elseif" | "for" | "foreach" | "while" | "switch"
                )
        })
    }

    /// Whether `else` or `elseif` at `at` ends one block without braces and opens the next.
    fn continues(&self, at: usize) -> bool {
        let head = at + 1;
        let behind = match self.at(head) {
            "(" => self.behind(head).unwrap_or(head),
            _ => head,
        };
        self.at(behind) == ":"
    }

    /// Whether the statement at `first` runs whenever its block does: no branch without braces is
    /// around it.
    fn stands_alone(&self, first: usize) -> bool {
        let Some(before) = first.checked_sub(1) else {
            return true;
        };
        match self.at(before) {
            ";" | "{" | "}" | "php" => true,
            ":" => {
                self.opens(before)
                    || self.at(before.saturating_sub(1)) == "default"
                    || (before.saturating_sub(12)..before)
                        .rev()
                        .take_while(|&at| !matches!(self.at(at), ";" | "{" | "}" | "?"))
                        .any(|at| self.at(at) == "case")
            }
            _ => false,
        }
    }

    /// All functions in the order of the text.
    fn functions(&self, scopes: &Scopes<'_>, facts: &Facts) -> Vec<Function<'_>> {
        let mut found: Vec<Function<'_>> = Vec::new();
        for at in 0..self.tokens.len() {
            let arrow = self.at(at) == "fn";
            // `$row->fn()`, `function fn()`
            let member = at > 0 && self.at(at - 1) == "function"
                || at > 1 && matches!(self.at(at - 1), ">" | ":") && !self.leads(at - 1);
            if !arrow && self.at(at) != "function" || member {
                continue;
            }
            let mut open = at + 1 + usize::from(self.at(at + 1) == "&");
            open += usize::from(!arrow && self.is_word(open));
            if self.at(open) != "(" {
                continue;
            }
            let Some(parameters) = self.behind(open) else {
                continue;
            };
            let mut body = parameters;
            let mut captured = Vec::new();
            if self.at(body) == "use" && self.at(body + 1) == "(" {
                let end = self.behind(body + 1).unwrap_or(self.tokens.len());
                captured.extend(
                    (body..end)
                        .filter(|&at| self.at(at) == "$")
                        .map(|at| self.at(at + 1)),
                );
                body = end;
            }
            // Behind the type of the result.
            let begins = |at: usize| match self.at(at) {
                "" | "{" | "}" | ";" | "function" => true,
                "=" => self.at(at + 1) == ">",
                _ => false,
            };
            while !begins(body) {
                body += 1;
            }
            let end = match self.at(body) {
                "{" => self
                    .behind(body)
                    .map_or(u32::MAX, |end| self.tokens[end - 1].end),
                "=" => self.start(self.expression_end(body + 2)),
                _ => continue,
            };
            let start = self.tokens[open].start;
            let mut around = found.len().checked_sub(1);
            while let Some(index) = around
                && found[index].bytes.end <= start
            {
                around = found[index].around;
            }
            let scope = scopes.at(start as usize);
            let symbol = scope.and_then(|scope| facts.symbols.get(scope as usize));
            let named = scope != around.and_then(|index| found[index].scope)
                && symbol.is_some_and(|symbol| symbol.kind().is_callable());
            let line = self.tokens[at].line;
            found.push(Function {
                bytes: start..end,
                parameters: start..self.tokens[parameters - 1].end,
                arrow,
                around,
                captured,
                scope,
                line: symbol
                    .filter(|_| named)
                    .map_or(line, |symbol| symbol.line.min(line)),
                named,
            });
        }
        found
    }

    /// Whether the token at `at` is the end of `=>` or a single `:`, no `->` and no `::`.
    fn leads(&self, at: usize) -> bool {
        let before = at.checked_sub(1).map_or("", |before| self.at(before));
        match self.at(at) {
            ">" => before != "-",
            _ => before != ":",
        }
    }

    /// `$row = $row->next()`: the right side reads what `$row` was before, so the new value holds
    /// behind it.
    fn hold_behind(&self, facts: &mut Facts) {
        for binding in &mut facts.bindings {
            let value = binding.type_name.as_str();
            let value = value.strip_prefix(facts::TYPEOF_PREFIX).unwrap_or(value);
            let own = value
                .strip_prefix(binding.name.as_str())
                .is_some_and(|rest| rest.starts_with('.'));
            if !own || binding.declared || binding.value_byte == NO_BYTE {
                continue;
            }
            let at = self
                .tokens
                .partition_point(|token| token.start < binding.value_byte);
            let start = self.start(self.expression_end(at));
            let range = binding.visibility.get_or_insert(start..u32::MAX);
            range.start = range.start.max(start);
        }
    }

    /// Every function has its own names. What a closure binds ends with it, and a name of the code
    /// around it means something else in it unless `use` or an arrow function takes it along.
    /// `renewed` names count where something was known of them.
    fn keep_apart(&self, scopes: &Scopes<'_>, facts: &mut Facts, renewed: Vec<Binding>) {
        let functions = self.functions(scopes, facts);
        let owner_of = |byte: u32| -> Option<usize> {
            let mut owner = functions
                .partition_point(|function| function.bytes.start <= byte)
                .checked_sub(1);
            while let Some(index) = owner
                && functions[index].bytes.end <= byte
            {
                owner = functions[index].around;
            }
            owner
        };
        let end_in = |binding: &mut Binding, owner: Option<usize>| {
            let Some(function) = owner.map(|index| &functions[index]) else {
                return;
            };
            if !function.named {
                let start = binding.value_byte;
                let range = binding.visibility.get_or_insert(start..u32::MAX);
                range.end = range.end.min(function.bytes.end);
            }
        };
        // The first place where a function binds a name.
        let mut bound: FastMap<(Option<usize>, Name), u32> = FastMap::default();
        let mut documented: FastSet<(Option<u32>, Name)> = FastSet::default();
        for binding in &mut facts.bindings {
            if binding.name.is_empty() {
                continue;
            }
            let name = binding.name;
            if binding.value_byte == NO_BYTE {
                documented.insert((binding.scope, name));
                continue;
            }
            let owner = owner_of(binding.value_byte);
            end_in(binding, owner);
            let first = bound.entry((owner, name)).or_insert(binding.value_byte);
            *first = binding.value_byte.min(*first);
        }
        // Whether the function or one around it binds the name in front of `byte`.
        let known = |owner: Option<usize>, name: Name, byte: u32| -> bool {
            // No one writes so many functions inside of each other.
            const DEEPEST: usize = 100;
            let mut key = (owner, name);
            for _ in 0..DEEPEST {
                if bound.get(&key).is_some_and(|&first| first < byte) {
                    return true;
                }
                let Some(index) = key.0 else {
                    return false;
                };
                key.0 = functions[index].around;
            }
            false
        };
        for mut binding in renewed {
            let owner = owner_of(binding.value_byte);
            // `function (Row $a = null)` states a default.
            let default = owner
                .is_some_and(|index| functions[index].parameters.contains(&binding.value_byte));
            let stated = known(owner, binding.name, binding.value_byte)
                || documented.contains(&(binding.scope, binding.name));
            if stated && !default {
                end_in(&mut binding, owner);
                facts.bindings.push(binding);
            }
        }
        let nested = functions.iter().any(|function| function.around.is_some());
        if nested || bound.keys().any(|(owner, _)| owner.is_none()) {
            let mut seen: FastSet<(usize, &str)> = FastSet::default();
            let mut hidden: Vec<String> = vec![String::new(); functions.len()];
            for at in 0..self.tokens.len() {
                let name = self.at(at + 1);
                if self.at(at) != "$" || !self.is_word(at + 1) || name == "this" {
                    continue;
                }
                let byte = self.tokens[at].start;
                let Some(owner) = owner_of(byte) else {
                    continue;
                };
                let function = &functions[owner];
                if function.arrow && !function.parameters.contains(&byte)
                    || function.captured.contains(&name)
                    || !seen.insert((owner, name))
                {
                    continue;
                }
                let name: Name = format!("${name}").into();
                let own = function.named && documented.contains(&(function.scope, name));
                if !own && known(function.around, name, function.bytes.start) {
                    hidden[owner].push(' ');
                    hidden[owner].push_str(&name);
                }
            }
            // One binding per function: how many of them back the one around it stands, and the
            // names (`Index::php_hiding`).
            let mut stored: Vec<Option<usize>> = vec![None; functions.len()];
            let mut count: FastMap<Option<u32>, usize> = FastMap::default();
            for (index, function) in functions.iter().enumerate() {
                if hidden[index].is_empty() {
                    continue;
                }
                let own = count.entry(function.scope).or_default();
                stored[index] = Some(*own);
                let mut around = function.around;
                while let Some(outer) = around
                    && stored[outer].is_none()
                {
                    around = functions[outer].around;
                }
                let back = around
                    .filter(|&outer| functions[outer].scope == function.scope)
                    .and_then(|outer| stored[outer])
                    .map_or(0, |outer| *own - outer);
                *own += 1;
                facts.bindings.push(Binding {
                    scope: function.scope,
                    name: facts::HIDING_BINDING.into(),
                    type_name: format!("{back}{}", hidden[index]).into(),
                    line: function.line,
                    visibility: Some(function.bytes.clone()),
                    value_byte: function.bytes.start,
                    declared: false,
                });
            }
        }
        // The stored form of the facts allows no empty range.
        facts.bindings.retain(|binding| {
            let range = binding.visibility.as_ref();
            range.is_none_or(|range| range.start < range.end)
        });
    }

    /// `$row = $this->load(1);`
    fn assignment(&self, at: usize, scopes: &Scopes<'_>) -> Option<Binding> {
        let starts = at == 0
            || matches!(
                self.at(at - 1),
                ";" | "{" | "}" | "(" | "," | ")" | ":" | "=" | "php"
            );
        if !starts || !self.is_set(at) || self.at(at + 3) == "&" {
            return None;
        }
        // `$row = (new Row($id));`
        let grouped = self.at(at + 3) == "("
            && self.at(at + 4) == "new"
            && self
                .behind(at + 3)
                .is_some_and(|end| matches!(self.at(end), ";" | "," | ")" | "]"));
        // `$row = $old ? new Row() : $this->load();`: a new object tells more than a call.
        if let Some(class) = self.chosen(at + 3) {
            return Some(self.named(scopes, at, class, false));
        }
        let (path, end) = self.path(at + 3 + usize::from(grouped))?;
        let end = end + usize::from(grouped);
        // `$a = $b->load() ?? $c`, but not `$a = $b->is() ? 1 : 2`.
        let alternative = self.at(end) == "?" && self.at(end + 1) == "?";
        if !alternative && !matches!(self.at(end), ";" | "," | ")" | "]") {
            return None;
        }
        let made =
            matches!(self.at(at + 3 + usize::from(grouped)), "new") && !path.contains(['.', '(']);
        let written = if made { path } else { type_of(&path)? };
        Some(self.named(scopes, at, written, false))
    }

    /// The class of the new object that `test ? new Row() : other` gives, if it names one alone.
    fn chosen(&self, from: usize) -> Option<String> {
        let mut at = from;
        let mut question = None;
        while !matches!(self.at(at), ";" | "" | "," | ")" | "]" | "}") {
            match (self.at(at), self.at(at + 1)) {
                ("(" | "[" | "{", _) => at = self.behind(at)?,
                ("?", "?") => return None,
                ("?", next) if next != "-" && question.is_none() => {
                    question = Some(at);
                    at += 1;
                }
                (":", ":") => at += 2,
                (":", _) if let Some(question) = question => {
                    let first = (self.at(question + 1) == "new").then(|| self.path(question + 1));
                    let second = (self.at(at + 1) == "new").then(|| self.path(at + 1));
                    let class = |made: Option<Option<(String, usize)>>| {
                        made.flatten()
                            .map(|(path, _)| path)
                            .filter(|path| !path.contains(['.', '(']))
                    };
                    return match (class(first), class(second)) {
                        (Some(first), Some(second)) => (first == second).then_some(first),
                        (first, second) => first.or(second),
                    };
                }
                _ => at += 1,
            }
            if at > from + 256 {
                return None;
            }
        }
        None
    }

    /// The index behind `new class(1) extends Row { .. }` at `at`.
    fn nameless(&self, at: usize) -> Option<usize> {
        let mut next = at + 1;
        while self.at(next) == "#" && self.at(next + 1) == "[" {
            next = self.behind(next + 1)?;
        }
        next += usize::from(self.at(next) == "readonly");
        if self.at(next) != "class" {
            return None;
        }
        next += 1;
        if self.at(next) == "(" {
            next = self.behind(next)?;
        }
        while self.is_word(next) || matches!(self.at(next), "\\" | ",") {
            next += 1;
        }
        (self.at(next) == "{").then(|| self.behind(next)).flatten()
    }

    /// `new self(1)` makes an object of the class around it, `new static` maybe one of a subclass.
    /// In a trait both mean the class that uses it.
    fn own_object(&self, at: usize, scopes: &Scopes<'_>, facts: &Facts) -> Option<Ref> {
        let word = self.at(at);
        // `new self::$kinds[1](2)` takes the class from the property.
        if !matches!(word, "self" | "static") || self.at(at + 1) == ":" {
            return None;
        }
        let token = self.tokens.get(at)?;
        let scope = scopes.at(token.start as usize);
        let mut around = scope;
        let class = loop {
            let symbol = facts.symbols.get(around? as usize)?;
            if symbol.kind().is_type() {
                break symbol;
            }
            around = symbol.parent;
        };
        if class.kind() == SymKind::Trait {
            return None;
        }
        let closed = class.kind() == SymKind::Enum
            || class
                .signature
                .split_whitespace()
                .take_while(|&word| word != "class")
                .any(|word| word == "final");
        Some(Ref {
            kind: RefKind::Call,
            name: class.name,
            qualifier: (word == "static" && !closed).then(|| facts::CONSTRUCTED.into()),
            scope,
            line: token.line,
            arity: NO_ARITY,
            byte: token.start,
        })
    }

    /// Calls on the result of a call whose receiver is too long to keep: the byte of the name and
    /// of the name in front of it (`SourceIdentityKind::CallChains`).
    fn long_chains(&self, facts: &mut Facts) {
        let mut lines = String::new();
        for reference in &facts.refs {
            let cut = reference.kind == RefKind::Call
                && reference
                    .qualifier
                    .as_deref()
                    .is_some_and(|receiver| receiver.ends_with('…'));
            if !cut {
                continue;
            }
            let at = self
                .tokens
                .partition_point(|token| token.start < reference.byte);
            let before = at
                .checked_sub(3)
                .filter(|&close| self.at(close + 1) == "-" && self.at(close + 2) == ">")
                .map(|close| close - usize::from(self.at(close) == "?" && close > 0))
                .filter(|&close| self.at(close) == ")")
                .and_then(|close| self.opening(close))
                .and_then(|open| open.checked_sub(1))
                .filter(|&name| self.is_word(name));
            if let Some(name) = before {
                lines.push_str(&format!(
                    "{}\t{}\n",
                    reference.byte, self.tokens[name].start
                ));
            }
        }
        if lines.is_empty() {
            return;
        }
        let mut identities = facts
            .source_identities
            .take()
            .unwrap_or_default()
            .into_vec();
        identities.push(SourceIdentity {
            kind: SourceIdentityKind::CallChains,
            index: 0,
            identity: lines,
        });
        identities.sort_by_key(|identity| (identity.kind, identity.index));
        facts.source_identities = Some(identities.into_boxed_slice());
    }

    /// The path of a list and the index behind it, also in `array_reverse($rows)`.
    fn list(&self, start: usize) -> Option<(String, usize)> {
        // `[...$rows]`
        if self.at(start) == "[" && (1..4).all(|dot| self.at(start + dot) == ".") {
            let (path, end) = self.path(start + 4)?;
            let behind = self.behind(start)?;
            return (end + 1 == behind).then_some((path, behind));
        }
        if SAME_ITEMS.contains(&self.at(start)) && self.at(start + 1) == "(" {
            let (path, end) = self.path(start + 2)?;
            let behind = self.behind(start + 1)?;
            return matches!(self.at(end), ")" | ",").then_some((path, behind));
        }
        self.path(start)
    }

    /// Lists that the code fills with new objects: `$rows = [new Row()]`, `$rows[] = new Row()`.
    /// Two classes in one list say nothing.
    fn filled(&self, scopes: &Scopes<'_>, facts: &Facts, elements: &mut Elements) {
        let mut found = Elements::default();
        for at in 0..self.tokens.len() {
            if self.at(at) != "$" || !self.is_word(at + 1) {
                continue;
            }
            let scope = scopes.at(self.tokens[at].start as usize);
            // `Row ...$rows`
            if at > 3 && (1..4).all(|dot| self.at(at - dot) == ".") {
                let first = (at.saturating_sub(24)..at - 3)
                    .rev()
                    .take_while(|&part| self.is_word(part) || matches!(self.at(part), "\\" | "?"))
                    .last();
                if let Some((class, _)) = first.and_then(|first| self.written_type(first)) {
                    let key = (scope, format!("${}", self.at(at + 1)));
                    found.insert(key, Some(class));
                }
                continue;
            }
            // `$this->rows[] = new Row();`
            let own = self.at(at + 1) == "this";
            if own && !(self.at(at + 2) == "-" && self.at(at + 3) == ">" && self.is_word(at + 4)) {
                continue;
            }
            let mut next = if own { at + 5 } else { at + 2 };
            let keyed = self.at(next) == "[";
            if keyed {
                match self.behind(next) {
                    Some(behind) => next = behind,
                    None => continue,
                }
            }
            if self.at(next) != "=" || matches!(self.at(next + 1), "=" | ">") {
                continue;
            }
            let value = next + 1;
            let mut hold = |made: Option<String>| {
                let key = if own {
                    let class = scope
                        .and_then(|scope| facts.symbols.get(scope as usize))
                        .and_then(|method| method.parent);
                    (class, self.at(at + 4).to_owned())
                } else {
                    (scope, format!("${}", self.at(at + 1)))
                };
                let known = found.entry(key).or_insert_with(|| made.clone());
                if *known != made {
                    *known = None;
                }
            };
            if keyed {
                hold(self.made(value));
            } else if self.at(value) == "[" && self.at(value + 1) != "]" {
                let Some(close) = self.behind(value) else {
                    continue;
                };
                let mut item = value + 1;
                while item + 1 < close {
                    let mut end = item;
                    let mut start = item;
                    while end + 1 < close && self.at(end) != "," {
                        // `'a' => new Row()`
                        if self.at(end) == "=" && self.at(end + 1) == ">" {
                            start = end + 2;
                        }
                        end = match self.at(end) {
                            "(" | "[" | "{" => self.behind(end).unwrap_or(close),
                            _ => end + 1,
                        };
                    }
                    hold(self.made(start));
                    item = end + 1;
                }
            }
        }
        for (key, element) in found {
            elements.entry(key).or_insert(element);
        }
    }

    /// `Row` of `new Row(..)` as a whole value.
    fn made(&self, at: usize) -> Option<String> {
        if self.at(at) != "new" {
            return None;
        }
        let (class, end) = self.path(at)?;
        (!class.contains(['.', '(']) && matches!(self.at(end), "," | ";" | "]" | ")"))
            .then_some(class)
    }

    /// `function make() { return new Row(); }`: the result where nothing declares one and every
    /// `return` gives a new object of one class.
    fn given_back(&self, scopes: &Scopes<'_>, facts: &mut Facts, elements: &mut Elements) {
        let declared: FastSet<Option<u32>> = facts
            .bindings
            .iter()
            .filter(|binding| binding.name.is_empty())
            .map(|binding| binding.scope)
            .collect();
        let functions = self.functions(scopes, facts);
        let mut results: FastMap<u32, Option<String>> = FastMap::default();
        for at in 0..self.tokens.len() {
            if !matches!(self.at(at), "return" | "yield")
                || matches!(
                    at.checked_sub(1).map_or("", |at| self.at(at)),
                    "$" | ">" | ":" | "::"
                )
            {
                continue;
            }
            let byte = self.tokens[at].start;
            let mut owner = functions
                .partition_point(|function| function.bytes.start <= byte)
                .checked_sub(1);
            while let Some(index) = owner
                && functions[index].bytes.end <= byte
            {
                owner = functions[index].around;
            }
            let Some(function) = owner.map(|index| &functions[index]) else {
                continue;
            };
            let Some(scope) = function.scope.filter(|_| function.named) else {
                continue;
            };
            if self.at(at) == "yield" {
                // `yield 'a' => new Row();`
                let keyed = (at + 1..at + 8)
                    .take_while(|&key| self.at(key) != ";")
                    .find(|&key| self.at(key) == "=" && self.at(key + 1) == ">");
                let element = self.made(keyed.map_or(at + 1, |key| key + 2));
                let symbol = &facts.symbols[scope as usize];
                let keys = match symbol.parent {
                    None => vec![
                        (Some(scope), "()".to_owned()),
                        (None, format!("{}()", symbol.name)),
                    ],
                    parent => vec![(parent, format!("{}()", symbol.name))],
                };
                for key in keys {
                    let known = elements.entry(key).or_insert_with(|| element.clone());
                    if *known != element {
                        *known = None;
                    }
                }
                results.insert(scope, None);
                continue;
            }
            let made = self.made(at + 1);
            let known = results.entry(scope).or_insert_with(|| made.clone());
            if *known != made {
                *known = None;
            }
        }
        let mut results: Vec<_> = results.into_iter().collect();
        results.sort_unstable();
        for (scope, made) in results {
            if let Some(made) = made
                && !declared.contains(&Some(scope))
            {
                facts.bindings.push(Binding {
                    scope: Some(scope),
                    name: String::new().into(),
                    type_name: made.into(),
                    line: facts.symbols[scope as usize].line,
                    visibility: None,
                    value_byte: NO_BYTE,
                    declared: true,
                });
            }
        }
    }

    /// The argument with the list and the parameters of the function that get its items.
    fn takes_list(&self, at: usize) -> Option<(usize, usize, Range<usize>)> {
        Some(match self.at(at) {
            "array_map" => (1, 0, 0..1),
            "array_filter" | "array_walk" | "array_find" | "array_any" | "array_all" => {
                (0, 1, 0..1)
            }
            "usort" | "uasort" => (0, 1, 0..2),
            "array_reduce" => (0, 1, 1..2),
            _ => return None,
        })
    }

    /// The parameters of `array_map(fn ($row) => $row->go(), $rows)`.
    fn handed(
        &self,
        at: usize,
        scopes: &Scopes<'_>,
        facts: &Facts,
        elements: &Elements,
    ) -> Vec<Binding> {
        let mut found = Vec::new();
        let (Some((list, function, places)), Some(close)) =
            (self.takes_list(at), self.behind(at + 1))
        else {
            return found;
        };
        // Where each argument starts.
        let mut arguments = vec![at + 2];
        let mut next = at + 2;
        while next + 1 < close {
            next = match self.at(next) {
                "(" | "[" | "{" => self.behind(next).unwrap_or(close),
                "," => {
                    arguments.push(next + 1);
                    next + 1
                }
                _ => next + 1,
            };
        }
        let (Some(&list), Some(&function)) = (arguments.get(list), arguments.get(function)) else {
            return found;
        };
        let mut head = function + usize::from(self.at(function) == "static");
        if !matches!(self.at(head), "fn" | "function") {
            return found;
        }
        head += 1;
        head += usize::from(self.at(head) == "&");
        let Some(end) = self.behind(head).filter(|_| self.at(head) == "(") else {
            return found;
        };
        let Some((path, _)) = self.list(list) else {
            return found;
        };
        let scope = scopes.at(self.tokens[at].start as usize);
        let Some(element) = item_of(&path, scope, facts, elements) else {
            return found;
        };
        let names = (head + 1..end)
            .filter(|&at| self.at(at) == "$" && matches!(self.at(at - 1), "(" | "," | "&"));
        for (place, name) in names.enumerate() {
            if places.contains(&place) {
                found.push(self.named(scopes, name, element.clone(), false));
            }
        }
        found
    }

    /// `$row = $this->rows[$id];` and `$row = end($rows);`
    fn item(
        &self,
        at: usize,
        scopes: &Scopes<'_>,
        facts: &Facts,
        elements: &Elements,
    ) -> Option<Binding> {
        if !self.is_set(at) {
            return None;
        }
        let start = at + 3;
        let (path, end) = if ONE_ITEM.contains(&self.at(start)) && self.at(start + 1) == "(" {
            let (path, end) = self.list(start + 2)?;
            let behind = self.behind(start + 1)?;
            (end + 1 == behind).then_some((path, behind))?
        } else {
            let (path, end) = self.path(start)?;
            (self.at(end) == "[")
                .then(|| self.behind(end))?
                .map(|behind| (path, behind))?
        };
        // `while ($row = array_pop($rows)) {`
        if !matches!(self.at(end), ";" | ")") {
            return None;
        }
        let scope = scopes.at(self.tokens[at].start as usize);
        let element = item_of(&path, scope, facts, elements)?;
        Some(self.named(scopes, at, element, false))
    }

    /// `foreach ($this->rows as $key => $row)`
    fn each(
        &self,
        start: usize,
        scopes: &Scopes<'_>,
        facts: &Facts,
        elements: &Elements,
    ) -> Option<Binding> {
        // `foreach ([new Row()] as $row)`
        let literal = self.at(start) == "[";
        let made = literal.then(|| self.made(start + 1)).flatten();
        let (path, end) = match made {
            Some(class) => (class, self.behind(start)?),
            None => self.list(start)?,
        };
        if self.at(end) != "as" {
            return None;
        }
        let mut name = end + 1;
        if self.at(name) == "$" && self.at(name + 2) == "=" && self.at(name + 3) == ">" {
            name += 4;
        }
        name += usize::from(self.at(name) == "&");
        if self.at(name) != "$" || !self.is_word(name + 1) {
            return None;
        }
        let scope = scopes.at(self.tokens[start].start as usize);
        let element = if literal {
            path
        } else {
            item_of(&path, scope, facts, elements)?
        };
        Some(self.named(scopes, name, element, false))
    }

    /// `$row instanceof Row` with `instanceof` at `at`.
    fn tested(&self, at: usize) -> Vec<Check> {
        self.tested_at(at).unwrap_or_default()
    }

    fn tested_at(&self, at: usize) -> Option<Vec<Check>> {
        let (start, name) = self.subject(at)?;
        let class_at = |at: usize| -> Option<(String, usize)> {
            let (class, end) = self.written_type(at)?;
            // `$row instanceof self::$kind`
            if self.at(end) == ":" && self.at(end + 1) == ":" {
                return None;
            }
            let own = class == "static";
            Some((if own { "self".to_owned() } else { class }, end))
        };
        let (mut class, mut end) = class_at(at + 1)?;
        // `$row instanceof Row || $row instanceof Cell`: one of them.
        if self.starts_operand(start) && !self.before_operand(start).and {
            while self.at(end) == "|"
                && self.at(end + 1) == "|"
                && let Some((other, stop)) = self.path(end + 2)
                && other == name
                && self.at(stop) == "instanceof"
                && let Some((also, behind)) = class_at(stop + 1)
                && self.ends_operand(behind)
                && !matches!(self.at(behind), "&" | "and" | "xor")
            {
                class.push('|');
                class.push_str(&also);
                end = behind;
            }
        }
        let (mut first, mut behind, mut holds) = (start, end, true);
        while let Some(before) = first.checked_sub(1) {
            if self.at(before) == "!" {
                holds = !holds;
                first = before;
            } else if self.at(before) == "(" && self.at(behind) == ")" && self.groups(before) {
                behind += 1;
                first = before;
            } else if self.starts_operand(first) && self.ends_operand(behind) {
                break;
            } else {
                // `$row instanceof Row === false`; any other operator tells nothing.
                let (from, to, turned) = self.compared(first, behind)?;
                (first, behind) = (from, to);
                holds ^= turned;
            }
        }
        let check = |class: String, holds: Vec<Range<u32>>| {
            (!holds.is_empty()).then(|| Check {
                place: self.tokens[at - 1].start,
                line: self.tokens[at].line,
                name: name.clone(),
                class,
                holds,
            })
        };
        // Where the check failed it is none of these classes.
        let fails = self.holding(at, first, behind, !holds);
        let holds = self.holding(at, first, behind, holds);
        let other = check(format!("{NO_CLASS}{class}"), fails);
        Some([check(class, holds), other].into_iter().flatten().collect())
    }

    /// `$this->assertInstanceOf(Row::class, $row);` of PHPUnit with the name at `at`.
    fn asserted(&self, at: usize) -> Option<Check> {
        let (class, end) = self.written_type(at + 2)?;
        let named = self.at(end) == ":"
            && self.at(end + 1) == ":"
            && self.at(end + 2) == "class"
            && self.at(end + 3) == ",";
        let (name, stop) = named.then(|| self.path(end + 4)).flatten()?;
        if !name.starts_with('$') || name.contains('(') || !matches!(self.at(stop), "," | ")") {
            return None;
        }
        // `$this->`, `self::` or `Assert::` in front of the name.
        let first = (0..at)
            .rev()
            .take_while(|&before| {
                self.is_word(before) && !matches!(self.at(before), "else" | "do" | "php")
                    || matches!(self.at(before), "$" | "-" | ">" | "\\")
                    || self.at(before) == ":"
                        && (self.at(before + 1) == ":" || before > 0 && self.at(before - 1) == ":")
            })
            .last()
            .unwrap_or(at);
        if !self.stands_alone(first) {
            return None;
        }
        let close = self.behind(at + 1)?;
        let holds = self.tokens[close - 1].end..u32::MAX;
        Some(Check {
            place: self.tokens[stop - 1].start,
            line: self.tokens[at].line,
            name,
            class,
            holds: vec![holds],
        })
    }

    /// The first token and the name of `$row`, `$this->row` or `($row = load())` in front of `at`.
    fn subject(&self, at: usize) -> Option<(usize, String)> {
        let last = at.checked_sub(1)?;
        if self.at(last) == ")" {
            let open = self.opening(last)?;
            let assigns = self.groups(open)
                && self.at(open + 1) == "$"
                && self.is_word(open + 2)
                && self.at(open + 3) == "="
                && !matches!(self.at(open + 4), "=" | ">");
            return assigns.then(|| (open, format!("${}", self.at(open + 2))));
        }
        let start = self.receiver_start(at)?;
        let (name, end) = self.path(start)?;
        (end == at && name.starts_with('$') && !name.contains('(')).then_some((start, name))
    }

    /// `$row = ..` gives a name a new value; `$row->load()` and `save($row)` may change its fields,
    /// which count if `has_field` says so. The assertions of PHPUnit change nothing.
    fn touched(&self, at: usize, has_field: impl Fn(&str) -> bool) -> Option<Touch> {
        if at > 1 && self.at(at - 1) == ":" && self.at(at - 2) == ":" {
            // `self::$row = ..` is no local name.
            return None;
        }
        let mut name = format!("${}", self.at(at + 1));
        let mut end = at + 2;
        loop {
            let arrow = end + usize::from(self.at(end) == "?" && self.at(end + 1) == "-");
            if self.at(arrow) != "-" || self.at(arrow + 1) != ">" || !self.is_word(arrow + 2) {
                break;
            }
            let member = self.at(arrow + 2);
            if self.at(arrow + 3) == "(" {
                if member.starts_with("assert") || !has_field(&name) {
                    return None;
                }
                let close = self.behind(arrow + 3)?;
                return Some(Touch {
                    name,
                    fields: true,
                    bound: false,
                    leaves: false,
                    end: self.tokens[close - 1].end,
                });
            }
            name.push('.');
            name.push_str(member);
            end = arrow + 3;
        }
        let back = |steps: usize| at.checked_sub(steps).map_or("", |before| self.at(before));
        // `$other = &$row`, `[&$row]`, `use (&$row)`: another name may change the value.
        if back(1) == "&" && matches!(back(2), "(" | "[" | "," | "=" | ">") {
            return Some(Touch {
                name,
                fields: false,
                bound: false,
                leaves: false,
                end: self.tokens[end - 1].end,
            });
        }
        if self.at(end) == "=" && !matches!(self.at(end + 1), "=" | ">") {
            return Some(Touch {
                name,
                fields: false,
                bound: true,
                leaves: false,
                end: self.tokens[end].end,
            });
        }
        let compared = back(1) == "=" && back(2) == "=";
        if compared || !matches!(self.at(end), "," | ")" | "]" | ";") || !has_field(&name) {
            return None;
        }
        // The other arguments are read before the call runs.
        let mut close = end;
        while !matches!(self.at(close), "" | ")" | "]" | "}" | ";") {
            close = match self.at(close) {
                "(" | "[" | "{" => self.behind(close)?,
                _ => close + 1,
            };
        }
        Some(Touch {
            name,
            fields: true,
            bound: false,
            leaves: false,
            end: self.tokens.get(close).map_or(u32::MAX, |token| token.end),
        })
    }

    /// `$row` and `$this.row` of the place at `dollar`, and the index behind it.
    fn place(&self, dollar: usize) -> (String, usize) {
        let mut name = format!("${}", self.at(dollar + 1));
        let mut end = dollar + 2;
        while self.at(end) == "-" && self.at(end + 1) == ">" && self.is_word(end + 2) {
            name.push('.');
            name.push_str(self.at(end + 2));
            end += 3;
        }
        (name, end)
    }

    /// What the name at `dollar` gets in the list that starts at `open`: `[$row, $page] = [$one,
    /// $other];`, `[$row] = $rows;`.
    fn part(
        &self,
        open: usize,
        dollar: usize,
        scopes: &Scopes<'_>,
        facts: &Facts,
        elements: &Elements,
    ) -> Option<String> {
        let first = open + usize::from(self.at(open) == "list");
        let behind = self.behind(first)?;
        if self.at(behind) != "=" || self.opening(behind - 1) != Some(first) {
            return None;
        }
        let place = self.place_in(first, dollar)?;
        let value = behind + 1;
        if self.at(value) != "[" {
            let (path, end) = self.path(value)?;
            let scope = scopes.at(self.tokens[open].start as usize);
            return (self.at(end) == ";")
                .then(|| item_of(&path, scope, facts, elements))
                .flatten();
        }
        // The value at the same place of the other list.
        let close = self.behind(value)?;
        let mut at = value + 1;
        for _ in 0..place {
            while !matches!(self.at(at), "," | "") && at < close {
                at = match self.at(at) {
                    "(" | "[" | "{" => self.behind(at)?,
                    _ => at + 1,
                };
            }
            at += 1;
        }
        if let Some(class) = self.made(at) {
            return Some(class);
        }
        let (path, end) = self.path(at)?;
        (at < close && matches!(self.at(end), "," | "]"))
            .then(|| type_of(&path))
            .flatten()
    }

    /// The place of a name among the parts of a list; none for one with a key or deeper inside.
    fn place_in(&self, open: usize, dollar: usize) -> Option<usize> {
        let mut place = 0;
        let mut at = open + 1;
        while at < dollar {
            at = match self.at(at) {
                "," => {
                    place += 1;
                    at + 1
                }
                "(" | "[" | "{" => self.behind(at).filter(|&end| end <= dollar)?,
                "=" => return None,
                _ => at + 1,
            };
        }
        matches!(self.at(dollar - 1), "[" | "(" | ",").then_some(place)
    }

    /// The `{` around a token, passing over whole groups.
    fn around(&self, at: usize) -> Option<usize> {
        const FURTHEST: usize = 2_000;
        let mut at = at;
        for _ in 0..FURTHEST {
            at = at.checked_sub(1)?;
            match self.at(at) {
                ")" | "]" | "}" => at = self.opening(at)?,
                "{" => return Some(at),
                ";" | "(" | "[" => return None,
                _ => {}
            }
        }
        None
    }

    /// The classes of a parameter `Row|Page $item`, which the readers leave open.
    fn unions(&self, facts: &mut Facts) {
        let mut unions: FastMap<(&str, u32), String> = FastMap::default();
        for at in 3..self.tokens.len() {
            if self.at(at) != "$" || !self.is_word(at + 1) || self.at(at - 2) != "|" {
                continue;
            }
            let mut classes: Vec<&str> = Vec::new();
            let mut first = at;
            loop {
                if !self.is_word(first - 1) {
                    break;
                }
                let class = self.at(first - 1);
                if class.starts_with(|ch: char| ch.is_ascii_uppercase()) {
                    classes.insert(0, class);
                }
                first -= 1;
                if first < 2 || self.at(first - 1) != "|" {
                    break;
                }
                first -= 1;
            }
            if classes.len() < 2 || !matches!(self.at(first - 1), "(" | ",") {
                continue;
            }
            let (name, line) = (self.at(at + 1), self.tokens[at].line);
            unions.insert((name, line), classes.join("|"));
        }
        if unions.is_empty() {
            return;
        }
        for binding in &mut facts.bindings {
            if binding.type_name.as_str() == facts::PATTERN_BINDING
                && let Some(name) = binding.name.strip_prefix('$')
                && let Some(classes) = unions.get(&(name, binding.line))
            {
                binding.type_name = classes.as_str().into();
                binding.declared = false;
            }
        }
    }

    /// What calling `$name` gives in front of `before`: the closure or function that the nearest
    /// assignment gives it.
    fn called(&self, name: &str, before: usize) -> Option<(String, usize)> {
        const FURTHEST: usize = 2_000;
        let at = (before.saturating_sub(FURTHEST)..before)
            .rev()
            .find(|&at| self.at(at) == "$" && self.at(at + 1) == name && self.is_set(at))?;
        let mut head = at + 3 + usize::from(self.at(at + 3) == "static");
        let arrow = self.at(head) == "fn";
        if !arrow && self.at(head) != "function" {
            // `$load = $this->load(...);`
            let (path, end) = self.path(head)?;
            let handed = self.at(end - 1) == ")"
                && self.opening(end - 1).is_some_and(|open| {
                    open + 5 == end && (1..4).all(|dot| self.at(open + dot) == ".")
                });
            return handed
                .then(|| type_of(&path))
                .flatten()
                .map(|path| (path, at));
        }
        head += 1;
        head += usize::from(self.at(head) == "&");
        let mut body = self.behind(head).filter(|_| self.at(head) == "(")?;
        if self.at(body) == "use" {
            body = self.behind(body + 1)?;
        }
        if self.at(body) == ":" {
            let (written, _) = self.written_type(body + 1)?;
            return Some((written, at));
        }
        let value = if arrow {
            (self.at(body) == "=" && self.at(body + 1) == ">").then_some(body + 2)?
        } else {
            // The only `return` of the body.
            let end = self.behind(body).filter(|_| self.at(body) == "{")?;
            let mut returns = (body..end).filter(|&at| self.at(at) == "return");
            let first = returns.next()?;
            returns.next().is_none().then_some(first + 1)?
        };
        if let Some((class, _)) = (self.at(value) == "new")
            .then(|| self.path(value))
            .flatten()
        {
            return (!class.contains(['.', '('])).then_some((class, at));
        }
        let (path, end) = self.path(value)?;
        matches!(self.at(end), ";" | "," | ")")
            .then(|| type_of(&path))
            .flatten()
            .map(|path| (path, at))
    }

    /// The names that `[$a, $b] = ..`, `foreach (.. as $a)`, `global $a`, `static $a`, `unset($a)`
    /// or `catch (E $a)` at `at` give a value nobody states.
    fn renewed(&self, at: usize) -> Option<Renewed> {
        let is_name = |index: usize| self.at(index) == "$" && self.is_word(index + 1);
        let back = |steps: usize| at.checked_sub(steps).map_or("", |before| self.at(before));
        let looped = self.at(at) == "as" || back(1) == "as" || back(1) == ">" && back(5) == "as";
        let mut from = None;
        let (names, last): (Range<usize>, usize) = match self.at(at) {
            "[" if at > 0
                && (self.is_word(at - 1) && back(1) != "as"
                    || matches!(back(1), ")" | "]" | "}")) =>
            {
                // `$rows[1]`
                return None;
            }
            word @ ("[" | "list") => {
                let open = at + usize::from(word == "list");
                if !matches!(self.at(open), "[" | "(") {
                    return None;
                }
                let behind = self.behind(open)?;
                if self.at(behind) == "=" && !matches!(self.at(behind + 1), "=" | ">") {
                    // The other side is read before.
                    from = Some(self.start(self.expression_end(behind + 1)));
                    (open + 1..behind, behind)
                } else if looped {
                    (open + 1..behind, behind - 1)
                } else {
                    return None;
                }
            }
            "as" => {
                // `$a`, `&$a`, `$key => $a`
                let end = (at + 1..self.tokens.len())
                    .find(|&end| matches!(self.at(end), "[" | ")" | ";" | "as"))?;
                (at + 1..end, end - 1)
            }
            "global" | "static" if is_name(at + 1) => {
                let end = (at + 1..self.tokens.len())
                    .find(|&end| matches!(self.at(end), ";" | "global" | "static"))?;
                (at + 1..end, end)
            }
            "unset" | "catch" if self.at(at + 1) == "(" => {
                let behind = self.behind(at + 1)?;
                (at + 2..behind, behind - 1)
            }
            _ => return None,
        };
        let caught = self.at(at) == "catch";
        let destructured = matches!(self.at(at), "[" | "list");
        let names = names
            .filter(|&index| is_name(index))
            .filter(|&index| {
                // An index and a key are read: `[$rows[$at], $key => $a]`.
                let read = index > 1
                    && self.at(index - 1) == "["
                    && self.is_word(index - 2)
                    && self.at(index - 2) != "as";
                let starts = matches!(
                    self.at(index - 1),
                    "as" | "global" | "static" | "," | "(" | "[" | ">" | "&"
                );
                let end = self.place(index).1;
                let key = self.at(end) == "=" && self.at(end + 1) == ">";
                let ends = matches!(self.at(end), "," | ")" | "]" | "=" | ";");
                (starts && !read || caught) && ends && !(key && destructured)
            })
            .collect();
        let end = self.tokens[last].end;
        Some(Renewed {
            names,
            end,
            from: from.unwrap_or(end),
            looped,
        })
    }

    /// `parent::save()` runs on the same object as `$this->save()`.
    fn own_call(&self, at: usize) -> Option<Touch> {
        let called = self.at(at + 1) == ":"
            && self.at(at + 2) == ":"
            && self.is_word(at + 3)
            && self.at(at + 4) == "("
            && !self.at(at + 3).starts_with("assert");
        let close = called.then(|| self.behind(at + 4)).flatten()?;
        Some(Touch {
            name: "$this".to_owned(),
            fields: true,
            bound: false,
            leaves: false,
            end: self.tokens[close - 1].end,
        })
    }

    /// Whether the bracket at `open` only groups: no call and no condition of a statement.
    fn groups(&self, open: usize) -> bool {
        open.checked_sub(1).is_none_or(|before| {
            let word = self.at(before);
            !self.is_word(before) && !matches!(word, ")" | "]" | "}")
                || matches!(word, "return" | "and" | "or" | "xor" | "echo" | "print")
        })
    }

    /// Whether the token at `first` starts an operand of `&&` and `||` or a whole expression.
    fn starts_operand(&self, first: usize) -> bool {
        let back = |steps: usize| first.checked_sub(steps).map_or("", |index| self.at(index));
        match back(1) {
            "" | "(" | "[" | "{" | "}" | ";" | "," | "?" | ":" | "and" | "or" | "xor"
            | "return" | "echo" | "print" | "case" | "else" | "do" | "yield" | "php" => true,
            joined @ ("&" | "|") => back(2) == joined,
            // `$known = $row instanceof Row`, but no comparison.
            "=" => !matches!(back(2), "=" | "!" | "<" | ">"),
            // `=>`
            ">" => back(2) == "=",
            _ => false,
        }
    }

    /// Whether an operand of `&&` and `||` or a whole expression ends in front of `behind`.
    fn ends_operand(&self, behind: usize) -> bool {
        let next = self.at(behind + 1);
        match self.at(behind) {
            "" | ")" | "]" | "}" | ";" | "," | "?" | ":" | "and" | "or" | "xor" => true,
            joined @ ("&" | "|") => next == joined,
            "=" => next == ">",
            _ => false,
        }
    }

    /// The operand `first..behind` with the `true` or `false` that it is compared with, and whether
    /// the comparison turns it around: `false === ..`, `.. !== true`.
    fn compared(&self, first: usize, behind: usize) -> Option<(usize, usize, bool)> {
        let truth = |index: usize| match self.at(index).to_ascii_lowercase().as_str() {
            "true" => Some(true),
            "false" => Some(false),
            _ => None,
        };
        // `==`, `===`, `!=` and `!==`
        let fits = |signs: usize, differs: bool| {
            signs + usize::from(differs) >= 2 && signs < 4 - usize::from(differs)
        };
        let equals = |from: usize| {
            (from..from + 3)
                .take_while(|&at| self.at(at) == "=")
                .count()
        };
        if self.starts_operand(first) {
            let differs = self.at(behind) == "!";
            let signs = equals(behind + usize::from(differs));
            if !fits(signs, differs) {
                return None;
            }
            let value = behind + usize::from(differs) + signs;
            let same = truth(value)? != differs;
            return self
                .ends_operand(value + 1)
                .then_some((first, value + 1, !same));
        }
        if !self.ends_operand(behind) {
            return None;
        }
        let signs = (1..4)
            .take_while(|&back| back <= first && self.at(first - back) == "=")
            .count();
        let sign = first.checked_sub(signs + 1)?;
        let differs = self.at(sign) == "!";
        if !fits(signs, differs) {
            return None;
        }
        let value = if differs { sign.checked_sub(1)? } else { sign };
        let same = truth(value)? != differs;
        self.starts_operand(value).then_some((value, behind, !same))
    }

    /// The index behind the expression at `from`.
    fn expression_end(&self, from: usize) -> usize {
        self.ends.get(from).map_or(from, |&end| end as usize)
    }

    /// The end of the expression at each token, read once from behind.
    fn expression_ends(&self) -> Vec<u32> {
        let count = self.tokens.len();
        let mut ends = vec![count as u32; count + 1];
        for at in (0..count).rev() {
            ends[at] = match self.at(at) {
                ";" | "," | ")" | "]" | "}" => at as u32,
                "(" | "[" | "{" => {
                    let behind = self.behind(at).unwrap_or(count);
                    ends[behind.min(count)]
                }
                _ => ends[at + 1],
            };
        }
        ends
    }

    fn start(&self, index: usize) -> u32 {
        self.tokens.get(index).map_or(u32::MAX, |token| token.start)
    }

    fn before_operand(&self, first: usize) -> Before {
        let mut found = Before {
            open: None,
            and: false,
            or: false,
        };
        let mut at = first;
        while let Some(before) = at.checked_sub(1) {
            let earlier = before.checked_sub(1).map_or("", |index| self.at(index));
            let mut next = before;
            match self.at(before) {
                ")" | "]" => match self.opening(before) {
                    Some(open) => next = open,
                    None => break,
                },
                "(" => {
                    found.open = Some(before);
                    break;
                }
                "&" if earlier == "&" => {
                    found.and = true;
                    next = before - 1;
                }
                "|" if earlier == "|" => {
                    found.or = true;
                    next = before - 1;
                }
                ":" if earlier == ":" => next = before - 1,
                "and" => found.and = true,
                "or" => found.or = true,
                // Both sides of `xor` run, whatever the other one is.
                "xor" => (found.and, found.or) = (true, true),
                ";" | "{" | "}" | "[" | "," | ":" | "return" => break,
                "?" if self.at(before + 1) != "-" => break,
                // `=>`, and `=` that is part of no comparison.
                ">" if earlier == "=" => break,
                "=" if !matches!(earlier, "=" | "!" | "<" | ">") && self.at(before + 1) != "=" => {
                    break;
                }
                _ => {}
            }
            at = next;
        }
        found
    }

    /// Where the condition with an operand in front of `behind` ends, and the first `&&` and `||`
    /// up to there.
    fn behind_operand(&self, behind: usize) -> (usize, Option<usize>, Option<usize>) {
        let (mut at, mut and, mut or) = (behind, None, None);
        loop {
            let next = self.at(at + 1);
            match self.at(at) {
                "" | ";" | "," | ")" | "]" | "}" => break,
                "(" | "[" | "{" => at = self.behind(at).unwrap_or(self.tokens.len()),
                "&" if next == "&" => {
                    and.get_or_insert(at);
                    at += 2;
                }
                "|" if next == "|" => {
                    or.get_or_insert(at);
                    at += 2;
                }
                "and" => {
                    and.get_or_insert(at);
                    at += 1;
                }
                "or" => {
                    or.get_or_insert(at);
                    at += 1;
                }
                "xor" => {
                    and.get_or_insert(at);
                    or.get_or_insert(at);
                    at += 1;
                }
                ":" if next == ":" => at += 2,
                ":" => break,
                "?" if next != "-" => break,
                "=" if next == ">" => break,
                _ => at += 1,
            }
        }
        (at, and, or)
    }

    /// Where the test at `at` is known to be true. It is the operand `first..behind` of its
    /// condition, which `holds` or, behind `!`, does not.
    fn holding(&self, at: usize, first: usize, behind: usize, holds: bool) -> Vec<Range<u32>> {
        let left = self.before_operand(first);
        let (end, and, or) = self.behind_operand(behind);
        let mut found = Vec::new();
        let whole = if holds {
            // `$a instanceof A && $a->b()`
            found.push(self.start(at)..self.start(or.unwrap_or(end)));
            !left.or && or.is_none()
        } else {
            // `!$a instanceof A || $a->b()`
            if let Some(or) = or
                && !left.and
                && and.is_none_or(|and| or < and)
            {
                found.push(self.start(or)..self.start(end));
            }
            !left.and && and.is_none()
        };
        if !whole {
            return found;
        }
        if self.at(end) == "?" && self.at(end + 1) != "?" {
            // `$a instanceof A ? $a->b() : null`
            if let Some(colon) = self.other_branch(end + 1) {
                found.push(if holds {
                    self.start(end)..self.start(colon)
                } else {
                    self.start(colon)..self.start(self.behind_operand(colon + 1).0)
                });
            }
            return found;
        }
        // `match (true) { $a instanceof A => $a->b(), .. }`
        if holds
            && self.at(end) == "="
            && self.at(end + 1) == ">"
            && let Some(open) = self.around(first)
            && open > 3
            && self.at(open - 1) == ")"
            && self.at(open - 2).eq_ignore_ascii_case("true")
            && self.at(open - 4) == "match"
        {
            found.push(self.start(end)..self.start(self.expression_end(end + 2)));
            return found;
        }
        let Some(open) = left.open.filter(|_| self.at(end) == ")") else {
            return found;
        };
        let word = |back: usize| open.checked_sub(back).map_or("", |index| self.at(index));
        let next = end + 1;
        let block = (self.at(next) == "{").then(|| self.behind(next)).flatten();
        match word(1) {
            "assert" if holds => {
                let first = open - 1 - usize::from(word(2) == "\\");
                if self.stands_alone(first) {
                    return std::iter::once(self.start(at)..u32::MAX).collect();
                }
            }
            "if" | "elseif" | "while" if holds => {
                if let Some(last) = block.or_else(|| self.statement_end(next)) {
                    return std::iter::once(self.start(at)..self.tokens[last - 1].end).collect();
                }
            }
            branch @ ("if" | "elseif") if !holds => {
                // Behind an `if` whose block leaves; an `elseif` may not have been asked.
                if branch == "if" && self.stands_alone(open - 1) {
                    let left = match block {
                        Some(end) => self.leaves(next, end).then_some(end),
                        None if leaves(self.at(next)) => self.statement_end(next),
                        None => None,
                    };
                    if let Some(left) = left {
                        found.push(self.tokens[left - 1].end..u32::MAX);
                    }
                }
                if let Some(other) = block
                    && self.at(other) == "else"
                    && self.at(other + 1) == "{"
                    && let Some(last) = self.behind(other + 1)
                {
                    found.push(self.start(other + 1)..self.tokens[last - 1].end);
                }
            }
            _ => {}
        }
        found
    }

    /// The `:` of the `? :` whose first branch starts at `from`.
    fn other_branch(&self, from: usize) -> Option<usize> {
        let colon = *self.colons.get(from)?;
        (colon != NO_COLON).then_some(colon as usize)
    }

    /// The next single `:` of the expression at each token, read once from behind.
    fn next_colons(&self) -> Vec<u32> {
        let count = self.tokens.len();
        let mut colons = vec![NO_COLON; count + 2];
        for at in (0..count).rev() {
            colons[at] = match self.at(at) {
                ";" | ")" | "]" | "}" | "," => NO_COLON,
                "(" | "[" | "{" => self.behind(at).map_or(NO_COLON, |behind| colons[behind]),
                ":" if self.at(at + 1) == ":" => colons[at + 2],
                ":" => at as u32,
                _ => colons[at + 1],
            };
        }
        colons
    }

    /// The index behind the statement at `from`; nothing for `if (..):`.
    fn statement_end(&self, from: usize) -> Option<usize> {
        let mut at = from;
        loop {
            match self.at(at) {
                "" | ")" | "]" | "}" => return None,
                ":" if at == from => return None,
                ";" => return Some(at + 1),
                "{" => return self.behind(at),
                "(" | "[" => at = self.behind(at)?,
                _ => at += 1,
            }
        }
    }

    /// Whether the last statement of the block `open..end` leaves it.
    fn leaves(&self, open: usize, end: usize) -> bool {
        (open..end.saturating_sub(2))
            .rev()
            .find(|&index| matches!(self.at(index), ";" | "{" | "}"))
            .is_some_and(|last| leaves(self.at(last + 1)))
    }

    /// `$rows[0]->sell()`: the receiver becomes a name of its own with the type of an element.
    fn indexed(
        &self,
        scopes: &Scopes<'_>,
        facts: &mut Facts,
        elements: &Elements,
        found: &mut Vec<Binding>,
    ) {
        let mut renamed = Vec::new();
        for (index, reference) in facts.refs.iter().enumerate() {
            let Some(receiver) = reference.qualifier.as_deref() else {
                continue;
            };
            if let Some(name) = receiver
                .strip_prefix("static::$")
                .or_else(|| receiver.strip_prefix("self::$"))
            {
                renamed.push((index, format!("self->{name}")));
                continue;
            }
            // `(new Row)->sell()` makes a row like `(new Row())`.
            if let Some(class) = receiver
                .strip_prefix("(new ")
                .and_then(|rest| rest.strip_suffix(')'))
                && class
                    .chars()
                    .all(|ch| ch.is_alphanumeric() || matches!(ch, '_' | '\\'))
            {
                renamed.push((index, format!("(new {class}())")));
                continue;
            }
            let at = self
                .tokens
                .partition_point(|token| token.start < reference.byte);
            // `$load()->open()`, `($this->row)->open()`, `array_shift($rows)->open()`
            let given = if let Some(name) = receiver
                .strip_prefix('$')
                .and_then(|rest| rest.strip_suffix("()"))
                .filter(|name| name.chars().all(|ch| ch.is_alphanumeric() || ch == '_'))
            {
                self.called(name, at)
                    .map(|(written, place)| (written, self.tokens[place].start))
            } else if receiver.starts_with("($") && receiver.ends_with(')') {
                let first = at.checked_sub(3).and_then(|close| self.opening(close));
                first
                    .and_then(|first| {
                        let (path, end) = self.path(first + 1)?;
                        (end + 3 == at).then(|| type_of(&path)).flatten()
                    })
                    .map(|written| (written, reference.byte))
            } else if ONE_ITEM.iter().any(|name| {
                receiver
                    .strip_prefix(name)
                    .is_some_and(|rest| rest.starts_with('('))
            }) {
                let first = at.checked_sub(3).and_then(|close| self.opening(close));
                let scope = scopes.at(reference.byte as usize);
                first
                    .and_then(|first| {
                        let (path, _) = self.list(first + 1)?;
                        item_of(&path, scope, facts, elements)
                    })
                    .map(|written| (written, reference.byte))
            } else {
                None
            };
            if let Some((written, byte)) = given {
                let name = format!("$_given_{}", reference.byte);
                found.push(Binding {
                    scope: scopes.at(reference.byte as usize),
                    name: name.as_str().into(),
                    type_name: written.into(),
                    line: reference.line,
                    visibility: None,
                    value_byte: byte,
                    declared: false,
                });
                renamed.push((index, name));
                continue;
            }
            if !receiver.ends_with(']') {
                continue;
            }
            // Back over the arrow and the index.
            let arrow = if at > 2 && self.at(at - 3) == "?" {
                4
            } else {
                3
            };
            let Some(open) = at
                .checked_sub(arrow)
                .filter(|&close| self.at(close) == "]")
                .and_then(|close| self.opening(close))
            else {
                continue;
            };
            let from = self.tokens[open].start as usize;
            let Some(start) = self.receiver_start(open) else {
                continue;
            };
            let Some((path, end)) = self.path(start) else {
                continue;
            };
            if end != open {
                continue;
            }
            let scope = scopes.at(from);
            let Some(element) = item_of(&path, scope, facts, elements) else {
                continue;
            };
            let name = format!("${}_element", path.replace(['$', '.', '(', ')', ':'], "_"));
            found.push(Binding {
                scope,
                name: name.as_str().into(),
                type_name: element.into(),
                line: reference.line,
                visibility: None,
                value_byte: reference.byte,
                declared: false,
            });
            renamed.push((index, name));
        }
        for (index, name) in renamed {
            facts.refs[index].qualifier = Some(name.into());
        }
    }

    /// The first token of the path that ends in front of `end`.
    fn receiver_start(&self, end: usize) -> Option<usize> {
        let mut at = end.checked_sub(1)?;
        loop {
            if self.at(at) == ")" {
                at = self.opening(at)?.checked_sub(1)?;
            }
            if !self.is_word(at) {
                return None;
            }
            if at > 0 && self.at(at - 1) == "$" {
                at -= 1;
            }
            let before = at.checked_sub(2)?;
            match (self.at(before), self.at(before + 1)) {
                ("-", ">") | (":", ":") => {
                    at = before.checked_sub(1)?;
                    at -= usize::from(self.at(at) == "?" && at > 0);
                }
                _ => return Some(at),
            }
        }
    }

    fn named(
        &self,
        scopes: &Scopes<'_>,
        dollar: usize,
        type_name: String,
        declared: bool,
    ) -> Binding {
        let mut binding = self.binding(scopes, dollar + 1, type_name, declared, None);
        binding.name = format!("${}", self.at(dollar + 1)).into();
        binding.value_byte = self.tokens[dollar].start;
        binding
    }

    /// `Row` of `?\Shop\Row` at `start` and the index behind it; nothing for a union.
    fn written_type(&self, start: usize) -> Option<(String, usize)> {
        let mut at = start + usize::from(self.at(start) == "?");
        let mut name;
        loop {
            if self.at(at) == "\\" {
                at += 1;
            } else if self.is_word(at) {
                name = Some(self.at(at));
                at += 1;
                if self.at(at) != "\\" {
                    break;
                }
            } else {
                return None;
            }
        }
        // `Row|Cell` is a union, `$a instanceof Row || $b` is not.
        if self.at(at) == "|" && self.at(at + 1) != "|" {
            return None;
        }
        let class = class_of(name?)?;
        let first = start + usize::from(self.at(start) == "?");
        if self.at(first) != "\\" {
            return Some((class, at));
        }
        let full = self.tokens[first].start as usize..self.tokens[at - 1].end as usize;
        Some((self.text[full].to_owned(), at))
    }

    /// The names and calls of the expression at `start` without arguments, joined by dots, and the
    /// index behind it: `$this.load()` of `$this->load(1)`, `Row` of `new Row(1)`.
    fn path(&self, start: usize) -> Option<(String, usize)> {
        self.path_within(start, 20)
    }

    fn path_within(&self, start: usize, brackets: usize) -> Option<(String, usize)> {
        let mut at = start;
        if self.at(at) == "clone" {
            at += 1;
        }
        let mut path;
        if self.at(at) == "(" {
            let close = self.behind(at)?;
            let (inner, end) = self.path_within(at + 1, brackets.checked_sub(1)?)?;
            if end + 1 != close {
                return None;
            }
            path = inner;
            at = close;
        } else if self.at(at) == "new" {
            let (written, end) = self.written_type(at + 1)?;
            path = written;
            at = if self.at(end) == "(" {
                self.behind(end)?
            } else {
                end
            };
        } else if self.at(at) == "$" && self.is_word(at + 1) {
            path = format!("${}", self.at(at + 1));
            at += 2;
        } else {
            let mut name = "";
            while self.at(at) == "\\" || self.is_word(at) {
                if self.is_word(at) {
                    name = self.at(at);
                    if self.at(at + 1) != "\\" {
                        at += 1;
                        break;
                    }
                }
                at += 1;
            }
            // `\App\Row::all()` says which `Row`; `\count()` is what `count()` is.
            let full = if at > start {
                &self.text[self.tokens[start].start as usize..self.tokens[at - 1].end as usize]
            } else {
                ""
            };
            if full.starts_with('\\') && (self.at(at) != "(" || full[1..].contains('\\')) {
                name = full;
            }
            if name.is_empty()
                || matches!(
                    name,
                    "function" | "fn" | "match" | "array" | "static" | "throw" | "yield"
                ) && !(name == "static" && self.at(at) == ":")
            {
                return None;
            }
            path = name.to_owned();
            if self.at(at) == "(" {
                at = self.behind(at)?;
                path.push_str("()");
            } else if self.at(at) != ":" || self.at(at + 1) != ":" {
                return None;
            }
        }
        loop {
            let mut next = at + usize::from(self.at(at) == "?" && self.at(at + 1) == "-");
            if self.at(next) == "-" && self.at(next + 1) == ">" && self.is_word(next + 2)
                || self.at(next) == ":" && self.at(next + 1) == ":" && self.is_word(next + 2)
            {
                path.push('.');
                path.push_str(self.at(next + 2));
                next += 3;
            } else if self.at(next) == ":" && self.at(next + 1) == ":" && self.at(next + 2) == "$" {
                path.push('.');
                path.push_str(self.at(next + 3));
                next += 4;
            } else {
                return Some((path, at));
            }
            at = next;
            if self.at(at) == "(" {
                at = self.behind(at)?;
                path.push_str("()");
            }
        }
    }
}

/// In front of a method that only the comment of a class states.
const DOCUMENTED: &str = "@";

/// Tells other files what the lists of the classes hold: `@return Row[]` of `rows()`.
fn share_items(facts: &mut Facts, elements: &Elements) {
    let mut lines: Vec<String> = elements
        .iter()
        .filter_map(|((class, name), element)| {
            let class = (*class).filter(|&class| {
                let kind = facts.symbols[class as usize].kind();
                kind.is_type() || name == "()"
            })?;
            Some(format!("{class}\t{name}\t{}\n", element.as_deref()?))
        })
        .collect();
    if lines.is_empty() {
        return;
    }
    lines.sort_unstable();
    let mut identities = facts
        .source_identities
        .take()
        .unwrap_or_default()
        .into_vec();
    identities.push(facts::SourceIdentity {
        kind: facts::SourceIdentityKind::WrittenFields,
        index: 0,
        identity: lines.concat(),
    });
    identities.sort_by_key(|identity| (identity.kind, identity.index));
    facts.source_identities = Some(identities.into_boxed_slice());
}

/// The element of a list that this file states, else a step that the resolver follows:
/// `$this.collector.rows().#item`.
fn item_of(path: &str, scope: Option<u32>, facts: &Facts, elements: &Elements) -> Option<String> {
    element(path, scope, facts, elements).or_else(|| {
        // `$rows` is what it was given, `rows()` states it where it is declared.
        let last = path.rsplit_once('.').map_or(path, |(_, last)| last);
        let known = !last.is_empty() && path != "$this";
        known.then(|| {
            let (prefix, item) = (facts::TYPEOF_PREFIX, facts::STEP_ITEM);
            format!("{prefix}{path}.{item}")
        })
    })
}

fn element(path: &str, scope: Option<u32>, facts: &Facts, elements: &Elements) -> Option<String> {
    let key = match path.strip_prefix("$this.") {
        Some(member) if !member.contains('.') => {
            let class = facts.symbols[scope? as usize].parent;
            (class, member.to_owned())
        }
        Some(_) => return None,
        None if path.ends_with("()") && !path.contains('.') => (None, path.to_owned()),
        None if !path.contains('.') => (scope, path.to_owned()),
        None => return None,
    };
    elements.get(&key).cloned().flatten()
}

/// Adds the type of a property, unless a native type states it.
fn set_field(facts: &mut Facts, owner: u32, name: &str, written: String) {
    let at = match facts.fields.iter().position(|group| group.owner == owner) {
        Some(at) => at,
        None => {
            facts.fields.push(Fields {
                owner,
                names: Vec::new(),
                types: Vec::new(),
            });
            facts.fields.len() - 1
        }
    };
    let group = &mut facts.fields[at];
    match group
        .names
        .iter()
        .position(|known| known.text() == Some(name))
    {
        Some(known) => {
            let before = group.types[known].as_str();
            // What the code states says more than what calls hand over.
            if matches!(before, "" | "array" | "mixed" | "object" | "iterable")
                || before.starts_with(facts::HANDED_PREFIX)
            {
                group.types[known] = written;
            }
        }
        None => {
            group.names.push(FieldName::Text(name.to_owned()));
            group.types.push(written);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(code: &str) -> Vec<String> {
        let mut facts = Facts::default();
        add(code, &Vec::new(), &mut facts);
        facts
            .bindings
            .iter()
            .map(|binding| format!("{} {}", binding.name, binding.type_name))
            .collect()
    }

    #[test]
    fn values_tell_the_type_of_a_name() {
        for (code, expected) in [
            ("$a = new \\Shop\\Row(1);", &["$a \\Shop\\Row"][..]),
            ("$a = (new Row(1))->load();", &["$a Row.load()"]),
            (
                "$a = $this->load(1)->next;",
                &["$a typeof:$this.load().next"],
            ),
            ("$a = Store::make()?->load();", &["$a Store.make().load()"]),
            ("$a = static::$one ?? new Row();", &["$a typeof:static.one"]),
            ("$a = clone $b;", &["$a typeof:$b"]),
            ("$a = $b + 1;", &[]),
            ("$a = $b[0];", &["$a typeof:$b.#item"]),
            ("$a = 5;", &[]),
            ("catch (\\Err $a) {}", &["$a \\Err"]),
            ("catch (Err | Other $a) {}", &[]),
            ("if ($a instanceof Row) { $a->b(); }", &["$a Row"]),
            // In the block that runs when the check fails it is anything but a row.
            (
                "if (!$a instanceof Row) { return; }",
                &["$a Row", "$a !Row"],
            ),
            ("if (!$a instanceof Row) { $b = 1; }", &["$a !Row"]),
            (
                "/** @var Row[] $rows */\nforeach ($rows as $k => $a) {}",
                &["$a Row"],
            ),
            (
                "/** @var array<string, \\Shop\\Row|null> $rows */\nforeach ($rows as $a) {}",
                &["$a \\Shop\\Row"],
            ),
            ("/** @var Row|null $a */\n$a = make();", &["$a Row"]),
            (
                "if ($a instanceof Row || $b) { $a->c(); }",
                &["$a Row", "$a !Row"],
            ),
            (
                "if ($a instanceof Row || $a instanceof Cell) {}",
                &["$a Row|Cell", "$a Cell"],
            ),
            ("$this->assertInstanceOf(Row::class, $a);", &["$a Row"]),
            (
                "if (!($a = $b->c()) instanceof Row) { return; }",
                &["$a $b.c()", "$a Row", "$a !Row"],
            ),
        ] {
            assert_eq!(read(&format!("<?php\n{code}")), expected, "{code}");
        }
    }

    /// Every closure is one binding, whatever names it hides: a reader of `$a` finds the one of its
    /// function, not those of all others.
    #[test]
    fn functions_with_one_name_stay_apart_without_a_binding_for_each() {
        let closures = "g(function ($a, $b) { $a->c(); });\n".repeat(500);
        let code =
            format!("function f(R $l) {{ assert($a instanceof R);\n$b = new R();\n{closures}}}");
        let found = read(&format!("<?php\n{code}"));
        let count = |start: &str| found.iter().filter(|it| it.starts_with(start)).count();
        assert_eq!((count("$a "), count("$b ")), (1, 1), "{:?}", &found[..4]);
        assert_eq!(count("hides: 0 $a $b"), 500);
    }

    /// Brackets and functions without an end: the partner of each bracket is found once.
    #[test]
    fn open_brackets_are_read_once() {
        let proof = crate::extract::proven::Proof::for_gate_stress();
        if proof.holds() {
            return;
        }
        let start = std::time::Instant::now();
        for part in [
            "[",
            "function f(",
            "$a = [",
            "f($a instanceof B && (",
            "$a = $b ? ",
            "$a = [new B(), ",
            "$a[] = new B(); ",
            "array_map(fn($a) => ",
            "function f() { return new A(); ",
            "function f() { yield new A(); } ",
            "$a = [...",
            "A ...$a, ",
            "[$a] = [$b, ",
            "$a = fn() => new B(); $a()->c(); ",
            "($a)->b(); ",
            "function f(A|B $c, ",
            "$a ??= new B(); ",
            "match (true) { $a instanceof B => ",
            "$a instanceof B => $a->c(), ",
        ] {
            read(&format!("<?php\n{}", part.repeat(40_000)));
        }
        assert!(start.elapsed().as_secs() < 60, "{:?}", start.elapsed());
        proof.keep();
    }

    #[test]
    fn cut_code_ends() {
        let code = "<?php class A { /** @var B[] */ private $b = []; /** @param C<int, D> $c\n * @return static */ public function e($c) { foreach ($this->b as $f => $g) { $h = (clone $g)?->i($c[0]->j())::$k; } if (!($h instanceof \\L\\M)) { throw new N; } $this->o[1]->p(); $this->q = new R; [$s, [$t]] = [$u, new V]; $w = static fn(): X|Y => $z; $w()->a(); $b ??= new C; match (true) { $d instanceof E => ($d)->f(), }; } }";
        for end in 0..code.len() {
            read(&code[..end]);
            read(&code[end..]);
        }
    }
}
