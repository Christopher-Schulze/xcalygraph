//! C: non-`static` definitions exported, prototypes flagged as declarations, `main` entry,
//! `#include` paths as imports. The hooks serve C++ and Objective-C too.

use super::Pack;
use crate::domain::facts::{
    FLAG_DECLARATION, FLAG_ENTRY, FLAG_TEST, Facts, Import, MACRO_BODY_ARGUMENTS,
    MACRO_BODY_PARAMETER, MACRO_CALL_ARGUMENT, NO_ARITY, Ref, RefKind, SymKind,
};
use crate::domain::filetype::FileType;
use crate::domain::hash::{FastMap, FastSet};
use crate::extract::engine::{Definition, FileContext, Hooks, ImportExpansion};

#[cfg(feature = "lang-c")]
pub static PACK: Pack = Pack {
    suffixes: &[],
    file_type: FileType::C,
    language: |_| tree_sitter_c::LANGUAGE.into(),
    query: include_str!("../queries/c.scm"),
    hooks: Hooks {
        exported,
        signature_prefix,
        flags,
        expand_import: ImportExpansion::Text(include_import),
        builtin,
    },
};

/// Visible beyond the file unless declared `static`.
pub(super) fn exported(definition: &Definition) -> bool {
    let head = definition
        .text
        .split(['(', '{', '='])
        .next()
        .unwrap_or_default();
    !head.split_whitespace().any(|word| word == "static")
}

/// Macros keep `#define` in their signature.
pub(super) fn signature_prefix(kind: SymKind, text: &str) -> &'static str {
    if kind == SymKind::Macro && !text.starts_with('#') {
        "#define "
    } else {
        ""
    }
}

/// Whether a brace opens outside of parentheses: `int load(Row row = {});` only declares.
fn has_body(text: &str) -> bool {
    let bytes = text.as_bytes();
    let (mut depth, mut at) = (0_usize, 0);
    while let Some(&byte) = bytes.get(at) {
        match byte {
            b'(' | b'[' => depth += 1,
            b')' | b']' => depth = depth.saturating_sub(1),
            b'{' if depth == 0 => return true,
            b'"' | b'\'' => {
                // A number can hold a sign of its own: `1'000`.
                let digit = at > 0 && bytes[at - 1].is_ascii_alphanumeric();
                if byte == b'"' || !digit {
                    at += 1;
                    while bytes.get(at).is_some_and(|&inner| inner != byte) {
                        at += 1 + usize::from(bytes[at] == b'\\');
                    }
                }
            }
            _ => {}
        }
        at += 1;
    }
    false
}

/// Declarations without body, `main`, and test macros (GoogleTest `TEST`, `TEST_F`, `TEST_P`,
/// `TYPED_TEST`; Catch2 `TEST_CASE`, `SCENARIO`).
pub(super) fn flags(definition: &Definition, _context: &FileContext) -> u8 {
    let callable = matches!(definition.kind, SymKind::Fn | SymKind::Method);
    let body = has_body(definition.text);
    let mut flags = 0;
    // `extern int limit;` names a variable that another line defines.
    let elsewhere = definition.kind == SymKind::Var
        && definition.text.starts_with("extern ")
        && !definition.text.contains('=');
    if callable && !body || elsewhere {
        flags |= FLAG_DECLARATION;
    }
    if definition.kind == SymKind::Fn && definition.name == "main" && body {
        flags |= FLAG_ENTRY;
    }
    if callable
        && matches!(
            definition.name,
            "TEST"
                | "TEST_F"
                | "TEST_P"
                | "TYPED_TEST"
                | "TYPED_TEST_P"
                | "TEST_CASE"
                | "TEST_CASE_METHOD"
                | "SCENARIO"
        )
    {
        flags |= FLAG_TEST;
    }
    flags
}

/// `#include "a/b.h"` -> spec `a/b.h`; `#include <a/b.h>` -> spec `sys:a/b.h` (searched in include
/// directories only); Objective-C `#import` alike.
pub(in crate::extract) fn include_import(text: &str, line: u32, _reexport: bool) -> Vec<Import> {
    let text = text.trim();
    let spec = if let Some(module) = text.strip_prefix("@import") {
        if !module.starts_with(char::is_whitespace) {
            return Vec::new();
        }
        // `@import Kit;` stands for the header of the whole module, `@import Kit.Row;` for one.
        let path = module.trim_end_matches(';').trim().replace('.', "/");
        match path.contains('/') {
            true => format!("sys:{path}.h"),
            false => format!("sys:{path}/{path}.h"),
        }
    } else if let Some(system) = text.strip_prefix('<') {
        format!("sys:{}", system.trim_end_matches('>'))
    } else {
        text.trim_matches('"').to_owned()
    };
    if spec.is_empty() || spec == "sys:" {
        return Vec::new();
    }
    vec![Import {
        spec: spec.into(),
        line,
        ..Import::default()
    }]
}

/// C standard library functions and macros: references to them carry no project edge.
pub(super) fn builtin(name: &str) -> bool {
    matches!(
        name,
        "printf"
            | "fprintf"
            | "sprintf"
            | "snprintf"
            | "puts"
            | "malloc"
            | "calloc"
            | "realloc"
            | "free"
            | "memcpy"
            | "memset"
            | "memmove"
            | "memcmp"
            | "strlen"
            | "strcmp"
            | "strncmp"
            | "strcpy"
            | "strncpy"
            | "strcat"
            | "strdup"
            | "assert"
            | "exit"
            | "abort"
            | "fopen"
            | "fclose"
            | "fread"
            | "fwrite"
            | "getenv"
            | "secure_getenv"
            | "NULL"
            | "size_t"
            | "uint8_t"
            | "uint16_t"
            | "uint32_t"
            | "uint64_t"
            | "int8_t"
            | "int16_t"
            | "int32_t"
            | "int64_t"
            | "FILE"
            | "bool"
            | "true"
            | "false"
    )
}

