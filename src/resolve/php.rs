//! PHP names that the code writes out in full (`src/extract/php_values.rs`, `qualified`):
//! `\App\Row` means one class, whatever the file declares or imports.

use super::*;

/// Whether a binding narrows what a name was: a check or a documented type. It holds behind its
/// place, any other binding from its place on.
pub(super) fn is_check(binding: &Binding) -> bool {
    let range = binding.visibility.as_ref();
    range.is_some_and(|range| range.start > binding.value_byte)
}

impl<'a> Index<'a> {
    /// The declarations of `\App\Row`; of several applications in one tree those nearest to the
    /// file.
    pub(super) fn php_absolute(&self, file: u32, name: &str) -> Ids {
        let Some(path) = name.strip_prefix('\\') else {
            return Ids::new();
        };
        let (space, last) = path.rsplit_once('\\').unwrap_or(("", path));
        let Some(module) = self.modules.get(&format!("php:{space}")) else {
            return Ids::new();
        };
        let mut found = self.module_symbol(module, last, None);
        found.retain(|symbol| self.symbols[*symbol as usize].parent == NONE);
        self.retain_nearest(file, &mut found);
        found
    }

    /// Keeps the declarations whose path shares the most folders with the file, all of them if
    /// several do.
    pub(super) fn retain_nearest(&self, file: u32, found: &mut Ids) {
        if found.len() < 2 {
            return;
        }
        let path = self.input.files[file as usize].path.as_str();
        let shared = |symbol: u32| {
            let other = &self.input.files[self.symbols[symbol as usize].file as usize].path;
            path.split('/')
                .zip(other.split('/'))
                .take_while(|(one, other)| one == other)
                .count()
        };
        let most = found.iter().map(|&symbol| shared(symbol)).max();
        found.retain(|symbol| Some(shared(*symbol)) == most);
    }

    /// What a reference means whose namespace is written out: `Row` of `new \App\Row()`.
    pub(super) fn php_qualified(&self, file: u32, reference: &Ref) -> Option<Outcome> {
        // `new static`: the class around it or one below.
        if reference.qualifier.as_deref() == Some(facts::CONSTRUCTED)
            && self.file_type(file) == Some(FileType::Php)
        {
            let types = self.owner_type(file, reference.scope)?;
            return Some(pick(&types, Confidence::Inferred));
        }
        let space = reference
            .qualifier
            .as_deref()
            .filter(|space| space.starts_with('\\') && space.ends_with('\\'))?;
        if self.file_type(file) != Some(FileType::Php) {
            return None;
        }
        let mut found = self.php_absolute(file, &format!("{space}{}", reference.name));
        found.retain(|symbol| {
            let kind = self.symbols[*symbol as usize].kind;
            match reference.kind {
                RefKind::Type | RefKind::Inherit | RefKind::Implement => kind.is_type(),
                RefKind::Call => kind.is_type() || kind.is_callable(),
                _ => true,
            }
        });
        Some(match found.as_slice() {
            [] => Outcome::External,
            &[only] => exact(only),
            _ => Outcome::Ambiguous,
        })
    }

    /// What a name is behind a check (`$row instanceof Row`) or by its documentation: the narrower
    /// of that class and of what it was before, both if neither is above the other. The code wins
    /// over a documentation that does not fit.
    pub(super) fn php_checked(
        &self,
        file: u32,
        imports: &Imports,
        scope: Option<u32>,
        check: &Binding,
    ) -> Option<(Ids, Confidence)> {
        let mut named = Ids::new();
        for class in check.type_name.split('|') {
            if let Some((types, _)) = self.resolve_type(file, Some(imports), scope, class) {
                named.extend(types);
            }
        }
        let stated = if check.declared && !check.type_name.contains('|') {
            Confidence::Exact
        } else {
            Confidence::Inferred
        };
        let Some((before, known)) = self.php_before(file, imports, scope, check) else {
            return (!named.is_empty()).then_some((named, stated));
        };
        let under = |lower: &Ids, upper: &Ids| {
            lower.iter().all(|&class| {
                self.declaring_types(class)
                    .iter()
                    .any(|above| upper.contains(above))
            })
        };
        if named.is_empty() {
            return Some((before, known));
        }
        if under(&named, &before) {
            return Some((named, stated));
        }
        if !check.declared || under(&before, &named) {
            return Some((before, known));
        }
        named.extend(before);
        Some((named, Confidence::Inferred))
    }

    /// What a name was in front of a check or without its documentation.
    fn php_before(
        &self,
        file: u32,
        imports: &Imports,
        scope: Option<u32>,
        check: &Binding,
    ) -> Option<(Ids, Confidence)> {
        if check.name.contains('.') {
            let reference = Ref {
                kind: RefKind::Value,
                name: check.name,
                qualifier: None,
                scope,
                line: check.line,
                byte: check.value_byte,
                arity: facts::NO_ARITY,
            };
            let steps = chains::receiver_steps(&check.name)?;
            let types = self.chain_type(file, imports, &reference, &steps).ok()?;
            return Some((types, Confidence::Inferred));
        }
        let before = self
            .binding(file, scope, &check.name, check.line, check.value_byte)
            .filter(|&before| !std::ptr::eq(before, check))?;
        self.bound_type(file, imports, scope, before).flatten()
    }

    /// A call that finds the same method by the type in the code as by the documented one is as
    /// certain as the code.
    pub(super) fn php_confidence(
        &self,
        file: u32,
        imports: &Imports,
        reference: &Ref,
        chain: &[&str],
        types: &Ids,
        confidence: Confidence,
    ) -> Confidence {
        let &[head] = chain else {
            return confidence;
        };
        if confidence == Confidence::Exact || self.file_type(file) != Some(FileType::Php) {
            return confidence;
        }
        let members = |types: &Ids| -> Ids {
            types
                .iter()
                .flat_map(|&class| self.members(class, &reference.name))
                .collect()
        };
        let proven = self
            .binding(file, reference.scope, head, reference.line, reference.byte)
            .filter(|stated| !stated.declared && is_check(stated))
            .and_then(|stated| self.php_before(file, imports, reference.scope, stated))
            .is_some_and(|(before, known)| {
                let found = members(&before);
                known == Confidence::Exact && !found.is_empty() && found == members(types)
            });
        if proven {
            Confidence::Exact
        } else {
            confidence
        }
    }
}
