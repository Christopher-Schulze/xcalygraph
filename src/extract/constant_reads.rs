//! Which words of a file read a constant: the passes over words (`value_reads`) and over syntax
//! trees (`tree_reads`) name the role of every word, this module applies the scopes and keeps out
//! every word that may be something else. The resolver decides which constant a word names.

use super::engine::Spans;
#[cfg(any(
    feature = "lang-bash",
    feature = "lang-c",
    feature = "lang-cpp",
    feature = "lang-csharp",
    feature = "lang-dart",
    feature = "lang-elixir",
    feature = "lang-erlang",
    feature = "lang-groovy",
    feature = "lang-java",
    feature = "lang-kotlin",
    feature = "lang-objc",
    feature = "lang-php",
    feature = "lang-ruby",
    feature = "lang-scala",
    feature = "lang-swift",
    feature = "lang-zig"
))]
use crate::domain::facts::{self, Symbol};
use crate::domain::facts::{
    Facts, NO_ARITY, NO_BYTE, Ref, RefKind, SourceIdentity, SourceIdentityKind, SymKind,
};
use crate::domain::hash::FastSet;

/// Removes the unqualified references of these kinds at these bytes; identities follow the moved
/// references.
pub(super) fn remove(wrong: &FastSet<u32>, kinds: &[RefKind], facts: &mut Facts) {
    let mut kept = 0;
    let mut places: Vec<Option<u32>> = Vec::with_capacity(facts.refs.len());
    facts.refs.retain(|reference| {
        let keep = !kinds.contains(&reference.kind)
            || reference.qualifier.is_some()
            || !wrong.contains(&reference.byte);
        places.push(keep.then_some(kept));
        kept += u32::from(keep);
        keep
    });
    if places.len() == facts.refs.len() {
        return;
    }
    if let Some(identities) = facts.source_identities.take() {
        let moved: Vec<SourceIdentity> = identities
            .into_vec()
            .into_iter()
            .filter_map(|mut identity| {
                if identity.kind == SourceIdentityKind::Reference {
                    identity.index = places.get(identity.index as usize).copied().flatten()?;
                }
                Some(identity)
            })
            .collect();
        facts.source_identities = Some(moved.into_boxed_slice());
    }
}

#[derive(Default)]
pub(super) struct Found {
    refs: Vec<Ref>,
    /// Bytes of words that name a local or a label.
    wrong: FastSet<u32>,
}

impl Found {
    pub(super) fn apply(self, facts: &mut Facts) {
        remove(&self.wrong, &[RefKind::Value], facts);
        facts.refs.extend(self.refs);
    }
}