/// Adds C++ `operator=` call references for simple assignment expressions on the engine
/// fallback path (the fast path emits the same candidates from its token walk).
#[cfg(feature = "lang-c")]
fn cpp_operator_scope(facts: &Facts, line: u32) -> Option<u32> {
    facts
        .symbols
        .iter()
        .enumerate()
        .filter(|(_, symbol)| {
            symbol.kind().is_callable()
                && symbol.line <= line
                && (symbol.end_line == 0 || line <= symbol.end_line)
        })
        .min_by_key(|(_, symbol)| (symbol.end_line.saturating_sub(symbol.line), symbol.line))
        .map(|(index, _)| index as u32)
}

#[cfg(feature = "lang-cpp")]
pub fn cpp_operator_references(source: &[u8], facts: &mut Facts) {
    let candidates = crate::extract::fast::c_passes::operator_assignment_candidates(source);
    for (byte, line, receiver, rvalue, _) in candidates {
        facts.refs.push(Ref {
            kind: RefKind::Call,
            name: "operator=".into(),
            qualifier: Some(receiver.into()),
            scope: cpp_operator_scope(facts, line),
            line,
            arity: if rvalue {
                crate::domain::facts::CXX_OPERATOR_RVALUE
            } else {
                crate::domain::facts::CXX_OPERATOR_LVALUE
            },
            byte: u32::try_from(byte).unwrap_or(crate::domain::facts::NO_BYTE),
        });
    }
    for (byte, line, receiver, operator) in
        crate::extract::fast::c_passes::operator_equality_candidates(source)
    {
        facts.refs.push(Ref {
            kind: RefKind::Call,
            name: operator.into(),
            qualifier: Some(receiver.into()),
            scope: cpp_operator_scope(facts, line),
            line,
            arity: NO_ARITY,
            byte: u32::try_from(byte).unwrap_or(crate::domain::facts::NO_BYTE),
        });
    }
    for (byte, line, receiver) in
        crate::extract::fast::c_passes::operator_subscript_candidates(source)
    {
        facts.refs.push(Ref {
            kind: RefKind::Call,
            name: "operator[]".into(),
            qualifier: Some(receiver.into()),
            scope: cpp_operator_scope(facts, line),
            line,
            arity: NO_ARITY,
            byte: u32::try_from(byte).unwrap_or(crate::domain::facts::NO_BYTE),
        });
    }
    cpp_member_initializer_references(source, facts);
    cpp_vexing_constructor_references(source, facts);
}

/// Most-vexing-parse local declarations (`Type name(value);`) are constructor calls.
#[cfg(feature = "lang-cpp")]
fn cpp_vexing_constructor_references(source: &[u8], facts: &mut Facts) {
    for (byte, line, qualifier, name) in
        crate::extract::fast::c_passes::vexing_constructor_candidates(source)
    {
        facts.refs.push(Ref {
            kind: RefKind::Call,
            name: name.into(),
            qualifier: qualifier.map(Into::into),
            scope: cpp_enclosing_definition(facts, line),
            line,
            arity: NO_ARITY,
            byte: u32::try_from(byte).unwrap_or(crate::domain::facts::NO_BYTE),
        });
    }
}

#[cfg(feature = "lang-cpp")]
fn cpp_enclosing_definition(facts: &Facts, line: u32) -> Option<u32> {
    facts
        .symbols
        .iter()
        .enumerate()
        .filter(|(_, symbol)| {
            symbol.kind().is_callable()
                && symbol.flags & FLAG_DECLARATION == 0
                && symbol.line <= line
                && (symbol.end_line == 0 || line <= symbol.end_line)
        })
        .min_by_key(|(_, symbol)| (symbol.end_line.saturating_sub(symbol.line), symbol.line))
        .map(|(index, _)| index as u32)
}

/// Constructor member-initializer `member(args)` constructs the field's class type.
#[cfg(feature = "lang-cpp")]
fn cpp_member_initializer_references(source: &[u8], facts: &mut Facts) {
    let non_value = crate::extract::fast::c_passes::non_value_declared_names(source);
    for (byte, line, member) in
        crate::extract::fast::c_passes::member_initializer_candidates(source)
    {
        if non_value.iter().any(|name| name == &member) {
            continue;
        }
        let Some(scope) = cpp_enclosing_callable(facts, line) else {
            continue;
        };
        let Some(owner) = cpp_constructor_owner(facts, scope) else {
            continue;
        };
        let Some(field_type) = facts
            .fields
            .iter()
            .find(|fields| fields.owner as usize == owner)
            .and_then(|fields| {
                fields
                    .names
                    .iter()
                    .position(|name| name.text() == Some(member.as_str()))
                    .and_then(|index| fields.types.get(index))
                    .map(String::as_str)
            })
        else {
            continue;
        };
        if field_type.contains('<') || field_type.starts_with("std::") {
            continue;
        }
        let (qualifier, name) = field_type
            .rsplit_once("::")
            .map_or((None, field_type), |(scope, name)| (Some(scope), name));
        if name.is_empty()
            || name.starts_with(|ch: char| ch.is_ascii_lowercase())
            || field_type.contains(['*', '&', '[', ']'])
        {
            continue;
        }
        facts.refs.push(Ref {
            kind: RefKind::Call,
            name: name.to_owned().into(),
            qualifier: qualifier.map(Into::into),
            scope: Some(scope as u32),
            line,
            arity: NO_ARITY,
            byte: u32::try_from(byte).unwrap_or(crate::domain::facts::NO_BYTE),
        });
    }
}

