//! Visual Basic .NET: `Public`, `Protected` and `Friend` visibility, `<Fact>`-style test
//! attributes, `Sub Main` entry. `Imports`, `Inherits` and `Implements` lines are scanned from the
//! text: the grammar misparses import aliases and supertype lines.

use super::Pack;
use super::csharp::{attributes, dotnet_flags, using_import};
use super::java::header;
use crate::domain::facts::{Binding, Facts, NO_ARITY, Ref, RefKind, SymKind};
use crate::domain::filetype::FileType;
use crate::domain::name::Name;
use crate::extract::engine::{Definition, FileContext, Hooks, ImportExpansion};

#[cfg(grammar_patched_vbnet)]
fn language(_path: &str) -> tree_sitter::Language {
    crate::extract::grammars::vbnet()
}

#[cfg(not(grammar_patched_vbnet))]
fn language(_path: &str) -> tree_sitter::Language {
    tree_sitter_vb_dotnet::LANGUAGE.into()
}

pub static PACK: Pack = Pack {
    suffixes: &[],
    file_type: FileType::VbNet,
    language,
    query: include_str!("../queries/vbnet.scm"),
    hooks: Hooks {
        exported,
        signature_prefix: |_, _| "",
        flags,
        expand_import: ImportExpansion::Text(|_, _, _| Vec::new()),
        builtin,
    },
};

fn exported(definition: &Definition) -> bool {
    header(definition).split_whitespace().any(|word| {
        matches!(
            word.to_ascii_lowercase().as_str(),
            "public" | "protected" | "friend"
        )
    }) || matches!(definition.parent, Some((SymKind::Iface, _)))
}

fn flags(definition: &Definition, _context: &FileContext) -> u8 {
    dotnet_flags(definition, &attributes(header(definition), '<', '>'), true)
}

/// Adds the `Imports` lines as imports and `Inherits`/`Implements` lines as supertype references
/// of the innermost type declared around them.
pub fn scan_lines(source: &[u8], facts: &mut Facts) {
    let text = String::from_utf8_lossy(source);
    for (index, line) in text.lines().enumerate() {
        let number = index as u32 + 1;
        let code = line.split('\'').next().unwrap_or_default().trim();
        let mut words = code.splitn(2, char::is_whitespace);
        let keyword = words.next().unwrap_or_default().to_ascii_lowercase();
        let rest = words.next().unwrap_or_default().trim();
        match keyword.as_str() {
            "imports" => {
                facts
                    .imports
                    .extend(using_import(&format!("using {rest}"), number, false))
            }
            "inherits" | "implements" => {
                let scope = facts
                    .symbols
                    .iter()
                    .enumerate()
                    .filter(|(_, symbol)| {
                        symbol.kind().is_type()
                            && symbol.line <= number
                            && number <= symbol.end_line
                    })
                    .max_by_key(|(_, symbol)| symbol.line)
                    .map(|(position, _)| position as u32);
                let kind = if keyword == "inherits" {
                    RefKind::Inherit
                } else {
                    RefKind::Implement
                };
                for name in rest.split(',') {
                    let name = name.split("(Of").next().unwrap_or_default().trim();
                    let name = name.rsplit('.').next().unwrap_or_default();
                    if !name.is_empty() {
                        facts.refs.push(Ref {
                            kind,
                            name: name.into(),
                            qualifier: None,
                            scope,
                            line: number,
                            arity: NO_ARITY,
                            byte: crate::domain::facts::NO_BYTE,
                        });
                    }
                }
            }
            _ => {
                if let Some((name, type_name)) = as_new_declaration(code) {
                    let scope = facts
                        .symbols
                        .iter()
                        .enumerate()
                        .filter(|(_, symbol)| symbol.line <= number && number <= symbol.end_line)
                        .max_by_key(|(_, symbol)| symbol.line)
                        .map(|(position, _)| position as u32);
                    facts.bindings.push(Binding {
                        scope,
                        name: Name::from(name),
                        type_name: type_name.into(),
                        line: number,
                        visibility: None,
                        value_byte: crate::domain::facts::NO_BYTE,
                        declared: true,
                    });
                }
            }
        }
    }
}

/// `Dim x As New Type(...)` declares `x` with `Type`; the VB grammar does not parse the
/// `As New` initializer as a typed `dim_statement`.
fn as_new_declaration(code: &str) -> Option<(&str, &str)> {
    let words: Vec<&str> = code.split_whitespace().collect();
    if words.len() < 5
        || !words[0].eq_ignore_ascii_case("dim")
        || !words[2].eq_ignore_ascii_case("as")
        || !words[3].eq_ignore_ascii_case("new")
    {
        return None;
    }
    let name = words[1].trim_end_matches('?');
    let rest = code
        .split_once(words[3])
        .map(|(_, rest)| rest.trim_start())?;
    let type_name = rest
        .split(|ch: char| ch == '(' || ch.is_whitespace())
        .next()?;
    if name.is_empty() || type_name.is_empty() {
        return None;
    }
    Some((name, type_name))
}

/// VB.NET keywords and `System` names visible everywhere.
fn builtin(name: &str) -> bool {
    matches!(
        name,
        "Console"
            | "Math"
            | "String"
            | "Object"
            | "Exception"
            | "Environment"
            | "CType"
            | "CStr"
            | "CInt"
            | "DirectCast"
            | "TryCast"
            | "Nothing"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn imports_and_supertypes_come_from_lines() {
        let mut facts = Facts::default();
        facts.symbols.push(crate::domain::facts::Symbol {
            kind: Some(SymKind::Class),
            name: "C".into(),
            line: 3,
            end_line: 6,
            ..crate::domain::facts::Symbol::default()
        });
        let source = b"Imports App.Store\nImports Repo = App.Store.IRepository\nPublic Class C\n    Inherits BaseC ' base\n    Implements IRepo, IOther(Of Integer)\nEnd Class\n";
        scan_lines(source, &mut facts);
        let imports: Vec<(&str, Option<&str>)> = facts
            .imports
            .iter()
            .map(|import| (import.spec.as_str(), import.alias.as_deref()))
            .collect();
        assert_eq!(imports, [("App.Store", None), ("App.Store", Some("Repo"))]);
        let refs: Vec<(RefKind, &str, Option<u32>)> = facts
            .refs
            .iter()
            .map(|reference| (reference.kind, reference.name.as_str(), reference.scope))
            .collect();
        assert_eq!(
            refs,
            [
                (RefKind::Inherit, "BaseC", Some(0)),
                (RefKind::Implement, "IRepo", Some(0)),
                (RefKind::Implement, "IOther", Some(0))
            ]
        );
    }
}
