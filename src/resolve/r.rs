//! R generic functions. `UseMethod("format")` runs `format.<class>` (S3), `standardGeneric("size")`
//! a method that `setMethod("size", "Account", ..)` declares (S4).

use super::*;

/// The methods per generic name, over all files.
pub(super) type RGenerics<'a> = HashMap<&'a str, Ids>;

/// More methods than an answer names.
const METHODS: usize = 40;

impl<'a> Index<'a> {
    fn r_generics(&self) -> &RGenerics<'a> {
        self.r_generics.get_or_init(|| {
            let mut generics = RGenerics::default();
            for file in 0..self.input.files.len() as u32 {
                if self.file_type(file) != Some(FileType::R) {
                    continue;
                }
                let Some(facts) = self.facts(file) else {
                    continue;
                };
                let first = self.base[file as usize];
                for (local, symbol) in facts.symbols.iter().enumerate() {
                    if symbol.kind() != SymKind::Fn || symbol.parent.is_some() {
                        continue;
                    }
                    let id = first + local as u32;
                    let name = symbol.name.as_str();
                    if declares_method(&symbol.signature) {
                        generics.entry(name).or_default().push(id);
                    }
                    for (at, _) in name.match_indices('.').filter(|&(at, _)| at > 0) {
                        generics.entry(&name[..at]).or_default().push(id);
                    }
                }
            }
            generics
        })
    }

    /// The methods of the package that a generic function can run.
    pub(super) fn r_dispatch(&self, file: u32, name: &str) -> Outcome {
        let module = self.module_of(file);
        let methods: Ids = self
            .r_generics()
            .get(name)
            .into_iter()
            .flatten()
            .copied()
            .filter(|&method| self.module_of(self.symbols[method as usize].file) == module)
            .take(METHODS)
            .collect();
        if methods.is_empty() {
            return Outcome::External;
        }
        Outcome::Targets(
            methods
                .into_iter()
                .map(|method| (method, Confidence::Inferred))
                .collect(),
            Confidence::Inferred,
        )
    }

    /// The name behind a constant that only names another one.
    pub(super) fn r_alias(&self, outcome: &Outcome) -> Option<&str> {
        let Outcome::Targets(targets, _) = outcome else {
            return None;
        };
        let [(target, _)] = targets.as_slice() else {
            return None;
        };
        let symbol = self.symbols.get(*target as usize)?;
        let (_, value) = symbol.signature.split_once("<-")?;
        let value = value.trim();
        let named = value
            .chars()
            .all(|ch| ch.is_alphanumeric() || matches!(ch, '_' | '.'))
            && value.starts_with(|ch: char| ch.is_alphabetic() || ch == '.');
        (symbol.kind == SymKind::Const && named && value != symbol.name).then_some(value)
    }

    /// Whether every target is a method for a class, of a generic function that R itself has.
    pub(super) fn r_only_methods(&self, targets: &[(u32, Confidence)]) -> bool {
        targets.iter().all(|&(target, _)| {
            self.symbols
                .get(target as usize)
                .is_some_and(|symbol| declares_method(&symbol.signature))
        })
    }

    /// `size(x)` calls what `setGeneric` declares, which picks one of the methods.
    pub(super) fn r_generic(&self, candidates: &[u32]) -> Option<u32> {
        let signature = |symbol: u32| self.symbols[symbol as usize].signature.as_str();
        let generics: Ids = candidates
            .iter()
            .copied()
            .filter(|&symbol| !declares_method(signature(symbol)))
            .collect();
        match generics.as_slice() {
            [only] => Some(*only),
            // `setGeneric("size", ..)` takes the place of a plain `size <- function(x)`.
            _ => {
                let mut declared = generics
                    .iter()
                    .copied()
                    .filter(|&symbol| signature(symbol).starts_with("setGeneric("));
                let first = declared.next()?;
                declared.next().is_none().then_some(first)
            }
        }
    }
}

/// `setMethod("size", "Account", function(x) ..)`, `method(size, Account) <- function(x)`
fn declares_method(signature: &str) -> bool {
    ["setMethod(", "setReplaceMethod(", "setValidity(", "method("]
        .iter()
        .any(|head| signature.starts_with(head))
}
