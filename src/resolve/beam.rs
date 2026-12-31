//! Elixir and Erlang: a function is its name and its number of arguments.

use super::{Confidence, Ids, Imports, Index, NONE, Outcome, Target};
use crate::domain::facts::{self, Ref, RefKind};
use crate::domain::filetype::FileType;

impl Index<'_> {
    pub(super) fn is_beam(&self, file: u32) -> bool {
        matches!(
            self.file_type(file),
            Some(FileType::Elixir | FileType::Erlang)
        )
    }

    /// The functions of an outcome that the call can mean: with its number of arguments, and in
    /// Elixir of the module around the call, imported, or public in the module it names.
    pub(super) fn beam_call(
        &self,
        file: u32,
        imports: &Imports,
        reference: &Ref,
        outcome: Outcome,
    ) -> Outcome {
        let elixir = self.file_type(file) == Some(FileType::Elixir);
        if elixir
            && reference.qualifier.is_none()
            && reference.kind == RefKind::Call
            && let Some(written) = self.elixir_used(file, imports, reference, &outcome)
        {
            return written;
        }
        let Outcome::Targets(targets, _) = &outcome else {
            return outcome;
        };
        let module = |mut symbol: u32| {
            while symbol != NONE && !self.symbols[symbol as usize].kind.is_type() {
                symbol = self.symbols[symbol as usize].parent;
            }
            symbol
        };
        let around = reference
            .scope
            .map_or(NONE, |scope| module(self.base[file as usize] + scope));
        let imported = match imports.names.get(reference.name.as_str()) {
            Some(Target::Symbols(imported)) if reference.qualifier.is_none() => &imported[..],
            _ => &[],
        };
        let named = reference
            .qualifier
            .as_deref()
            .is_some_and(|path| path.starts_with(|ch: char| ch.is_ascii_uppercase()));
        let visible = |symbol: u32| {
            let Some(target) = self.symbols.get(symbol as usize) else {
                return true;
            };
            !elixir
                || !target.kind.is_callable()
                || if named {
                    target.exported
                } else {
                    reference.qualifier.is_some()
                        || target.file != file
                        || module(symbol) == around
                        || imported.contains(&symbol)
                }
        };
        let seen: Ids = targets
            .iter()
            .map(|&(symbol, _)| symbol)
            .filter(|&symbol| visible(symbol))
            .collect();
        let mut taking = self.beam_taking(&seen, reference.arity);
        if taking.is_empty() {
            taking = self.beam_taking(imported, reference.arity);
        }
        if taking.is_empty() {
            return Outcome::Unresolved;
        }
        let kept: smallvec::SmallVec<_> = taking
            .iter()
            .map(|&symbol| {
                let known = targets.iter().find(|&&(target, _)| target == symbol);
                (
                    symbol,
                    known.map_or(Confidence::Exact, |&(_, confidence)| confidence),
                )
            })
            .collect();
        let confidence = kept
            .iter()
            .map(|&(_, confidence)| confidence)
            .max()
            .unwrap_or(Confidence::Exact);
        Outcome::Targets(kept, confidence)
    }

    /// `save(row)` that `use Store` writes into the module, unless the module has or imports one.
    fn elixir_used(
        &self,
        file: u32,
        imports: &Imports,
        reference: &Ref,
        outcome: &Outcome,
    ) -> Option<Outcome> {
        let name = reference.name.as_str();
        if imports.names.contains_key(name) {
            return None;
        }
        let mut around = self.base[file as usize] + reference.scope?;
        while around != NONE && !self.symbols[around as usize].kind.is_type() {
            around = self.symbols[around as usize].parent;
        }
        if around == NONE {
            return None;
        }
        if let Outcome::Targets(targets, _) = outcome
            && targets.iter().any(|&(target, _)| {
                let target = self.symbols.get(target as usize);
                target.is_none_or(|target| target.file == file)
            })
        {
            return None;
        }
        let (written, confidence) = self.elixir_written(around, name);
        let taking = self.beam_taking(&written, reference.arity);
        (!taking.is_empty()).then(|| {
            let targets = taking.iter().map(|&id| (id, confidence)).collect();
            Outcome::Targets(targets, confidence)
        })
    }

    /// One function is exact. Elixir gathers its clauses from the whole module; in Erlang several
    /// of one name and number stand in branches of a condition.
    pub(super) fn beam_overloads(&self, candidates: &[u32], arity: u8) -> (Ids, Confidence) {
        let taking = self.beam_taking(candidates, arity);
        let one_module = taking.first().is_some_and(|&first| {
            let first = &self.symbols[first as usize];
            arity != facts::NO_ARITY
                && self.file_type(first.file) == Some(FileType::Elixir)
                && taking.iter().all(|&other| {
                    let other = &self.symbols[other as usize];
                    other.parent == first.parent && other.file == first.file
                })
        });
        let confidence = if taking.len() > 1 && !one_module {
            Confidence::Inferred
        } else {
            Confidence::Exact
        };
        (taking, confidence)
    }

    fn beam_taking(&self, candidates: &[u32], arity: u8) -> Ids {
        let taking = |given: usize, macros: bool| -> Ids {
            candidates
                .iter()
                .copied()
                .filter(|&symbol| {
                    let symbol = &self.symbols[symbol as usize];
                    if !symbol.kind.is_callable() || !self.is_beam(symbol.file) {
                        return !macros;
                    }
                    if macros && !symbol.signature.starts_with("defmacro") {
                        return false;
                    }
                    parameters(&symbol.signature, &symbol.name)
                        .is_none_or(|(required, total)| (required..=total).contains(&given))
                })
                .collect()
        };
        if arity == facts::NO_ARITY {
            return Ids::from_slice(candidates);
        }
        let given = usize::from(arity);
        let exact = taking(given, false);
        if exact.is_empty() {
            // `get "/", to: Page do .. end` passes the block as one more argument.
            return taking(given + 1, true);
        }
        exact
    }
}