/// Collects what the words of a file are and decides at its end which of them read a constant.
pub(super) struct Reader<'s> {
    values: FastSet<&'s str>,
    imported: FastSet<&'s str>,
    captured: FastSet<&'s str>,
    taken: FastSet<(u32, &'s str)>,
    defined: FastSet<(u32, &'s str)>,
    hidden: FastSet<(Option<u32>, &'s str)>,
    members: FastSet<(Option<u32>, &'s str, &'s str)>,
    reads: Vec<(usize, &'s str, u32)>,
    scopes: Scopes<'s>,
    found: Found,
}

impl<'s> Reader<'s> {
    pub(super) fn new(spans: &'s Spans, facts: &'s Facts) -> Self {
        let values: FastSet<&str> = facts
            .symbols
            .iter()
            .filter(|symbol| matches!(symbol.kind(), SymKind::Var | SymKind::Const))
            .map(|symbol| symbol.name.as_str())
            .collect();
        let imported = facts
            .imports
            .iter()
            .flat_map(|import| import.names.iter().map(|name| name.as_str()))
            // `Row.of(1)`: the import of a type; its member carries the evidence.
            .filter(|name| !name.starts_with(|ch: char| ch.is_ascii_uppercase()))
            .collect();
        let mut captured: FastSet<&str> = FastSet::default();
        let mut taken: FastSet<(u32, &str)> = FastSet::default();
        for reference in &facts.refs {
            let name = reference.name.as_str();
            if reference.kind == RefKind::Value && reference.qualifier.is_none() {
                captured.insert(name);
            }
            // A grammar reads the constant in `array<int, LIMIT>` as a type.
            if reference.kind != RefKind::Type || !values.contains(name) {
                taken.insert((reference.byte, name));
            }
        }
        let defined: FastSet<(u32, &str)> = facts
            .symbols
            .iter()
            .map(|symbol| (symbol.line, symbol.name.as_str()))
            .collect();
        let hidden = facts
            .bindings
            .iter()
            .filter(|binding| !defined.contains(&(binding.line, binding.name.as_str())))
            .map(|binding| (binding.scope, binding.name.as_str()))
            .collect();
        Reader {
            values,
            imported,
            captured,
            taken,
            defined,
            hidden,
            members: FastSet::default(),
            reads: Vec::new(),
            scopes: Scopes::new(spans),
            found: Found::default(),
        }
    }

    #[cfg(feature = "lang-julia")]
    pub(super) fn scope(&self, start: usize) -> Option<u32> {
        self.scopes.at(start)
    }

    pub(super) fn candidate(&self, word: &str) -> bool {
        self.values.contains(word) || self.imported.contains(word) || is_constant_name(word)
    }

    pub(super) fn matters(&self, word: &str) -> bool {
        self.candidate(word) || self.captured.contains(word)
    }

    pub(super) fn note(&mut self, role: Role, start: u32, word: &'s str, line: u32) {
        match role {
            Role::Declared => {
                if !self.defined.contains(&(line, word)) {
                    self.hidden.insert((self.scopes.at(start as usize), word));
                    self.found.wrong.insert(start);
                }
            }
            Role::Label => {
                self.found.wrong.insert(start);
            }
            Role::Read => self.reads.push((start as usize, word, line)),
            Role::Other => {}
        }
    }

    /// `Limits.MAX`: the member behind its owner. False when a query captured the position.
    pub(super) fn member(&mut self, owner: &'s str, word: &'s str, start: u32, line: u32) -> bool {
        if self.taken.contains(&(start, word)) {
            return false;
        }
        let scope = self.scopes.at(start as usize);
        if self.members.insert((scope, owner, word)) {
            self.found
                .refs
                .push(value(word, Some(owner), scope, line, start));
        }
        true
    }

    /// `file_locals_hide`: a local at file level hides its name in the functions too. The word pass
    /// needs it, since it does not know the scope of a block outside functions.
    pub(super) fn finish(mut self, facts: &Facts, file_locals_hide: bool) -> Found {
        let mut reads = std::mem::take(&mut self.reads);
        reads.retain(|&(start, name, _)| {
            let local = self
                .scopes
                .hides(&self.hidden, start, name, file_locals_hide);
            if local && let Ok(byte) = u32::try_from(start) {
                self.found.wrong.insert(byte);
            }
            !local && self.candidate(name)
        });
        let mut found = self.found;
        let mut seen: FastSet<(Option<u32>, &str)> = facts
            .refs
            .iter()
            .filter(|reference| {
                reference.kind == RefKind::Value
                    && reference.qualifier.is_none()
                    && !found.wrong.contains(&reference.byte)
            })
            .map(|reference| (reference.scope, reference.name.as_str()))
            .collect();
        for (start, name, line) in reads {
            let byte = u32::try_from(start).unwrap_or(NO_BYTE);
            let scope = self.scopes.at(start);
            if self.taken.contains(&(byte, name))
                || self.defined.contains(&(line, name))
                || !seen.insert((scope, name))
            {
                continue;
            }
            found.refs.push(value(name, None, scope, line, byte));
        }
        found
    }
}

#[cfg(any(
    feature = "lang-bash",
    feature = "lang-c",
    feature = "lang-cpp",
    feature = "lang-csharp",
    feature = "lang-dart",
    feature = "lang-elixir",
    feature = "lang-erlang",
    feature = "lang-groovy",
    feature = "lang-java",
    feature = "lang-kotlin",
    feature = "lang-objc",
    feature = "lang-php",
    feature = "lang-ruby",
    feature = "lang-scala",
    feature = "lang-swift",
    feature = "lang-zig"
))]
/// A constant or variable whose declaration is one line, with the comment above it.
pub(super) fn line_symbol(
    text: &str,
    kind: SymKind,
    name: &str,
    start: usize,
    line: u32,
    comment: char,
) -> Symbol {
    let first = text[..start].rfind('\n').map_or(0, |end| end + 1);
    let end = text[start..]
        .find('\n')
        .map_or(text.len(), |end| start + end);
    let mut doc: Vec<&str> = text[..first]
        .lines()
        .rev()
        .map(str::trim)
        .take_while(|above| above.starts_with(comment) && !above.starts_with("#!"))
        .map(|above| above.trim_start_matches(comment).trim())
        .collect();
    doc.reverse();
    Symbol {
        kind: Some(kind),
        name: name.into(),
        line,
        end_line: line,
        signature: facts::clip_space(text[first..end].trim(), 160).into(),
        doc: facts::first_sentence(&doc.join(" ")).into(),
        ..Symbol::default()
    }
}

