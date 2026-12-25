//! Structural languages (`docs/documentation.md`, Corpus model and Facts): symbols, includes and calls from line
//! patterns for XAML. Includes are path
//! references to the included file; calls resolve by unique name (inferred).

use crate::domain::name::Name;
use std::sync::OnceLock;

use regex::Regex;

use crate::domain::facts::{self, Facts, NO_ARITY, Ref, RefKind, SymKind, Symbol};
use crate::domain::filetype::FileType;

pub fn extract(file_type: FileType, path: &str, content: &[u8]) -> Facts {
    let text = String::from_utf8_lossy(content);
    let mut facts = match file_type {
        FileType::Xaml => xaml(path, &text),
        _ => Facts::default(),
    };
    facts.lines = text.lines().count() as u32;
    facts
}

fn regex(cell: &'static OnceLock<Option<Regex>>, pattern: &str) -> Option<&'static Regex> {
    cell.get_or_init(|| Regex::new(pattern).ok()).as_ref()
}

fn push_symbol(facts: &mut Facts, kind: SymKind, name: &str, line: u32, signature: &str) -> u32 {
    let parent = innermost(facts, line);
    facts.symbols.push(Symbol {
        kind: Some(kind),
        name: name.into(),
        parent,
        line,
        end_line: line,
        signature: facts::clip_space(signature, 160).into(),
        exported: true,
        ..Symbol::default()
    });
    facts.symbols.len() as u32 - 1
}

/// The innermost symbol whose line range contains `line`.
fn innermost(facts: &Facts, line: u32) -> Option<u32> {
    facts
        .symbols
        .iter()
        .rposition(|symbol| symbol.line <= line && line <= symbol.end_line)
        .map(|position| position as u32)
}

fn push_ref(facts: &mut Facts, kind: RefKind, name: &str, qualifier: Option<&str>, line: u32) {
    let scope = innermost(facts, line);
    let duplicate = facts.refs.iter().any(|reference| {
        reference.kind == kind
            && reference.scope == scope
            && reference.name == name
            && reference.qualifier.as_deref() == qualifier
    });
    if !duplicate && !name.is_empty() {
        facts.refs.push(Ref {
            kind,
            name: name.into(),
            qualifier: qualifier.map(Name::from),
            scope,
            line,
            arity: NO_ARITY,
            byte: crate::domain::facts::NO_BYTE,
        });
    }
}

/// Line (1-based) of a byte offset.
fn line_of(text: &str, offset: usize) -> u32 {
    text[..offset.min(text.len())].matches('\n').count() as u32 + 1
}

/// XAML: `x:Class` as the class (its code-behind `.xaml.cs` as a path reference), `x:Name`
/// elements, event handler attributes as calls, resource dictionary and image sources as path
/// references.
fn xaml(path: &str, text: &str) -> Facts {
    static CLASS: OnceLock<Option<Regex>> = OnceLock::new();
    static NAME: OnceLock<Option<Regex>> = OnceLock::new();
    static HANDLER: OnceLock<Option<Regex>> = OnceLock::new();
    static SOURCE: OnceLock<Option<Regex>> = OnceLock::new();
    let mut facts = Facts::default();
    let (Some(class), Some(name), Some(handler), Some(source)) = (
        regex(&CLASS, r#"x:Class="([\w.]+)""#),
        regex(&NAME, r#"\bx:Name="(\w+)""#),
        regex(
            &HANDLER,
            r#"\b(Click|Loaded|Unloaded|Checked|Unchecked|SelectionChanged|TextChanged|MouseDown|MouseUp|KeyDown|KeyUp|Closing|Closed|Tapped|ValueChanged|Toggled|Executed|CanExecute|Activated|Opened|PointerPressed|Drop|DragOver|GotFocus|LostFocus)="(\w+)""#,
        ),
        regex(
            &SOURCE,
            r#"\b(?:Source|ImageSource|Icon)="([\w./\-]+\.(?:xaml|png|jpg|jpeg|gif|ico|svg|bmp))""#,
        ),
    ) else {
        return facts;
    };
    let class_name = class
        .captures(text)
        .and_then(|found| found.get(1))
        .map(|found| {
            let full = found.as_str();
            (
                full.rsplit('.').next().unwrap_or(full).to_owned(),
                line_of(text, found.start()),
            )
        });
    if let Some((simple, line)) = &class_name {
        let id = push_symbol(&mut facts, SymKind::Class, simple, *line, simple);
        facts.symbols[id as usize].end_line = text.lines().count().max(1) as u32;
        let file = path.rsplit('/').next().unwrap_or(path);
        push_ref(
            &mut facts,
            RefKind::Path,
            &format!("{file}.cs"),
            None,
            *line,
        );
    }
    for found in name.captures_iter(text).filter_map(|found| found.get(1)) {
        push_symbol(
            &mut facts,
            SymKind::Var,
            found.as_str(),
            line_of(text, found.start()),
            found.as_str(),
        );
    }
    // Handlers live in the code-behind partial class; structural calls resolve by unique name.
    for found in handler.captures_iter(text).filter_map(|found| found.get(2)) {
        push_ref(
            &mut facts,
            RefKind::Call,
            found.as_str(),
            None,
            line_of(text, found.start()),
        );
    }
    for found in source.captures_iter(text).filter_map(|found| found.get(1)) {
        push_ref(
            &mut facts,
            RefKind::Path,
            found.as_str().trim_start_matches('/'),
            None,
            line_of(text, found.start()),
        );
    }
    facts
}

#[cfg(test)]
mod tests {
    use super::*;

    fn summary(facts: &Facts) -> (Vec<String>, Vec<String>) {
        let symbols = facts
            .symbols
            .iter()
            .map(|symbol| {
                let parent = symbol.parent.map_or("-".to_owned(), |p| {
                    facts.symbols[p as usize].name.to_string()
                });
                format!(
                    "{} {} {}-{} <{parent} f{}",
                    symbol.kind().id(),
                    symbol.name,
                    symbol.line,
                    symbol.end_line,
                    symbol.flags
                )
            })
            .collect();
        let refs = facts
            .refs
            .iter()
            .map(|reference| {
                let qualifier = reference
                    .qualifier
                    .as_deref()
                    .map_or(String::new(), |q| format!("{q}."));
                format!(
                    "{} {:?} {qualifier}{}",
                    reference.line, reference.kind, reference.name
                )
            })
            .collect();
        (symbols, refs)
    }

    #[test]
    fn xaml_handlers_and_paths() {
        let text = "<Window x:Class=\"Store.MainWindow\"\n        Loaded=\"OnLoaded\">\n  <Button x:Name=\"SaveButton\" Click=\"OnSave\"/>\n  <Image Source=\"Assets/logo.png\"/>\n</Window>\n";
        let (symbols, refs) = summary(&xaml("Views/MainWindow.xaml", text));
        assert_eq!(
            symbols,
            [
                "class MainWindow 1-5 <- f0",
                "var SaveButton 3-3 <MainWindow f0"
            ]
        );
        assert_eq!(
            refs,
            [
                "1 Path MainWindow.xaml.cs",
                "2 Call OnLoaded",
                "3 Call OnSave",
                "4 Path Assets/logo.png"
            ]
        );
    }
}
