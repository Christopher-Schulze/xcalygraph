//! Elixir and Erlang: `defp` private, ExUnit and Common Test modules in test files, OTP
//! callbacks and Phoenix controller actions as entrypoints.

use super::Pack;
use crate::domain::facts::{FLAG_ENTRY, SymKind};
use crate::domain::filetype::FileType;
use crate::extract::engine::{self, Definition, FileContext, Hooks, ImportExpansion};

/// Callbacks a behaviour (GenServer, Supervisor, Application, gen_server) calls.
fn callback(name: &str) -> bool {
    matches!(
        name,
        "init"
            | "handle_call"
            | "handle_cast"
            | "handle_info"
            | "handle_continue"
            | "terminate"
            | "code_change"
            | "start"
            | "start_link"
            | "child_spec"
            | "stop"
    )
}

#[cfg(all(feature = "lang-elixir", grammar_patched_elixir))]
fn elixir_language(_path: &str) -> tree_sitter::Language {
    crate::extract::grammars::elixir()
}

#[cfg(all(feature = "lang-elixir", not(grammar_patched_elixir)))]
fn elixir_language(_path: &str) -> tree_sitter::Language {
    tree_sitter_elixir::LANGUAGE.into()
}

#[cfg(all(feature = "lang-erlang", grammar_patched_erlang))]
fn erlang_language(_path: &str) -> tree_sitter::Language {
    crate::extract::grammars::erlang()
}

#[cfg(all(feature = "lang-erlang", not(grammar_patched_erlang)))]
fn erlang_language(_path: &str) -> tree_sitter::Language {
    tree_sitter_erlang::LANGUAGE.into()
}

#[cfg(feature = "lang-elixir")]
pub static ELIXIR: Pack = Pack {
    suffixes: &[],
    file_type: FileType::Elixir,
    language: elixir_language,
    query: include_str!("../queries/elixir.scm"),
    hooks: Hooks {
        exported: |definition| !definition.text.trim_start().starts_with("defp"),
        signature_prefix: |_, _| "",
        flags: elixir_flags,
        expand_import: ImportExpansion::Text(engine::single_import),
        builtin: elixir_builtin,
    },
};

#[cfg(feature = "lang-elixir")]
fn elixir_flags(definition: &Definition, context: &FileContext) -> u8 {
    let function = matches!(definition.kind, SymKind::Fn | SymKind::Method);
    let framework =
        context.path.contains("_web/controllers/") || context.path.contains("_web/live/");
    if function && (callback(definition.name) || framework) {
        FLAG_ENTRY
    } else {
        0
    }
}

#[cfg(feature = "lang-elixir")]
fn elixir_builtin(name: &str) -> bool {
    matches!(
        name,
        "def"
            | "defp"
            | "defmodule"
            | "defmacro"
            | "defmacrop"
            | "defprotocol"
            | "defimpl"
            | "defstruct"
            | "defexception"
            | "defguard"
            | "defdelegate"
            | "alias"
            | "import"
            | "use"
            | "require"
            | "if"
            | "unless"
            | "case"
            | "cond"
            | "with"
            | "for"
            | "fn"
            | "raise"
            | "quote"
            | "unquote"
            | "test"
            | "describe"
            | "setup"
            | "assert"
            | "refute"
            | "is_nil"
            | "is_binary"
            | "is_integer"
            | "is_map"
            | "is_list"
            | "is_atom"
            | "to_string"
            | "inspect"
            | "elem"
            | "map_size"
            | "moduledoc"
            | "doc"
            | "spec"
            | "impl"
            | "type"
            | "typep"
            | "opaque"
            | "callback"
            | "behaviour"
            | "derive"
    )
}

#[cfg(feature = "lang-erlang")]
pub static ERLANG: Pack = Pack {
    suffixes: &[],
    file_type: FileType::Erlang,
    language: erlang_language,
    query: include_str!("../queries/erlang.scm"),
    hooks: Hooks {
        exported: |_| true,
        signature_prefix: |_, _| "",
        flags: erlang_flags,
        expand_import: ImportExpansion::Text(engine::single_import),
        builtin: |name| {
            matches!(
                name,
                "length"
                    | "element"
                    | "is_list"
                    | "is_atom"
                    | "is_integer"
                    | "self"
                    | "spawn"
                    | "throw"
                    | "error"
                    | "exit"
            )
        },
    },
};

#[cfg(feature = "lang-erlang")]
fn erlang_flags(definition: &Definition, _context: &FileContext) -> u8 {
    if callback(definition.name) || definition.name == "main" {
        FLAG_ENTRY
    } else {
        0
    }
}

/// `defimpl Inspect, for: Shop.Row` is the module `Inspect.Shop.Row`, `defimpl Inspect` inside of
/// `Shop.Row` as well. Of a list of types the first one names it.
#[cfg(feature = "lang-elixir")]
pub(in crate::extract) fn name_implementations(facts: &mut crate::domain::facts::Facts) {
    let whole = |facts: &crate::domain::facts::Facts, name: &str| {
        let (head, rest) = name
            .split_once('.')
            .map_or((name, ""), |(head, _)| (head, &name[head.len()..]));
        let alias = facts
            .imports
            .iter()
            .find(|import| import.alias.is_some_and(|alias| *alias == *head));
        alias.map_or_else(
            || name.to_owned(),
            |import| format!("{}{rest}", import.spec),
        )
    };
    for index in 0..facts.symbols.len() {
        let symbol = &facts.symbols[index];
        if !symbol.signature.starts_with("defimpl ") {
            continue;
        }
        let around = symbol
            .parent
            .map(|parent| facts.symbols[parent as usize].name);
        let stated = symbol.signature.split_once("for:").map(|(_, written)| {
            let written = written.trim_start_matches([' ', '[']);
            let end = written.find(|ch: char| !(ch.is_alphanumeric() || matches!(ch, '_' | '.')));
            &written[..end.unwrap_or(written.len())]
        });
        let target = match (stated, around) {
            (Some("__MODULE__") | None, Some(around)) => around.as_str().to_owned(),
            (Some(stated), _) if !stated.is_empty() => whole(facts, stated),
            _ => continue,
        };
        let old = symbol.name;
        let name: crate::domain::name::Name =
            format!("{}.{target}", whole(facts, old.as_str())).into();
        facts.symbols[index].name = name;
        let index = u32::try_from(index).ok();
        for member in &mut facts.symbols {
            if member.parent == index && member.owner == old {
                member.owner = name;
            }
        }
    }
}