/// The least and the greatest number of arguments: `def save(row, opts \\\\ [])` takes one or two.
fn parameters(signature: &str, name: &str) -> Option<(usize, usize)> {
    let head = match signature.split_once(' ') {
        Some((
            "def" | "defp" | "defmacro" | "defmacrop" | "defguard" | "defguardp" | "defdelegate",
            head,
        )) => head,
        _ => signature,
    };
    let rest = head.trim_start_matches('\'').strip_prefix(name)?;
    let Some(list) = rest.trim_start_matches('\'').strip_prefix('(') else {
        return (!rest.starts_with(|ch: char| ch.is_alphanumeric() || ch == '_')).then_some((0, 0));
    };
    let (mut depth, mut bits, mut commas, mut defaults, mut filled) =
        (0_usize, 0_usize, 0, 0, false);
    let mut quote = None;
    let mut behind_word = false;
    // `lexer: lexer, parser: parser` are one list.
    let mut keywords = false;
    let mut chars = list.chars().peekable();
    while let Some(ch) = chars.next() {
        if let Some(open) = quote {
            if ch == '\\' {
                chars.next();
            } else if ch == open {
                quote = None;
            }
            continue;
        }
        let word = std::mem::replace(&mut behind_word, ch.is_alphanumeric() || ch == '_');
        match ch {
            '"' | '\'' => {
                quote = Some(ch);
                filled = true;
            }
            // The end of a head that was cut; `opts \\ …` only lost its default.
            '…' if chars.peek().is_none() => return None,
            // The characters `$,` and `?(`; `valid?(` is a name.
            '$' | '?' if !word => {
                if chars.next() == Some('\\') {
                    chars.next();
                }
                filled = true;
            }
            '\\' if depth == 0 && chars.peek() == Some(&'\\') => {
                chars.next();
                defaults += 1;
            }
            // `<<row, rest::binary>>`
            '<' if chars.peek() == Some(&'<') => {
                chars.next();
                bits += 1;
                filled = true;
            }
            '>' if bits > 0 && chars.peek() == Some(&'>') => {
                chars.next();
                bits -= 1;
            }
            '(' | '[' | '{' => {
                depth += 1;
                filled = true;
            }
            ')' if depth == 0 => {
                let total = if filled { commas + 1 } else { 0 };
                return Some((total - defaults.min(total), total));
            }
            ')' | ']' | '}' => depth = depth.saturating_sub(1),
            ':' if word && depth == 0 && bits == 0 && chars.peek() == Some(&' ') => keywords = true,
            ',' if depth == 0 && bits == 0 && !keywords => commas += 1,
            _ => filled |= !ch.is_whitespace(),
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::parameters;

    #[test]
    fn a_head_tells_how_many_arguments_it_takes() {
        for (signature, name, expected) in [
            ("def save(row, opts \\\\ [])", "save", Some((1, 2))),
            ("def save", "save", Some((0, 0))),
            ("defp save()", "save", Some((0, 0))),
            (
                "def save(%{a: b, c: d} = row, \",)\") when a > b",
                "save",
                Some((2, 2)),
            ),
            (
                "reply(_, _, _, #{has_sent_resp := _})",
                "reply",
                Some((4, 4)),
            ),
            (
                "reply(Status, Req=#{a := <<\"(\">>})",
                "reply",
                Some((2, 2)),
            ),
            ("colon(<<$,, $\\s, $(>>, N)", "colon", Some((2, 2))),
            (
                "def part(<<h, t::binary>>, a) when h in ?a..?z",
                "part",
                Some((2, 2)),
            ),
            ("def part(<<?,, ?(>>)", "part", Some((1, 1))),
            ("default(State, Opts)", "default", Some((2, 2))),
            ("def save(row, _, opts \\\\ …) when a", "save", Some((2, 3))),
            ("reply(Status, …", "reply", None),
            ("def parse( text, a: a, b: b )", "parse", Some((2, 2))),
        ] {
            assert_eq!(parameters(signature, name), expected, "{signature}");
        }
    }
}
