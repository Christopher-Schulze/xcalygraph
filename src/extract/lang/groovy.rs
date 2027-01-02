//! Groovy (`.groovy`, `.gradle`): public unless `private`, JUnit tests and Spock specifications
//! (`*Spec`), `main` and scripts as entrypoints; imports and annotations as in Java.

use super::Pack;
use super::header;
use super::java::{jvm_flags, jvm_import};
use crate::domain::facts::{Binding, Facts};
use crate::domain::filetype::FileType;
use crate::domain::name::Name;
use crate::extract::engine::{Definition, FileContext, Hooks, ImportExpansion};

#[cfg(grammar_patched_groovy)]
fn language(_path: &str) -> tree_sitter::Language {
    crate::extract::grammars::groovy()
}

#[cfg(not(grammar_patched_groovy))]
fn language(_path: &str) -> tree_sitter::Language {
    tree_sitter_groovy::LANGUAGE.into()
}

pub static PACK: Pack = Pack {
    suffixes: &[],
    file_type: FileType::Groovy,
    language,
    query: include_str!("../queries/groovy.scm"),
    hooks: Hooks {
        exported,
        signature_prefix: |_, _| "",
        flags,
        expand_import: ImportExpansion::Text(jvm_import),
        builtin,
    },
};

fn exported(definition: &Definition) -> bool {
    !header(definition)
        .split_whitespace()
        .any(|word| word == "private")
}

fn flags(definition: &Definition, context: &FileContext) -> u8 {
    jvm_flags(definition, context, FileType::Groovy, &["Spec"], false)
}

/// `java.lang`, `groovy.lang` and GDK names visible without import.
fn builtin(name: &str) -> bool {
    matches!(
        name,
        "String"
            | "Object"
            | "Integer"
            | "Long"
            | "Double"
            | "Boolean"
            | "Map"
            | "List"
            | "Closure"
            | "GString"
            | "System"
            | "Math"
            | "Exception"
            | "RuntimeException"
            | "IllegalArgumentException"
            | "IllegalStateException"
            | "def"
            | "var"
            | "println"
            | "print"
            | "Override"
    )
}

/// Groovy `def`/`var` locals: the grammar omits the `type` field of untyped declarations,
/// so query bindings miss them. Record the constructed type of `new Type(...)` and, in
/// Spock specifications, the mocked type of `Mock(Type)`/`Spy(Type)`/`Stub(Type)`.
pub fn bindings(source: &[u8], facts: &mut Facts) {
    let spock = facts
        .imports
        .iter()
        .any(|import| import.spec.starts_with("spock.lang"));
    let text = String::from_utf8_lossy(source);
    let mut found = Vec::new();
    for (index, line) in text.lines().enumerate() {
        let number = index as u32 + 1;
        let code = strip_line_comment(line).trim();
        let mut words = code.split_whitespace();
        if !matches!(words.next(), Some("def" | "var")) {
            continue;
        }
        let Some(rest) = code
            .split_once(char::is_whitespace)
            .map(|(_, rest)| rest.trim_start())
        else {
            continue;
        };
        let Some((name, value)) = rest.split_once('=') else {
            continue;
        };
        let name = name.trim();
        let value = value.trim();
        let type_name = if let Some(rest) = value.strip_prefix("new ") {
            rest.split(|ch: char| ch == '(' || ch.is_whitespace())
                .next()
                .filter(|name| is_type_name(name))
        } else if spock
            && let Some((callee, argument)) = value.split_once('(')
            && matches!(callee.trim(), "Mock" | "Spy" | "Stub")
        {
            let argument = argument.split(')').next().unwrap_or_default().trim();
            is_type_name(argument).then_some(argument)
        } else {
            None
        };
        let Some(type_name) = type_name else {
            continue;
        };
        if !is_type_name(name) {
            continue;
        }
        let scope = facts
            .symbols
            .iter()
            .enumerate()
            .filter(|(_, symbol)| symbol.line <= number && number <= symbol.end_line)
            .max_by_key(|(_, symbol)| symbol.line)
            .map(|(position, _)| position as u32);
        found.push(Binding {
            scope,
            name: Name::from(name),
            type_name: type_name.into(),
            line: number,
            visibility: None,
            value_byte: crate::domain::facts::NO_BYTE,
            declared: true,
        });
    }
    facts.bindings.extend(found);
}

fn is_type_name(text: &str) -> bool {
    !text.is_empty()
        && text
            .chars()
            .all(|ch| ch.is_alphanumeric() || matches!(ch, '_' | '.' | '$'))
}

/// Groovy ends statements at line breaks, the grammar expects `;`: appends one to every line
/// that completes a statement, keeping all line numbers. A line continues (no `;`) when it ends
/// with an operator, comma or opening bracket, when the next code line starts with an operator,
/// `.`, `{` or a closing bracket, inside triple-quoted strings and block comments, and after
/// annotation-only lines.
pub fn terminate_statements(source: &[u8]) -> Vec<u8> {
    let text = String::from_utf8_lossy(source);
    let lines: Vec<&str> = text.split('\n').collect();
    let mut out = String::with_capacity(source.len() + lines.len());
    let mut in_block = false;
    for (index, line) in lines.iter().enumerate() {
        out.push_str(line);
        let opens = line.matches("\"\"\"").count() + line.matches("'''").count();
        let code = strip_line_comment(line).trim_end();
        let was_block = in_block;
        if code.contains("/*") && !code.contains("*/") {
            in_block = true;
        } else if in_block && code.contains("*/") {
            in_block = false;
        }
        let next = lines[index + 1..]
            .iter()
            .map(|next| next.trim())
            .find(|next| !next.is_empty() && !next.starts_with("//"))
            .unwrap_or("}");
        let completes = code.chars().next_back().is_some_and(|last| {
            last.is_alphanumeric() || matches!(last, '_' | ')' | ']' | '"' | '\'' | '}')
        });
        let continues = next.starts_with([
            '.', '?', '&', '|', '+', '-', '*', '/', ':', '{', ')', ']', '=', '<', '>',
        ]) || next.starts_with("as ");
        let annotation = code.trim_start().starts_with('@') && !code.contains(' ');
        if completes
            && !continues
            && !annotation
            && !was_block
            && !in_block
            && opens % 2 == 0
            && !code.ends_with('}')
        {
            out.push(';');
        }
        if index + 1 < lines.len() {
            out.push('\n');
        }
    }
    out.into_bytes()
}

/// A line without its `//` comment (not inside a string literal).
fn strip_line_comment(line: &str) -> &str {
    let mut quote: Option<char> = None;
    let mut previous = ' ';
    for (index, ch) in line.char_indices() {
        match quote {
            Some(open) if ch == open && previous != '\\' => quote = None,
            Some(_) => {}
            None if ch == '"' || ch == '\'' => quote = Some(ch),
            None if ch == '/' && previous == '/' => return &line[..index - 1],
            None => {}
        }
        previous = ch;
    }
    line
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn statements_end_at_line_breaks_unless_continued() {
        let source = "@Field\nprivate final Formatter formatter\nGreeter(Formatter f) {\n  this.f = f\n  def x = a\n    .b()\n  call(1,\n    2)\n}\n";
        let want = "@Field\nprivate final Formatter formatter;\nGreeter(Formatter f) {\n  this.f = f;\n  def x = a\n    .b();\n  call(1,\n    2);\n}\n";
        assert_eq!(
            String::from_utf8_lossy(&terminate_statements(source.as_bytes())),
            want
        );
    }
}