#[cfg(feature = "lang-cpp")]
fn cpp_enclosing_callable(facts: &Facts, line: u32) -> Option<usize> {
    facts
        .symbols
        .iter()
        .enumerate()
        .filter(|(_, symbol)| {
            symbol.kind().is_callable()
                && symbol.line <= line
                && (symbol.end_line == 0 || line <= symbol.end_line)
        })
        .min_by_key(|(_, symbol)| (symbol.end_line.saturating_sub(symbol.line), symbol.line))
        .map(|(index, _)| index)
}

#[cfg(feature = "lang-cpp")]
fn cpp_constructor_owner(facts: &Facts, scope: usize) -> Option<usize> {
    let symbol = facts.symbols.get(scope)?;
    if let Some(parent) = symbol.parent
        && facts
            .symbols
            .get(parent as usize)
            .is_some_and(|parent| parent.kind().is_type())
    {
        return Some(parent as usize);
    }
    let owner = symbol.owner.as_str();
    let wanted = owner.rsplit("::").next().unwrap_or(owner);
    if wanted.is_empty() {
        return None;
    }
    facts
        .symbols
        .iter()
        .position(|candidate| candidate.kind().is_type() && candidate.name.as_str() == wanted)
}

/// Identifiers in `#define` bodies as value references of their macro: macro bodies are
/// unparsed text, yet they call functions (`#define getaddr(S,n) getaddr_(S, n)`). References
/// that name nothing in the root resolve to nothing.
pub fn macro_references(source: &[u8], facts: &mut Facts) {
    let text = String::from_utf8_lossy(source);
    let lines: Vec<&str> = text.lines().collect();
    let mut active = Some(true);
    let mut conditionals: Vec<ConditionalFrame> = Vec::new();
    let mut defined: FastSet<String> = FastSet::default();
    // The first macro of each line.
    let mut macros: FastMap<u32, usize> = FastMap::default();
    for (at, symbol) in facts.symbols.iter().enumerate() {
        if symbol.kind() == SymKind::Macro {
            macros.entry(symbol.line).or_insert(at);
        }
    }
    let mut index = 0;
    while index < lines.len() {
        let start = index;
        let mut body = String::new();
        let trimmed = lines[index].trim_start();
        let is_define = trimmed
            .strip_prefix('#')
            .is_some_and(|rest| rest.trim_start().starts_with("define"));
        loop {
            body.push_str(lines[index].trim_end_matches('\\'));
            body.push(' ');
            let continued = lines[index].trim_end().ends_with('\\');
            index += 1;
            if !continued || index >= lines.len() {
                break;
            }
        }
        if let Some(rest) = body.trim_start().strip_prefix('#').map(str::trim_start) {
            let keyword_end = rest.find(char::is_whitespace).unwrap_or(rest.len());
            let keyword = &rest[..keyword_end];
            let argument = rest[keyword_end..].trim();
            match keyword {
                "if" | "ifdef" | "ifndef" => {
                    let parent = active;
                    let condition = if parent == Some(true) {
                        match keyword {
                            "if" => eval_c_condition(strip_c_comment(argument), &defined),
                            "ifdef" => {
                                let name = argument.split_whitespace().next().unwrap_or("");
                                Some(defined.contains(name))
                            }
                            "ifndef" => {
                                let name = argument.split_whitespace().next().unwrap_or("");
                                Some(!defined.contains(name))
                            }
                            _ => None,
                        }
                    } else {
                        parent.map(|_| false)
                    };
                    let (next, satisfied, unknown) = match condition {
                        Some(true) => (Some(true), true, false),
                        Some(false) => (Some(false), false, false),
                        None => (None, false, true),
                    };
                    conditionals.push(ConditionalFrame {
                        parent,
                        satisfied,
                        unknown,
                        active: next,
                    });
                    active = next;
                    continue;
                }
                "elif" => {
                    if let Some(frame) = conditionals.last_mut() {
                        let next = if frame.parent != Some(true) {
                            frame.parent.map(|_| false)
                        } else if frame.satisfied {
                            Some(false)
                        } else if frame.unknown {
                            None
                        } else {
                            match eval_c_condition(strip_c_comment(argument), &defined) {
                                Some(true) => {
                                    frame.satisfied = true;
                                    Some(true)
                                }
                                Some(false) => Some(false),
                                None => {
                                    frame.unknown = true;
                                    None
                                }
                            }
                        };
                        frame.active = next;
                        active = next;
                    }
                    continue;
                }
                "else" => {
                    if let Some(frame) = conditionals.last_mut() {
                        let next = if frame.parent != Some(true) {
                            frame.parent.map(|_| false)
                        } else if frame.satisfied {
                            Some(false)
                        } else if frame.unknown {
                            None
                        } else {
                            frame.satisfied = true;
                            Some(true)
                        };
                        frame.active = next;
                        active = next;
                    }
                    continue;
                }
                "endif" => {
                    if let Some(frame) = conditionals.pop() {
                        active = frame.parent;
                    }
                    continue;
                }
                "undef" => {
                    if active == Some(true) {
                        let name = argument.split_whitespace().next().unwrap_or("");
                        defined.remove(name);
                    }
                    continue;
                }
                _ => {}
            }
        }
        if !is_define {
            continue;
        }
        let number = start as u32 + 1;
        let Some(&scope) = macros.get(&number) else {
            continue;
        };
        let name = facts.symbols[scope].name;
        let expand_calls = active == Some(true);
        if expand_calls {
            defined.insert(name.to_string());
        }
        // Skip `#define NAME(params)`: identifiers after the parameter list are the body.
        let after_name = body.split_once(name.as_ref()).map_or("", |(_, rest)| rest);
        let (body, parameters) = match after_name.strip_prefix('(') {
            Some(rest) => rest
                .split_once(')')
                .map_or(("", ""), |(parameters, rest)| (rest, parameters)),
            None => (after_name, ""),
        };
        let parameters: Vec<&str> = parameters
            .split(',')
            .map(str::trim)
            .filter(|parameter| !parameter.is_empty())
            .collect();
        let mut seen: Vec<&str> = Vec::new();
        let mut calls_seen: Vec<&str> = Vec::new();
        let mut param_calls_seen: Vec<u8> = Vec::new();
        let bytes = body.as_bytes();
        let mut at = 0;
        while at < bytes.len() {
            let byte = bytes[at];
            if !(byte.is_ascii_alphabetic() || byte == b'_') {
                at += 1;
                continue;
            }
            let start = at;
            at += 1;
            while at < bytes.len() && (bytes[at].is_ascii_alphanumeric() || bytes[at] == b'_') {
                at += 1;
            }
            let word = &body[start..at];
            let mut next = at;
            while next < bytes.len() && bytes[next].is_ascii_whitespace() {
                next += 1;
            }
            let call_like = next < bytes.len() && bytes[next] == b'(';
            let valid = word != &*name && !builtin(word) && !is_c_keyword(word);
            if valid && !seen.contains(&word) {
                seen.push(word);
                facts.refs.push(Ref {
                    kind: RefKind::Value,
                    name: word.into(),
                    qualifier: None,
                    scope: u32::try_from(scope).ok(),
                    line: number,
                    arity: NO_ARITY,
                    byte: crate::domain::facts::NO_BYTE,
                });
            }
            if expand_calls && valid && call_like && !parameters.contains(&word) {
                if !calls_seen.contains(&word) {
                    calls_seen.push(word);
                    let arguments = if call_like {
                        encoded_body_arguments(body, next, &parameters)
                    } else {
                        None
                    };
                    facts.refs.push(Ref {
                        kind: RefKind::Call,
                        name: word.into(),
                        qualifier: arguments
                            .map(|arguments| format!("{MACRO_BODY_ARGUMENTS}{arguments}").into()),
                        scope: u32::try_from(scope).ok(),
                        line: number,
                        arity: NO_ARITY,
                        byte: crate::domain::facts::NO_BYTE,
                    });
                }
            } else if expand_calls
                && valid
                && call_like
                && let Some(position) = parameters.iter().position(|parameter| *parameter == word)
                && let Ok(position) = u8::try_from(position)
                && !param_calls_seen.contains(&position)
            {
                param_calls_seen.push(position);
                facts.refs.push(Ref {
                    kind: RefKind::Call,
                    name: word.into(),
                    qualifier: Some(MACRO_BODY_PARAMETER.into()),
                    scope: u32::try_from(scope).ok(),
                    line: number,
                    arity: position,
                    byte: crate::domain::facts::NO_BYTE,
                });
            }
        }
    }
    macro_call_argument_references(source, facts);
}

