//! Visual Basic .NET: `Public`, `Protected` and `Friend` visibility, `<Fact>`-style test
//! attributes, `Sub Main` entry. The files are read by `crate::extract::fast::vbnet`.

use super::csharp::{attributes, dotnet_flags};
use super::java::header;
use crate::domain::facts::SymKind;
use crate::extract::engine::{Definition, FileContext, Hooks, ImportExpansion};

pub static HOOKS: Hooks = Hooks {
    exported,
    signature_prefix: |_, _| "",
    flags,
    expand_import: ImportExpansion::Text(|_, _, _| Vec::new()),
    builtin,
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

/// VB.NET keywords and `System` names visible everywhere.
fn builtin(name: &str) -> bool {
    matches!(
        name,
        "MsgBox"
            | "Console"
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