pub(super) fn value(
    name: &str,
    owner: Option<&str>,
    scope: Option<u32>,
    line: u32,
    byte: u32,
) -> Ref {
    Ref {
        kind: RefKind::Value,
        name: name.into(),
        qualifier: owner.map(Into::into),
        scope,
        line,
        byte,
        arity: NO_ARITY,
    }
}

/// The symbols around a byte, innermost first.
pub(super) struct Scopes<'s> {
    spans: &'s Spans,
    around: Vec<Option<u32>>,
}

impl<'s> Scopes<'s> {
    pub(super) fn new(spans: &'s Spans) -> Self {
        let mut around: Vec<Option<u32>> = Vec::with_capacity(spans.len());
        for (index, &(start, _)) in spans.iter().enumerate() {
            let mut outer = index
                .checked_sub(1)
                .and_then(|last| u32::try_from(last).ok());
            while let Some(symbol) = outer
                && spans[symbol as usize].1 <= start
            {
                outer = around[symbol as usize];
            }
            around.push(outer);
        }
        Scopes { spans, around }
    }

    pub(super) fn at(&self, byte: usize) -> Option<u32> {
        let behind = self.spans.partition_point(|&(start, _)| start <= byte);
        let mut symbol = behind
            .checked_sub(1)
            .and_then(|last| u32::try_from(last).ok());
        while let Some(index) = symbol
            && self.spans[index as usize].1 <= byte
        {
            symbol = self.around[index as usize];
        }
        symbol
    }

    pub(super) fn hides(
        &self,
        hidden: &FastSet<(Option<u32>, &str)>,
        byte: usize,
        name: &str,
        file_locals: bool,
    ) -> bool {
        let mut scope = self.at(byte);
        let at_file_level = scope.is_none();
        while let Some(index) = scope {
            if hidden.contains(&(scope, name)) {
                return true;
            }
            scope = self.around[index as usize];
        }
        (file_locals || at_file_level) && hidden.contains(&(None, name))
    }
}

/// `MAX_SIZE`, `LIMIT`: written like a constant, so it may come from another file.
pub(super) fn is_constant_name(word: &str) -> bool {
    word.len() > 1
        && word.starts_with(|ch: char| ch.is_ascii_uppercase())
        && word
            .bytes()
            .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'_')
}

#[derive(PartialEq)]
pub(super) enum Role {
    Read,
    Declared,
    /// The name of an argument or of a field that is set.
    Label,
    Other,
}