/// Bare identifier arguments passed to calls, retained for macro parameter substitution.
pub fn macro_call_argument_references(source: &[u8], facts: &mut Facts) {
    let known: FastSet<&str> = facts
        .symbols
        .iter()
        .filter(|symbol| {
            symbol.kind().is_type()
                || (symbol.kind().is_callable() && symbol.kind() != SymKind::Macro)
        })
        .map(|symbol| symbol.name.as_ref())
        .collect();
    let mut bindings: FastMap<&str, Vec<(u32, Option<u32>)>> = FastMap::default();
    for binding in &facts.bindings {
        let places = bindings.entry(binding.name.as_ref()).or_default();
        places.push((binding.line, binding.scope));
    }
    let mut refs = Vec::new();
    let mut last = None;
    for (call_byte, line, callee, args) in
        crate::extract::fast::c_passes::call_identifier_arguments(source)
    {
        if known.contains(callee.as_str()) {
            continue;
        }
        let scope = match last {
            Some((at, scope)) if at == line => scope,
            _ => cpp_operator_scope(facts, line),
        };
        last = Some((line, scope));
        for (position, arg) in args {
            let bound = bindings.get(arg.as_str()).is_some_and(|places| {
                places
                    .iter()
                    .any(|&(at, place)| at <= line && (place == scope || place.is_none()))
            });
            if bound {
                continue;
            }
            refs.push(Ref {
                kind: RefKind::Call,
                name: arg.into(),
                qualifier: Some(MACRO_CALL_ARGUMENT.into()),
                scope,
                line,
                arity: position,
                byte: call_byte,
            });
        }
    }
    facts.refs.extend(refs);
}

