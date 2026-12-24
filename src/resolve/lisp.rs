//! Common Lisp names that stand for more than a function of that name: the class of
//! `(make-instance 'row)`, the methods of a generic function and the functions of a structure.

use super::*;

/// More methods than an answer names.
const METHODS: usize = 40;
const ACCESSORS: usize = 4;

impl Index<'_> {
    pub(super) fn lisp_marked(
        &self,
        file: u32,
        imports: &Imports,
        reference: &Ref,
    ) -> Option<Outcome> {
        let qualifier = reference.qualifier.as_deref()?;
        // `#'load` is the function, never the variable of that name.
        if let Some(package) = qualifier.strip_prefix(facts::LISP_FUNCTION) {
            let function = Ref {
                kind: RefKind::Call,
                qualifier: (!package.is_empty()).then(|| package.into()),
                ..reference.clone()
            };
            let outcome = self.resolve_ref(file, imports, &function);
            let open = matches!(outcome, Outcome::External | Outcome::Unresolved);
            return Some(if open && package.is_empty() {
                self.lisp_made(file, imports, &function).unwrap_or(outcome)
            } else {
                outcome
            });
        }
        match qualifier {
            facts::LISP_CLASS => {
                let types =
                    self.resolve_type(file, Some(imports), reference.scope, &reference.name);
                Some(types.map_or(Outcome::External, |(types, confidence)| {
                    pick(&types, confidence)
                }))
            }
            facts::LISP_DISPATCH => {
                let module = self.module_of(file);
                let methods: smallvec::SmallVec<[(u32, Confidence); 4]> = self
                    .by_name
                    .get(reference.name.as_str())
                    .into_iter()
                    .flatten()
                    .filter(|&&candidate| {
                        let symbol = &self.symbols[candidate as usize];
                        symbol.kind.is_callable()
                            && symbol.flags & FLAG_DECLARATION == 0
                            && self.module_of(symbol.file) == module
                    })
                    .take(METHODS)
                    .map(|&candidate| (candidate, Confidence::Inferred))
                    .collect();
                Some(if methods.is_empty() {
                    Outcome::External
                } else {
                    Outcome::Targets(methods.into_iter().collect(), Confidence::Inferred)
                })
            }
            _ => None,
        }
    }

    /// The functions that a class or a structure makes: `(name :accessor row-name)`, and
    /// `make-point`, `point-x`, `point-p` and `copy-point` of `(defstruct point x y)`.
    pub(super) fn lisp_made(
        &self,
        file: u32,
        imports: &Imports,
        reference: &Ref,
    ) -> Option<Outcome> {
        let module = self.module_of(file);
        let accessors: Ids = self
            .by_name
            .get(reference.name.as_str())
            .into_iter()
            .flatten()
            .copied()
            .filter(|&candidate| {
                let symbol = &self.symbols[candidate as usize];
                let home = self.module_of(symbol.file);
                symbol.kind == SymKind::Method
                    && self.file_type(symbol.file) == Some(FileType::Lisp)
                    && (home == module || imports.globs.contains(&home))
            })
            .collect();
        match accessors.as_slice() {
            [] => {}
            // Several classes with an accessor of one name: the object decides.
            all if all.len() <= ACCESSORS => {
                let confidence = if all.len() == 1 {
                    Confidence::Exact
                } else {
                    Confidence::Inferred
                };
                return Some(Outcome::Targets(
                    all.iter().map(|&symbol| (symbol, confidence)).collect(),
                    confidence,
                ));
            }
            _ => return Some(Outcome::Ambiguous),
        }
        let name = reference.name.to_ascii_lowercase();
        let made = name
            .strip_prefix("make-")
            .or_else(|| name.strip_prefix("copy-"));
        let parts = name.match_indices('-').map(|(at, _)| &name[..at]);
        made.into_iter().chain(parts).find_map(|structure| {
            let (types, confidence) =
                self.resolve_type(file, Some(imports), reference.scope, structure)?;
            let [only] = types.as_slice() else {
                return None;
            };
            (self.symbols[*only as usize].kind == SymKind::Struct)
                .then(|| pick(&[*only], confidence))
        })
    }
}
