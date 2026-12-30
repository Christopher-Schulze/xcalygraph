//! What a TypeScript test leaves of the type of a name: `isDisk(x)`, `x.kind === "disk"`, the
//! `else` of `x instanceof Disk`. A test that proves nothing here counts as not written.

use super::{
    BOUND_NARROWINGS, Binding, Confidence, DepthGuard, Ids, Index, Outcome, RESOLVING, Receiver,
    facts, known, receiver_call,
};
use crate::domain::facts::SymKind;
use crate::domain::typescript_text;

/// The types that stay possible and whether the test decides between them.
pub(super) type Narrowed = Option<(Ids, Confidence)>;

/// How one alternative of a union answers a test.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Answer {
    Yes,
    No,
    Unknown,
}

impl Index<'_> {
    /// The types that `binding`, a test marked by [`facts::NARROWED_PREFIX`], leaves.
    pub(super) fn narrowed(&self, file: u32, binding: &Binding) -> Narrowed {
        let follow = || self.narrowed_types(file, binding);
        let index = self
            .facts(file)
            .and_then(|facts| facts.bindings.element_offset(binding));
        match index {
            Some(index) if RESOLVING.get() => {
                known::remembered(&BOUND_NARROWINGS, (file, index), || None, follow)
            }
            _ => follow(),
        }
    }

    fn narrowed_types(&self, file: u32, binding: &Binding) -> Narrowed {
        let _guard = DepthGuard::enter()?;
        let tests = binding.type_name.strip_prefix(facts::NARROWED_PREFIX)?;
        let before = self.tested_types(file, binding);
        let arms = before.as_ref().map(|(arms, _)| arms.as_slice());
        let mut left: Vec<Ids> = Vec::new();
        for test in tests.split(" || ") {
            for arm in self.arms_behind(file, binding, test, arms)? {
                if !left.contains(&arm) {
                    left.push(arm);
                }
            }
        }
        if left.is_empty() || arms.is_some_and(|arms| arms == left.as_slice()) {
            return None;
        }
        let confidence = if left.len() == 1 {
            Confidence::Exact
        } else {
            before.map_or(Confidence::Inferred, |(_, confidence)| confidence)
        };
        let mut types: Ids = left.into_iter().flatten().collect();
        types.sort_unstable();
        types.dedup();
        Some((types, confidence))
    }

    /// The alternatives of the tested name in front of the test.
    fn tested_types(&self, file: u32, binding: &Binding) -> Option<(Vec<Ids>, Confidence)> {
        let imports = self.file_imports.get(file as usize)?;
        let reference = receiver_call("", binding.scope, binding.line, binding.value_byte);
        let chain: Vec<&str> = binding.name.split('.').collect();
        match self.receiver_type(file, imports, &reference, &chain) {
            Receiver::Known(types, confidence) => Some(match self.alias_arms(&types) {
                Some(arms) => (arms, Confidence::Inferred),
                None if types.len() > 1 => {
                    let arms = types.iter().map(|&part| smallvec::smallvec![part]);
                    (arms.collect(), confidence)
                }
                None => (vec![types], confidence),
            }),
            Receiver::Composite(arms, confidence) => Some((arms, confidence)),
            _ => None,
        }
    }

    /// What one test leaves of `arms`; `None` if it proves nothing.
    fn arms_behind(
        &self,
        file: u32,
        binding: &Binding,
        test: &str,
        arms: Option<&[Ids]>,
    ) -> Option<Vec<Ids>> {
        let (fails, test) = match test.strip_prefix('!') {
            Some(test) => (true, test),
            None => (false, test),
        };
        let (kind, rest) = test.split_once(' ')?;
        if kind == "eq" {
            let (key, literals) = rest.split_once(' ')?;
            let wanted = if fails { Answer::No } else { Answer::Yes };
            let kept = arms?.iter().filter(|arm| {
                let place = (file, binding.scope);
                let answer = self.literal_answer(arm, key, literals, place, fails);
                answer == wanted || answer == Answer::Unknown
            });
            return Some(kept.cloned().collect());
        }
        let proven = match kind {
            "of" => {
                let imports = self.file_imports.get(file as usize);
                let (types, _) = self.resolve_type(file, imports, binding.scope, rest)?;
                vec![types]
            }
            "is" | "assertis" => self.predicate_types(file, binding, rest, kind == "assertis")?,
            _ => return None,
        };
        let is_proven = |arm: &Ids| {
            arm.iter().any(|&part| {
                let declaring = self.declaring_types(part);
                proven
                    .iter()
                    .flatten()
                    .any(|wanted| declaring.contains(wanted))
            })
        };
        if fails {
            // A failed test excludes the alternatives it names; a single type stays what it is.
            let arms = arms.filter(|arms| arms.len() > 1)?;
            return Some(arms.iter().filter(|arm| !is_proven(arm)).cloned().collect());
        }
        let kept: Vec<Ids> = arms
            .unwrap_or_default()
            .iter()
            .filter(|arm| is_proven(arm))
            .cloned()
            .collect();
        Some(if kept.is_empty() { proven } else { kept })
    }

    /// The alternatives of `T` where the called function declares `x is T`.
    fn predicate_types(
        &self,
        file: u32,
        binding: &Binding,
        callee: &str,
        asserted: bool,
    ) -> Option<Vec<Ids>> {
        let own = callee.strip_suffix("()");
        let imports = self.file_imports.get(file as usize)?;
        let call = receiver_call(
            own.unwrap_or(callee),
            binding.scope,
            binding.line,
            binding.value_byte,
        );
        let Outcome::Targets(callees, _) = self.resolve_ref(file, imports, &call) else {
            return None;
        };
        let mut proven: Vec<Ids> = Vec::new();
        for &(callee, _) in &callees {
            let symbol = &self.symbols[callee as usize];
            if matches!(symbol.kind, SymKind::Const | SymKind::Var) {
                // `const isRow = predicate(Row)`
                proven.push(self.proven_by(callee, asserted)?);
                continue;
            }
            let (asserts, declared) = typescript_text::predicate(&symbol.signature)?;
            if asserts != asserted {
                return None;
            }
            let scope = Some(callee - self.base[symbol.file as usize]);
            for arm in typescript_text::arms(declared) {
                let name = typescript_text::plain_name(arm)?;
                let (types, _) = self.resolve_type(symbol.file, None, scope, name)?;
                let arms = self.alias_arms(&types).unwrap_or_else(|| vec![types]);
                for arm in arms {
                    if !proven.contains(&arm) {
                        proven.push(arm);
                    }
                }
            }
        }
        (!proven.is_empty()).then_some(proven)
    }

    /// Whether the member `key` of an alternative is one of `literals`. `whole` asks for every
    /// value it can have, as only then a failed test excludes the alternative. The literals are
    /// written at `place`, a file and scope.
    fn literal_answer(
        &self,
        arm: &Ids,
        key: &str,
        literals: &str,
        place: (u32, Option<u32>),
        whole: bool,
    ) -> Answer {
        let declared = arm.iter().find_map(|&part| {
            self.declaring_types(part)
                .into_iter()
                .find_map(|owner| Some((owner, *self.field_types.get(&(owner, key))?)))
        });
        let Some((owner, declared)) = declared else {
            return Answer::Unknown;
        };
        // `typeof Kind.Disk` names a value, `Kind.Disk` of an enumeration one as well.
        let values = declared.starts_with(facts::TYPEOF_PREFIX);
        let home = self.symbols[owner as usize].file;
        let declared = declared
            .strip_prefix(facts::TYPEOF_PREFIX)
            .or_else(|| declared.strip_prefix(facts::TYPESCRIPT_UNION_FIELD_TYPE_PREFIX))
            .unwrap_or(declared);
        let mut answers = declared.split('|').map(|value| {
            let mut unknown = false;
            for literal in literals.split('|') {
                let same = same_literal(value, literal)
                    .or_else(|| {
                        let left = self.named_literal(home, None, value)?;
                        let right = self.named_literal(place.0, place.1, literal)?;
                        Some(left == right)
                    })
                    .or_else(|| self.same_member(home, value, literal, values));
                match same {
                    Some(true) => return Answer::Yes,
                    Some(false) => {}
                    None => unknown = true,
                }
            }
            if unknown { Answer::Unknown } else { Answer::No }
        });
        let decisive = if whole { Answer::No } else { Answer::Yes };
        let mut last = if whole { Answer::Yes } else { Answer::No };
        for answer in answers.by_ref() {
            if answer == decisive {
                return answer;
            }
            if answer == Answer::Unknown {
                last = answer;
            }
        }
        last
    }

    /// `Kind.Disk` and `Kind.Tape`, two members of one enumeration or object, differ.
    fn same_member(&self, file: u32, left: &str, right: &str, values: bool) -> Option<bool> {
        let (owner, _) = left.rsplit_once('.')?;
        let (other, _) = right.rsplit_once('.')?;
        let members = || {
            values
                || self
                    .resolve_type(file, None, None, owner)
                    .is_some_and(|(types, _)| {
                        types
                            .iter()
                            .all(|&id| self.symbols[id as usize].kind == SymKind::Enum)
                    })
        };
        (owner == other && members()).then_some(false)
    }

    /// The literal behind a constant: `'disk'` for `Kind.Disk` with `export const Disk = "disk"`
    /// and for `Kind.DiskType` with `export type DiskType = typeof Disk`.
    fn named_literal(&self, file: u32, scope: Option<u32>, text: &str) -> Option<String> {
        if text.starts_with('\'') {
            return Some(text.to_owned());
        }
        let _guard = DepthGuard::enter()?;
        let imports = self.file_imports.get(file as usize)?;
        let symbols = match text.rsplit_once('.') {
            Some((owner, name)) => {
                self.qualified_symbols(file, Some(imports), scope, owner, name)?
            }
            None => self.module_symbol(self.module_of(file), text, None),
        };
        let &[symbol] = symbols.as_slice() else {
            return None;
        };
        let declared = &self.symbols[symbol as usize];
        let value = typescript_text::alias_value(&declared.signature)?;
        match declared.kind {
            SymKind::Const => typescript_text::literal_type(value.trim_end_matches(" as const")),
            SymKind::Alias => match value.strip_prefix("typeof ") {
                Some(constant) => self.named_literal(declared.file, None, constant),
                None => typescript_text::literal_type(value),
            },
            _ => None,
        }
    }
}

/// Whether two literals are the same value; `None` where only a computation could tell.
fn same_literal(left: &str, right: &str) -> Option<bool> {
    if left == right {
        return Some(true);
    }
    let plain = |text: &str| text.starts_with('\'') || matches!(text, "true" | "false");
    if plain(left) && plain(right) {
        return Some(false);
    }
    None
}