/// Payload for a direct macro-body call: comma-separated `position:value` entries for
/// single-identifier arguments; a macro parameter becomes `$index`.
fn encoded_body_arguments(body: &str, open: usize, parameters: &[&str]) -> Option<String> {
    let bytes = body.as_bytes();
    if bytes.get(open) != Some(&b'(') {
        return None;
    }
    let mut depth = 0i32;
    let mut close = None;
    for (index, byte) in bytes.iter().enumerate().skip(open) {
        match byte {
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 {
                    close = Some(index);
                    break;
                }
            }
            _ => {}
        }
    }
    let close = close?;
    let mut segments: Vec<&str> = Vec::new();
    let mut start = open + 1;
    let mut local_depth = 0i32;
    for (index, byte) in bytes.iter().enumerate().take(close).skip(open + 1) {
        match byte {
            b'(' | b'[' | b'{' => local_depth += 1,
            b')' | b']' | b'}' => local_depth -= 1,
            b',' if local_depth == 0 => {
                segments.push(&body[start..index]);
                start = index + 1;
            }
            _ => {}
        }
    }
    segments.push(&body[start..close]);
    let mut entries = Vec::new();
    for (position, segment) in segments.into_iter().enumerate() {
        let word = segment.trim();
        if word.is_empty()
            || !word
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
        {
            continue;
        }
        let position = u8::try_from(position).ok()?;
        let value = if let Some(index) = parameters.iter().position(|parameter| *parameter == word)
        {
            format!("${index}")
        } else {
            word.to_owned()
        };
        entries.push(format!("{position}:{value}"));
    }
    (!entries.is_empty()).then(|| entries.join(","))
}

#[derive(Clone, Copy)]
struct ConditionalFrame {
    parent: Option<bool>,
    satisfied: bool,
    unknown: bool,
    active: Option<bool>,
}

fn strip_c_comment(argument: &str) -> &str {
    let argument = argument.trim();
    let without_block = argument
        .find("/*")
        .map_or(argument, |start| argument[..start].trim_end());
    without_block
        .find("//")
        .map_or(without_block, |start| without_block[..start].trim_end())
}

fn eval_c_condition(expression: &str, defined: &FastSet<String>) -> Option<bool> {
    let expression = strip_outer_parens(expression.trim());
    if expression.is_empty() {
        return None;
    }
    if let Some(rest) = split_top_level(expression, "||") {
        let left = eval_c_condition(rest.0, defined);
        let right = eval_c_condition(rest.1, defined);
        return match (left, right) {
            (Some(true), _) | (_, Some(true)) => Some(true),
            (Some(false), Some(false)) => Some(false),
            _ => None,
        };
    }
    if let Some(rest) = split_top_level(expression, "&&") {
        let left = eval_c_condition(rest.0, defined);
        let right = eval_c_condition(rest.1, defined);
        return match (left, right) {
            (Some(false), _) | (_, Some(false)) => Some(false),
            (Some(true), Some(true)) => Some(true),
            _ => None,
        };
    }
    if let Some(rest) = expression.strip_prefix('!') {
        return eval_c_condition(rest, defined).map(|value| !value);
    }
    if expression == "1" {
        return Some(true);
    }
    if expression == "0" {
        return Some(false);
    }
    if let Some(rest) = expression.strip_prefix("defined") {
        let rest = rest.trim();
        let name = if let Some(inner) = rest.strip_prefix('(') {
            inner.strip_suffix(')').map(str::trim).unwrap_or("")
        } else {
            rest
        };
        if !name.is_empty() && name.chars().all(|ch| ch.is_alphanumeric() || ch == '_') {
            return Some(defined.contains(name));
        }
        return None;
    }
    if expression
        .chars()
        .all(|ch| ch.is_alphanumeric() || ch == '_')
    {
        return None;
    }
    None
}

fn strip_outer_parens(mut expression: &str) -> &str {
    loop {
        let trimmed = expression.trim();
        if !(trimmed.starts_with('(') && trimmed.ends_with(')')) {
            return trimmed;
        }
        let mut depth = 0i32;
        let mut wraps = true;
        for (index, byte) in trimmed.bytes().enumerate() {
            match byte {
                b'(' => depth += 1,
                b')' => {
                    depth -= 1;
                    if depth == 0 && index + 1 != trimmed.len() {
                        wraps = false;
                        break;
                    }
                }
                _ => {}
            }
        }
        if !wraps || depth != 0 {
            return trimmed;
        }
        expression = &trimmed[1..trimmed.len() - 1];
    }
}

fn split_top_level<'a>(expression: &'a str, operator: &str) -> Option<(&'a str, &'a str)> {
    let bytes = expression.as_bytes();
    let operator = operator.as_bytes();
    let mut depth = 0i32;
    let mut index = 0;
    while index + operator.len() <= bytes.len() {
        match bytes[index] {
            b'(' => depth += 1,
            b')' => depth -= 1,
            _ if depth == 0 && &bytes[index..index + operator.len()] == operator => {
                return Some((
                    expression[..index].trim(),
                    expression[index + operator.len()..].trim(),
                ));
            }
            _ => {}
        }
        index += 1;
    }
    None
}

fn is_c_keyword(word: &str) -> bool {
    matches!(
        word,
        "if" | "else"
            | "while"
            | "for"
            | "do"
            | "return"
            | "sizeof"
            | "int"
            | "char"
            | "long"
            | "short"
            | "unsigned"
            | "signed"
            | "void"
            | "const"
            | "static"
            | "struct"
            | "union"
            | "enum"
            | "typedef"
            | "double"
            | "float"
            | "break"
            | "continue"
            | "switch"
            | "case"
            | "default"
            | "goto"
            | "volatile"
            | "extern"
            | "inline"
    )
}

/// Macros the grammars cannot parse, rewritten in place with the same byte length so every line
/// and column stays valid: symbol export macros before a declaration (`class LEVELDB_EXPORT DB`,
/// `MYLIB_API int f();`) and Apple region markers (`NS_ASSUME_NONNULL_BEGIN`,
/// `CF_EXTERN_C_BEGIN`) become blanks, and `typedef NS_ENUM(Base, Name) {...}` becomes
/// `enum Name {...}` so its enumerators are definitions. `None` when nothing matched.
pub fn mask_platform_macros(source: &[u8]) -> Option<Vec<u8>> {
    const REGIONS: [&[u8]; 8] = [
        b"NS_ASSUME_NONNULL_BEGIN",
        b"NS_ASSUME_NONNULL_END",
        b"CF_ASSUME_NONNULL_BEGIN",
        b"CF_ASSUME_NONNULL_END",
        b"CF_EXTERN_C_BEGIN",
        b"CF_EXTERN_C_END",
        b"CF_IMPLICIT_BRIDGING_ENABLED",
        b"CF_IMPLICIT_BRIDGING_DISABLED",
    ];
    const ENUMS: [&[u8]; 7] = [
        b"NS_ENUM",
        b"NS_OPTIONS",
        b"NS_CLOSED_ENUM",
        b"NS_ERROR_ENUM",
        b"CF_ENUM",
        b"CF_OPTIONS",
        b"CF_CLOSED_ENUM",
    ];
    let exports = export_macros(source);
    let annotations = annotation_macros(source);
    let macro_comments = macro_definition_comment_spans(source);
    if exports.is_empty()
        && annotations.is_empty()
        && macro_comments.is_empty()
        && !REGIONS
            .iter()
            .chain(ENUMS.iter())
            .any(|word| memchr_word(source, word, 0).is_some())
    {
        return None;
    }
    let mut out = source.to_vec();
    for &(start, end) in exports.iter().chain(&annotations).chain(&macro_comments) {
        for byte in &mut out[start..end] {
            if *byte != b'\n' {
                *byte = b' ';
            }
        }
    }
    // The macro goes on behind each line of a comment in it.
    for (start, end) in macro_comments {
        for at in start + 1..end {
            if source[at] == b'\n' {
                let carried = at > start + 1 && source[at - 1] == b'\r';
                out[at - 1 - usize::from(carried)] = b'\\';
                if carried {
                    out[at - 1] = b'\r';
                }
            }
        }
    }
    for word in REGIONS {
        let mut from = 0;
        while let Some(start) = memchr_word(&out, word, from) {
            out[start..start + word.len()].fill(b' ');
            from = start + word.len();
        }
    }
    for word in ENUMS {
        let mut from = 0;
        while let Some(start) = memchr_word(&out, word, from) {
            from = start + word.len();
            let Some(open) = out[from..]
                .iter()
                .position(|&b| !b.is_ascii_whitespace())
                .map(|offset| from + offset)
                .filter(|&open| out[open] == b'(')
            else {
                continue;
            };
            let Some(close) = out[open..]
                .iter()
                .position(|&b| b == b')' || b == b'\n')
                .map(|offset| open + offset)
                .filter(|&close| out[close] == b')')
            else {
                continue;
            };
            // The name is the last argument: `NS_ENUM(NSUInteger, Mode)`.
            let comma = out[open..close].iter().rposition(|&b| b == b',');
            let name_start = comma.map_or(open + 1, |offset| open + offset + 1);
            out[start..name_start].fill(b' ');
            out[start..start + 4].copy_from_slice(b"enum");
            out[close] = b' ';
            // A preceding `typedef` would leave a declaration without declarator.
            let before = &out[..start];
            let trimmed = before.len()
                - before
                    .iter()
                    .rev()
                    .take_while(|b| b.is_ascii_whitespace())
                    .count();
            if out[..trimmed].ends_with(b"typedef")
                && (trimmed == 7 || !is_word_byte(out[trimmed - 8]))
            {
                out[trimmed - 7..trimmed].fill(b' ');
            }
        }
    }
    Some(out)
}

/// Block comments inside `#define` logical lines; apostrophes in them derail the C grammar's
/// preprocessor-argument parsing, so they are blanked at equal length.
fn macro_definition_comment_spans(source: &[u8]) -> Vec<(usize, usize)> {
    let mut spans = Vec::new();
    let mut line_start = 0usize;
    let mut in_macro = false;
    let mut macro_start = 0usize;
    let mut macro_end = 0usize;
    while line_start <= source.len() {
        let line_end = source[line_start..]
            .iter()
            .position(|&byte| byte == b'\n')
            .map_or(source.len(), |offset| line_start + offset + 1);
        let line = &source[line_start..line_end];
        let trimmed = line
            .iter()
            .skip_while(|byte| byte.is_ascii_whitespace())
            .copied()
            .collect::<Vec<_>>();
        let is_define = trimmed.first() == Some(&b'#') && {
            let rest = trimmed
                .get(1..)
                .unwrap_or_default()
                .iter()
                .skip_while(|byte| byte.is_ascii_whitespace())
                .copied()
                .collect::<Vec<_>>();
            rest.starts_with(b"define")
                && rest
                    .get(6)
                    .is_none_or(|byte| !(byte.is_ascii_alphanumeric() || *byte == b'_'))
        };
        if !in_macro && is_define {
            in_macro = true;
            macro_start = line_start;
        }
        if in_macro {
            macro_end = line_end;
        }
        let continued = line
            .iter()
            .rev()
            .find(|byte| !byte.is_ascii_whitespace() && **byte != b'\n')
            == Some(&b'\\');
        if in_macro && !continued {
            let mut block = macro_start;
            while block < macro_end {
                let Some(open) = source[block..macro_end]
                    .windows(2)
                    .position(|window| window == b"/*")
                    .map(|offset| block + offset)
                else {
                    break;
                };
                let Some(close) = source[open + 2..macro_end]
                    .windows(2)
                    .position(|window| window == b"*/")
                    .map(|offset| open + 2 + offset + 2)
                else {
                    break;
                };
                // Preserve a final comment as a token. Blanks alone after an empty
                // macro can make the grammar consume the next directive as its body.
                // Hide comment text from the macro reference scanner in both cases.
                if source[close..macro_end].trim_ascii().is_empty() {
                    spans.push((open + 2, close - 2));
                } else {
                    spans.push((open, close));
                }
                block = close;
            }
            in_macro = false;
        }
        if line_end >= source.len() {
            break;
        }
        line_start = line_end;
    }
    spans
}

/// Spans of symbol export macros (`FOO_EXPORT`, `FOO_API`, `FOO_DLL`, `FOO_PUBLIC`, ...): an
/// upper-case word with such a suffix followed on the same line by another word, outside
/// preprocessor lines.
fn export_macros(source: &[u8]) -> Vec<(usize, usize)> {
    const SUFFIXES: [&[u8]; 7] = [
        b"EXPORT",
        b"_API",
        b"_DLL",
        b"_DECL",
        b"_PUBLIC",
        b"_VISIBLE",
        b"_IMPORT",
    ];
    let mut spans = Vec::new();
    let mut position = 0;
    let mut line_start = true;
    let mut preprocessor = false;
    while position < source.len() {
        let byte = source[position];
        if byte == b'\n' {
            line_start = true;
            preprocessor = false;
            position += 1;
            continue;
        }
        if line_start && !byte.is_ascii_whitespace() {
            preprocessor = byte == b'#';
            line_start = false;
        }
        if !is_word_byte(byte) || (position > 0 && is_word_byte(source[position - 1])) {
            position += 1;
            continue;
        }
        let end = position
            + source[position..]
                .iter()
                .take_while(|&&b| is_word_byte(b))
                .count();
        let word = &source[position..end];
        let macro_like = word.len() > 4
            && word[0].is_ascii_uppercase()
            && word
                .iter()
                .all(|&b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
            && SUFFIXES.iter().any(|suffix| word.ends_with(suffix));
        if macro_like && !preprocessor {
            let next = source[end..]
                .iter()
                .position(|&b| b != b' ' && b != b'\t')
                .map(|offset| end + offset);
            if next.is_some_and(|next| next > end && is_word_byte(source[next])) {
                spans.push((position, end));
            }
        }
        position = end;
    }
    spans
}

/// Spans of C++ thread-safety annotation macros after declarations (`GUARDED_BY(mu)`,
/// `EXCLUSIVE_LOCKS_REQUIRED(mu)`, `LOCKS_EXCLUDED(mu)`, `*_FUNCTION`, `*_ANALYSIS`): the
/// grammar cannot parse an attribute macro between a declarator and `;`, `{` or `=`.
fn annotation_macros(source: &[u8]) -> Vec<(usize, usize)> {
    const SUFFIXES: [&[u8]; 8] = [
        b"_BY",
        b"_REQUIRED",
        b"_EXCLUDED",
        b"_FUNCTION",
        b"_ANALYSIS",
        b"_CAPABILITY",
        b"_ANNOTATION",
        b"LOCKABLE",
    ];
    let mut spans = Vec::new();
    let mut position = 0;
    let mut line_start = true;
    let mut preprocessor = false;
    while position < source.len() {
        let byte = source[position];
        if byte == b'\n' {
            line_start = true;
            preprocessor = false;
            position += 1;
            continue;
        }
        if line_start && !byte.is_ascii_whitespace() {
            preprocessor = byte == b'#';
            line_start = false;
        }
        if !is_word_byte(byte) || (position > 0 && is_word_byte(source[position - 1])) {
            position += 1;
            continue;
        }
        let end = position
            + source[position..]
                .iter()
                .take_while(|&&b| is_word_byte(b))
                .count();
        let word = &source[position..end];
        let annotation_like = word.len() >= 3
            && word
                .iter()
                .all(|&b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
            && SUFFIXES.iter().any(|suffix| word.ends_with(suffix));
        // At the start of a line stands a definition: `DEFINE_METHOD_FUNCTION(EVP_MD, EVP_md5) {`.
        let opens_line = position == 0 || source[position - 1] == b'\n';
        if annotation_like && !preprocessor && !opens_line {
            let previous = source[..position]
                .iter()
                .rposition(|&b| !b.is_ascii_whitespace());
            let previous_ok = previous.is_some_and(|previous| {
                is_word_byte(source[previous])
                    || source[previous] == b')'
                    || source[previous] == b']'
            });
            let open = source[end..]
                .iter()
                .position(|&b| !b.is_ascii_whitespace())
                .map(|offset| end + offset);
            let mut close = None;
            if let Some(open) = open.filter(|&open| source[open] == b'(') {
                let mut depth = 0i32;
                for (index, &current) in source[open..].iter().enumerate() {
                    if current == b'(' {
                        depth += 1;
                    } else if current == b')' {
                        depth -= 1;
                        if depth == 0 {
                            close = Some(open + index);
                            break;
                        }
                    }
                }
            }
            let after = close.and_then(|close| {
                source[close + 1..]
                    .iter()
                    .position(|&b| !b.is_ascii_whitespace())
                    .map(|offset| source[close + 1 + offset])
            });
            let after_ok = close.is_some()
                && after.is_some_and(|after| matches!(after, b';' | b'{' | b'=' | b',' | b':'));
            let next = source[end..]
                .iter()
                .find(|&&b| !b.is_ascii_whitespace())
                .copied();
            let standalone = close.is_none()
                && (word.ends_with(b"_ANALYSIS") || word.ends_with(b"LOCKABLE"))
                && next
                    .is_some_and(|next| is_word_byte(next) || matches!(next, b';' | b'{' | b'='));
            if previous_ok && after_ok {
                spans.push((position, close.map_or(end, |close| close + 1)));
            } else if previous_ok && standalone {
                spans.push((position, end));
            }
        }
        position = end;
    }
    spans
}

fn is_word_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

/// First whole-word occurrence of `word` at or after `from`.
fn memchr_word(haystack: &[u8], word: &[u8], from: usize) -> Option<usize> {
    let mut position = from;
    while position + word.len() <= haystack.len() {
        let offset = haystack[position..]
            .windows(word.len())
            .position(|window| window == word)?;
        let start = position + offset;
        let end = start + word.len();
        let before = start == 0 || !is_word_byte(haystack[start - 1]);
        let after = end == haystack.len() || !is_word_byte(haystack[end]);
        if before && after {
            return Some(start);
        }
        position = start + 1;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn includes_distinguish_quoted_and_system_paths() {
        let spec = |text: &str| {
            include_import(text, 1, false)
                .into_iter()
                .map(|import| import.spec)
                .collect::<Vec<_>>()
        };
        assert_eq!(spec("\"store/db.h\""), ["store/db.h"]);
        assert_eq!(spec("<stdio.h>"), ["sys:stdio.h"]);
        assert!(
            spec("MACRO_PATH")
                .first()
                .is_some_and(|value| value == "MACRO_PATH")
        );
    }

    #[test]
    fn platform_macros_are_masked_with_the_same_length() {
        let source = b"NS_ASSUME_NONNULL_BEGIN\ntypedef NS_ENUM(NSUInteger, Mode) {\n    ModeNone,\n};\n@interface Foo : NSObject\n@end\nNS_ASSUME_NONNULL_END\n";
        let masked = mask_platform_macros(source).unwrap_or_default();
        assert_eq!(masked.len(), source.len());
        let text = String::from_utf8(masked).unwrap_or_default();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines[0].trim(), "");
        assert_eq!(
            lines[1].split_whitespace().collect::<Vec<_>>(),
            ["enum", "Mode", "{"]
        );
        assert_eq!(lines[4], "@interface Foo : NSObject");
        assert_eq!(lines[6].trim(), "");
        assert!(mask_platform_macros(b"@interface Foo : NSObject\n@end\n").is_none());
        // Whole words only: a longer identifier stays untouched.
        assert!(mask_platform_macros(b"int MY_NS_ENUM_COUNT = 1;\n").is_none());
    }

    #[test]
    fn annotation_macros_after_declarators_are_blanked() {
        let source = b"class SCOPED_LOCKABLE A {\n    int x GUARDED_BY(mu);\n    void f() EXCLUSIVE_LOCKS_REQUIRED(mu);\n    int y = 0;\n};\nclass LOCKABLE B {};\n";
        let masked =
            String::from_utf8(mask_platform_macros(source).unwrap_or_default()).unwrap_or_default();
        let lines: Vec<&str> = masked.lines().collect();
        assert_eq!(
            lines[0].split_whitespace().collect::<Vec<_>>(),
            ["class", "A", "{"]
        );
        assert_eq!(
            lines[1].split_whitespace().collect::<Vec<_>>(),
            ["int", "x", ";"]
        );
        assert_eq!(
            lines[2].split_whitespace().collect::<Vec<_>>(),
            ["void", "f()", ";"]
        );
        assert_eq!(lines[3].trim(), "int y = 0;");
        assert_eq!(
            lines[5].split_whitespace().collect::<Vec<_>>(),
            ["class", "B", "{};"]
        );
        assert_eq!(masked.len(), source.len());
    }

    #[test]
    fn export_macros_before_declarations_are_blanked() {
        let source = b"#define LEVELDB_EXPORT __declspec(dllexport)\nclass LEVELDB_EXPORT DB {\n};\nMYLIB_API int count();\n#ifdef MYLIB_API\nint x = MAX_EXPORT;\n";
        let masked =
            String::from_utf8(mask_platform_macros(source).unwrap_or_default()).unwrap_or_default();
        let lines: Vec<&str> = masked.lines().collect();
        // Preprocessor lines and macros used as values stay.
        assert_eq!(lines[0], "#define LEVELDB_EXPORT __declspec(dllexport)");
        assert_eq!(
            lines[1].split_whitespace().collect::<Vec<_>>(),
            ["class", "DB", "{"]
        );
        assert_eq!(
            lines[3].split_whitespace().collect::<Vec<_>>(),
            ["int", "count();"]
        );
        assert_eq!(lines[4], "#ifdef MYLIB_API");
        assert_eq!(lines[5], "int x = MAX_EXPORT;");
        assert_eq!(masked.len(), source.len());
    }
}
