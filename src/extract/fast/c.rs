//! C fast extractor (TASK 243): a token skim over [`super::lexer`] that produces the same
//! `Parsed` as the tree-sitter engine (`queries/c.scm` plus engine assembly and the C pack
//! hooks), or bails so the engine runs unchanged. Coverage: file-scope and local
//! declarations (including multi-declarator forms), function definitions and prototypes
//! with named parameters, struct/union/enum specifiers with fields and enumerators,
//! typedefs, macros, `#include` imports, doc comments, and the value/call/type/reference
//! slots of `c.scm` walked token-wise through bodies and expressions. Anything the skim
//! cannot mirror with certainty bails to the engine; the differential oracle in the tests
//! below proves identity over fixtures and the lua corpus, never by dispatching a partial
//! skim.

use super::lexer::{Lexer, Tok, Token};
use crate::domain::facts;
use crate::domain::facts::{
    Binding, Coverage, EnvAccess, EnvRead, Facts, FieldName, Fields, Import, NO_ARITY, NO_BYTE,
    Ref, RefKind, SymKind, Symbol,
};
use crate::extract::engine::{self, Definition, FileContext, Hooks, ImportExpansion, Parsed};

/// More facts than any written file has.
const MAX_MATCHES: usize = 1 << 20;

/// One definition candidate, mirroring the engine's assembled `RawDef` fields the skim needs.
struct RawDef {
    name: String,
    owner: String,
    kind: SymKind,
    start: usize,
    end: usize,
    name_start: usize,
    body_brace: Option<usize>,
    doc: String,
}

/// One declaration binding candidate: `@binding` patterns bind the declarator name with
/// the declared type at the declaration's start position.
struct RawDeclBinding {
    position: usize,
    name: String,
    type_name: String,
    line: u32,
}

/// One `@field` capture candidate: the owning field declaration's start, name, declared type.
struct RawField {
    position: usize,
    name: String,
    type_name: String,
}

/// One `@env` capture candidate: the string literal text, the call's byte and line.
struct RawEnv {
    text: String,
    byte: usize,
    line: u32,
}

/// How an initializer walk ended: at the declaration's `;`, at a declarator-separating
/// `,`, or at the caller's limit (a for-header segment).
#[derive(Clone, Copy, PartialEq, Eq)]
enum InitEnd {
    Semi,
    Comma,
    Limit,
}

/// `Skim::declarator`'s return: the name token, whether a parameter suffix was seen,
/// the outer pointer-star count, whether the core was parenthesized, whether an array
/// suffix was seen, parameter bindings, and the index after the declarator.
type DeclaratorParts = (
    Option<usize>,
    bool,
    u32,
    bool,
    bool,
    Vec<RawDeclBinding>,
    usize,
    String,
);

/// One declarator record of `declaration`: name token, kind, bind flag, body brace,
/// `auto` binding override, qualified-declarator owner.
type DeclRecord = (
    usize,
    Option<SymKind>,
    bool,
    Option<usize>,
    Option<String>,
    String,
);

/// `Skim::scan_type_chain`'s return: last segment token, index after the type,
/// qualifier text, and the angle range when templated.
type TypeChain = (usize, usize, Option<String>, Option<(usize, usize)>);

/// One reference candidate before assembly folding and filtering.
struct RawRef {
    kind: RefKind,
    name: String,
    qualifier: Option<String>,
    byte: usize,
    line: u32,
    arity: u8,
}

/// Simple receiver of a C++ assignment (`name = rhs`, `obj.field = rhs`, `ptr->field = rhs`,
/// `*ptr = rhs`), rejecting compound/equality operators and pointer-like right-hand sides.
#[cfg(feature = "lang-cpp")]
fn simple_assignment_lhs(
    tokens: &[Token],
    text: &str,
    index: usize,
) -> Option<(usize, u32, String, bool, bool)> {
    let token = tokens.get(index)?;
    if token.kind != Tok::Punct || token_text(text, token) != "=" {
        return None;
    }
    let bytes = text.as_bytes();
    let start_byte = token.start as usize;
    let end_byte = token.end as usize;
    if start_byte > 0
        && matches!(
            bytes[start_byte - 1],
            b'=' | b'!' | b'<' | b'>' | b'+' | b'-' | b'*' | b'/' | b'%' | b'&' | b'|' | b'^'
        )
    {
        return None;
    }
    if bytes.get(end_byte) == Some(&b'=') {
        return None;
    }
    let prev_sig = |index: usize| {
        let mut pos = index;
        while pos > 0 {
            pos -= 1;
            if !matches!(tokens[pos].kind, Tok::LineComment | Tok::BlockComment) {
                return Some(pos);
            }
        }
        None
    };
    let left = prev_sig(index)?;
    let left_token = tokens.get(left)?;
    if left_token.kind != Tok::Word
        || left_token.line != token.line
        || is_keywordish(token_text(text, left_token))
        || token_text(text, left_token) == "operator"
    {
        return None;
    }
    let mut start = left;
    let mut qualifier = token_text(text, left_token).to_owned();
    let mut deref = false;
    while let Some(separator) = prev_sig(start) {
        let separator_text = token_text(text, &tokens[separator]);
        if tokens[separator].kind == Tok::Punct && separator_text == "." {
            let word = prev_sig(separator)?;
            if tokens[word].kind != Tok::Word || is_keywordish(token_text(text, &tokens[word])) {
                return None;
            }
            qualifier = format!("{}.{}", token_text(text, &tokens[word]), qualifier);
            start = word;
            continue;
        }
        if tokens[separator].kind == Tok::Punct && separator_text == ">" {
            let dash = prev_sig(separator)?;
            if tokens[dash].kind != Tok::Punct || token_text(text, &tokens[dash]) != "-" {
                break;
            }
            let word = prev_sig(dash)?;
            if tokens[word].kind != Tok::Word || is_keywordish(token_text(text, &tokens[word])) {
                return None;
            }
            qualifier = format!("{}->{}", token_text(text, &tokens[word]), qualifier);
            start = word;
            continue;
        }
        if tokens[separator].kind == Tok::Punct && separator_text == "]" {
            return None;
        }
        if tokens[separator].kind == Tok::Punct && separator_text == "*" {
            let unary = prev_sig(separator).is_none_or(|before| {
                let before_token = &tokens[before];
                let before_text = token_text(text, before_token);
                if before_token.kind == Tok::Punct {
                    !matches!(before_text, ")" | "]" | "}")
                } else {
                    before_token.kind != Tok::Word || is_keywordish(before_text)
                }
            });
            if unary {
                start = separator;
                deref = true;
                continue;
            }
            return None;
        }
        break;
    }
    if let Some(before) = prev_sig(start) {
        if tokens[before].kind == Tok::Word {
            let before_word = token_text(text, &tokens[before]);
            if !is_keywordish(before_word)
                || is_type_keyword(before_word)
                || is_qualifier_or_storage(before_word)
            {
                return None;
            }
        }
        let before_text = token_text(text, &tokens[before]);
        if tokens[before].kind == Tok::Punct && matches!(before_text, "." | "-" | "&" | "]") {
            return None;
        }
        if tokens[before].kind == Tok::Punct && before_text == ">" {
            let arrow = prev_sig(before).is_some_and(|dash| {
                tokens[dash].kind == Tok::Punct && token_text(text, &tokens[dash]) == "-"
            });
            if arrow {
                return None;
            }
        }
    }
    let mut rhs = index + 1;
    while rhs < tokens.len() && matches!(tokens[rhs].kind, Tok::LineComment | Tok::BlockComment) {
        rhs += 1;
    }
    let rhs_token = tokens.get(rhs)?;
    if rhs_token.kind == Tok::Word
        && matches!(
            token_text(text, rhs_token),
            "new"
                | "nullptr"
                | "NULL"
                | "reinterpret_cast"
                | "static_cast"
                | "const_cast"
                | "dynamic_cast"
        )
    {
        return None;
    }
    if rhs_token.kind == Tok::Punct && token_text(text, rhs_token) == "&" {
        return None;
    }
    let mut rvalue = matches!(
        rhs_token.kind,
        Tok::Number | Tok::Str | Tok::Rune | Tok::RawStr
    ) || (rhs_token.kind == Tok::Word
        && matches!(token_text(text, rhs_token), "true" | "false"));
    let mut depth = 0i32;
    let mut scan = rhs;
    while scan < tokens.len() {
        if matches!(tokens[scan].kind, Tok::LineComment | Tok::BlockComment) {
            scan += 1;
            continue;
        }
        let current = token_text(text, &tokens[scan]);
        if tokens[scan].kind == Tok::Punct {
            if matches!(current, "(" | "[" | "{") {
                depth += 1;
                if depth == 1 && current == "(" {
                    rvalue = true;
                }
            } else if matches!(current, ")" | "]" | "}") {
                if depth == 0 {
                    break;
                }
                depth -= 1;
            } else if depth == 0 && matches!(current, ";" | ",") {
                break;
            }
        }
        scan += 1;
    }
    Some((
        tokens[start].start as usize,
        left_token.line,
        qualifier,
        rvalue,
        deref,
    ))
}

#[cfg(feature = "lang-cpp")]
fn pointer_declared_names<'a>(tokens: &[Token], text: &'a str) -> Vec<&'a str> {
    let prev_sig = |index: usize| {
        let mut pos = index;
        while pos > 0 {
            pos -= 1;
            if !matches!(tokens[pos].kind, Tok::LineComment | Tok::BlockComment) {
                return Some(pos);
            }
        }
        None
    };
    let next_sig = |index: usize| {
        let mut pos = index + 1;
        while pos < tokens.len() {
            if !matches!(tokens[pos].kind, Tok::LineComment | Tok::BlockComment) {
                return Some(pos);
            }
            pos += 1;
        }
        None
    };
    let mut pointer_names: Vec<&str> = Vec::new();
    for index in 0..tokens.len() {
        if tokens[index].kind != Tok::Word {
            continue;
        }
        let name = token_text(text, &tokens[index]);
        if is_keywordish(name) {
            continue;
        }
        let Some(star) = prev_sig(index) else {
            continue;
        };
        if tokens[star].kind != Tok::Punct || token_text(text, &tokens[star]) != "*" {
            continue;
        }
        let Some(before) = prev_sig(star) else {
            continue;
        };
        if tokens[before].kind == Tok::Word && is_keywordish(token_text(text, &tokens[before])) {
            continue;
        }
        let next = next_sig(index).and_then(|next| {
            (tokens[next].kind == Tok::Punct).then(|| token_text(text, &tokens[next]))
        });
        if matches!(next, Some(";" | "," | ")" | "=" | "(")) {
            pointer_names.push(name);
        }
    }
    pointer_names
}

/// Simple C++ assignment expressions `name = ...` for the engine fallback path. Returns
/// `(byte, line, receiver, rvalue, deref)` for each candidate; the resolver decides whether
/// the receiver type declares an operator=.
#[cfg(feature = "lang-cpp")]
pub(crate) fn operator_assignment_candidates(
    source: &[u8],
) -> Vec<(usize, u32, String, bool, bool)> {
    let Ok(text) = std::str::from_utf8(source) else {
        return Vec::new();
    };
    let tokens: Vec<Token> = Lexer::new_c(source).collect();
    if tokens
        .iter()
        .any(|token| token.bad || token.kind == Tok::RawStr)
    {
        return Vec::new();
    }
    let pointer_names = pointer_declared_names(&tokens, text);
    let mut found = Vec::new();
    for index in 0..tokens.len() {
        if let Some((byte, line, qualifier, rvalue, deref)) =
            simple_assignment_lhs(&tokens, text, index)
        {
            let simple = !qualifier.contains('.') && !qualifier.contains("->");
            if !deref && simple && pointer_names.contains(&qualifier.as_str()) {
                continue;
            }
            found.push((byte, line, qualifier, rvalue, deref));
        }
    }
    found
}

/// C++ comparison expressions `receiver == rhs` / `receiver != rhs` for free comparison
/// operators; the resolver matches the receiver type against the operator signature.
#[cfg(feature = "lang-cpp")]
pub(crate) fn operator_equality_candidates(
    source: &[u8],
) -> Vec<(usize, u32, String, &'static str)> {
    let Ok(text) = std::str::from_utf8(source) else {
        return Vec::new();
    };
    let tokens: Vec<Token> = Lexer::new_c(source).collect();
    if tokens
        .iter()
        .any(|token| token.bad || token.kind == Tok::RawStr)
    {
        return Vec::new();
    }
    let pointer_names = pointer_declared_names(&tokens, text);
    let prev_sig = |index: usize| {
        let mut pos = index;
        while pos > 0 {
            pos -= 1;
            if !matches!(tokens[pos].kind, Tok::LineComment | Tok::BlockComment) {
                return Some(pos);
            }
        }
        None
    };
    let next_sig = |index: usize| {
        let mut pos = index + 1;
        while pos < tokens.len() {
            if !matches!(tokens[pos].kind, Tok::LineComment | Tok::BlockComment) {
                return Some(pos);
            }
            pos += 1;
        }
        None
    };
    let mut found = Vec::new();
    for index in 0..tokens.len() {
        let token = &tokens[index];
        if token.kind != Tok::Punct {
            continue;
        }
        let text_here = token_text(text, token);
        let (operator, next_eq) = match text_here {
            "=" => ("operator==", true),
            "!" => ("operator!=", true),
            _ => continue,
        };
        let Some(eq) = next_sig(index) else {
            continue;
        };
        if !next_eq
            || tokens[eq].kind != Tok::Punct
            || token_text(text, &tokens[eq]) != "="
            || tokens[eq].start != token.end
        {
            continue;
        }
        let Some(left) = prev_sig(index) else {
            continue;
        };
        if tokens[left].kind != Tok::Word
            || tokens[left].line != token.line
            || is_keywordish(token_text(text, &tokens[left]))
            || token_text(text, &tokens[left]) == "operator"
        {
            continue;
        }
        let receiver = token_text(text, &tokens[left]);
        if pointer_names.contains(&receiver) {
            continue;
        }
        if let Some(before) = prev_sig(left) {
            let before_text = token_text(text, &tokens[before]);
            if tokens[before].kind == Tok::Punct
                && matches!(before_text, "." | "-" | ">" | "]" | "&" | "*")
            {
                continue;
            }
        }
        found.push((
            tokens[left].start as usize,
            tokens[left].line,
            receiver.to_owned(),
            operator,
        ));
    }
    found
}

/// C++ subscript expressions `receiver[index]` for member `operator[]` resolution.
#[cfg(feature = "lang-cpp")]
pub(crate) fn operator_subscript_candidates(source: &[u8]) -> Vec<(usize, u32, String)> {
    let Ok(text) = std::str::from_utf8(source) else {
        return Vec::new();
    };
    let tokens: Vec<Token> = Lexer::new_c(source).collect();
    if tokens
        .iter()
        .any(|token| token.bad || token.kind == Tok::RawStr)
    {
        return Vec::new();
    }
    let pointer_names = pointer_declared_names(&tokens, text);
    let prev_sig = |index: usize| {
        let mut pos = index;
        while pos > 0 {
            pos -= 1;
            if !matches!(tokens[pos].kind, Tok::LineComment | Tok::BlockComment) {
                return Some(pos);
            }
        }
        None
    };
    let mut found = Vec::new();
    for index in 0..tokens.len() {
        let token = &tokens[index];
        if token.kind != Tok::Punct || token_text(text, token) != "[" {
            continue;
        }
        let Some(left) = prev_sig(index) else {
            continue;
        };
        if tokens[left].kind != Tok::Word || tokens[left].line != token.line {
            continue;
        }
        let receiver = token_text(text, &tokens[left]);
        if is_keywordish(receiver) || receiver == "operator" || pointer_names.contains(&receiver) {
            continue;
        }
        if let Some(before) = prev_sig(left) {
            let before_text = token_text(text, &tokens[before]);
            if tokens[before].kind == Tok::Word
                && (is_type_keyword(before_text)
                    || is_qualifier_or_storage(before_text)
                    || !is_keywordish(before_text))
            {
                continue;
            }
            if tokens[before].kind == Tok::Punct
                && matches!(before_text, "." | "-" | ">" | "&" | "*" | "]" | ")" | "(")
            {
                continue;
            }
        }
        if !tokens[index + 1..]
            .iter()
            .any(|token| token.kind == Tok::Punct && token_text(text, token) == "]")
        {
            continue;
        }
        found.push((
            tokens[left].start as usize,
            tokens[left].line,
            receiver.to_owned(),
        ));
    }
    found
}

/// Plain call expressions whose top-level arguments include bare identifiers:
/// `(call_byte, line, [(argument_position, identifier)])`.
type CallIdentifierArguments = Vec<(u32, u32, String, Vec<(u8, String)>)>;

pub(crate) fn call_identifier_arguments(source: &[u8]) -> CallIdentifierArguments {
    let Ok(text) = std::str::from_utf8(source) else {
        return Vec::new();
    };
    let tokens: Vec<Token> = Lexer::new_c(source).collect();
    if tokens
        .iter()
        .any(|token| token.bad || token.kind == Tok::RawStr)
    {
        return Vec::new();
    }
    let prev_sig = |index: usize| {
        let mut pos = index;
        while pos > 0 {
            pos -= 1;
            if !matches!(tokens[pos].kind, Tok::LineComment | Tok::BlockComment) {
                return Some(pos);
            }
        }
        None
    };
    let next_sig = |index: usize| {
        let mut pos = index + 1;
        while pos < tokens.len() {
            if !matches!(tokens[pos].kind, Tok::LineComment | Tok::BlockComment) {
                return Some(pos);
            }
            pos += 1;
        }
        None
    };
    let mut found = Vec::new();
    for index in 0..tokens.len() {
        if tokens[index].kind != Tok::Word {
            continue;
        }
        let callee = token_text(text, &tokens[index]);
        if is_keywordish(callee)
            || builtin_name(callee)
            || callee
                .bytes()
                .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'_')
        {
            continue;
        }
        if let Some(before) = prev_sig(index) {
            if tokens[before].kind == Tok::Punct
                && matches!(token_text(text, &tokens[before]), "." | "->" | ":")
            {
                continue;
            }
            if tokens[before].kind == Tok::Punct && token_text(text, &tokens[before]) == "#" {
                continue;
            }
            if tokens[before].kind == Tok::Word
                && matches!(
                    token_text(text, &tokens[before]),
                    "define" | "include" | "ifdef" | "ifndef" | "undef"
                )
            {
                continue;
            }
        }
        let Some(open) = next_sig(index) else {
            continue;
        };
        if tokens[open].kind != Tok::Punct || token_text(text, &tokens[open]) != "(" {
            continue;
        }
        let mut depth = 0i32;
        let mut close = None;
        for (at, token) in tokens.iter().enumerate().skip(open) {
            if token.kind != Tok::Punct {
                continue;
            }
            match token_text(text, token) {
                "(" => depth += 1,
                ")" => {
                    depth -= 1;
                    if depth == 0 {
                        close = Some(at);
                        break;
                    }
                }
                _ => {}
            }
        }
        let Some(close) = close else {
            continue;
        };
        let mut args = Vec::new();
        let mut position = 0usize;
        let mut segment_start = open + 1;
        let mut local_depth = 0i32;
        let mut at = open + 1;
        while at <= close {
            if at == close
                || (tokens[at].kind == Tok::Punct
                    && local_depth == 0
                    && token_text(text, &tokens[at]) == ",")
            {
                let words: Vec<&Token> = tokens[segment_start..at]
                    .iter()
                    .filter(|token| !matches!(token.kind, Tok::LineComment | Tok::BlockComment))
                    .collect();
                if let [word] = words.as_slice()
                    && word.kind == Tok::Word
                    && !is_keywordish(token_text(text, word))
                    && !builtin_name(token_text(text, word))
                    && let Ok(pos) = u8::try_from(position)
                {
                    args.push((pos, token_text(text, word).to_owned()));
                }
                position += 1;
                segment_start = at + 1;
            } else if tokens[at].kind == Tok::Punct && token_text(text, &tokens[at]) == "(" {
                local_depth += 1;
            } else if tokens[at].kind == Tok::Punct && token_text(text, &tokens[at]) == ")" {
                local_depth -= 1;
            }
            at += 1;
        }
        if !args.is_empty() {
            found.push((
                tokens[index].start,
                tokens[index].line,
                callee.to_owned(),
                args,
            ));
        }
    }
    found
}

fn builtin_name(name: &str) -> bool {
    matches!(
        name,
        "sizeof" | "alignof" | "_Alignof" | "offsetof" | "_Generic" | "nullptr" | "NULL"
    )
}

/// C++ constructor member-initializer segments before the body: `: member(args), ... {`.
/// Returns `(byte, line, member)` for each `member(...)` / `member{...}` segment.
pub(crate) fn member_initializer_candidates(source: &[u8]) -> Vec<(usize, u32, String)> {
    let Ok(text) = std::str::from_utf8(source) else {
        return Vec::new();
    };
    let tokens: Vec<Token> = Lexer::new_c(source).collect();
    if tokens
        .iter()
        .any(|token| token.bad || token.kind == Tok::RawStr)
    {
        return Vec::new();
    }
    let prev_sig = |index: usize| {
        let mut pos = index;
        while pos > 0 {
            pos -= 1;
            if !matches!(tokens[pos].kind, Tok::LineComment | Tok::BlockComment) {
                return Some(pos);
            }
        }
        None
    };
    let next_sig = |index: usize| {
        let mut pos = index + 1;
        while pos < tokens.len() {
            if !matches!(tokens[pos].kind, Tok::LineComment | Tok::BlockComment) {
                return Some(pos);
            }
            pos += 1;
        }
        None
    };
    let mut found = Vec::new();
    for index in 0..tokens.len() {
        if tokens[index].kind != Tok::Punct || token_text(text, &tokens[index]) != ":" {
            continue;
        }
        if let Some(before) = prev_sig(index)
            && token_text(text, &tokens[before]) == ":"
        {
            continue;
        }
        let Some(mut prev) = prev_sig(index) else {
            continue;
        };
        while tokens[prev].kind == Tok::Word
            && matches!(
                token_text(text, &tokens[prev]),
                "noexcept" | "override" | "final"
            )
        {
            let Some(earlier) = prev_sig(prev) else {
                break;
            };
            prev = earlier;
        }
        if tokens[prev].kind != Tok::Punct || token_text(text, &tokens[prev]) != ")" {
            continue;
        }
        let Some(mut cursor) = next_sig(index) else {
            continue;
        };
        let mut segments: Vec<(usize, u32, String)> = Vec::new();
        let mut valid = true;
        let mut body = false;
        loop {
            if cursor >= tokens.len() || tokens[cursor].kind != Tok::Word {
                valid = false;
                break;
            }
            let member = token_text(text, &tokens[cursor]).to_owned();
            if is_keywordish(&member) {
                valid = false;
                break;
            }
            let Some(open) = next_sig(cursor) else {
                valid = false;
                break;
            };
            let open_text = token_text(text, &tokens[open]);
            let close_char = match open_text {
                "(" => b')',
                "{" => b'}',
                _ => {
                    valid = false;
                    break;
                }
            };
            let mut depth = 0i32;
            let mut close = None;
            for (at, token) in tokens.iter().enumerate().skip(open) {
                if token.kind != Tok::Punct {
                    continue;
                }
                let value = token_text(text, token);
                if value == open_text {
                    depth += 1;
                } else if value.as_bytes().first() == Some(&close_char) {
                    depth -= 1;
                    if depth == 0 {
                        close = Some(at);
                        break;
                    }
                }
            }
            let Some(close) = close else {
                valid = false;
                break;
            };
            let nested_call = open_text == "("
                && tokens[open + 1..close].iter().any(|token| {
                    token.kind == Tok::Punct && matches!(token_text(text, token), "(" | "{")
                });
            if !nested_call {
                segments.push((tokens[cursor].start as usize, tokens[cursor].line, member));
            }
            let Some(after) = next_sig(close) else {
                valid = false;
                break;
            };
            if tokens[after].kind == Tok::Punct && token_text(text, &tokens[after]) == "," {
                let Some(next) = next_sig(after) else {
                    valid = false;
                    break;
                };
                cursor = next;
            } else if tokens[after].kind == Tok::Punct && token_text(text, &tokens[after]) == "{" {
                body = true;
                break;
            } else {
                valid = false;
                break;
            }
        }
        if valid && body {
            found.extend(segments);
        }
    }
    found
}

/// Names declared with a pointer/reference/array declarator anywhere in the file; member
/// initializers of such fields are not constructor calls to the field's element type.
pub(crate) fn non_value_declared_names(source: &[u8]) -> Vec<String> {
    let Ok(text) = std::str::from_utf8(source) else {
        return Vec::new();
    };
    let tokens: Vec<Token> = Lexer::new_c(source).collect();
    if tokens
        .iter()
        .any(|token| token.bad || token.kind == Tok::RawStr)
    {
        return Vec::new();
    }
    let prev_sig = |index: usize| {
        let mut pos = index;
        while pos > 0 {
            pos -= 1;
            if !matches!(tokens[pos].kind, Tok::LineComment | Tok::BlockComment) {
                return Some(pos);
            }
        }
        None
    };
    let next_sig = |index: usize| {
        let mut pos = index + 1;
        while pos < tokens.len() {
            if !matches!(tokens[pos].kind, Tok::LineComment | Tok::BlockComment) {
                return Some(pos);
            }
            pos += 1;
        }
        None
    };
    let mut names = Vec::new();
    for index in 0..tokens.len() {
        if tokens[index].kind != Tok::Word || is_keywordish(token_text(text, &tokens[index])) {
            continue;
        }
        let name = token_text(text, &tokens[index]);
        if let Some(before) = prev_sig(index)
            && tokens[before].kind == Tok::Punct
            && matches!(token_text(text, &tokens[before]), "*" | "&")
            && let Some(after) = next_sig(index)
            && tokens[after].kind == Tok::Punct
            && matches!(
                token_text(text, &tokens[after]),
                ";" | "," | "=" | "[" | ")"
            )
        {
            let before_decl = prev_sig(before).is_some_and(|decl| {
                (tokens[decl].kind == Tok::Punct
                    && matches!(token_text(text, &tokens[decl]), ">" | "]" | "*" | "&"))
                    || (tokens[decl].kind == Tok::Word
                        && !is_control_word(token_text(text, &tokens[decl])))
            });
            if before_decl {
                names.push(name.to_owned());
            }
        }
        if let Some(after) = next_sig(index)
            && tokens[after].kind == Tok::Punct
            && token_text(text, &tokens[after]) == "["
            && let Some(before) = prev_sig(index)
            && (tokens[before].kind == Tok::Punct
                && matches!(token_text(text, &tokens[before]), ">" | "]")
                || (tokens[before].kind == Tok::Word
                    && !is_keywordish(token_text(text, &tokens[before]))))
        {
            names.push(name.to_owned());
        }
    }
    names
}

/// C++ most-vexing-parse local declarations that are really constructor calls:
/// `Type name(lowercase_ident, ...);` at statement start inside a body.
pub(crate) fn vexing_constructor_candidates(
    source: &[u8],
) -> Vec<(usize, u32, Option<String>, String)> {
    let Ok(text) = std::str::from_utf8(source) else {
        return Vec::new();
    };
    let tokens: Vec<Token> = Lexer::new_c(source).collect();
    if tokens
        .iter()
        .any(|token| token.bad || token.kind == Tok::RawStr)
    {
        return Vec::new();
    }
    let next_sig = |index: usize| {
        let mut pos = index + 1;
        while pos < tokens.len() {
            if !matches!(tokens[pos].kind, Tok::LineComment | Tok::BlockComment) {
                return Some(pos);
            }
            pos += 1;
        }
        None
    };
    let prev_sig = |index: usize| {
        let mut pos = index;
        while pos > 0 {
            pos -= 1;
            if !matches!(tokens[pos].kind, Tok::LineComment | Tok::BlockComment) {
                return Some(pos);
            }
        }
        None
    };
    let mut found = Vec::new();
    let mut index = 0usize;
    while index < tokens.len() {
        if tokens[index].kind != Tok::Word || is_keywordish(token_text(text, &tokens[index])) {
            index += 1;
            continue;
        }
        let Some(before) = prev_sig(index) else {
            index += 1;
            continue;
        };
        if tokens[before].kind != Tok::Punct
            || !matches!(token_text(text, &tokens[before]), "{" | ";")
        {
            index += 1;
            continue;
        }
        let mut names = vec![token_text(text, &tokens[index]).to_owned()];
        let mut cursor = index;
        while let Some(next) = next_sig(cursor) {
            let mut colon = next;
            if tokens[next].kind == Tok::Punct && token_text(text, &tokens[next]) == ":" {
                let Some(second) = next_sig(next) else {
                    break;
                };
                if tokens[second].kind != Tok::Punct || token_text(text, &tokens[second]) != ":" {
                    break;
                }
                colon = second;
            } else if tokens[next].kind == Tok::Punct && token_text(text, &tokens[next]) != "::" {
                break;
            }
            let Some(member) = next_sig(colon) else {
                break;
            };
            if tokens[member].kind != Tok::Word {
                break;
            }
            names.push(token_text(text, &tokens[member]).to_owned());
            cursor = member;
        }
        if !names
            .last()
            .and_then(|name| name.bytes().next())
            .is_some_and(|byte| byte.is_ascii_uppercase())
        {
            index += 1;
            continue;
        }
        let Some(variable) = next_sig(cursor) else {
            index += 1;
            continue;
        };
        if tokens[variable].kind != Tok::Word || is_keywordish(token_text(text, &tokens[variable]))
        {
            index += 1;
            continue;
        }
        let Some(open) = next_sig(variable) else {
            index += 1;
            continue;
        };
        if tokens[open].kind != Tok::Punct || token_text(text, &tokens[open]) != "(" {
            index += 1;
            continue;
        }
        let mut depth = 0i32;
        let mut close = None;
        for (at, token) in tokens.iter().enumerate().skip(open) {
            if token.kind != Tok::Punct {
                continue;
            }
            if token_text(text, token) == "(" {
                depth += 1;
            } else if token_text(text, token) == ")" {
                depth -= 1;
                if depth == 0 {
                    close = Some(at);
                    break;
                }
            }
        }
        let Some(close) = close else {
            index += 1;
            continue;
        };
        let mut args_ok = true;
        let mut arg_count = 0usize;
        let mut at = open + 1;
        while at < close {
            if tokens[at].kind == Tok::LineComment || tokens[at].kind == Tok::BlockComment {
                at += 1;
                continue;
            }
            if tokens[at].kind != Tok::Word {
                args_ok = false;
                break;
            }
            let arg = token_text(text, &tokens[at]);
            if is_keywordish(arg)
                || !arg
                    .bytes()
                    .next()
                    .is_some_and(|byte| byte.is_ascii_lowercase())
            {
                args_ok = false;
                break;
            }
            arg_count += 1;
            let Some(next) = next_sig(at) else {
                args_ok = false;
                break;
            };
            if next >= close {
                break;
            }
            if tokens[next].kind != Tok::Punct || token_text(text, &tokens[next]) != "," {
                args_ok = false;
                break;
            }
            at = next + 1;
        }
        let Some(semicolon) = next_sig(close) else {
            index += 1;
            continue;
        };
        if !args_ok
            || arg_count == 0
            || tokens[semicolon].kind != Tok::Punct
            || token_text(text, &tokens[semicolon]) != ";"
        {
            index += 1;
            continue;
        }
        let type_name = names.pop().unwrap_or_default();
        let qualifier = if names.is_empty() {
            None
        } else {
            Some(names.join("::"))
        };
        found.push((
            tokens[index].start as usize,
            tokens[variable].line,
            qualifier,
            type_name,
        ));
        index = semicolon;
    }
    found
}

/// Extracts C facts without a syntax tree, or returns `None` (bail) for the engine path.
/// `capture_sql` mirrors the dispatch: Src/Test/Gen code files also scan string literals
/// for embedded SQL through the engine's tree-walking post-parse.
pub fn extract(
    path: &str,
    source: &[u8],
    capture_identities: bool,
    capture_sql: bool,
    hooks: &Hooks,
) -> Option<Parsed> {
    extract_mode(path, source, capture_identities, capture_sql, hooks, false)
}

/// C++ mode on the same skim: the C++ grammar adds namespaces, classes, qualified and
/// template names and reference declarators, all gated on `cpp` so C facts are unchanged.
#[cfg(feature = "lang-cpp")]
pub fn extract_cpp(
    path: &str,
    source: &[u8],
    capture_identities: bool,
    capture_sql: bool,
    hooks: &Hooks,
) -> Option<Parsed> {
    extract_mode(path, source, capture_identities, capture_sql, hooks, true)
}

fn extract_mode(
    path: &str,
    source: &[u8],
    capture_identities: bool,
    capture_sql: bool,
    hooks: &Hooks,
    cpp: bool,
) -> Option<Parsed> {
    if capture_identities {
        return None;
    }
    let text = std::str::from_utf8(source).ok()?;
    let tokens: Vec<Token> = Lexer::new_c(source).collect();
    if tokens.iter().any(|token| token.bad) {
        return None;
    }
    if cpp
        && tokens
            .iter()
            .any(|token| token.kind == Tok::Word && token_text(text, token) == "operator")
    {
        return None;
    }
    // Constructs the base lexer cannot represent for C: backtick raw strings, bare `$`
    // (GCC identifier extension, unsupported by the grammar scan here), backslash splices
    // outside literals, trigraphs, empty char literals, and non-ASCII identifier bytes.
    if tokens.iter().any(|token| token.kind == Tok::RawStr) {
        return None;
    }
    if tokens.iter().any(|token| {
        (token.kind == Tok::Punct && matches!(token_text(text, token), "\\" | "$"))
            || (token.kind == Tok::Rune && token.end - token.start == 2)
            || (token.kind == Tok::Word && !token_text(text, token).is_ascii())
    }) {
        return None;
    }
    if source.windows(3).any(|w| {
        w[0] == b'?'
            && w[1] == b'?'
            && matches!(
                w[2],
                b'=' | b'/' | b'\'' | b'(' | b')' | b'!' | b'<' | b'>' | b'-'
            )
    }) {
        return None;
    }
    let literals: Vec<(usize, &str)> = if capture_sql {
        tokens
            .iter()
            .filter(|token| token.kind == Tok::Str)
            .filter_map(|token| {
                let start = token.start as usize + 1;
                let end = (token.end as usize).saturating_sub(1);
                text.get(start..end).map(|inner| (start, inner))
            })
            .collect()
    } else {
        Vec::new()
    };
    // The grammar errors on a file that ends right after a token with no newline
    // terminator (truncations); bail rather than complete.
    let last_code_end = tokens
        .iter()
        .rev()
        .find(|t| !matches!(t.kind, Tok::LineComment | Tok::BlockComment))
        .map(|t| t.end as usize);
    if let Some(end) = last_code_end
        && !text[end..].contains('\n')
    {
        return None;
    }
    let token_count = tokens.len();
    let mut skim = Skim {
        src: text,
        tokens,
        hooks,
        defs: Vec::with_capacity(token_count / 16 + 1),
        refs: Vec::new(),
        imports: Vec::new(),
        returns: Vec::new(),
        bindings: Vec::new(),
        raw_fields: Vec::new(),
        raw_envs: Vec::new(),
        cond_ifdef: Vec::new(),
        matches: 0,
        cpp,
        current_return: None,
    };
    skim.file().ok()?;
    let mut parsed = skim.assemble(path, hooks);
    if capture_sql {
        super::super::sql::embedded_from_literals(text, &literals, &mut parsed.facts);
    }
    Some(parsed)
}

fn token_text<'a>(src: &'a str, token: &Token) -> &'a str {
    src.get(token.start as usize..token.end as usize)
        .unwrap_or_default()
}

struct Skim<'a> {
    src: &'a str,
    tokens: Vec<Token>,
    hooks: &'a Hooks,
    defs: Vec<RawDef>,
    refs: Vec<RawRef>,
    imports: Vec<Import>,
    returns: Vec<(usize, String)>,
    bindings: Vec<RawDeclBinding>,
    raw_fields: Vec<RawField>,
    raw_envs: Vec<RawEnv>,
    /// Preprocessor conditional stack: `true` for `#ifdef`/`#ifndef` frames (a variable
    /// directly inside one still defines), `false` for `#if`/`#elif`/`#else` frames.
    cond_ifdef: Vec<bool>,
    matches: usize,
    /// C++ mode: constructs beyond C are handled (or bail) only here.
    cpp: bool,
    /// Declared value return type of the function body being walked (`return s;` copies it).
    current_return: Option<String>,
}

type Bail = Result<(), ()>;

impl<'a> Skim<'a> {
    fn text_at(&self, index: usize) -> &'a str {
        self.tokens
            .get(index)
            .map_or("", |token| token_text(self.src, token))
    }

    /// The declarator name text: a destructor's `~` belongs to the name.
    fn declarator_name_text(&self, index: usize) -> String {
        if self.cpp
            && self
                .prev_sig(index)
                .is_some_and(|prev| self.punct(prev, b'~'))
        {
            format!("~{}", self.text_at(index))
        } else {
            self.text_at(index).to_owned()
        }
    }

    /// Next non-comment token at or after `index` (`tokens.len()` at the end).
    fn sig(&self, mut index: usize) -> usize {
        while index < self.tokens.len()
            && matches!(
                self.tokens[index].kind,
                Tok::LineComment | Tok::BlockComment
            )
        {
            index += 1;
        }
        index
    }

    fn punct(&self, index: usize, byte: u8) -> bool {
        self.tokens.get(index).is_some_and(|token| {
            token.kind == Tok::Punct
                && self
                    .src
                    .as_bytes()
                    .get(token.start as usize..token.end as usize)
                    == Some(&[byte])
        })
    }

    fn word_is(&self, index: usize, word: &str) -> bool {
        self.tokens
            .get(index)
            .is_some_and(|token| token.kind == Tok::Word && self.text_at(index) == word)
    }

    fn first_on_line(&self, index: usize) -> bool {
        index == 0
            || self
                .tokens
                .get(index - 1)
                .is_some_and(|prev| prev.line != self.tokens[index].line)
    }

    /// The logical line starting at `pos`: physical lines joined by trailing
    /// backslashes. Returns the first token index after it and its last token index.
    fn logical_line(&self, pos: usize) -> (usize, usize) {
        let bytes = self.src.as_bytes();
        let mut end = self.tokens[pos].start as usize;
        loop {
            match bytes[end..].iter().position(|&byte| byte == b'\n') {
                Some(rel) => {
                    let nl = end + rel;
                    let continued = nl > 0
                        && (bytes[nl - 1] == b'\\'
                            || (bytes[nl - 1] == b'\r' && nl >= 2 && bytes[nl - 2] == b'\\'));
                    end = nl + 1;
                    if !continued {
                        break;
                    }
                }
                None => {
                    end = bytes.len();
                    break;
                }
            }
        }
        let mut next = pos;
        while next < self.tokens.len() && (self.tokens[next].start as usize) < end {
            next += 1;
        }
        (next, next.saturating_sub(1))
    }

    fn note(&mut self) -> Bail {
        self.matches += 1;
        if self.matches > MAX_MATCHES {
            return Err(());
        }
        Ok(())
    }

    /// Pushes one comment onto a doc chain when the engine's line arithmetic accepts
    /// it (its end line must reach the line below the chain so far). Returns whether
    /// the chain continues.
    fn push_doc_comment(&self, lines: &mut Vec<String>, expected: &mut u32, index: usize) -> bool {
        let token = &self.tokens[index];
        let text = token_text(self.src, token);
        if text.starts_with("//!") || text.starts_with("/*!") {
            return false;
        }
        let end_line = token.line + text.bytes().filter(|byte| *byte == b'\n').count() as u32;
        if end_line + 1 < *expected {
            return false;
        }
        if !(token.start == 0 && text.starts_with("#!")) {
            lines.push(super::strip_comment(text));
        }
        *expected = token.line;
        true
    }

    /// The doc of a definition starting at token `index`: the comment chain directly
    /// above it (each comment's end line must reach the next line down), first sentence,
    /// mirroring the engine's `doc_comment` over token lines.
    fn def_doc(&self, index: usize) -> String {
        let mut expected = self.tokens[index].line;
        let mut lines: Vec<String> = Vec::new();
        for pos in (0..index).rev() {
            // A comment behind code or a directive on its line belongs to that line.
            if !matches!(self.tokens[pos].kind, Tok::LineComment | Tok::BlockComment)
                || !self.first_on_line(pos)
                || !self.push_doc_comment(&mut lines, &mut expected, pos)
            {
                break;
            }
        }
        lines.reverse();
        facts::first_sentence(&lines.join(" "))
    }

    fn file(&mut self) -> Bail {
        self.toplevel(0, self.tokens.len(), false)
    }

    /// Top-level declarations in `[start, end)`: the file scope, a namespace body and
    /// an `extern "C"` body share this loop (their declarations sit in a
    /// `declaration_list` in the grammar).
    fn toplevel(&mut self, mut pos: usize, end: usize, in_body: bool) -> Bail {
        while pos < end {
            let token = &self.tokens[pos];
            match token.kind {
                Tok::LineComment | Tok::BlockComment => pos += 1,
                Tok::Punct if self.punct(pos, b'#') => {
                    if !self.first_on_line(pos) {
                        return Err(());
                    }
                    pos = self.preproc(pos)?;
                }
                Tok::Punct if self.punct(pos, b';') => pos += 1,
                Tok::Word => {
                    if self.cpp && self.word_is(pos, "namespace") {
                        pos = self.namespace_decl(pos, end)?;
                        continue;
                    }
                    if self.cpp && self.word_is(pos, "template") {
                        let angles = self.sig(pos + 1);
                        if self.punct(angles, b'<') {
                            let after = self.skip_angles(angles)?;
                            self.template_params(angles, after)?;
                            pos = after;
                            continue;
                        }
                    }
                    if self.cpp && self.word_is(pos, "using") {
                        pos = self.using_decl(pos, end)?;
                        continue;
                    }
                    if self.cpp
                        && self.word_is(pos, "extern")
                        && self
                            .tokens
                            .get(self.sig(pos + 1))
                            .is_some_and(|token| token.kind == Tok::Str)
                    {
                        pos = self.extern_decl(pos, end)?;
                        continue;
                    }
                    if self.cpp
                        && matches!(self.text_at(pos), "static_assert" | "concept" | "export")
                    {
                        return Err(());
                    }
                    if self.cpp && self.toplevel_ctor_shape(pos, end) {
                        pos = self.qualified_ctor_decl(pos, end)?;
                        continue;
                    }
                    pos = self.declaration(pos, end, in_body, false)?;
                }
                _ => return Err(()),
            }
        }
        Ok(())
    }

    /// `namespace name { ... }` (also anonymous and nested `a::b`): emits the module
    /// definition for a single-segment name and walks the body at top level.
    fn namespace_decl(&mut self, pos: usize, end: usize) -> Result<usize, ()> {
        let mut scan = self.sig(pos + 1);
        if self.word_is(scan, "inline") {
            return Err(());
        }
        let mut name_idx: Option<usize> = None;
        if scan < self.tokens.len() && self.tokens[scan].kind == Tok::Word {
            let mut segments = vec![scan];
            loop {
                let colon = self.sig(segments[segments.len() - 1] + 1);
                if !self.punct(colon, b':') {
                    break;
                }
                let second = self.sig(colon + 1);
                if !self.punct(second, b':') {
                    break;
                }
                let word = self.sig(second + 1);
                if word >= self.tokens.len() || self.tokens[word].kind != Tok::Word {
                    break;
                }
                segments.push(word);
            }
            if segments.len() == 1 {
                name_idx = Some(scan);
            }
            scan = self.sig(*segments.last().unwrap_or(&scan) + 1);
        }
        if self.punct(scan, b'=') {
            // A namespace alias defines nothing in the grammar patterns.
            let mut seek = scan;
            while seek < end && !self.punct(seek, b';') {
                seek += 1;
            }
            if seek >= end {
                return Err(());
            }
            return Ok(self.sig(seek + 1));
        }
        if !self.punct(scan, b'{') {
            return Err(());
        }
        let close = self.matching(scan, b'{', b'}')?;
        if close > end {
            return Err(());
        }
        if let Some(name) = name_idx {
            self.defs.push(RawDef {
                name: self.text_at(name).to_owned(),
                owner: String::new(),
                kind: SymKind::Mod,
                start: self.tokens[pos].start as usize,
                end: self.tokens[close].end as usize,
                name_start: self.tokens[name].start as usize,
                body_brace: Some(self.tokens[scan].start as usize),
                doc: self.def_doc(pos),
            });
            self.note()?;
        }
        self.toplevel(scan + 1, close, false)?;
        Ok(self.sig(close + 1))
    }

    /// `extern "C"` at `pos`: a braced body walks at top level; a single declaration
    /// after the string parses as itself.
    fn extern_decl(&mut self, pos: usize, end: usize) -> Result<usize, ()> {
        let after = self.sig(self.sig(pos + 1) + 1);
        if self.punct(after, b'{') {
            let close = self.matching(after, b'{', b'}')?;
            if close > end {
                return Err(());
            }
            self.toplevel(after + 1, close, false)?;
            return Ok(self.sig(close + 1));
        }
        self.declaration(after, end, false, false)
    }

    /// `using` declarations: `using X = Y;` is a type alias definition plus a type
    /// reference for `Y`; `using a::b;` carries a type reference for the last segment.
    fn using_decl(&mut self, pos: usize, end: usize) -> Result<usize, ()> {
        let mut scan = self.sig(pos + 1);
        if self.word_is(scan, "namespace") {
            let mut seek = scan;
            while seek < end && !self.punct(seek, b';') {
                seek += 1;
            }
            if seek >= end {
                return Err(());
            }
            return Ok(self.sig(seek + 1));
        }
        if self.word_is(scan, "typename") || self.word_is(scan, "enum") {
            if self.word_is(scan, "enum") {
                return Err(());
            }
            scan = self.sig(scan + 1);
        }
        if scan < self.tokens.len()
            && self.tokens[scan].kind == Tok::Word
            && self.punct(self.sig(scan + 1), b'=')
        {
            let name_idx = scan;
            let rhs = self.sig(scan + 2);
            let mut seek = rhs;
            let mut depth = 0i32;
            while seek < end {
                if depth == 0 && self.punct(seek, b';') {
                    break;
                }
                if self.punct(seek, b'(') || self.punct(seek, b'[') || self.punct(seek, b'<') {
                    depth += 1;
                } else if self.punct(seek, b')') || self.punct(seek, b']') || self.punct(seek, b'>')
                {
                    depth -= 1;
                }
                seek += 1;
            }
            if seek >= end {
                return Err(());
            }
            self.type_refs_in_range(rhs, seek)?;
            self.defs.push(RawDef {
                name: self.text_at(name_idx).to_owned(),
                owner: String::new(),
                kind: SymKind::Alias,
                start: self.tokens[pos].start as usize,
                end: self.tokens[seek].end as usize,
                name_start: self.tokens[name_idx].start as usize,
                body_brace: None,
                doc: self.def_doc(pos),
            });
            self.note()?;
            return Ok(self.sig(seek + 1));
        }
        if self.punct(scan, b':') {
            let second = self.sig(scan + 1);
            if !self.punct(second, b':') {
                return Err(());
            }
            scan = self.sig(second + 1);
        }
        if scan >= self.tokens.len() || self.tokens[scan].kind != Tok::Word {
            return Err(());
        }
        let mut segments = vec![scan];
        loop {
            let colon = self.sig(segments[segments.len() - 1] + 1);
            if !self.punct(colon, b':') {
                break;
            }
            let second = self.sig(colon + 1);
            if !self.punct(second, b':') {
                break;
            }
            let word = self.sig(second + 1);
            if word >= self.tokens.len() || self.tokens[word].kind != Tok::Word {
                break;
            }
            segments.push(word);
        }
        let last = *segments.last().unwrap_or(&scan);
        let after = self.sig(last + 1);
        let mut seek = after;
        if self.punct(after, b'<') {
            seek = self.skip_angles(after)?;
        }
        if !self.punct(seek, b';') {
            return Err(());
        }
        let _ = last;
        Ok(self.sig(seek + 1))
    }

    /// Inheritance references for a base clause in `[start, end)`: one inherit
    /// reference per base (last segment named, scope as qualifier), access and
    /// `virtual` words skipped, template arguments as type references.
    fn base_clause_refs(&mut self, start: usize, end: usize) -> Bail {
        let mut seg_start = start;
        let mut index = start;
        let mut angle = 0i32;
        let mut paren = 0i32;
        let mut segments: Vec<(usize, usize)> = Vec::new();
        while index <= end {
            if index == end || (angle == 0 && paren == 0 && self.punct(index, b',') && index < end)
            {
                segments.push((seg_start, index));
                seg_start = index + 1;
                index += 1;
                continue;
            }
            if index >= end {
                break;
            }
            if self.punct(index, b'<') {
                angle += 1;
            } else if self.punct(index, b'>') {
                angle -= 1;
            } else if token_text(self.src, &self.tokens[index]) == ">>" {
                angle -= 2;
            } else if self.punct(index, b'(') || self.punct(index, b'[') {
                paren += 1;
            } else if self.punct(index, b')') || self.punct(index, b']') {
                paren -= 1;
            }
            index += 1;
        }
        for (seg_start, seg_end) in segments {
            let mut scan = self.sig(seg_start);
            while scan < seg_end
                && self.tokens[scan].kind == Tok::Word
                && matches!(
                    self.text_at(scan),
                    "public" | "private" | "protected" | "virtual"
                )
            {
                scan = self.sig(scan + 1);
            }
            if self.punct(scan, b':') {
                let second = self.sig(scan + 1);
                if self.punct(second, b':') {
                    scan = self.sig(second + 1);
                }
            }
            if scan >= seg_end || self.tokens[scan].kind != Tok::Word {
                continue;
            }
            let mut chain = vec![scan];
            loop {
                let colon = self.sig(*chain.last().unwrap_or(&scan) + 1);
                if !self.punct(colon, b':') {
                    break;
                }
                let second = self.sig(colon + 1);
                if !self.punct(second, b':') {
                    break;
                }
                let word = self.sig(second + 1);
                if word >= seg_end || self.tokens[word].kind != Tok::Word {
                    break;
                }
                chain.push(word);
            }
            let last = *chain.last().unwrap_or(&scan);
            let qualifier = if chain.len() > 1 {
                let prev = chain[chain.len() - 2];
                Some(
                    self.src[self.tokens[prev].start as usize..self.tokens[prev].end as usize]
                        .to_owned(),
                )
            } else {
                None
            };
            let after = self.sig(last + 1);
            if chain.len() == 1 && !self.punct(after, b'<') {
                self.refs.push(RawRef {
                    kind: RefKind::Inherit,
                    name: self.text_at(last).to_owned(),
                    qualifier: None,
                    byte: self.tokens[last].start as usize,
                    line: self.tokens[last].line,
                    arity: 0,
                });
            } else {
                self.refs.push(RawRef {
                    kind: RefKind::Type,
                    name: self.text_at(last).to_owned(),
                    qualifier: if self.punct(after, b'<') {
                        None
                    } else {
                        qualifier
                    },
                    byte: self.tokens[last].start as usize,
                    line: self.tokens[last].line,
                    arity: NO_ARITY,
                });
            }
            self.note()?;
            if self.punct(after, b'<') && after < seg_end {
                match self.skip_angles(after) {
                    Ok(angles_end) => self.type_refs_in_range(after + 1, angles_end)?,
                    Err(()) => return Err(()),
                }
            }
        }
        Ok(())
    }

    /// Whether the member at `pos` opens with a constructor or destructor declarator:
    /// optional `virtual`/`explicit`/`~`, a plain name, optional template arguments,
    /// then `(`. Return-typed methods and fields are not constructors.
    fn ctor_shape(&self, pos: usize, end: usize) -> bool {
        let mut scan = pos;
        while scan < end
            && self.tokens[scan].kind == Tok::Word
            && matches!(self.text_at(scan), "virtual" | "explicit")
        {
            scan = self.sig(scan + 1);
        }
        if self.punct(scan, b'~') {
            scan = self.sig(scan + 1);
        }
        if scan >= end || self.tokens[scan].kind != Tok::Word {
            return false;
        }
        let word = self.text_at(scan);
        if word == "operator" || is_keywordish(word) {
            return false;
        }
        scan = self.sig(scan + 1);
        if self.punct(scan, b'<') {
            match self.skip_angles(scan) {
                Ok(next) => scan = next,
                Err(()) => return false,
            }
        }
        scan < end && self.punct(scan, b'(')
    }

    /// Whether the member at `pos` declares a method: a parameter list directly after
    /// a name word before any `=` or body brace at depth zero. A lone literal in the
    /// parens is a field initializer, not a parameter list.
    fn member_is_function(&self, pos: usize, end: usize) -> bool {
        let mut scan = pos;
        let mut depth = 0i32;
        while scan < end {
            if depth == 0 && self.punct(scan, b'(') {
                let Some(prev) = self.prev_sig(scan) else {
                    return false;
                };
                if self.tokens[prev].kind != Tok::Word
                    || is_control_word(self.text_at(prev))
                    || self.text_at(prev) == "operator"
                {
                    return false;
                }
                let Ok(close) = self.matching(scan, b'(', b')') else {
                    return false;
                };
                let inner: Vec<usize> = (scan + 1..close)
                    .filter(|&index| {
                        !matches!(
                            self.tokens[index].kind,
                            Tok::LineComment | Tok::BlockComment
                        )
                    })
                    .collect();
                if inner.len() == 1
                    && matches!(
                        self.tokens[inner[0]].kind,
                        Tok::Number | Tok::Str | Tok::Rune | Tok::RawStr
                    )
                {
                    return false;
                }
                return true;
            }
            if depth == 0
                && (self.punct(scan, b'=') || self.punct(scan, b'{') || self.punct(scan, b';'))
            {
                return false;
            }
            if self.punct(scan, b'(') || self.punct(scan, b'[') || self.punct(scan, b'{') {
                depth += 1;
            } else if self.punct(scan, b')') || self.punct(scan, b']') || self.punct(scan, b'}') {
                depth -= 1;
            }
            scan += 1;
        }
        false
    }

    /// A constructor or destructor declaration at `pos`; `owner` carries the qualified
    /// scope for out-of-line definitions and is empty inside the class.
    fn ctor_decl(&mut self, pos: usize, end: usize, owner: String) -> Result<usize, ()> {
        let mut scan = pos;
        while scan < end
            && self.tokens[scan].kind == Tok::Word
            && matches!(self.text_at(scan), "virtual" | "explicit")
        {
            scan = self.sig(scan + 1);
        }
        if self.punct(scan, b'~') {
            scan = self.sig(scan + 1);
        }
        if scan >= end || self.tokens[scan].kind != Tok::Word {
            return Err(());
        }
        let name_idx = scan;
        scan = self.sig(scan + 1);
        if self.punct(scan, b'<') {
            scan = self.skip_angles(scan)?;
        }
        if !self.punct(scan, b'(') {
            return Err(());
        }
        self.finish_ctor(pos, name_idx, scan, owner, end)
    }

    /// Whether the top-level tokens at `pos` form an out-of-line constructor or
    /// destructor (`Class::Class(...)`, `Class::~Class(...)`): a qualified chain of
    /// at least two segments ending at a parameter list.
    fn toplevel_ctor_shape(&self, pos: usize, end: usize) -> bool {
        let mut scan = pos;
        if self.punct(scan, b':') {
            let second = self.sig(scan + 1);
            if !self.punct(second, b':') {
                return false;
            }
            scan = self.sig(second + 1);
        }
        let mut segments = 0usize;
        loop {
            if self.punct(scan, b'~') {
                scan = self.sig(scan + 1);
            }
            if scan >= end || self.tokens[scan].kind != Tok::Word {
                return false;
            }
            segments += 1;
            scan = self.sig(scan + 1);
            if self.punct(scan, b'<') {
                match self.skip_angles(scan) {
                    Ok(next) => scan = next,
                    Err(()) => return false,
                }
            }
            let colon = scan;
            if self.punct(colon, b':') {
                let second = self.sig(colon + 1);
                if self.punct(second, b':') {
                    scan = self.sig(second + 1);
                    continue;
                }
            }
            break;
        }
        segments == 2 && scan < end && self.punct(scan, b'(')
    }

    /// An out-of-line constructor or destructor at `pos`: parses the qualified chain,
    /// then finishes like an in-class constructor with the scope as owner.
    fn qualified_ctor_decl(&mut self, pos: usize, end: usize) -> Result<usize, ()> {
        let mut scan = pos;
        if self.punct(scan, b':') {
            scan = self.sig(self.sig(scan + 1) + 1);
        }
        let mut segments: Vec<usize> = Vec::new();
        loop {
            if self.punct(scan, b'~') {
                scan = self.sig(scan + 1);
            }
            if scan >= end || self.tokens[scan].kind != Tok::Word {
                return Err(());
            }
            segments.push(scan);
            scan = self.sig(scan + 1);
            if self.punct(scan, b'<') {
                scan = self.skip_angles(scan)?;
            }
            let colon = scan;
            if self.punct(colon, b':') {
                let second = self.sig(colon + 1);
                if self.punct(second, b':') {
                    scan = self.sig(second + 1);
                    continue;
                }
            }
            break;
        }
        let name_idx = *segments.last().ok_or(())?;
        let prev = segments[segments.len() - 2];
        let owner = self.src
            [self.tokens[segments[0]].start as usize..self.tokens[prev].end as usize]
            .to_owned();
        self.finish_ctor(pos, name_idx, scan, owner, end)
    }

    /// One member-initializer segment: a `name(args)` or `name{args}` head takes no
    /// reference (the patterns capture only its argument list); anything else walks
    /// as a plain expression segment.
    fn walk_init_segment(&mut self, start: usize, end: usize) -> Bail {
        let first = self.sig(start);
        if first >= end {
            return Ok(());
        }
        let mut scan = first;
        if self.punct(scan, b':') {
            let second = self.sig(scan + 1);
            if self.punct(second, b':') {
                scan = self.sig(second + 1);
            }
        }
        if scan < end && self.tokens[scan].kind == Tok::Word {
            let mut last = scan;
            loop {
                let colon = self.sig(last + 1);
                if !self.punct(colon, b':') {
                    break;
                }
                let second = self.sig(colon + 1);
                if !self.punct(second, b':') {
                    break;
                }
                let word = self.sig(second + 1);
                if word >= end || self.tokens[word].kind != Tok::Word {
                    break;
                }
                last = word;
            }
            let after = self.sig(last + 1);
            if after < end && self.punct(after, b'(') {
                let close = self.matching(after, b'(', b')')?;
                self.arg_list(after, close)?;
                let rest = self.sig(close + 1);
                if rest < end {
                    self.walk_expr(rest, end)?;
                }
                return Ok(());
            }
            if after < end && self.punct(after, b'{') {
                let next = self.init_list(after)?;
                if next < end {
                    self.walk_expr(next, end)?;
                }
                return Ok(());
            }
        }
        self.walk_expr(start, end)?;
        Ok(())
    }

    /// Shared constructor tail: parameters, trailing qualifiers, an optional member
    /// initializer list, then a body, `;`, or `= default`/`delete`.
    fn finish_ctor(
        &mut self,
        start: usize,
        name_idx: usize,
        open: usize,
        owner: String,
        end: usize,
    ) -> Result<usize, ()> {
        let (mut next, bindings) = self.params(open)?;
        for binding in bindings {
            self.bindings.push(binding);
            self.note()?;
        }
        next = self.skip_trailing_quals(next)?;
        if self.punct(next, b':') {
            let list_start = self.sig(next + 1);
            let mut scan = list_start;
            let mut depth = 0i32;
            while scan < end {
                if depth == 0 && (self.punct(scan, b'{') || self.punct(scan, b';')) {
                    break;
                }
                if self.punct(scan, b'(') || self.punct(scan, b'[') || self.punct(scan, b'{') {
                    depth += 1;
                } else if self.punct(scan, b')') || self.punct(scan, b']') || self.punct(scan, b'}')
                {
                    depth -= 1;
                }
                scan += 1;
            }
            for (seg_start, seg_end) in self.segments(list_start, scan) {
                self.walk_init_segment(seg_start, seg_end)?;
            }
            next = scan;
        }
        let probe = self.sig(next);
        // Inline destructors are `destructor_name` declarations without an engine definition
        // pattern; out-of-line destructor definitions (`A::~A()`) match the engine's qualified
        // destructor pattern and keep their class scope.
        let dtor = self
            .prev_sig(name_idx)
            .is_some_and(|prev| self.punct(prev, b'~'));
        let emit = !dtor || !owner.is_empty();
        let doc = self.def_doc(start);
        let name_start = self.tokens[name_idx].start as usize;
        let push_def = |skim: &mut Self, def_end: usize, body_brace: Option<usize>| {
            skim.defs.push(RawDef {
                name: skim.declarator_name_text(name_idx),
                owner: owner.clone(),
                kind: SymKind::Fn,
                start: skim.tokens[start].start as usize,
                end: def_end,
                name_start,
                body_brace,
                doc: doc.clone(),
            });
        };
        if self.punct(probe, b'{') {
            let close = self.matching(probe, b'{', b'}')?;
            self.walk_body(probe + 1, close)?;
            if emit {
                push_def(
                    self,
                    self.tokens[close].end as usize,
                    Some(self.tokens[probe].start as usize),
                );
                self.note()?;
            }
            return Ok(self.sig(close + 1));
        }
        if self.punct(probe, b';') {
            if emit {
                push_def(self, self.tokens[probe].end as usize, None);
                self.note()?;
            }
            return Ok(self.sig(probe + 1));
        }
        if self.punct(probe, b'=') {
            let mut seek = self.sig(probe + 1);
            while seek < end && !self.punct(seek, b';') {
                seek += 1;
            }
            if seek >= end {
                return Err(());
            }
            if emit {
                push_def(self, self.tokens[seek].end as usize, None);
                self.note()?;
            }
            return Ok(self.sig(seek + 1));
        }
        Err(())
    }

    /// A C++ class body in `[start, close)`: access labels, constructors, methods,
    /// fields, nested types and using declarations, in source order.
    fn class_body(&mut self, mut pos: usize, close: usize) -> Bail {
        while pos < close {
            pos = self.sig(pos);
            if pos >= close {
                break;
            }
            if self.punct(pos, b';') {
                pos += 1;
                continue;
            }
            if self.punct(pos, b'#') {
                if !self.first_on_line(pos) {
                    return Err(());
                }
                pos = self.preproc(pos)?;
                continue;
            }
            if self.punct(pos, b'~') {
                if self.ctor_shape(pos, close) {
                    pos = self.ctor_decl(pos, close, String::new())?;
                    continue;
                }
                return Err(());
            }
            if self.tokens[pos].kind != Tok::Word {
                return Err(());
            }
            let word = self.text_at(pos).to_owned();
            if matches!(word.as_str(), "public" | "private" | "protected") {
                let colon = self.sig(pos + 1);
                if self.punct(colon, b':') && !self.punct(self.sig(colon + 1), b':') {
                    pos = self.sig(colon + 1);
                    continue;
                }
                return Err(());
            }
            if word == "template" {
                let angles = self.sig(pos + 1);
                if self.punct(angles, b'<') {
                    let after = self.skip_angles(angles)?;
                    self.template_params(angles, after)?;
                    pos = after;
                    continue;
                }
                return Err(());
            }
            if matches!(word.as_str(), "friend" | "static_assert" | "concept") {
                return Err(());
            }
            if word == "using" {
                pos = self.using_decl(pos, close)?;
                continue;
            }
            if word == "typedef" {
                pos = self.declaration(pos, close, true, true)?;
                continue;
            }
            if self.ctor_shape(pos, close) {
                pos = self.ctor_decl(pos, close, String::new())?;
                continue;
            }
            if self.member_is_function(pos, close) {
                pos = self.declaration(pos, close, true, true)?;
                continue;
            }
            self.fields(pos, close, true)?;
            pos = self.after_field(pos, close);
        }
        Ok(())
    }

    /// The index after the field declaration starting at `pos` (its `;` consumed).
    fn after_field(&self, pos: usize, close: usize) -> usize {
        let mut scan = pos;
        let mut depth = 0i32;
        while scan < close {
            if depth == 0 && self.punct(scan, b';') {
                return self.sig(scan + 1);
            }
            if self.punct(scan, b'(') || self.punct(scan, b'[') || self.punct(scan, b'{') {
                depth += 1;
            } else if self.punct(scan, b')') || self.punct(scan, b']') || self.punct(scan, b'}') {
                depth -= 1;
            }
            scan += 1;
        }
        close
    }

    fn preproc(&mut self, pos: usize) -> Result<usize, ()> {
        let line = self.tokens[pos].line;
        let (logical_next, _) = self.logical_line(pos);
        let directive = self.sig(pos + 1);
        if directive >= self.tokens.len() || self.tokens[directive].line != line {
            return Ok(logical_next);
        }
        if self.tokens[directive].kind != Tok::Word {
            return Ok(logical_next);
        }
        match self.text_at(directive) {
            "if" => self.cond_ifdef.push(false),
            "ifdef" | "ifndef" => self.cond_ifdef.push(true),
            "elif" | "else" => {
                if let Some(top) = self.cond_ifdef.last_mut() {
                    *top = false;
                }
            }
            "endif" => {
                self.cond_ifdef.pop();
            }
            _ => {}
        }
        match self.text_at(directive) {
            "include" => {
                let first = self.sig(directive + 1);
                if first >= logical_next || self.tokens[first].line != line {
                    return Err(());
                }
                let mut last = first;
                for index in first..logical_next {
                    if !matches!(
                        self.tokens[index].kind,
                        Tok::LineComment | Tok::BlockComment
                    ) {
                        last = index;
                    }
                }
                let slice =
                    &self.src[self.tokens[first].start as usize..self.tokens[last].end as usize];
                match self.hooks.expand_import {
                    ImportExpansion::Text(expand) => {
                        self.imports.extend(expand(slice, line, false));
                    }
                    _ => return Err(()),
                }
                self.note()?;
                Ok(logical_next)
            }
            "define" => {
                let name = self.sig(directive + 1);
                if name >= logical_next
                    || self.tokens[name].line != line
                    || self.tokens[name].kind != Tok::Word
                {
                    return Err(());
                }
                let mut end = self.tokens[logical_next - 1].end as usize;
                // The node spans the terminating newline when only blanks follow the last
                // token, and with a `\` there the next line as well.
                for line in self.src[end..].split_inclusive('\n') {
                    if !line.ends_with('\n') || !matches!(line.trim(), "" | "\\") {
                        break;
                    }
                    end += line.len();
                    if line.trim().is_empty() {
                        break;
                    }
                }
                self.defs.push(RawDef {
                    name: self.text_at(name).to_owned(),
                    owner: String::new(),
                    kind: SymKind::Macro,
                    start: self.tokens[pos].start as usize,
                    end,
                    name_start: self.tokens[name].start as usize,
                    body_brace: None,
                    doc: self.def_doc(pos),
                });
                self.note()?;
                Ok(logical_next)
            }
            "if" | "elif" => {
                // The condition is a real expression node: its binary/assignment slots
                // carry value references like anywhere else.
                self.walk_expr(directive + 1, logical_next)?;
                Ok(logical_next)
            }
            _ => Ok(logical_next),
        }
    }

    /// One declaration: specifiers, one declarator, then `;`, an initializer or a function
    /// body. `limit` bounds the scan (a for-header segment ends at its `;`); `in_body`
    /// suppresses the file-level variable definition (bindings still emit). Anything
    /// outside the rules bails.
    fn declaration(
        &mut self,
        start: usize,
        limit: usize,
        in_body: bool,
        class_member: bool,
    ) -> Result<usize, ()> {
        let mut pos = start;
        let mut typedef = false;
        let mut first = true;
        let mut kw_types = 0usize;
        let mut prim_words = 0usize;
        let mut struct_specs = 0usize;
        let mut type_words: Vec<String> = Vec::new();
        let mut type_segments = 1usize;
        let mut struct_tag_only: Option<String> = None;
        let mut had_auto = false;
        let mut had_extern = false;
        let mut type_range: Option<(usize, usize)> = None;
        let mut type_qualifier: Option<String> = None;
        let mut type_angles = false;
        loop {
            pos = self.sig(pos);
            if pos >= limit {
                return Err(());
            }
            if self.word_is(pos, "typedef") {
                if !first {
                    return Err(());
                }
                typedef = true;
                first = false;
                pos += 1;
                continue;
            }
            if self.word_is(pos, "struct")
                || self.word_is(pos, "union")
                || self.word_is(pos, "enum")
                || (self.cpp && self.word_is(pos, "class"))
            {
                let is_enum = self.word_is(pos, "enum");
                let (next, tag, had_body, spec_end) = self.specifier(pos)?;
                extend_type(&mut type_range, self.tokens[pos].start as usize, spec_end);
                struct_specs += 1;
                pos = next;
                struct_tag_only = tag.filter(|_| !had_body && !is_enum);
                first = false;
                continue;
            }
            if self.tokens[pos].kind != Tok::Word {
                break;
            }
            let word = self.text_at(pos).to_owned();
            if matches!(
                word.as_str(),
                "__attribute__" | "__declspec" | "_Pragma" | "__asm__" | "asm"
            ) {
                return Err(());
            }
            if let Some(close) = self.alignment(pos) {
                self.walk_expr(self.sig(pos + 1) + 1, close)?;
                type_range = None;
                first = false;
                pos = close + 1;
                continue;
            }
            if is_qualifier_or_storage(&word)
                || (self.cpp
                    && matches!(
                        word.as_str(),
                        "virtual"
                            | "explicit"
                            | "mutable"
                            | "constexpr"
                            | "consteval"
                            | "constinit"
                            | "thread_local"
                    ))
            {
                if word == "extern" {
                    had_extern = true;
                }
                if (is_qualifier(&word) && word != "_Atomic") || (self.cpp && word == "auto") {
                    if word == "auto" {
                        had_auto = true;
                    }
                    extend_type(
                        &mut type_range,
                        self.tokens[pos].start as usize,
                        self.tokens[pos].end as usize,
                    );
                }
                first = false;
                pos += 1;
                continue;
            }
            if self.cpp && word == "operator" {
                return Err(());
            }
            if is_type_keyword(&word) {
                kw_types += 1;
                if is_primitive_word(&word) {
                    prim_words += 1;
                }
                extend_type(
                    &mut type_range,
                    self.tokens[pos].start as usize,
                    self.tokens[pos].end as usize,
                );
                first = false;
                pos += 1;
                continue;
            }
            if self.cpp
                && let Some(chain) = self.scan_type_chain(pos)?
            {
                let (last, type_end, qualifier, angles) = chain;
                type_qualifier = if angles.is_some() {
                    None
                } else {
                    qualifier.clone()
                };
                type_angles = angles.is_some();
                if (kw_types > 0 || !type_words.is_empty() || struct_specs > 0)
                    && self.punct(type_end, b'(')
                {
                    // A qualified declarator after the return type (`void AP::M()`),
                    // not another type specifier.
                    break;
                }
                let last_tok = type_end - 1;
                extend_type(
                    &mut type_range,
                    self.tokens[pos].start as usize,
                    self.tokens[last_tok].end as usize,
                );
                self.refs.push(RawRef {
                    kind: RefKind::Type,
                    name: self.text_at(last).to_owned(),
                    qualifier: if angles.is_some() { None } else { qualifier },
                    byte: self.tokens[last].start as usize,
                    line: self.tokens[last].line,
                    arity: NO_ARITY,
                });
                self.note()?;
                if let Some((open, close)) = angles {
                    self.type_refs_in_range(open + 1, close)?;
                }
                type_segments = (pos..=last).filter(|&i| self.punct(i, b':')).count() / 2 + 1;
                type_words.push(self.text_at(last).to_owned());
                first = false;
                pos = type_end;
                continue;
            }
            // A type-name word is a specifier only when a declarator must follow it; the
            // next word (or `*`) proves that, anything else makes this word the declarator.
            let next = self.sig(pos + 1);
            if next < self.tokens.len()
                && (self.tokens[next].kind == Tok::Word || self.punct(next, b'*'))
            {
                extend_type(
                    &mut type_range,
                    self.tokens[pos].start as usize,
                    self.tokens[pos].end as usize,
                );
                self.refs.push(RawRef {
                    kind: RefKind::Type,
                    name: word.clone(),
                    qualifier: None,
                    byte: self.tokens[pos].start as usize,
                    line: self.tokens[pos].line,
                    arity: NO_ARITY,
                });
                self.note()?;
                type_words.push(word);
                first = false;
                pos += 1;
                continue;
            }
            break;
        }
        if spec_bail(type_words.len(), prim_words, struct_specs, kw_types) {
            return Err(());
        }
        if kw_types == 0 && type_words.is_empty() && struct_specs == 0 && !had_auto {
            // The grammar requires a type specifier; a bare declarator here is a
            // macro-shaped declaration the engine does not parse as one.
            return Err(());
        }
        pos = self.sig(pos);
        if self.punct(pos, b';') {
            // Specifier-only declaration (`struct S { ... };`): definitions already emitted.
            return Ok(pos + 1);
        }
        // One record per declarator: definitions span the whole declaration in the
        // engine, so records emit only once its end is known.
        let def_start = self.tokens[start].start as usize;
        let mut records: Vec<DeclRecord> = Vec::new();
        let mut body_brace: Option<usize> = None;
        let (end, next_pos) = loop {
            let (
                name_idx,
                is_function,
                stars,
                parenthesized,
                array,
                param_bindings,
                after,
                decl_owner,
            ) = self.declarator(pos, 0)?;
            for binding in param_bindings {
                self.bindings.push(binding);
                self.note()?;
            }
            let Some(name_idx) = name_idx else {
                return Err(());
            };
            // Pointer stars around a parenthesized core, by position: stars inside the core
            // before the name (`(*f)(...)`) have no engine pattern; a star before the core
            // (`lua_State *(f)(...)`) bails for definitions because the skim's expression
            // parity on such units is unproven, while the engine extracts it.
            let mut stars_before_core = 0u32;
            // `void (*run)(void)` declares a variable that no pattern takes for a symbol.
            let mut holds_function = false;
            if parenthesized && is_function && !typedef {
                let mut seen_paren = false;
                for index in pos..name_idx {
                    if self.punct(index, b'(') {
                        seen_paren = true;
                    } else if self.punct(index, b'*') {
                        holds_function |= seen_paren;
                        stars_before_core += 1;
                    }
                }
            }
            if typedef {
                // A typedef declarator name is a type_identifier: a type reference
                // unless it is the winning definition's own name (folded at assembly).
                self.refs.push(RawRef {
                    kind: RefKind::Type,
                    name: self.text_at(name_idx).to_owned(),
                    qualifier: None,
                    byte: self.tokens[name_idx].start as usize,
                    line: self.tokens[name_idx].line,
                    arity: NO_ARITY,
                });
                self.note()?;
            }
            let probe = if self.cpp && is_function {
                self.skip_trailing_quals(after)?
            } else {
                self.sig(after)
            };
            let is_init = self.punct(probe, b'=');
            if self.cpp
                && !typedef
                && !had_extern
                && !class_member
                && kw_types == 0
                && struct_specs == 0
                && !had_auto
                && !type_angles
                && type_words.len() == 1
                && type_segments <= 2
                && stars == 0
                && !parenthesized
                && !array
                && !is_function
                && (self.punct(probe, b';')
                    || self.punct(probe, b',')
                    || (probe >= limit && limit < self.tokens.len())
                    || (is_init
                        && self.sig(probe + 1) + 1 < self.tokens.len()
                        && self.tokens[self.sig(probe + 1)].kind == Tok::Word
                        && matches!(
                            self.text_at(self.sig(probe + 1)),
                            value if !is_keywordish(value)
                        )
                        && (self.punct(self.sig(probe + 2), b';')
                            || self.punct(self.sig(probe + 2), b',')
                            || self.punct(self.sig(probe + 2), b')'))))
            {
                self.refs.push(RawRef {
                    kind: RefKind::Call,
                    name: type_words[0].clone(),
                    qualifier: type_qualifier.clone(),
                    byte: self.tokens[name_idx].start as usize,
                    line: self.tokens[name_idx].line,
                    arity: NO_ARITY,
                });
                self.note()?;
            }
            let kind: Option<SymKind> = if typedef {
                if !is_function && !parenthesized && !array {
                    Some(SymKind::Alias)
                } else {
                    None
                }
            } else if holds_function {
                None
            } else if is_function {
                Some(SymKind::Fn)
            } else if stars == 0
                && !parenthesized
                && (!array || is_init)
                && (!self.cpp || is_init)
                && !in_body
                && self.cond_ifdef.last().copied().unwrap_or(true)
            {
                Some(SymKind::Var)
            } else {
                None
            };
            let bind = !typedef && !is_function && !parenthesized && !array && type_range.is_some();
            if self.punct(probe, b'=') {
                let auto_override = if self.cpp
                    && type_range.is_some_and(|(ts, te)| self.src[ts..te].trim() == "auto")
                {
                    self.auto_binding_type(probe)?
                } else {
                    None
                };
                let (next, end_kind) = self.walk_initializer(probe, limit)?;
                records.push((
                    name_idx,
                    kind,
                    bind,
                    None,
                    auto_override,
                    decl_owner.clone(),
                ));
                match end_kind {
                    InitEnd::Comma => {
                        pos = next;
                        continue;
                    }
                    InitEnd::Semi => {
                        break (self.tokens[next - 1].end as usize, next);
                    }
                    InitEnd::Limit => {
                        if limit >= self.tokens.len() {
                            return Err(());
                        }
                        break (self.tokens[next - 1].end as usize, next);
                    }
                }
            } else if self.punct(probe, b'{') {
                if !is_function || !records.is_empty() {
                    return Err(());
                }
                if parenthesized && stars_before_core > 0 {
                    return Err(());
                }
                body_brace = Some(self.tokens[probe].start as usize);
                let close = self.matching(probe, b'{', b'}')?;
                let previous_return = self.current_return.take();
                self.current_return = if self.cpp
                    && stars == 0
                    && kw_types == 0
                    && type_words.len() == 1
                    && type_segments <= 2
                {
                    Some(type_words[0].clone())
                } else {
                    None
                };
                let walked = self.walk_body(probe + 1, close);
                self.current_return = previous_return;
                walked?;
                records.push((name_idx, kind, bind, body_brace, None, decl_owner.clone()));
                break (self.tokens[close].end as usize, close + 1);
            } else if self.punct(probe, b';') {
                records.push((name_idx, kind, bind, None, None, decl_owner.clone()));
                break (self.tokens[probe].end as usize, probe + 1);
            } else if self.punct(probe, b',') {
                records.push((name_idx, kind, bind, None, None, decl_owner.clone()));
                pos = probe + 1;
                continue;
            } else if probe >= limit && limit < self.tokens.len() {
                // A for-header declaration ends at the header boundary.
                records.push((name_idx, kind, bind, None, None, decl_owner.clone()));
                break (self.tokens[after - 1].end as usize, after);
            } else {
                return Err(());
            }
        };
        let doc = self.def_doc(start);
        // The engine keys definition and binding entries by the declaration node, so
        // with several declarators the last matching capture wins and emits one fact.
        let def_rec = records.iter().rposition(|record| record.1.is_some());
        let bind_rec = records.iter().rposition(|record| record.2);
        for (index, (name_idx, kind, bind, rec_body, auto_override, rec_owner)) in
            records.into_iter().enumerate()
        {
            if Some(index) == def_rec
                && let Some(kind) = kind
            {
                self.defs.push(RawDef {
                    name: self.declarator_name_text(name_idx),
                    owner: rec_owner,
                    kind,
                    start: def_start,
                    end,
                    name_start: self.tokens[name_idx].start as usize,
                    body_brace: rec_body,
                    doc: doc.clone(),
                });
                self.note()?;
            }
            if bind
                && Some(index) == bind_rec
                && let Some((type_start, type_end)) = type_range
            {
                let type_text = &self.src[type_start..type_end];
                let type_name = if self.cpp && type_text.trim() == "auto" {
                    auto_override.clone()
                } else {
                    Some(engine::type_name(type_text))
                };
                if let Some(type_name) = type_name {
                    self.bindings.push(RawDeclBinding {
                        position: def_start,
                        name: self.declarator_name_text(name_idx),
                        type_name,
                        line: self.tokens[start].line,
                    });
                    self.note()?;
                }
            }
        }
        if body_brace.is_some() {
            let return_type = if kw_types == 0 && type_words.len() == 1 && type_segments <= 2 {
                Some(type_words[0].clone())
            } else if kw_types == 0 && type_words.is_empty() {
                struct_tag_only.clone()
            } else {
                None
            };
            if let Some(return_type) = return_type {
                self.returns.push((def_start, return_type));
            }
        }
        Ok(next_pos)
    }

    /// Walks an initializer expression from `=` to its depth-zero terminator, emitting
    /// its references. Returns the index after the terminator and which one ended the
    /// initializer: the declaration's `;`, a `,` before the next declarator, or `limit`.
    fn walk_initializer(&mut self, eq: usize, limit: usize) -> Result<(usize, InitEnd), ()> {
        let mut depth = 0i32;
        let mut index = eq + 1;
        let (term, kind) = loop {
            if index >= limit {
                break (limit, InitEnd::Limit);
            }
            if self.punct(index, b'(') || self.punct(index, b'[') || self.punct(index, b'{') {
                depth += 1;
            } else if self.punct(index, b')') || self.punct(index, b']') || self.punct(index, b'}')
            {
                depth -= 1;
                if depth < 0 {
                    return Err(());
                }
            } else if self.punct(index, b',') && depth == 0 {
                break (index, InitEnd::Comma);
            } else if self.punct(index, b';') && depth == 0 {
                break (index, InitEnd::Semi);
            }
            index += 1;
        };
        self.walk_expr_inner(eq + 1, term, true, eq)?;
        Ok(if kind == InitEnd::Limit {
            (term, kind)
        } else {
            (term + 1, kind)
        })
    }

    /// Index of the bracket matching the opener at `open` (`{`/`}` or `[`/`]` pairs only).
    fn matching(&self, open: usize, open_byte: u8, close_byte: u8) -> Result<usize, ()> {
        let mut depth = 0i32;
        let mut index = open;
        while index < self.tokens.len() {
            if self.punct(index, open_byte) {
                depth += 1;
            } else if self.punct(index, close_byte) {
                depth -= 1;
                if depth == 0 {
                    return Ok(index);
                }
            }
            index += 1;
        }
        Err(())
    }

    /// Parses one declarator: pointer prefixes, a parenthesized or plain name, then array
    /// and function suffixes. Returns the name token index, whether a function suffix was
    /// seen, the outer pointer-star count, whether the core was parenthesized, whether an
    /// array suffix was seen, and the index after the declarator. Named parameters bail.
    /// Template parameters between `<` at `open` and the `>` just before `after`:
    /// type parameters carry a type reference for their name, value parameters a
    /// binding like ordinary parameters, and default arguments carry type references.
    fn template_params(&mut self, open: usize, after: usize) -> Bail {
        let Some(close) = self.prev_sig(after) else {
            return Err(());
        };
        if close <= open {
            return Ok(());
        }
        let mut segments: Vec<(usize, usize)> = Vec::new();
        let mut seg_start = open + 1;
        let (mut angles, mut parens, mut brackets, mut braces) = (0i32, 0i32, 0i32, 0i32);
        let mut index = open + 1;
        while index < close {
            let flat = parens == 0 && brackets == 0 && braces == 0;
            if self.punct(index, b'<') {
                if flat {
                    angles += 1;
                }
            } else if self.punct(index, b'>') {
                if flat {
                    angles -= 1;
                    if angles < 0 {
                        return Err(());
                    }
                }
            } else if token_text(self.src, &self.tokens[index]) == ">>" {
                if flat {
                    angles -= 2;
                    if angles < 0 {
                        return Err(());
                    }
                }
            } else if self.punct(index, b'(') {
                parens += 1;
            } else if self.punct(index, b')') {
                parens -= 1;
            } else if self.punct(index, b'[') {
                brackets += 1;
            } else if self.punct(index, b']') {
                brackets -= 1;
            } else if self.punct(index, b'{') {
                braces += 1;
            } else if self.punct(index, b'}') {
                braces -= 1;
            } else if self.punct(index, b',')
                && angles == 0
                && parens == 0
                && brackets == 0
                && braces == 0
            {
                segments.push((seg_start, index));
                seg_start = index + 1;
            }
            index += 1;
        }
        if angles != 0 || parens != 0 || brackets != 0 || braces != 0 {
            return Err(());
        }
        segments.push((seg_start, close));
        for (seg_start, seg_end) in segments {
            self.template_param(seg_start, seg_end)?;
        }
        Ok(())
    }

    /// One template parameter segment `[start, end)`: see `template_params`.
    fn template_param(&mut self, start: usize, end: usize) -> Bail {
        let mut sigs: Vec<usize> = Vec::new();
        let mut index = self.sig(start);
        while index < end {
            sigs.push(index);
            index = self.sig(index + 1);
        }
        if sigs.is_empty() {
            return Ok(());
        }
        if sigs.iter().any(|&token| self.punct(token, b'.')) {
            return Err(());
        }
        let mut eq: Option<usize> = None;
        {
            let (mut angles, mut parens, mut brackets, mut braces) = (0i32, 0i32, 0i32, 0i32);
            for (position, &token) in sigs.iter().enumerate() {
                let flat = parens == 0 && brackets == 0 && braces == 0;
                if self.punct(token, b'<') {
                    if flat {
                        angles += 1;
                    }
                } else if self.punct(token, b'>') {
                    if flat {
                        angles -= 1;
                    }
                } else if token_text(self.src, &self.tokens[token]) == ">>" {
                    if flat {
                        angles -= 2;
                    }
                } else if self.punct(token, b'(') {
                    parens += 1;
                } else if self.punct(token, b')') {
                    parens -= 1;
                } else if self.punct(token, b'[') {
                    brackets += 1;
                } else if self.punct(token, b']') {
                    brackets -= 1;
                } else if self.punct(token, b'{') {
                    braces += 1;
                } else if self.punct(token, b'}') {
                    braces -= 1;
                } else if self.punct(token, b'=')
                    && angles == 0
                    && parens == 0
                    && brackets == 0
                    && braces == 0
                {
                    eq = Some(position);
                    break;
                }
            }
        }
        let head_len = eq.unwrap_or(sigs.len());
        let first = sigs[0];
        if self.tokens[first].kind == Tok::Word
            && matches!(self.text_at(first), "typename" | "class" | "concept")
        {
            if head_len > 1 && self.tokens[sigs[1]].kind == Tok::Word {
                let name = sigs[1];
                self.refs.push(RawRef {
                    kind: RefKind::Type,
                    name: self.text_at(name).to_owned(),
                    qualifier: None,
                    byte: self.tokens[name].start as usize,
                    line: self.tokens[name].line,
                    arity: NO_ARITY,
                });
                self.note()?;
            }
            if let Some(position) = eq {
                self.type_refs_in_range(sigs[position] + 1, end)?;
            }
            return Ok(());
        }
        let head = &sigs[..head_len];
        if head.iter().any(|&token| {
            self.punct(token, b'(') || self.punct(token, b'[') || self.punct(token, b'{')
        }) {
            return Err(());
        }
        let name_pos = head
            .iter()
            .rposition(|&token| self.tokens[token].kind == Tok::Word);
        let named = name_pos.is_some_and(|position| {
            let name = head[position];
            !is_keywordish(self.text_at(name)) && !is_type_keyword(self.text_at(name))
        });
        let mut type_last = head_len;
        if named {
            let name_position = name_pos.unwrap_or_default();
            let mut scan = name_position;
            while scan > 0 {
                let token = head[scan - 1];
                if self.punct(token, b'*')
                    || self.punct(token, b'&')
                    || (self.tokens[token].kind == Tok::Word && is_qualifier(self.text_at(token)))
                {
                    scan -= 1;
                } else {
                    break;
                }
            }
            type_last = scan;
            self.type_refs_in_range(start, head[scan])?;
        } else {
            let head_end = eq.map_or(end, |position| sigs[position]);
            self.type_refs_in_range(start, head_end)?;
        }
        if named && type_last > 0 && eq.is_none() {
            let name = head[name_pos.unwrap_or_default()];
            let type_start = self.tokens[first].start as usize;
            let type_end = self.tokens[head[type_last - 1]].end as usize;
            self.bindings.push(RawDeclBinding {
                position: type_start,
                name: self.text_at(name).to_owned(),
                type_name: engine::type_name(&self.src[type_start..type_end]),
                line: self.tokens[first].line,
            });
            self.note()?;
        }
        if let Some(position) = eq {
            self.type_refs_in_range(sigs[position] + 1, end)?;
        }
        Ok(())
    }

    /// Skips a balanced `<...>` template argument list starting at `open` (`<`):
    /// returns the index after the closing `>`. `>>` closes two levels at once.
    fn skip_angles(&self, open: usize) -> Result<usize, ()> {
        let mut depth = 0i32;
        let mut index = open;
        while index < self.tokens.len() {
            if self.punct(index, b'<') {
                depth += 1;
            } else if self.punct(index, b'>') {
                depth -= 1;
                if depth == 0 {
                    return Ok(self.sig(index + 1));
                }
            } else if token_text(self.src, &self.tokens[index]) == ">>" {
                depth -= 2;
                if depth <= 0 {
                    return Ok(self.sig(index + 1));
                }
            }
            index += 1;
        }
        Err(())
    }

    /// Scans a qualified or templated type at `pos` (a word): returns the last segment
    /// token, the index after the type, the qualifier text for chains of two or more
    /// segments, and the angle range when templated. `None` for a plain single word.
    fn scan_type_chain(&self, pos: usize) -> Result<Option<TypeChain>, ()> {
        let mut segments: Vec<usize> = vec![pos];
        let mut scan = pos;
        loop {
            let colon = self.sig(scan + 1);
            if !self.punct(colon, b':') {
                break;
            }
            let second = self.sig(colon + 1);
            if !self.punct(second, b':') {
                break;
            }
            let word = self.sig(second + 1);
            if word >= self.tokens.len() || self.tokens[word].kind != Tok::Word {
                break;
            }
            segments.push(word);
            scan = word;
        }
        let last = *segments.last().unwrap_or(&pos);
        let after = self.sig(last + 1);
        let mut angles = None;
        let mut type_end = after;
        if self.punct(after, b'<') {
            let end = self.skip_angles(after)?;
            angles = Some((after, end));
            type_end = end;
        }
        if segments.len() < 2 && angles.is_none() {
            return Ok(None);
        }
        let qualifier = if segments.len() > 1 {
            let prev = segments[segments.len() - 2];
            Some(
                self.src[self.tokens[prev].start as usize..self.tokens[prev].end as usize]
                    .to_owned(),
            )
        } else {
            None
        };
        Ok(Some((last, type_end, qualifier, angles)))
    }

    /// Emits type references for the type words in `[start, end)`, collapsing qualified
    /// chains to their last segment with the scope as qualifier (template arguments,
    /// trailing return types, alias right-hand sides, cast type lists in C++).
    fn type_refs_in_range(&mut self, start: usize, end: usize) -> Bail {
        let mut index = start;
        while index < end {
            index = self.sig(index);
            if index >= end {
                break;
            }
            if self.tokens[index].kind == Tok::Word && !is_keywordish(self.text_at(index)) {
                // A continuation segment was emitted with its chain head.
                let continuation = self.prev_sig(index).is_some_and(|prev| {
                    self.punct(prev, b':')
                        && self
                            .prev_sig(prev)
                            .is_some_and(|before| self.punct(before, b':'))
                });
                if continuation {
                    index += 1;
                    continue;
                }
                let mut last = index;
                let mut segment_words: Vec<usize> = vec![index];
                loop {
                    let colon = self.sig(last + 1);
                    if !self.punct(colon, b':') {
                        break;
                    }
                    let second = self.sig(colon + 1);
                    if !self.punct(second, b':') {
                        break;
                    }
                    let word = self.sig(second + 1);
                    if word >= self.tokens.len() || self.tokens[word].kind != Tok::Word {
                        break;
                    }
                    last = word;
                    segment_words.push(word);
                }
                let qualifier = if segment_words.len() > 1 && !self.punct(self.sig(last + 1), b'<')
                {
                    let prev = segment_words[segment_words.len() - 2];
                    Some(
                        self.src[self.tokens[prev].start as usize..self.tokens[prev].end as usize]
                            .to_owned(),
                    )
                } else {
                    None
                };
                self.refs.push(RawRef {
                    kind: RefKind::Type,
                    name: self.text_at(last).to_owned(),
                    qualifier,
                    byte: self.tokens[last].start as usize,
                    line: self.tokens[last].line,
                    arity: NO_ARITY,
                });
                self.note()?;
                index = self.sig(last + 1);
                continue;
            }
            index += 1;
        }
        Ok(())
    }

    /// Skips function trailing qualifiers: `const`, `override`, `final`, `noexcept(...)`,
    /// ref qualifiers and a trailing return type (emitting its type references).
    /// Returns the index of the terminator (`{`, `;`, `:`, `=`).
    fn skip_trailing_quals(&mut self, pos: usize) -> Result<usize, ()> {
        let mut index = pos;
        loop {
            index = self.sig(index);
            if index >= self.tokens.len() {
                return Ok(index);
            }
            if self.tokens[index].kind == Tok::Word {
                let word = self.text_at(index);
                if matches!(word, "const" | "override" | "final") {
                    index += 1;
                    continue;
                }
                if matches!(word, "noexcept" | "throw") && self.punct(self.sig(index + 1), b'(') {
                    let open = self.sig(index + 1);
                    index = self.sig(self.matching(open, b'(', b')')? + 1);
                    continue;
                }
            }
            if self.punct(index, b'&') {
                index = self.sig(index + 1);
                if self.punct(index, b'&') {
                    index = self.sig(index + 1);
                }
                continue;
            }
            if self.punct(index, b'-') && self.punct(self.sig(index + 1), b'>') {
                let start = self.sig(index + 2);
                let mut scan = start;
                let mut depth = 0i32;
                while scan < self.tokens.len() {
                    if depth == 0
                        && (self.punct(scan, b'{')
                            || self.punct(scan, b';')
                            || self.punct(scan, b'='))
                    {
                        break;
                    }
                    if self.punct(scan, b'(') || self.punct(scan, b'[') {
                        depth += 1;
                    } else if self.punct(scan, b')') || self.punct(scan, b']') {
                        depth -= 1;
                    }
                    scan += 1;
                }
                self.type_refs_in_range(start, scan)?;
                index = scan;
                continue;
            }
            return Ok(index);
        }
    }

    /// The binding type an `auto` declaration takes from its initializer under the
    /// C++ patterns: a `new` expression's type, or a capitalized constructor call.
    fn auto_binding_type(&self, eq: usize) -> Result<Option<String>, ()> {
        let value = self.sig(eq + 1);
        if self.word_is(value, "new") {
            let mut scan = self.sig(value + 1);
            if self.punct(scan, b':') {
                let second = self.sig(scan + 1);
                if self.punct(second, b':') {
                    scan = self.sig(second + 1);
                }
            }
            if scan >= self.tokens.len() || self.tokens[scan].kind != Tok::Word {
                return Ok(None);
            }
            let first = scan;
            let mut last = scan;
            loop {
                let colon = self.sig(last + 1);
                if !self.punct(colon, b':') {
                    break;
                }
                let second = self.sig(colon + 1);
                if !self.punct(second, b':') {
                    break;
                }
                let word = self.sig(second + 1);
                if word >= self.tokens.len() || self.tokens[word].kind != Tok::Word {
                    break;
                }
                last = word;
            }
            let mut end = self.tokens[last].end as usize;
            let after = self.sig(last + 1);
            if self.punct(after, b'<') {
                let angles_end = self.skip_angles(after)?;
                end = self.tokens[angles_end - 1].end as usize;
            }
            return Ok(Some(engine::type_name(
                &self.src[self.tokens[first].start as usize..end],
            )));
        }
        if value < self.tokens.len()
            && self.tokens[value].kind == Tok::Word
            && !is_keywordish(self.text_at(value))
            && self
                .text_at(value)
                .bytes()
                .next()
                .is_some_and(|byte| byte.is_ascii_uppercase())
            && self.punct(self.sig(value + 1), b'(')
        {
            return Ok(Some(self.text_at(value).to_owned()));
        }
        Ok(None)
    }

    /// A qualified declarator name (`Class::method`, `ns::Class::~Class`) starting at
    /// `index`: the last segment's token, the owner text before it, and the index after
    /// the chain. `None` when the tokens do not form a chain of at least two segments.
    fn declarator_chain(&self, index: usize) -> Result<Option<(usize, String, usize)>, ()> {
        let mut scan = index;
        let mut leading_colons = false;
        if self.punct(scan, b':') {
            let next = self.sig(scan + 1);
            if !self.punct(next, b':') {
                return Ok(None);
            }
            leading_colons = true;
            scan = self.sig(next + 1);
        }
        let mut segments: Vec<usize> = Vec::new();
        let mut after = scan;
        loop {
            let mut at = after;
            if self.punct(at, b'~') {
                at = self.sig(at + 1);
            }
            if at >= self.tokens.len() || self.tokens[at].kind != Tok::Word {
                break;
            }
            segments.push(at);
            after = self.sig(at + 1);
            let colon = after;
            if self.punct(colon, b':') {
                let second = self.sig(colon + 1);
                if self.punct(second, b':') {
                    after = self.sig(second + 1);
                    continue;
                }
            }
            break;
        }
        if segments.len() > 2 {
            return Err(());
        }
        if segments.len() < 2 {
            if leading_colons && segments.len() == 1 {
                // `::name` has no scope node: no engine definition pattern matches.
                return Err(());
            }
            return Ok(None);
        }
        let last = *segments.last().unwrap_or(&0);
        let prev = segments[segments.len() - 2];
        let owner = self.src
            [self.tokens[segments[0]].start as usize..self.tokens[prev].end as usize]
            .to_owned();
        Ok(Some((last, owner, after)))
    }

    fn declarator(&mut self, pos: usize, depth: usize) -> Result<DeclaratorParts, ()> {
        if depth > 32 {
            return Err(());
        }
        let mut index = self.sig(pos);
        let mut stars = 0u32;
        while self.punct(index, b'*') || (self.cpp && self.punct(index, b'&')) {
            if self.cpp && self.punct(index, b'&') {
                index = self.sig(index + 1);
                if self.punct(index, b'&') {
                    index = self.sig(index + 1);
                }
            } else {
                index = self.sig(index + 1);
            }
            stars += 1;
            while index < self.tokens.len()
                && self.tokens[index].kind == Tok::Word
                && is_qualifier(self.text_at(index))
            {
                index = self.sig(index + 1);
            }
        }
        let mut bindings: Vec<RawDeclBinding> = Vec::new();
        let name: Option<usize>;
        let mut is_function = false;
        let mut parenthesized = false;
        let mut owner = String::new();
        let chain = if self.cpp {
            self.declarator_chain(index)?
        } else {
            None
        };
        if let Some((chain_name, chain_owner, chain_after)) = chain {
            name = Some(chain_name);
            owner = chain_owner;
            index = chain_after;
        } else if self.punct(index, b'(') {
            let (inner_name, inner_function, _, _, _, inner_bindings, after, _) =
                self.declarator(self.sig(index + 1), depth + 1)?;
            bindings.extend(inner_bindings);
            name = inner_name;
            is_function = inner_function;
            parenthesized = true;
            let close = self.sig(after);
            if !self.punct(close, b')') {
                return Err(());
            }
            index = self.sig(close + 1);
        } else if index < self.tokens.len() && self.tokens[index].kind == Tok::Word {
            name = Some(index);
            index = self.sig(index + 1);
        } else if stars > 0 && matches!(self.text_at(index), ")" | "," | "[") {
            // `void **`, `int (*)(void)`: a parameter without a name.
            name = None;
        } else {
            return Err(());
        }
        let mut array = false;
        loop {
            if self.cpp && self.punct(index, b'<') {
                // A template function declarator (`f<T>(...)`) has no engine
                // definition pattern: bail so the engine decides.
                return Err(());
            }
            if self.punct(index, b'[') {
                array = true;
                let close = self.matching(index, b'[', b']')?;
                self.walk_expr(index + 1, close)?;
                index = self.sig(close + 1);
            } else if self.punct(index, b'(') {
                let (next, param_bindings) = self.params(index)?;
                bindings.extend(param_bindings);
                is_function = true;
                index = next;
            } else {
                break;
            }
        }
        Ok((
            name,
            is_function,
            stars,
            parenthesized,
            array,
            bindings,
            index,
            owner,
        ))
    }

    /// Parses a parameter list starting at `(`: entries split at top-level commas, each
    /// parsed as a mini-declaration for its binding. Returns the index after `)` and the
    /// bindings. A bare-identifier entry (K&R parameter list) bails the whole file.
    fn params(&mut self, open: usize) -> Result<(usize, Vec<RawDeclBinding>), ()> {
        let close = self.matching(open, b'(', b')')?;
        let mut bindings = Vec::new();
        let mut entry = self.sig(open + 1);
        while entry < close {
            // Entry end: next top-level comma or the closing paren.
            let mut scan = entry;
            let mut depth = 0i32;
            while scan < close {
                if self.punct(scan, b'(') || self.punct(scan, b'[') || self.punct(scan, b'{') {
                    depth += 1;
                } else if self.punct(scan, b')') || self.punct(scan, b']') || self.punct(scan, b'}')
                {
                    depth -= 1;
                } else if self.punct(scan, b',') && depth == 0 {
                    break;
                }
                scan += 1;
            }
            if let Some(binding) = self.param_entry(entry, scan)? {
                bindings.push(binding);
            }
            entry = self.sig(scan + 1);
            if self.punct(scan, b')') || scan >= close {
                break;
            }
        }
        Ok((self.sig(close + 1), bindings))
    }

    /// One parameter entry as a mini-declaration over `[start, end)`. Returns its binding
    /// when the declarator is a plain or single-pointer name with a type; `None` for
    /// unnamed, variadic, array, parenthesized or function parameters.
    fn param_entry(&mut self, start: usize, end: usize) -> Result<Option<RawDeclBinding>, ()> {
        let mut pos = start;
        let mut type_range: Option<(usize, usize)> = None;
        let mut had_type = false;
        let mut tw = 0usize;
        let mut prim = 0usize;
        let mut structs = 0usize;
        let mut kws = 0usize;
        loop {
            pos = self.sig(pos);
            if pos >= end {
                return if spec_bail(tw, prim, structs, kws) {
                    Err(())
                } else {
                    Ok(None)
                };
            }
            if self.word_is(pos, "struct")
                || self.word_is(pos, "union")
                || self.word_is(pos, "enum")
                || (self.cpp && self.word_is(pos, "class"))
            {
                let (next, _, _, spec_end) = self.specifier(pos)?;
                extend_type(&mut type_range, self.tokens[pos].start as usize, spec_end);
                structs += 1;
                had_type = true;
                pos = next;
                continue;
            }
            if self.tokens[pos].kind != Tok::Word {
                break;
            }
            let word = self.text_at(pos).to_owned();
            if matches!(
                word.as_str(),
                "__attribute__" | "__declspec" | "_Pragma" | "__asm__" | "asm"
            ) {
                return Err(());
            }
            if is_qualifier(&word) {
                extend_type(
                    &mut type_range,
                    self.tokens[pos].start as usize,
                    self.tokens[pos].end as usize,
                );
                pos += 1;
                continue;
            }
            if is_qualifier_or_storage(&word) {
                pos += 1;
                continue;
            }
            if is_type_keyword(&word) {
                kws += 1;
                if is_primitive_word(&word) {
                    prim += 1;
                }
                extend_type(
                    &mut type_range,
                    self.tokens[pos].start as usize,
                    self.tokens[pos].end as usize,
                );
                had_type = true;
                pos += 1;
                continue;
            }
            if self.cpp
                && let Some(chain) = self.scan_type_chain(pos)?
            {
                let (last, type_end, qualifier, angles) = chain;
                let last_tok = type_end - 1;
                extend_type(
                    &mut type_range,
                    self.tokens[pos].start as usize,
                    self.tokens[last_tok].end as usize,
                );
                had_type = true;
                tw += 1;
                self.refs.push(RawRef {
                    kind: RefKind::Type,
                    name: self.text_at(last).to_owned(),
                    qualifier: if angles.is_some() { None } else { qualifier },
                    byte: self.tokens[last].start as usize,
                    line: self.tokens[last].line,
                    arity: NO_ARITY,
                });
                self.note()?;
                if let Some((open, close_angles)) = angles {
                    self.type_refs_in_range(open + 1, close_angles)?;
                }
                pos = type_end;
                continue;
            }
            let next = self.sig(pos + 1);
            if next < end
                && (self.tokens[next].kind == Tok::Word
                    || self.punct(next, b'*')
                    || (self.cpp && self.punct(next, b'&')))
            {
                extend_type(
                    &mut type_range,
                    self.tokens[pos].start as usize,
                    self.tokens[pos].end as usize,
                );
                had_type = true;
                tw += 1;
                self.refs.push(RawRef {
                    kind: RefKind::Type,
                    name: word.clone(),
                    qualifier: None,
                    byte: self.tokens[pos].start as usize,
                    line: self.tokens[pos].line,
                    arity: NO_ARITY,
                });
                self.note()?;
                pos += 1;
                continue;
            }
            break;
        }
        if spec_bail(tw, prim, structs, kws) {
            return Err(());
        }
        pos = self.sig(pos);
        if pos >= end || self.punct(pos, b'.') {
            return Ok(None);
        }
        let (name_idx, is_function, _, parenthesized, array, nested, after, _) =
            self.declarator(pos, 0)?;
        for binding in nested {
            self.bindings.push(binding);
            self.note()?;
        }
        if self.sig(after) < end {
            return Err(());
        }
        let Some(name_idx) = name_idx else {
            return Ok(None);
        };
        if !had_type {
            // A bare identifier entry: a K&R parameter list this slice does not reproduce.
            return Err(());
        }
        if is_function || parenthesized || array {
            return Ok(None);
        }
        let Some((type_start, type_end)) = type_range else {
            return Ok(None);
        };
        self.note()?;
        Ok(Some(RawDeclBinding {
            position: self.tokens[start].start as usize,
            name: self.text_at(name_idx).to_owned(),
            type_name: engine::type_name(&self.src[type_start..type_end]),
            line: self.tokens[start].line,
        }))
    }

    /// Parses a struct/union/enum specifier at `pos`. Returns the index after it, the tag
    /// name when present, and whether a body was present. A tagged body emits the type
    /// definition; enum bodies also emit enumerators, struct/union bodies emit fields.
    fn specifier(&mut self, pos: usize) -> Result<(usize, Option<String>, bool, usize), ()> {
        let is_enum = self.word_is(pos, "enum");
        let is_class = self.cpp && self.word_is(pos, "class");
        let mut index = self.sig(pos + 1);
        if is_enum
            && index < self.tokens.len()
            && self.tokens[index].kind == Tok::Word
            && matches!(self.text_at(index), "class" | "struct")
        {
            index = self.sig(index + 1);
        }
        let mut tag: Option<usize> = None;
        let mut qualified_owner = String::new();
        if index < self.tokens.len() && self.tokens[index].kind == Tok::Word {
            let first = index;
            let mut last = index;
            let mut owner_end = self.tokens[last].end as usize;
            index = self.sig(last + 1);
            if self.cpp {
                loop {
                    let colon = index;
                    if !self.punct(colon, b':') {
                        break;
                    }
                    let second = self.sig(colon + 1);
                    if !self.punct(second, b':') {
                        break;
                    }
                    let next = self.sig(second + 1);
                    if next >= self.tokens.len() || self.tokens[next].kind != Tok::Word {
                        break;
                    }
                    owner_end = self.tokens[last].end as usize;
                    last = next;
                    index = self.sig(last + 1);
                }
            }
            tag = Some(last);
            if last != first {
                qualified_owner = self.src[self.tokens[first].start as usize..owner_end].to_owned();
            }
        }
        if is_class && self.word_is(index, "final") {
            index = self.sig(index + 1);
        }
        let mut body_open: Option<usize> = None;
        if self.punct(index, b'{') {
            body_open = Some(index);
        } else if self.cpp && self.punct(index, b':') {
            // Base clause (class/struct) or underlying type (enum) up to the body.
            let clause = self.sig(index + 1);
            let mut scan = clause;
            let mut depth = 0i32;
            while scan < self.tokens.len() {
                if depth == 0 && (self.punct(scan, b'{') || self.punct(scan, b';')) {
                    break;
                }
                if self.punct(scan, b'(') || self.punct(scan, b'[') {
                    depth += 1;
                } else if self.punct(scan, b')') || self.punct(scan, b']') {
                    depth -= 1;
                }
                scan += 1;
            }
            if scan >= self.tokens.len() {
                return Err(());
            }
            if self.punct(scan, b'{') {
                if is_enum {
                    self.type_refs_in_range(clause, scan)?;
                } else {
                    self.base_clause_refs(clause, scan)?;
                }
                index = scan;
                body_open = Some(scan);
            } else {
                index = scan;
            }
        }
        if let Some(open) = body_open {
            let index = open;
            let close = self.matching(index, b'{', b'}')?;
            let tag_name = tag.map(|t| self.text_at(t).to_owned());
            if let Some(tag_idx) = tag {
                self.refs.push(RawRef {
                    kind: RefKind::Type,
                    name: self.text_at(tag_idx).to_owned(),
                    qualifier: None,
                    byte: self.tokens[tag_idx].start as usize,
                    line: self.tokens[tag_idx].line,
                    arity: NO_ARITY,
                });
                self.note()?;
                self.defs.push(RawDef {
                    name: self.text_at(tag_idx).to_owned(),
                    owner: qualified_owner.clone(),
                    kind: if is_enum {
                        SymKind::Enum
                    } else if is_class {
                        SymKind::Class
                    } else {
                        SymKind::Struct
                    },
                    start: self.tokens[pos].start as usize,
                    end: self.tokens[close].end as usize,
                    name_start: self.tokens[tag_idx].start as usize,
                    body_brace: Some(self.tokens[index].start as usize),
                    doc: self.def_doc(pos),
                });
                self.note()?;
            }
            if is_enum {
                self.enumerators(index + 1, close)?;
            } else if self.cpp {
                self.class_body(index + 1, close)?;
            } else {
                self.fields(index + 1, close, false)?;
            }
            return Ok((
                self.sig(close + 1),
                tag_name,
                true,
                self.tokens[close].end as usize,
            ));
        }
        let Some(tag_idx) = tag else {
            return Err(());
        };
        self.refs.push(RawRef {
            kind: RefKind::Type,
            name: self.text_at(tag_idx).to_owned(),
            qualifier: None,
            byte: self.tokens[tag_idx].start as usize,
            line: self.tokens[tag_idx].line,
            arity: NO_ARITY,
        });
        self.note()?;
        Ok((
            index,
            Some(self.text_at(tag_idx).to_owned()),
            false,
            self.tokens[tag_idx].end as usize,
        ))
    }

    /// Emits one field candidate per field declaration between the braces at `open`/`close`:
    /// the last declarator shaped like the `@field` patterns (plain or single-pointer name)
    /// wins, mirroring the engine's per-node entry keyed by the declaration node.
    fn fields(&mut self, mut pos: usize, close: usize, one: bool) -> Bail {
        while pos < close {
            pos = self.sig(pos);
            if pos >= close {
                break;
            }
            if self.punct(pos, b';') {
                pos += 1;
                continue;
            }
            let fstart = pos;
            let mut type_range: Option<(usize, usize)> = None;
            let mut tw = 0usize;
            let mut prim = 0usize;
            let mut structs = 0usize;
            let mut kws = 0usize;
            let mut is_static = false;
            let mut is_const = false;
            let mut members: Vec<usize> = Vec::new();
            loop {
                pos = self.sig(pos);
                if pos >= close {
                    return Err(());
                }
                if self.word_is(pos, "struct")
                    || self.word_is(pos, "union")
                    || self.word_is(pos, "enum")
                {
                    let (next, _, _, spec_end) = self.specifier(pos)?;
                    extend_type(&mut type_range, self.tokens[pos].start as usize, spec_end);
                    structs += 1;
                    pos = next;
                    continue;
                }
                if self.tokens[pos].kind != Tok::Word {
                    break;
                }
                if let Some(end) = self.alignment(pos) {
                    self.walk_expr(self.sig(pos + 1) + 1, end)?;
                    pos = end + 1;
                    continue;
                }
                let word = self.text_at(pos).to_owned();
                if matches!(
                    word.as_str(),
                    "__attribute__" | "__declspec" | "_Pragma" | "__asm__" | "asm" | "typedef"
                ) {
                    return Err(());
                }
                if is_qualifier_or_storage(&word) {
                    is_static |= word == "static";
                    is_const |= word.starts_with("const");
                    if is_qualifier(&word) && word != "_Atomic" {
                        extend_type(
                            &mut type_range,
                            self.tokens[pos].start as usize,
                            self.tokens[pos].end as usize,
                        );
                    }
                    pos += 1;
                    continue;
                }
                if is_type_keyword(&word) {
                    kws += 1;
                    if is_primitive_word(&word) {
                        prim += 1;
                    }
                    extend_type(
                        &mut type_range,
                        self.tokens[pos].start as usize,
                        self.tokens[pos].end as usize,
                    );
                    pos += 1;
                    continue;
                }
                if self.cpp
                    && let Some(chain) = self.scan_type_chain(pos)?
                {
                    let (last, type_end, qualifier, angles) = chain;
                    let last_tok = type_end - 1;
                    extend_type(
                        &mut type_range,
                        self.tokens[pos].start as usize,
                        self.tokens[last_tok].end as usize,
                    );
                    tw += 1;
                    self.refs.push(RawRef {
                        kind: RefKind::Type,
                        name: self.text_at(last).to_owned(),
                        qualifier: if angles.is_some() { None } else { qualifier },
                        byte: self.tokens[last].start as usize,
                        line: self.tokens[last].line,
                        arity: NO_ARITY,
                    });
                    self.note()?;
                    if let Some((open, close_angles)) = angles {
                        self.type_refs_in_range(open + 1, close_angles)?;
                    }
                    pos = type_end;
                    continue;
                }
                let next = self.sig(pos + 1);
                if next < close
                    && (self.tokens[next].kind == Tok::Word
                        || self.punct(next, b'*')
                        || (self.cpp && self.punct(next, b'&')))
                {
                    extend_type(
                        &mut type_range,
                        self.tokens[pos].start as usize,
                        self.tokens[pos].end as usize,
                    );
                    tw += 1;
                    self.refs.push(RawRef {
                        kind: RefKind::Type,
                        name: word,
                        qualifier: None,
                        byte: self.tokens[pos].start as usize,
                        line: self.tokens[pos].line,
                        arity: NO_ARITY,
                    });
                    self.note()?;
                    pos += 1;
                    continue;
                }
                break;
            }
            if spec_bail(tw, prim, structs, kws) {
                return Err(());
            }
            pos = self.sig(pos);
            if !self.cpp
                && type_range.is_none()
                && pos < close
                && self.tokens[pos].kind == Tok::Word
                && self.punct(self.sig(pos + 1), b';')
            {
                // `CommonHeader;`: a macro that stands for fields.
                self.push_ref(RefKind::Type, pos)?;
                pos = self.sig(pos + 1) + 1;
                continue;
            }
            if pos >= close {
                return Err(());
            }
            if self.punct(pos, b';') {
                pos += 1;
                continue;
            }
            let mut candidate: Option<String> = None;
            loop {
                pos = self.sig(pos);
                if self.punct(pos, b':') {
                    // Anonymous bitfield: no declarator name.
                    pos = self.skip_field_width(pos + 1, close)?;
                } else {
                    let (name_idx, is_function, _, parenthesized, array, param_bindings, after, _) =
                        self.declarator(pos, 0)?;
                    for binding in param_bindings {
                        self.bindings.push(binding);
                        self.note()?;
                    }
                    if after > close {
                        return Err(());
                    }
                    if !is_function
                        && !parenthesized
                        && (!array || self.cpp)
                        && let Some(name_idx) = name_idx
                    {
                        candidate = Some(self.text_at(name_idx).to_owned());
                    }
                    if is_static && self.cpp && !is_function {
                        // `static Row **rows`, `static int &count`: rare, left to the grammar.
                        let plain = !parenthesized
                            && !self.punct(pos, b'&')
                            && !(self.punct(pos, b'*') && self.punct(self.sig(pos + 1), b'*'));
                        members.push(name_idx.filter(|_| plain).ok_or(())?);
                    }
                    pos = self.sig(after);
                    if self.punct(pos, b':') {
                        pos = self.skip_field_width(pos + 1, close)?;
                    }
                }
                pos = self.sig(pos);
                if self.punct(pos, b',') {
                    pos += 1;
                    continue;
                }
                if self.punct(pos, b';') {
                    pos += 1;
                    break;
                }
                return Err(());
            }
            for name_idx in members {
                self.defs.push(RawDef {
                    name: self.text_at(name_idx).to_owned(),
                    owner: String::new(),
                    kind: if is_const {
                        SymKind::Const
                    } else {
                        SymKind::Var
                    },
                    start: self.tokens[fstart].start as usize,
                    end: self.tokens[pos - 1].end as usize,
                    name_start: self.tokens[name_idx].start as usize,
                    body_brace: None,
                    doc: self.def_doc(fstart),
                });
                self.note()?;
            }
            if let (Some(name), Some((type_start, type_end))) = (candidate, type_range) {
                self.raw_fields.push(RawField {
                    position: self.tokens[fstart].start as usize,
                    name,
                    type_name: engine::type_name(&self.src[type_start..type_end]),
                });
                self.note()?;
            }
            if one {
                return Ok(());
            }
        }
        Ok(())
    }

    /// Skips a bitfield width expression up to (not past) the `,` or `;` at depth zero.
    fn skip_field_width(&self, mut pos: usize, close: usize) -> Result<usize, ()> {
        let mut depth = 0i32;
        while pos < close {
            if self.punct(pos, b'(') || self.punct(pos, b'[') || self.punct(pos, b'{') {
                depth += 1;
            } else if self.punct(pos, b')') || self.punct(pos, b']') || self.punct(pos, b'}') {
                depth -= 1;
                if depth < 0 {
                    return Err(());
                }
            } else if (self.punct(pos, b',') || self.punct(pos, b';')) && depth == 0 {
                return Ok(pos);
            }
            pos += 1;
        }
        Err(())
    }

    /// Emits one constant definition per enumerator between the braces at `open`/`close`.
    fn enumerators(&mut self, mut index: usize, close: usize) -> Bail {
        while index < close {
            index = self.sig(index);
            if index >= close {
                break;
            }
            if self.punct(index, b',') {
                index += 1;
                continue;
            }
            if self.tokens[index].kind != Tok::Word {
                return Err(());
            }
            let name_idx = index;
            let mut depth = 0i32;
            let mut last_end = self.tokens[name_idx].end as usize;
            let mut scan = name_idx + 1;
            while scan < close {
                if self.punct(scan, b'{') {
                    return Err(());
                }
                if self.punct(scan, b'(') || self.punct(scan, b'[') {
                    depth += 1;
                } else if self.punct(scan, b')') || self.punct(scan, b']') {
                    depth -= 1;
                    if depth < 0 {
                        return Err(());
                    }
                } else if self.punct(scan, b',') && depth == 0 {
                    break;
                }
                if !matches!(self.tokens[scan].kind, Tok::LineComment | Tok::BlockComment) {
                    last_end = self.tokens[scan].end as usize;
                }
                scan += 1;
            }
            self.defs.push(RawDef {
                name: self.text_at(name_idx).to_owned(),
                owner: String::new(),
                kind: SymKind::Const,
                start: self.tokens[name_idx].start as usize,
                end: last_end,
                name_start: self.tokens[name_idx].start as usize,
                body_brace: None,
                doc: self.def_doc(name_idx),
            });
            self.note()?;
            index = scan;
        }
        Ok(())
    }

    /// Previous non-comment token index before `index`.
    fn prev_sig(&self, index: usize) -> Option<usize> {
        let mut pos = index;
        while pos > 0 {
            pos -= 1;
            if !matches!(self.tokens[pos].kind, Tok::LineComment | Tok::BlockComment) {
                return Some(pos);
            }
        }
        None
    }

    /// The byte of a punctuation token (single-byte by lexer construction).
    fn punct_byte(&self, index: usize) -> u8 {
        self.src
            .as_bytes()
            .get(self.tokens[index].start as usize)
            .copied()
            .unwrap_or_default()
    }

    /// Whether the token at `index` can end an operand (a word that is no keyword, a
    /// literal, or a closing bracket): the test that separates binary from unary operators.
    fn operand_end(&self, index: usize) -> bool {
        match self.tokens[index].kind {
            Tok::Word => {
                !is_keywordish(self.text_at(index)) || is_type_keyword(self.text_at(index))
            }
            Tok::Number | Tok::Str | Tok::Rune | Tok::RawStr => true,
            Tok::Punct => self.punct(index, b')') || self.punct(index, b']'),
            _ => false,
        }
    }

    fn push_ref(&mut self, kind: RefKind, index: usize) -> Bail {
        // The grammar has nodes of their own for these.
        if kind == RefKind::Value && matches!(self.text_at(index), "TRUE" | "FALSE") {
            return Ok(());
        }
        self.refs.push(RawRef {
            kind,
            name: self.text_at(index).to_owned(),
            qualifier: None,
            byte: self.tokens[index].start as usize,
            line: self.tokens[index].line,
            arity: NO_ARITY,
        });
        self.note()
    }

    /// The receiver text of a field call `recv.name(...)`: the argument of the enclosing
    /// field expression, scanned backwards over its postfix chain. A receiver longer
    /// than the engine's qualifier budget bails (the engine tags such chains instead).
    fn call_qualifier(&self, word_idx: usize) -> Result<Option<String>, ()> {
        let Some(dot) = self.prev_sig(word_idx) else {
            return Ok(None);
        };
        let recv_end = if self.punct(dot, b'.') {
            self.prev_sig(dot)
        } else if self.punct(dot, b'>') {
            match self.prev_sig(dot) {
                Some(minus) if self.punct(minus, b'-') => self.prev_sig(minus),
                _ => None,
            }
        } else {
            None
        };
        let Some(mut pos) = recv_end else {
            return Ok(None);
        };
        loop {
            if self.punct(pos, b']') || self.punct(pos, b')') {
                let (open_b, close_b) = if self.punct(pos, b']') {
                    (b'[', b']')
                } else {
                    (b'(', b')')
                };
                let Some(opener) = self.backward_match(pos, open_b, close_b) else {
                    return Ok(None);
                };
                pos = opener;
                match self.prev_sig(pos) {
                    Some(p) if self.tokens[p].kind == Tok::Word => {
                        pos = p;
                    }
                    // `static_cast<Store*>(raw)->open()`
                    Some(p) if self.cpp && self.punct(p, b'>') => {
                        let name = self
                            .backward_match(p, b'<', b'>')
                            .and_then(|open| self.prev_sig(open))
                            .filter(|&name| self.tokens[name].kind == Tok::Word);
                        let Some(name) = name else { break };
                        pos = name;
                    }
                    _ => break,
                }
                continue;
            }
            if self.tokens[pos].kind == Tok::Word
                || matches!(self.tokens[pos].kind, Tok::Number | Tok::Str | Tok::Rune)
            {
                match self.prev_sig(pos) {
                    Some(p) if self.punct(p, b'.') => {
                        let Some(back) = self.prev_sig(p) else {
                            break;
                        };
                        pos = back;
                    }
                    Some(p) if self.punct(p, b'>') => match self.prev_sig(p) {
                        Some(m) if self.punct(m, b'-') => {
                            let Some(back) = self.prev_sig(m) else {
                                break;
                            };
                            pos = back;
                        }
                        _ => break,
                    },
                    // `std::move(store)->open()`
                    Some(p) if self.cpp && self.punct(p, b':') => {
                        let scope = self
                            .prev_sig(p)
                            .filter(|&colon| self.punct(colon, b':'))
                            .and_then(|colon| self.prev_sig(colon))
                            .filter(|&scope| self.tokens[scope].kind == Tok::Word);
                        let Some(scope) = scope else { break };
                        pos = scope;
                    }
                    _ => break,
                }
                continue;
            }
            break;
        }
        let start = self.tokens[pos].start as usize;
        let end = self.tokens[recv_end.unwrap_or_default()].end as usize;
        let text = &self.src[start..end];
        if text.len() > facts::QUALIFIER_TEXT_BUDGET {
            return Err(());
        }
        Ok(Some(facts::clip_space(text, facts::QUALIFIER_TEXT_BUDGET)))
    }

    /// Index of the opener matching the closer at `close_idx`, scanning backwards.
    fn backward_match(&self, close_idx: usize, open_b: u8, close_b: u8) -> Option<usize> {
        let mut depth = 0i32;
        let mut pos = close_idx;
        loop {
            if self.punct(pos, close_b) {
                depth += 1;
            } else if self.punct(pos, open_b) {
                depth -= 1;
                if depth == 0 {
                    return Some(pos);
                }
            }
            pos = self.prev_sig(pos)?;
        }
    }

    /// Whether a segment cannot be a grammar expression: empty beside siblings, or
    /// ending in a dangling operator (the `cast(Type*, x)` macro shape, and lone
    /// operators like `f(+)`, which the grammar rejects inside a call).
    fn seg_bad(&self, start: usize, end: usize, siblings: bool) -> bool {
        let mut last: Option<usize> = None;
        let mut all_keyword = true;
        let mut all_type_word = true;
        let mut words = 0usize;
        let mut any = false;
        for index in start..end {
            if !matches!(
                self.tokens[index].kind,
                Tok::LineComment | Tok::BlockComment
            ) {
                last = Some(index);
                any = true;
                if self.tokens[index].kind != Tok::Word || !is_keywordish(self.text_at(index)) {
                    all_keyword = false;
                }
                if self.tokens[index].kind == Tok::Word {
                    words += 1;
                    if !is_type_keyword(self.text_at(index)) {
                        all_type_word = false;
                    }
                }
            }
        }
        // A lone type word is a complete argument in the grammar (`f(int)` keeps a
        // value reference for `int`, measured); two or more keyword words, or one
        // non-type keyword, cannot be an expression.
        if any && all_keyword && (words > 1 || !all_type_word) {
            return true;
        }
        let Some(index) = last else {
            return siblings;
        };
        if self.tokens[index].kind != Tok::Punct {
            return false;
        }
        let byte = self.punct_byte(index);
        if byte == b'>' && self.cpp {
            // A template-type segment (`Foo<int>`, `ns::Foo<int>`) ends at its `>`.
            let first = self.sig(start);
            if first < end
                && self.tokens[first].kind == Tok::Word
                && let Ok(Some((_, type_end, _, angles))) = self.scan_type_chain(first)
                && angles.is_some()
                && type_end >= end
            {
                return false;
            }
        }
        if !matches!(
            byte,
            b'+' | b'-'
                | b'*'
                | b'/'
                | b'%'
                | b'<'
                | b'>'
                | b'='
                | b'&'
                | b'|'
                | b'^'
                | b'~'
                | b'!'
                | b'?'
                | b':'
                | b'.'
        ) {
            return false;
        }
        // Postfix `++`/`--` ends a valid operand.
        if matches!(byte, b'+' | b'-')
            && self.prev_sig(index).is_some_and(|p| {
                self.punct(p, byte) && self.tokens[p].end == self.tokens[index].start
            })
        {
            return false;
        }
        true
    }

    /// Whether the word at `index` is a GNU label address (`&&label`): two `&` with no
    /// operand before them. The grammar has no such expression here.
    fn is_label_address(&self, index: usize) -> bool {
        let Some(first) = self.prev_sig(index) else {
            return false;
        };
        if !self.punct(first, b'&') {
            return false;
        }
        let Some(second) = self.prev_sig(first) else {
            return false;
        };
        if !self.punct(second, b'&') {
            return false;
        }
        self.prev_sig(second).is_none_or(|p| !self.operand_end(p))
    }

    /// Whether the word at `index` heads the operand of a cast: only unary operators
    /// between it and the cast's closing paren, or it is the sole token of a
    /// parenthesized cast operand (`(T)(x)`, `(T)((x))`).
    fn after_cast(&self, index: usize) -> bool {
        let mut pos = match self.prev_sig(index) {
            Some(p) => p,
            None => return false,
        };
        while self.tokens[pos].kind == Tok::Punct
            && matches!(
                self.punct_byte(pos),
                b'+' | b'-' | b'*' | b'&' | b'!' | b'~'
            )
        {
            let Some(prev) = self.prev_sig(pos) else {
                return false;
            };
            pos = prev;
        }
        if self.punct(pos, b')') {
            return self.cast_close(pos);
        }
        if !self.punct(pos, b'(') {
            return false;
        }
        let Ok(mut close) = self.matching(pos, b'(', b')') else {
            return false;
        };
        if self.sig(index + 1) != close {
            return false;
        }
        let mut inner_open = pos;
        loop {
            let Some(mut q) = self.prev_sig(inner_open) else {
                return false;
            };
            while self.tokens[q].kind == Tok::Punct
                && matches!(self.punct_byte(q), b'+' | b'-' | b'*' | b'&' | b'!' | b'~')
            {
                let Some(prev) = self.prev_sig(q) else {
                    return false;
                };
                q = prev;
            }
            if self.punct(q, b')') {
                return self.cast_close(q);
            }
            if !self.punct(q, b'(') {
                return false;
            }
            let Ok(outer_close) = self.matching(q, b'(', b')') else {
                return false;
            };
            if self.sig(q + 1) != inner_open || self.sig(close + 1) != outer_close {
                return false;
            }
            inner_open = q;
            close = outer_close;
        }
    }

    /// Whether the `)` at `index` closes a cast group.
    fn cast_close(&self, index: usize) -> bool {
        match self.backward_match(index, b'(', b')') {
            Some(open) => self.is_cast_paren(open, index),
            None => false,
        }
    }

    /// Whether the word in front belongs to a directive on an earlier line (`#ifdef X`).
    fn on_directive(&self, word: usize, next: usize) -> bool {
        let line = self.tokens[word].line;
        let mut first = word;
        while first > 0 && self.tokens[first - 1].line == line {
            first -= 1;
        }
        self.punct(first, b'#') && self.tokens[next].line > line
    }

    /// Whether an operand of the same expression ends right before the token.
    fn follows_operand(&self, index: usize) -> bool {
        self.prev_sig(index).is_some_and(|p| {
            self.operand_end(p) && !self.closes_header(p) && !self.on_directive(p, index)
        })
    }

    /// Whether the parenthesis ends the header of `if (x) *y = z;`.
    fn closes_header(&self, close: usize) -> bool {
        self.punct(close, b')')
            && self
                .backward_match(close, b'(', b')')
                .and_then(|open| self.prev_sig(open))
                .is_some_and(|word| matches!(self.text_at(word), "if" | "while" | "for" | "switch"))
    }

    /// The reference kind a plain word carries in expression position, by the neighboring
    /// significant tokens (the `c.scm` value slots, token-wise): type after `struct` and
    /// friends, values as binary/assignment/conditional operands and after `return`/`case`,
    /// pointer-expression values after a plain `=`; field names and operands of unary,
    /// subscript, parenthesized and place expressions carry none.
    fn word_ref_kind(
        &self,
        index: usize,
        end: usize,
        ternary: bool,
        assign_ok: bool,
        init_eq: usize,
    ) -> Option<RefKind> {
        if is_keywordish(self.text_at(index)) && !is_type_keyword(self.text_at(index)) {
            return None;
        }
        if self.after_cast(index) {
            return None;
        }
        // `L'x'` is one literal.
        if self.tokens.get(index + 1).is_some_and(|next| {
            matches!(next.kind, Tok::Rune | Tok::Str) && next.start == self.tokens[index].end
        }) {
            return None;
        }
        // `n++ < 9`: the operand is the update, not the name.
        let sign = self.sig(index + 1);
        if (self.punct(sign, b'+') || self.punct(sign, b'-'))
            && sign + 1 < self.tokens.len()
            && self.punct(sign + 1, self.punct_byte(sign))
            && self.tokens[sign].end == self.tokens[sign + 1].start
        {
            return None;
        }
        // A word heading a field, subscript or arrow expression is never itself the
        // identifier node a value slot captures.
        let head = self.sig(index + 1);
        if head < end && (self.punct(head, b'.') || self.punct(head, b'[')) {
            return None;
        }
        if head < end && self.punct(head, b'-') {
            let after = self.sig(head + 1);
            if after < self.tokens.len()
                && self.punct(after, b'>')
                && self.tokens[index].end == self.tokens[head].start
                && self.tokens[head].end == self.tokens[after].start
            {
                return None;
            }
        }
        let prev = self.prev_sig(index);
        let next = {
            let candidate = self.sig(index + 1);
            (candidate < end).then_some(candidate)
        };
        let ends_value = next.is_none_or(|n| matches!(self.text_at(n), ";" | "," | ")" | "}"));
        if let Some(p) = prev
            && self.tokens[p].kind == Tok::Word
            && matches!(self.text_at(p), "struct" | "union" | "enum")
        {
            return Some(RefKind::Type);
        }
        if let Some(p) = prev {
            if self.tokens[p].kind == Tok::Punct {
                let byte = self.punct_byte(p);
                if matches!(byte, b'.' | b'!' | b'~') {
                    return None;
                }
                if byte == b'>' && self.prev_sig(p).is_some_and(|pp| self.punct(pp, b'-')) {
                    return None;
                }
                if byte == b'&' && self.prev_sig(p).is_some_and(|pp| self.punct(pp, b'&')) {
                    return Some(RefKind::Value);
                }
                if byte == b'*' || byte == b'&' {
                    let unary = !self.follows_operand(p);
                    if unary {
                        if assign_ok
                            && let Some(eq) = self.prev_sig(p)
                            && self.punct(eq, b'=')
                        {
                            let equality = self.prev_sig(eq).is_some_and(|x| {
                                self.punct(x, b'=')
                                    || self.punct(x, b'!')
                                    || self.punct(x, b'<')
                                    || self.punct(x, b'>')
                            });
                            if !equality && eq != init_eq && ends_value {
                                return Some(RefKind::Value);
                            }
                        }
                        return None;
                    }
                }
                if matches!(
                    byte,
                    b'+' | b'-' | b'*' | b'/' | b'%' | b'&' | b'|' | b'^' | b'<' | b'>'
                ) {
                    let before = self.prev_sig(p);
                    let doubled = matches!(byte, b'<' | b'>' | b'&' | b'|')
                        && before.is_some_and(|x| self.punct(x, byte));
                    let postfix = before.is_some_and(|x| {
                        matches!(self.text_at(x), "+" | "-")
                            && x > 0
                            && self.text_at(x - 1) == self.text_at(x)
                            && self.tokens[x - 1].end == self.tokens[x].start
                            && self.prev_sig(x - 1).is_some_and(|o| self.operand_end(o))
                    });
                    if doubled || postfix || self.follows_operand(p) {
                        return Some(RefKind::Value);
                    }
                    return None;
                }
                if byte == b'=' {
                    let compared = self.prev_sig(p).is_some_and(|x| {
                        matches!(self.text_at(x), "=" | "!" | "<" | ">")
                            && self.tokens[x].end == self.tokens[p].start
                    });
                    if compared {
                        return Some(RefKind::Value);
                    }
                    if ends_value {
                        return assign_ok.then_some(RefKind::Value);
                    }
                }
                if byte == b'?' {
                    return Some(RefKind::Value);
                }
                if byte == b':' {
                    return ternary.then_some(RefKind::Value);
                }
            } else if self.tokens[p].kind == Tok::Word {
                let pw = self.text_at(p);
                if matches!(
                    pw,
                    "sizeof" | "_Alignof" | "__alignof__" | "alignof" | "defined"
                ) {
                    return None;
                }
                if pw == "return" && next.is_some_and(|n| self.punct(n, b';')) {
                    return Some(RefKind::Value);
                }
                if pw == "case" && next.is_some_and(|n| self.punct(n, b':')) {
                    return Some(RefKind::Value);
                }
            }
        }
        if let Some(n) = next
            && self.tokens[n].kind == Tok::Punct
        {
            let byte = self.punct_byte(n);
            let after = {
                let candidate = self.sig(n + 1);
                (candidate < end).then_some(candidate)
            };
            let tight = |a: usize, b: usize| self.tokens[a].end == self.tokens[b].start;
            if byte == b'-'
                && let Some(a) = after
                && self.punct(a, b'>')
                && tight(index, n)
                && tight(n, a)
            {
                return None;
            }
            if byte == b'+' || byte == b'-' {
                if let Some(a) = after
                    && self.punct(a, byte)
                    && tight(index, n)
                    && tight(n, a)
                {
                    return None;
                }
                if let Some(a) = after
                    && self.punct(a, b'=')
                {
                    return None;
                }
                return Some(RefKind::Value);
            }
            if byte == b'=' {
                if let Some(a) = after
                    && self.punct(a, b'=')
                {
                    return Some(RefKind::Value);
                }
                return None;
            }
            if byte == b'!' {
                if let Some(a) = after
                    && self.punct(a, b'=')
                {
                    return Some(RefKind::Value);
                }
                return None;
            }
            if matches!(byte, b'*' | b'/' | b'%' | b'&' | b'|' | b'^') {
                if let Some(a) = after
                    && self.punct(a, b'=')
                {
                    return None;
                }
                return Some(RefKind::Value);
            }
            if matches!(byte, b'<' | b'>') {
                if let Some(a) = after
                    && self.punct(a, byte)
                {
                    let after2 = self.sig(a + 1);
                    if after2 < end && self.punct(after2, b'=') {
                        return None;
                    }
                }
                return Some(RefKind::Value);
            }
        }
        None
    }

    /// Whether the statement at `start` opens with declaration specifiers and a declarator:
    /// a type keyword, a struct/union/enum specifier, or a type word that a declarator must
    /// follow (the next token is a word or `*`).
    fn looks_like_declaration(&self, start: usize, end: usize) -> bool {
        let mut pos = start;
        let mut had_type = false;
        loop {
            pos = self.sig(pos);
            if pos >= end {
                return false;
            }
            if self.word_is(pos, "struct")
                || self.word_is(pos, "union")
                || self.word_is(pos, "enum")
                || (self.cpp && self.word_is(pos, "class"))
            {
                let mut index = self.sig(pos + 1);
                if index < end && self.tokens[index].kind == Tok::Word {
                    index = self.sig(index + 1);
                }
                if index < end && self.punct(index, b'{') {
                    let Ok(close) = self.matching(index, b'{', b'}') else {
                        return false;
                    };
                    index = self.sig(close + 1);
                }
                had_type = true;
                pos = index;
                continue;
            }
            if self.tokens[pos].kind != Tok::Word {
                break;
            }
            let word = self.text_at(pos);
            if is_control_word(word) {
                return false;
            }
            if let Some(close) = self.alignment(pos) {
                pos = close + 1;
                continue;
            }
            if self.cpp
                && matches!(
                    word,
                    "delete"
                        | "new"
                        | "throw"
                        | "co_return"
                        | "co_yield"
                        | "co_await"
                        | "return"
                        | "case"
                        | "goto"
                        | "using"
                        | "namespace"
                        | "template"
                )
            {
                return false;
            }
            if word == "typedef" {
                pos += 1;
                continue;
            }
            if is_type_keyword(word) {
                had_type = true;
                pos += 1;
                continue;
            }
            if is_qualifier_or_storage(word) {
                if word == "auto" {
                    had_type = true;
                }
                pos += 1;
                continue;
            }
            if self.cpp
                && let Ok(Some((_, type_end, _, _))) = self.scan_type_chain(pos)
                && type_end < end
            {
                if self.punct(type_end, b'(') {
                    if had_type {
                        return true;
                    }
                    // `ns::f(...)` or `f<T>(...)` at statement start is a call.
                    return false;
                }
                had_type = true;
                pos = type_end;
                continue;
            }
            let next = self.sig(pos + 1);
            if next < end
                && (self.tokens[next].kind == Tok::Word
                    || self.punct(next, b'*')
                    || (self.cpp && self.punct(next, b'&')))
            {
                had_type = true;
                pos += 1;
                continue;
            }
            break;
        }
        if !had_type {
            return false;
        }
        let mut pos = self.sig(pos);
        if pos < end && (self.punct(pos, b'*') || (self.cpp && self.punct(pos, b'&'))) {
            // Pointer/reference declarator: a name or parenthesized core must follow
            // the stars and references (`le *= 2` is an assignment, never a declaration).
            while pos < end && (self.punct(pos, b'*') || (self.cpp && self.punct(pos, b'&'))) {
                pos = self.sig(pos + 1);
                while pos < end
                    && self.tokens[pos].kind == Tok::Word
                    && is_qualifier(self.text_at(pos))
                {
                    pos = self.sig(pos + 1);
                }
            }
            return pos < end && (self.tokens[pos].kind == Tok::Word || self.punct(pos, b'('));
        }
        pos < end
            && (self.tokens[pos].kind == Tok::Word
                || self.punct(pos, b'(')
                || self.punct(pos, b';'))
    }

    /// Walks a statement block's interior `[start, end)`: declarations at statement starts,
    /// blocks recursively, preprocessor lines, and expression statements by word slots.
    fn walk_body(&mut self, start: usize, end: usize) -> Bail {
        let mut index = start;
        let mut stmt_start = true;
        let mut ternary = false;
        while index < end {
            match self.tokens[index].kind {
                Tok::LineComment | Tok::BlockComment => {
                    index += 1;
                }
                Tok::Punct if self.punct(index, b'#') => {
                    if !self.first_on_line(index) {
                        return Err(());
                    }
                    index = self.preproc(index)?;
                }
                Tok::Punct
                    if self.punct(index, b'{')
                        && !stmt_start
                        && self
                            .prev_sig(index)
                            .is_some_and(|p| self.punct(p, b')') && self.cast_close(p)) =>
                {
                    index = self.init_list(index)?;
                }
                Tok::Punct if self.punct(index, b'{') => {
                    let close = self.matching(index, b'{', b'}')?;
                    self.walk_body(index + 1, close)?;
                    index = close + 1;
                    stmt_start = true;
                    ternary = false;
                }
                Tok::Punct if self.punct(index, b';') => {
                    index += 1;
                    stmt_start = true;
                    ternary = false;
                }
                Tok::Punct if self.punct(index, b':') => {
                    index += 1;
                    stmt_start = true;
                }
                Tok::Punct if self.punct(index, b'?') => {
                    ternary = true;
                    index += 1;
                    stmt_start = false;
                }
                Tok::Punct if self.punct(index, b'(') => {
                    let (next, control) = self.paren_walk(index)?;
                    index = next;
                    stmt_start = control;
                    if control {
                        ternary = false;
                    }
                }
                Tok::Punct if self.cpp && self.punct(index, b'[') && self.is_lambda(index) => {
                    return Err(());
                }
                Tok::Punct => {
                    index += 1;
                    stmt_start = false;
                }
                Tok::Word => {
                    if stmt_start && self.looks_like_declaration(index, end) {
                        index = self.declaration(index, end, true, false)?;
                        stmt_start = true;
                        ternary = false;
                        continue;
                    }
                    let word = self.text_at(index).to_owned();
                    if is_control_word(&word) {
                        if matches!(word.as_str(), "else" | "do") {
                            stmt_start = true;
                        } else if word == "return" {
                            stmt_start = false;
                            if let Some(return_type) = self.current_return.clone() {
                                let expr_start = self.sig(index + 1);
                                let mut scan = expr_start;
                                let mut valid = true;
                                let mut has_word = false;
                                let mut brackets = 0i32;
                                while scan < end {
                                    let token = &self.tokens[scan];
                                    if matches!(token.kind, Tok::LineComment | Tok::BlockComment) {
                                        scan += 1;
                                        continue;
                                    }
                                    if token.kind == Tok::Punct {
                                        let punct = self.text_at(scan);
                                        if punct == ";" && brackets == 0 {
                                            break;
                                        }
                                        match punct {
                                            "(" | ")" | "{" | "}" | "=" | "?" | ":" | "+" | "/"
                                            | "%" | "&" | "|" | "^" | "~" | "!" | "," => {
                                                valid = false;
                                                break;
                                            }
                                            "[" => brackets += 1,
                                            "]" => {
                                                if brackets == 0 {
                                                    valid = false;
                                                    break;
                                                }
                                                brackets -= 1;
                                            }
                                            "*" if scan != expr_start => {
                                                valid = false;
                                                break;
                                            }
                                            "-" => {
                                                let arrow = self.sig(scan + 1);
                                                if !self.punct(arrow, b'>') {
                                                    valid = false;
                                                    break;
                                                }
                                            }
                                            "*" | "." | ">" => {}
                                            _ => {
                                                valid = false;
                                                break;
                                            }
                                        }
                                        scan += 1;
                                        continue;
                                    }
                                    if token.kind == Tok::Word {
                                        let value = self.text_at(scan);
                                        if is_keywordish(value)
                                            || matches!(
                                                value,
                                                "nullptr" | "NULL" | "true" | "false"
                                            )
                                        {
                                            valid = false;
                                            break;
                                        }
                                        has_word = true;
                                        scan += 1;
                                        continue;
                                    }
                                    valid = false;
                                    break;
                                }
                                if valid
                                    && has_word
                                    && brackets == 0
                                    && scan < end
                                    && self.punct(scan, b';')
                                {
                                    self.refs.push(RawRef {
                                        kind: RefKind::Call,
                                        name: return_type,
                                        qualifier: None,
                                        byte: self.tokens[index].start as usize,
                                        line: self.tokens[expr_start].line,
                                        arity: NO_ARITY,
                                    });
                                    self.note()?;
                                }
                            }
                        }
                        index += 1;
                        continue;
                    }
                    if self.cpp && word == "catch" {
                        let open = self.sig(index + 1);
                        if self.punct(open, b'(') {
                            let (next, catch_bindings) = self.params(open)?;
                            for binding in catch_bindings {
                                self.bindings.push(binding);
                                self.note()?;
                            }
                            index = next;
                            stmt_start = false;
                            continue;
                        }
                    }
                    if self.cpp && word == "try" {
                        index += 1;
                        stmt_start = true;
                        continue;
                    }
                    if self.cpp
                        && let Some(next) = self.cpp_word(index, end, ternary, true, usize::MAX)?
                    {
                        index = next;
                        stmt_start = false;
                        continue;
                    }
                    if is_keywordish(&word) && !is_type_keyword(&word) {
                        return Err(());
                    }
                    if self.is_label_address(index) {
                        return Err(());
                    }
                    if let Some(p) = self.prev_sig(index)
                        && self.tokens[p].kind == Tok::Word
                        && !is_keywordish(self.text_at(p))
                        && !self.on_directive(p, index)
                        && !matches!(
                            self.text_at(p),
                            "elif" | "ifdef" | "ifndef" | "endif" | "undef" | "error" | "pragma"
                        )
                        && !(self.cpp
                            && matches!(
                                self.text_at(p),
                                "delete"
                                    | "new"
                                    | "throw"
                                    | "this"
                                    | "co_return"
                                    | "co_yield"
                                    | "co_await"
                                    | "try"
                                    | "catch"
                                    | "case"
                            ))
                        && !is_keywordish(&word)
                    {
                        // Two plain identifiers in a row cannot be one expression.
                        return Err(());
                    }
                    let next = self.sig(index + 1);
                    if next < end && self.punct(next, b'(') && !is_keywordish(&word) {
                        index = self.handle_call(index, next)?;
                        stmt_start = false;
                        continue;
                    }
                    if let Some(kind) = self.word_ref_kind(index, end, ternary, true, usize::MAX) {
                        self.push_ref(kind, index)?;
                    }
                    index += 1;
                    stmt_start = false;
                }
                _ => {
                    index += 1;
                    stmt_start = false;
                }
            }
        }
        Ok(())
    }

    /// Walks an expression region `[start, end)` and stops at a `;` on its own level.
    fn walk_expr(&mut self, start: usize, end: usize) -> Result<usize, ()> {
        self.walk_expr_inner(start, end, true, usize::MAX)
    }

    fn walk_expr_inner(
        &mut self,
        start: usize,
        end: usize,
        assign_ok: bool,
        init_eq: usize,
    ) -> Result<usize, ()> {
        let mut index = start;
        let mut ternary = false;
        while index < end {
            match self.tokens[index].kind {
                Tok::LineComment | Tok::BlockComment => {
                    index += 1;
                }
                Tok::Punct if self.punct(index, b'#') && self.first_on_line(index) => {
                    index = self.preproc(index)?;
                }
                Tok::Punct if self.punct(index, b';') => return Ok(index),
                Tok::Punct if self.punct(index, b'{') => {
                    index = self.init_list(index)?;
                }
                Tok::Punct if self.punct(index, b'(') => {
                    let (next, _) = self.paren_walk(index)?;
                    index = next;
                }
                Tok::Punct if self.punct(index, b'?') => {
                    ternary = true;
                    index += 1;
                }
                Tok::Word => {
                    let word = self.text_at(index);
                    if is_control_word(word) {
                        index += 1;
                        continue;
                    }
                    if word == "defined" {
                        index += 1;
                        continue;
                    }
                    if self.cpp
                        && let Some(next) =
                            self.cpp_word(index, end, ternary, assign_ok, init_eq)?
                    {
                        index = next;
                        continue;
                    }
                    if is_keywordish(word) && !is_type_keyword(word) {
                        return Err(());
                    }
                    if self.is_label_address(index) {
                        return Err(());
                    }
                    if let Some(p) = self.prev_sig(index)
                        && self.tokens[p].kind == Tok::Word
                        && !is_keywordish(self.text_at(p))
                        && !self.on_directive(p, index)
                        && !matches!(
                            self.text_at(p),
                            "elif" | "ifdef" | "ifndef" | "endif" | "undef" | "error" | "pragma"
                        )
                        && !(self.cpp
                            && matches!(
                                self.text_at(p),
                                "delete"
                                    | "new"
                                    | "throw"
                                    | "this"
                                    | "co_return"
                                    | "co_yield"
                                    | "co_await"
                                    | "try"
                                    | "catch"
                                    | "case"
                            ))
                        && !is_keywordish(word)
                    {
                        return Err(());
                    }
                    let next = self.sig(index + 1);
                    if next < end && self.punct(next, b'(') && !is_keywordish(word) {
                        index = self.handle_call(index, next)?;
                        continue;
                    }
                    if let Some(kind) = self.word_ref_kind(index, end, ternary, assign_ok, init_eq)
                    {
                        self.push_ref(kind, index)?;
                    }
                    index += 1;
                }
                Tok::Punct if self.cpp && self.punct(index, b'[') && self.is_lambda(index) => {
                    return Err(());
                }
                _ => {
                    index += 1;
                }
            }
        }
        Ok(index)
    }

    /// Handles a `(...)` group in expression position: control conditions, the for header,
    /// `sizeof` and cast type lists, plain groups recursively. Returns the index after
    /// `)` and whether the group was a control header (a statement may follow).
    fn paren_walk(&mut self, open: usize) -> Result<(usize, bool), ()> {
        let close = self.matching(open, b'(', b')')?;
        if let Some(p) = self.prev_sig(open)
            && self.tokens[p].kind == Tok::Word
        {
            let pw = self.text_at(p).to_owned();
            if matches!(pw.as_str(), "if" | "while" | "switch") {
                self.walk_expr(open + 1, close)?;
                return Ok((close + 1, true));
            }
            if pw == "for" {
                return Ok((self.handle_for(open, close)?, true));
            }
            if pw == "sizeof" {
                self.sizeof_paren(open + 1, close)?;
                return Ok((close + 1, false));
            }
            if matches!(
                pw.as_str(),
                "_Alignof" | "__alignof__" | "__alignof" | "alignof"
            ) {
                self.type_paren(open + 1, close)?;
                return Ok((close + 1, false));
            }
        }
        if self.is_cast_paren(open, close) {
            self.type_paren(open + 1, close)?;
            return Ok((close + 1, false));
        }
        if let Some(p) = self.prev_sig(open)
            && self.punct(p, b')')
            && self.cast_close(p)
        {
            // The operand of a cast, parenthesized: plain expression inside.
            self.walk_expr(open + 1, close)?;
            return Ok((close + 1, false));
        }
        if let Some(p) = self.prev_sig(open)
            && (self.punct(p, b')') || self.punct(p, b']'))
            && !self.closes_header(p)
        {
            // A call on a computed function: the parens hold an argument list.
            self.arg_list(open, close)?;
            return Ok((close + 1, false));
        }
        self.walk_expr(open + 1, close)?;
        Ok((close + 1, false))
    }

    /// Walks a for header between the parens at `open`/`close`: the init segment may be a
    /// declaration, the other two are plain expressions.
    fn handle_for(&mut self, open: usize, close: usize) -> Result<usize, ()> {
        let mut semis: Vec<usize> = Vec::new();
        let mut depth = 0i32;
        let mut index = open + 1;
        while index < close {
            if self.punct(index, b'(') || self.punct(index, b'[') || self.punct(index, b'{') {
                depth += 1;
            } else if self.punct(index, b')') || self.punct(index, b']') || self.punct(index, b'}')
            {
                depth -= 1;
            } else if self.punct(index, b';') && depth == 0 {
                semis.push(index);
            }
            index += 1;
        }
        if semis.len() != 2 {
            self.walk_expr(open + 1, close)?;
            return Ok(close + 1);
        }
        let first = self.sig(open + 1);
        if first < semis[0] && self.looks_like_declaration(first, semis[0]) {
            self.declaration(first, semis[0], true, false)?;
        } else {
            self.walk_expr(open + 1, semis[0])?;
        }
        self.walk_expr(semis[0] + 1, semis[1])?;
        self.walk_expr(semis[1] + 1, close)?;
        Ok(close + 1)
    }

    /// Emits the call reference for the word at `word_idx` and walks its arguments:
    /// a segment that is one identifier (optionally pointer-prefixed) is a value
    /// reference, anything else recurses. `getenv` with a string first argument also
    /// records an environment read.
    /// C++ word forms in expression position, dispatched before the C word rules:
    /// qualified chains (`a::b`, calls and value slots), template calls (`f<T>(...)`),
    /// `new` expressions, `*_cast<T>(...)` and skipped keywords (`this`, `throw`,
    /// `delete`). Returns the next index when the word was consumed here.
    fn cpp_word(
        &mut self,
        index: usize,
        end: usize,
        _ternary: bool,
        _assign_ok: bool,
        _init_eq: usize,
    ) -> Result<Option<usize>, ()> {
        let word = self.text_at(index);
        // Continuation segment of a chain: the head already decided its fate.
        if let Some(prev) = self.prev_sig(index)
            && self.punct(prev, b':')
            && let Some(before_colons) = self.prev_sig(prev)
            && self.punct(before_colons, b':')
        {
            let before = self.prev_sig(before_colons);
            let mid_chain = before.is_some_and(|b| {
                (self.tokens[b].kind == Tok::Word
                    && !is_keywordish(self.text_at(b))
                    && !is_type_keyword(self.text_at(b)))
                    || self.punct(b, b'>')
                    || self.punct(b, b']')
                    || self.punct(b, b')')
            });
            if !mid_chain {
                // Leading `::name`: no scope node, so no call/value pattern matches;
                // a following argument list still carries its value slots.
                let after = self.sig(index + 1);
                if self.punct(after, b':') {
                    return Err(());
                }
                if self.punct(after, b'(') {
                    let close = self.matching(after, b'(', b')')?;
                    self.arg_list(after, close)?;
                    return Ok(Some(self.sig(close + 1)));
                }
                return Ok(Some(after));
            }
            return Ok(Some(index + 1));
        }
        if word == "static_assert" {
            return Err(());
        }
        if word == "new" {
            return Ok(Some(self.new_expr(index, end)?));
        }
        if matches!(
            word,
            "static_cast" | "dynamic_cast" | "const_cast" | "reinterpret_cast"
        ) && self.punct(self.sig(index + 1), b'<')
        {
            return Ok(Some(self.template_cast(index, end)?));
        }
        if matches!(word, "this" | "throw" | "delete") {
            return Ok(Some(index + 1));
        }
        // Qualified chain head.
        let mut segments = vec![index];
        let mut scan = index;
        loop {
            let colon = self.sig(scan + 1);
            if !self.punct(colon, b':') {
                break;
            }
            let second = self.sig(colon + 1);
            if !self.punct(second, b':') {
                break;
            }
            let next_word = self.sig(second + 1);
            if next_word >= self.tokens.len() || self.tokens[next_word].kind != Tok::Word {
                break;
            }
            segments.push(next_word);
            scan = next_word;
        }
        let last = *segments.last().unwrap_or(&index);
        let qualifier = if segments.len() > 1 {
            let prev = segments[segments.len() - 2];
            Some(
                self.src[self.tokens[segments[0]].start as usize..self.tokens[prev].end as usize]
                    .to_owned(),
            )
        } else {
            None
        };
        let after = self.sig(last + 1);
        let mut angles: Option<(usize, usize)> = None;
        let mut after_type = after;
        if self.punct(after, b'<')
            && let Ok(angles_end) = self.skip_angles(after)
        {
            angles = Some((after, angles_end));
            after_type = angles_end;
        }
        if !is_keywordish(self.text_at(last)) && self.punct(after_type, b'(') {
            if segments.len() > 2 {
                // A three-or-more-segment call head matches no engine pattern
                // (the qualifier capture is a single scope node); its arguments
                // still carry value slots, its template arguments type refs.
                if let Some((open, close)) = angles {
                    self.type_refs_in_range(open + 1, close)?;
                }
                let close = self.matching(after_type, b'(', b')')?;
                self.arg_list(after_type, close)?;
                return Ok(Some(self.sig(close + 1)));
            }
            if segments.len() > 1 || angles.is_some() {
                if let Some((open, close)) = angles {
                    self.type_refs_in_range(open + 1, close)?;
                }
                let next = self.handle_call_q(last, after_type, qualifier)?;
                return Ok(Some(next));
            }
            if angles.is_none() {
                return Ok(None);
            }
        }
        if let Some((open, close_angles)) = angles
            && self.punct(after_type, b':')
            && self.punct(self.sig(after_type + 1), b':')
        {
            // `Chain<...>::name(...)`: the template type carries a plain type
            // reference, the trailing call none (its scope is the template type).
            self.refs.push(RawRef {
                kind: RefKind::Type,
                name: self.text_at(last).to_owned(),
                qualifier: None,
                byte: self.tokens[last].start as usize,
                line: self.tokens[last].line,
                arity: NO_ARITY,
            });
            self.note()?;
            self.type_refs_in_range(open + 1, close_angles)?;
            let mut rest = self.sig(after_type + 2);
            if rest >= self.tokens.len() || self.tokens[rest].kind != Tok::Word {
                return Err(());
            }
            loop {
                let colon = self.sig(rest + 1);
                if !self.punct(colon, b':') {
                    break;
                }
                let second = self.sig(colon + 1);
                if !self.punct(second, b':') {
                    break;
                }
                let word = self.sig(second + 1);
                if word >= self.tokens.len() || self.tokens[word].kind != Tok::Word {
                    return Err(());
                }
                rest = word;
            }
            let after_rest = self.sig(rest + 1);
            if self.punct(after_rest, b'(') {
                let close = self.matching(after_rest, b'(', b')')?;
                self.arg_list(after_rest, close)?;
                return Ok(Some(self.sig(close + 1)));
            }
            if self.punct(after_rest, b'<') {
                return Err(());
            }
            return Ok(Some(after_rest));
        }
        if self.punct(after_type, b'{')
            && !is_keywordish(self.text_at(last))
            && !is_type_keyword(self.text_at(last))
        {
            // A braced-init type (`Row{...}`, `ns::Row{...}`): a type reference whose
            // qualifier is the immediate scope segment only.
            if let Some((open, close)) = angles {
                self.type_refs_in_range(open + 1, close)?;
            }
            let qualifier = if segments.len() > 1 {
                let prev = segments[segments.len() - 2];
                Some(
                    self.src[self.tokens[prev].start as usize..self.tokens[prev].end as usize]
                        .to_owned(),
                )
            } else {
                None
            };
            self.refs.push(RawRef {
                kind: RefKind::Type,
                name: self.text_at(last).to_owned(),
                qualifier,
                byte: self.tokens[last].start as usize,
                line: self.tokens[last].line,
                arity: NO_ARITY,
            });
            self.note()?;
            let next = self.init_list(after_type)?;
            return Ok(Some(next));
        }
        if let Some((open, close)) = angles
            && !is_keywordish(self.text_at(last))
            && close <= end
            && (after_type >= self.tokens.len() || self.tokens[after_type].kind != Tok::Word)
            && (open + 1..close).all(|index| {
                matches!(self.tokens[index].kind, Tok::Word | Tok::Number)
                    || matches!(
                        self.tokens[index].kind,
                        Tok::LineComment | Tok::BlockComment
                    )
                    || self.punct(index, b':')
                    || self.punct(index, b',')
                    || self.punct(index, b'<')
                    || self.punct(index, b'>')
                    || self.punct(index, b'&')
                    || self.punct(index, b'*')
                    || token_text(self.src, &self.tokens[index]) == ">>"
            })
        {
            // A template type as a plain expression (`x = Foo<int>;`, an argument
            // `g(Foo<int>)`): the head carries no reference in the patterns, its
            // template arguments carry type references. The angle contents must
            // stay type-shaped, or this is a comparison chain that merely
            // contains a `<` and a later `>`.
            self.type_refs_in_range(open + 1, close)?;
            return Ok(Some(after_type));
        }
        if segments.len() > 1 {
            // A value slot through the chain: the head takes the slot decision,
            // the reference names the last segment with the scope as qualifier.
            // `case a::b:` takes no reference in the patterns (identifier only).
            let pointer_assign = self.prev_sig(index).is_some_and(|star| {
                (self.punct(star, b'*') || self.punct(star, b'&'))
                    && self.prev_sig(star).is_some_and(|before| {
                        self.tokens[before].kind == Tok::Punct
                            && matches!(
                                token_text(self.src, &self.tokens[before]),
                                "=" | "+=" | "-=" | "*=" | "/=" | "%=" | "&=" | "|=" | "^="
                            )
                    })
            });
            if pointer_assign && segments.len() == 2 {
                self.refs.push(RawRef {
                    kind: RefKind::Value,
                    name: self.text_at(last).to_owned(),
                    qualifier,
                    byte: self.tokens[last].start as usize,
                    line: self.tokens[last].line,
                    arity: NO_ARITY,
                });
                self.note()?;
            }
            return Ok(Some(self.sig(last + 1)));
        }
        Ok(None)
    }

    /// A `new` expression at `index`: placement arguments when parenthesized, then the
    /// type (a call reference for a plain or qualified type name), an optional `[size]`,
    /// and constructor arguments or a braced initializer.
    fn new_expr(&mut self, index: usize, end: usize) -> Result<usize, ()> {
        let mut pos = self.sig(index + 1);
        if self.punct(pos, b'(') {
            // Placement arguments; a parenthesized type name is not a placement list.
            if !self.is_cast_paren(pos, self.matching(pos, b'(', b')')?) {
                let close = self.matching(pos, b'(', b')')?;
                self.arg_list(pos, close)?;
                pos = self.sig(close + 1);
            }
        }
        if self.punct(pos, b':') {
            let second = self.sig(pos + 1);
            if self.punct(second, b':') {
                pos = self.sig(second + 1);
            }
        }
        // Leading type keywords first: a primitive or struct-led type takes no call
        // reference; only a plain (possibly qualified) type name does.
        let mut plain: Option<(usize, Option<String>, usize, usize, bool)> = None;
        let mut scan = pos;
        let type_start = scan;
        while scan < self.tokens.len() && self.tokens[scan].kind == Tok::Word {
            let word = self.text_at(scan);
            if matches!(word, "struct" | "union" | "enum" | "class") {
                scan = self.sig(scan + 1);
                if scan < self.tokens.len() && self.tokens[scan].kind == Tok::Word {
                    scan = self.sig(scan + 1);
                }
                break;
            }
            if is_type_keyword(word) || is_qualifier(word) {
                scan = self.sig(scan + 1);
                continue;
            }
            break;
        }
        if scan == type_start && scan < self.tokens.len() && self.tokens[scan].kind == Tok::Word {
            // Plain or qualified type name.
            let mut segments = vec![scan];
            loop {
                let colon = self.sig(*segments.last().unwrap_or(&scan) + 1);
                if !self.punct(colon, b':') {
                    break;
                }
                let second = self.sig(colon + 1);
                if !self.punct(second, b':') {
                    break;
                }
                let word = self.sig(second + 1);
                if word >= self.tokens.len() || self.tokens[word].kind != Tok::Word {
                    break;
                }
                segments.push(word);
            }
            let last = *segments.last().unwrap_or(&scan);
            let qualifier = if segments.len() > 1 {
                let prev = segments[segments.len() - 2];
                Some(
                    self.src
                        [self.tokens[segments[0]].start as usize..self.tokens[prev].end as usize]
                        .to_owned(),
                )
            } else {
                None
            };
            scan = self.sig(last + 1);
            let mut templated = false;
            if self.punct(scan, b'<') {
                let angles_end = self.skip_angles(scan)?;
                self.type_refs_in_range(scan + 1, angles_end)?;
                templated = true;
                scan = angles_end;
            }
            let qualifier = if segments.len() > 2 && !templated {
                let prev = segments[segments.len() - 2];
                Some(
                    self.src[self.tokens[prev].start as usize..self.tokens[prev].end as usize]
                        .to_owned(),
                )
            } else {
                qualifier
            };
            plain = Some((last, qualifier, scan, segments.len(), templated));
        } else {
            scan = type_start;
            // Consume a keyword-led type: words, chains and angles alike.
            while scan < end && self.tokens[scan].kind == Tok::Word {
                scan = self.sig(scan + 1);
                let colon = self.sig(scan);
                if self.punct(colon, b':') && self.punct(self.sig(colon + 1), b':') {
                    scan = self.sig(colon + 2);
                    continue;
                }
                if self.punct(scan, b'<') {
                    scan = self.skip_angles(scan)?;
                    continue;
                }
                break;
            }
        }
        let mut after = scan;
        if self.punct(after, b'[') {
            let close = self.matching(after, b'[', b']')?;
            self.walk_expr(after + 1, close)?;
            after = self.sig(close + 1);
        }
        let args_open = if self.punct(after, b'(') {
            Some(after)
        } else {
            None
        };
        if let Some((last, qualifier, _, seg_count, templated)) = plain {
            if seg_count > 2 || templated {
                // `new a::b::Thing` and any templated new type: the call patterns
                // need a plain or single-scope type name, so only the generic
                // type pattern matches.
                self.refs.push(RawRef {
                    kind: RefKind::Type,
                    name: self.text_at(last).to_owned(),
                    qualifier: if templated { None } else { qualifier },
                    byte: self.tokens[last].start as usize,
                    line: self.tokens[last].line,
                    arity: NO_ARITY,
                });
                self.note()?;
            } else if let Some(open) = args_open {
                let close = self.matching(open, b'(', b')')?;
                let segments = self.segments(open + 1, close);
                let arity = u8::try_from(
                    segments
                        .iter()
                        .filter(|&&(s, e)| {
                            (s..e).any(|i| {
                                !matches!(self.tokens[i].kind, Tok::LineComment | Tok::BlockComment)
                            })
                        })
                        .count(),
                )
                .unwrap_or(NO_ARITY - 1);
                self.refs.push(RawRef {
                    kind: RefKind::Call,
                    name: self.text_at(last).to_owned(),
                    qualifier,
                    byte: self.tokens[last].start as usize,
                    line: self.tokens[last].line,
                    arity,
                });
                self.note()?;
            } else {
                self.refs.push(RawRef {
                    kind: RefKind::Call,
                    name: self.text_at(last).to_owned(),
                    qualifier,
                    byte: self.tokens[last].start as usize,
                    line: self.tokens[last].line,
                    arity: NO_ARITY,
                });
                self.note()?;
            }
        }
        if let Some(open) = args_open {
            let close = self.matching(open, b'(', b')')?;
            self.arg_list(open, close)?;
            return Ok(self.sig(close + 1));
        }
        if self.punct(after, b'{') {
            return self.init_list(after);
        }
        Ok(after)
    }

    /// `static_cast<T>(expr)` and siblings at `index`: type references for `T`, then a
    /// plain expression walk for the operand (a lone word there takes no reference,
    /// exactly like a C cast operand).
    fn template_cast(&mut self, index: usize, _end: usize) -> Result<usize, ()> {
        let open = self.sig(index + 1);
        let angles_end = self.skip_angles(open)?;
        self.type_refs_in_range(open + 1, angles_end)?;
        let paren = self.sig(angles_end);
        if !self.punct(paren, b'(') {
            return Ok(angles_end);
        }
        let close = self.matching(paren, b'(', b')')?;
        // The grammar reads `static_cast<T>(...)` as a template call: a call
        // reference for the cast word, arguments as an argument list.
        let segments = self.segments(paren + 1, close);
        let argc = segments
            .iter()
            .filter(|&&(seg_start, seg_end)| {
                (seg_start..seg_end)
                    .any(|i| !matches!(self.tokens[i].kind, Tok::LineComment | Tok::BlockComment))
            })
            .count();
        self.refs.push(RawRef {
            kind: RefKind::Call,
            name: self.text_at(index).to_owned(),
            qualifier: None,
            byte: self.tokens[index].start as usize,
            line: self.tokens[index].line,
            arity: u8::try_from(argc).unwrap_or(NO_ARITY - 1),
        });
        self.note()?;
        self.arg_list(paren, close)?;
        Ok(self.sig(close + 1))
    }

    /// A lone qualified value segment (`a::b`, optionally `*`/`&`-led): the last
    /// segment and its scope text, for value slots in argument and initializer lists.
    fn seg_chain_value(&self, start: usize, end: usize) -> Option<(usize, String)> {
        let mut index = self.sig(start);
        if self.punct(index, b'*') || self.punct(index, b'&') {
            index = self.sig(index + 1);
            if self.punct(index, b'&') {
                index = self.sig(index + 1);
            }
        }
        if index >= end || self.tokens[index].kind != Tok::Word {
            return None;
        }
        if self.punct(index, b':') {
            return None;
        }
        let mut segments = vec![index];
        loop {
            let colon = self.sig(*segments.last().unwrap_or(&index) + 1);
            if !self.punct(colon, b':') {
                break;
            }
            let second = self.sig(colon + 1);
            if !self.punct(second, b':') {
                break;
            }
            let word = self.sig(second + 1);
            if word >= end || self.tokens[word].kind != Tok::Word {
                break;
            }
            segments.push(word);
        }
        if segments.len() < 2 || segments.len() > 2 {
            return None;
        }
        let last = *segments.last().unwrap_or(&index);
        if self.sig(last + 1) < end {
            return None;
        }
        let prev = segments[segments.len() - 2];
        let qualifier = self.src
            [self.tokens[segments[0]].start as usize..self.tokens[prev].end as usize]
            .to_owned();
        Some((last, qualifier))
    }

    /// Whether the `[` at `index` opens a lambda capture list: no operand before it
    /// and a parameter list after the matching `]`.
    fn is_lambda(&self, index: usize) -> bool {
        if self
            .prev_sig(index)
            .is_some_and(|prev| self.operand_end(prev))
        {
            return false;
        }
        match self.matching(index, b'[', b']') {
            Ok(close) => self.punct(self.sig(close + 1), b'('),
            Err(()) => false,
        }
    }

    fn handle_call(&mut self, word_idx: usize, open: usize) -> Result<usize, ()> {
        if matches!(self.text_at(word_idx), "offsetof" | "alignof") {
            let close = self.matching(open, b'(', b')')?;
            let end = self.segments(open + 1, close)[0].1;
            self.type_paren(open + 1, end)?;
            return Ok(close + 1);
        }
        let qualifier = self.call_qualifier(word_idx)?;
        self.handle_call_q(word_idx, open, qualifier)
    }

    /// `handle_call` with an explicit qualifier (a `::` chain head or template head
    /// whose last segment is `word_idx`).
    fn handle_call_q(
        &mut self,
        word_idx: usize,
        open: usize,
        qualifier: Option<String>,
    ) -> Result<usize, ()> {
        let name = self.text_at(word_idx).to_owned();
        let close = self.matching(open, b'(', b')')?;
        let segments = self.segments(open + 1, close);
        let argc = segments
            .iter()
            .filter(|&&(seg_start, seg_end)| {
                (seg_start..seg_end).any(|index| {
                    !matches!(
                        self.tokens[index].kind,
                        Tok::LineComment | Tok::BlockComment
                    )
                })
            })
            .count();
        self.refs.push(RawRef {
            kind: RefKind::Call,
            name: name.clone(),
            qualifier,
            byte: self.tokens[word_idx].start as usize,
            line: self.tokens[word_idx].line,
            arity: u8::try_from(argc).unwrap_or(NO_ARITY - 1),
        });
        self.note()?;
        if matches!(name.as_str(), "getenv" | "secure_getenv")
            && let Some(&(seg_start, seg_end)) = segments.first()
        {
            let mut only: Option<usize> = None;
            let mut count = 0usize;
            for index in seg_start..seg_end {
                if !matches!(
                    self.tokens[index].kind,
                    Tok::LineComment | Tok::BlockComment
                ) {
                    only = Some(index);
                    count += 1;
                }
            }
            if count == 1 && only.is_some_and(|index| self.tokens[index].kind == Tok::Str) {
                let index = only.unwrap_or_default();
                self.raw_envs.push(RawEnv {
                    text: self.text_at(index).to_owned(),
                    byte: self.tokens[word_idx].start as usize,
                    line: self.tokens[word_idx].line,
                });
            }
        }
        self.arg_list(open, close)?;
        Ok(close + 1)
    }

    /// Walks a call argument list between the parens at `open`/`close`: plain segments
    /// are value slots, the rest recurse. Also used for calls on a computed function
    /// (`(*fp)(...)`, `f()(...)`), whose argument list carries the same slots.
    fn arg_list(&mut self, open: usize, close: usize) -> Bail {
        let segments = self.segments(open + 1, close);
        let many = segments.len() > 1;
        for (seg_start, seg_end) in segments {
            if self.seg_bad(seg_start, seg_end, many) {
                return Err(());
            }
            if let Some(word) = self.seg_value_word(seg_start, seg_end) {
                self.push_ref(RefKind::Value, word)?;
            } else if self.cpp
                && let Some((last, qualifier)) = self.seg_chain_value(seg_start, seg_end)
            {
                self.refs.push(RawRef {
                    kind: RefKind::Value,
                    name: self.text_at(last).to_owned(),
                    qualifier: Some(qualifier),
                    byte: self.tokens[last].start as usize,
                    line: self.tokens[last].line,
                    arity: NO_ARITY,
                });
                self.note()?;
            } else {
                self.walk_expr(seg_start, seg_end)?;
            }
        }
        Ok(())
    }

    /// Splits `[start, end)` into segments at commas on the top bracket level.
    fn segments(&self, start: usize, end: usize) -> Vec<(usize, usize)> {
        let mut out = Vec::new();
        let mut seg_start = start;
        let mut depth = 0i32;
        for index in start..end {
            if self.punct(index, b'(') || self.punct(index, b'[') || self.punct(index, b'{') {
                depth += 1;
            } else if self.punct(index, b')') || self.punct(index, b']') || self.punct(index, b'}')
            {
                depth -= 1;
            } else if self.punct(index, b',') && depth == 0 {
                out.push((seg_start, index));
                seg_start = index + 1;
            }
        }
        out.push((seg_start, end));
        out
    }

    /// The word of a segment that is a plain value slot: one identifier, optionally
    /// behind a single `*` or `&`.
    fn seg_value_word(&self, start: usize, end: usize) -> Option<usize> {
        let mut first: Option<usize> = None;
        let mut second: Option<usize> = None;
        for index in start..end {
            if matches!(
                self.tokens[index].kind,
                Tok::LineComment | Tok::BlockComment
            ) {
                continue;
            }
            if first.is_none() {
                first = Some(index);
            } else if second.is_none() {
                second = Some(index);
            } else {
                return None;
            }
        }
        match (first, second) {
            (Some(word), None) if self.tokens[word].kind == Tok::Word => Some(word),
            (Some(star), Some(word))
                if self.tokens[word].kind == Tok::Word
                    && (self.punct(star, b'*') || self.punct(star, b'&')) =>
            {
                Some(word)
            }
            _ => None,
        }
    }

    /// Walks an initializer list at the `{` token: segments are value slots when plain,
    /// recursed otherwise.
    fn init_list(&mut self, open: usize) -> Result<usize, ()> {
        let close = self.matching(open, b'{', b'}')?;
        let mut segments = self.segments(open + 1, close);
        // `{ a, b, }`
        if let Some(&(start, end)) = segments.last()
            && segments.len() > 1
            && self.sig(start) >= end
        {
            segments.pop();
        }
        let many = segments.len() > 1;
        for (seg_start, seg_end) in segments {
            if self.seg_bad(seg_start, seg_end, many) {
                return Err(());
            }
            if let Some(word) = self.seg_value_word(seg_start, seg_end) {
                self.push_ref(RefKind::Value, word)?;
            } else if self.cpp
                && let Some((last, qualifier)) = self.seg_chain_value(seg_start, seg_end)
            {
                self.refs.push(RawRef {
                    kind: RefKind::Value,
                    name: self.text_at(last).to_owned(),
                    qualifier: Some(qualifier),
                    byte: self.tokens[last].start as usize,
                    line: self.tokens[last].line,
                    arity: NO_ARITY,
                });
                self.note()?;
            } else {
                self.walk_expr(seg_start, seg_end)?;
            }
        }
        Ok(close + 1)
    }

    /// Walks a `sizeof(...)` operand: a type descriptor (keyword-led, or a word with a
    /// pointer star after it) emits type references; a plain expression operand (one
    /// identifier, a subscript, a parenthesized value) walks as an expression.
    fn sizeof_paren(&mut self, start: usize, end: usize) -> Bail {
        let first = self.sig(start);
        if first >= end {
            return Ok(());
        }
        let mut type_form = false;
        if self.tokens[first].kind == Tok::Word {
            let word = self.text_at(first);
            type_form = is_type_keyword(word)
                || is_qualifier_or_storage(word)
                || matches!(word, "struct" | "union" | "enum");
        }
        if !type_form {
            let mut seen_word = false;
            for index in start..end {
                if self.tokens[index].kind == Tok::Word {
                    seen_word = true;
                } else if seen_word && self.punct(index, b'*') {
                    type_form = true;
                    break;
                }
            }
        }
        if self.cpp && !type_form {
            // A qualified or templated name alone reads as a type in the grammar.
            let mut all_typeish = true;
            let mut any_word = false;
            let mut qualified_or_templated = false;
            for index in start..end {
                match self.tokens[index].kind {
                    Tok::Word => any_word = true,
                    Tok::LineComment | Tok::BlockComment => {}
                    Tok::Punct
                        if matches!(
                            self.punct_byte(index),
                            b':' | b'*' | b'<' | b'>' | b',' | b'[' | b']' | b'&'
                        ) =>
                    {
                        if matches!(self.punct_byte(index), b':' | b'<') {
                            qualified_or_templated = true;
                        }
                    }
                    _ => all_typeish = false,
                }
            }
            type_form = any_word && all_typeish && qualified_or_templated;
        }
        if type_form {
            self.type_paren(start, end)
        } else {
            self.walk_expr(start, end)?;
            Ok(())
        }
    }

    /// Emits type references for the non-keyword words of a type list between parens
    /// (cast type and `_Alignof` operand): typedef names and struct tags.
    /// The closing parenthesis of `alignas(16)` before a declaration.
    fn alignment(&self, word: usize) -> Option<usize> {
        let open = self.sig(word + 1);
        if !matches!(self.text_at(word), "alignas" | "_Alignas") || !self.punct(open, b'(') {
            return None;
        }
        self.matching(open, b'(', b')').ok()
    }

    fn type_paren(&mut self, start: usize, end: usize) -> Bail {
        if self.cpp {
            return self.type_refs_in_range(start, end);
        }
        for index in start..end {
            if self.tokens[index].kind == Tok::Word && !is_keywordish(self.text_at(index)) {
                self.push_ref(RefKind::Type, index)?;
            }
        }
        Ok(())
    }

    /// Whether the paren group at `open`/`close` reads as a cast: only type words and
    /// abstract-declarator punctuation inside, an operand-start token after `)`, and no
    /// operand before `(`.
    fn is_cast_paren(&self, open: usize, close: usize) -> bool {
        if let Some(p) = self.prev_sig(open)
            && self.tokens[p].kind == Tok::Word
            && self.text_at(p) == "defined"
        {
            return false;
        }
        if let Some(p) = self.prev_sig(open) {
            // A cast whose operand is itself a cast (`(T)(U)x`): the previous `)`
            // closes a group whose content reads as a type list, so it is no
            // operand barrier. The following-group check below decides the pair.
            let cast_close = self.punct(p, b')')
                && self
                    .backward_match(p, b'(', b')')
                    .is_some_and(|o| self.content_typeish(o, p));
            if !cast_close && self.operand_end(p) {
                return false;
            }
            if matches!(
                self.text_at(p),
                "if" | "while" | "switch" | "for" | "sizeof" | "alignof" | "_Alignof"
            ) {
                return false;
            }
        }
        // `(*callback)(buffer)` calls what the pointer holds.
        if self.punct(self.sig(open + 1), b'*') {
            return false;
        }
        let mut typeish = false;
        let mut words = 0usize;
        let mut has_type_keyword = false;
        let mut forced = false;
        for index in open + 1..close {
            match self.tokens[index].kind {
                Tok::Word => {
                    words += 1;
                    let word = self.text_at(index);
                    if is_control_word(word) || word == "defined" {
                        return false;
                    }
                    if is_type_keyword(word) {
                        has_type_keyword = true;
                        typeish = true;
                    } else if matches!(word, "struct" | "union" | "enum") {
                        forced = true;
                        typeish = true;
                    } else if !is_keywordish(word) {
                        typeish = true;
                    }
                }
                Tok::Number => {}
                Tok::LineComment | Tok::BlockComment => {}
                Tok::Punct => {
                    if matches!(self.punct_byte(index), b'*' | b'[') {
                        forced = true;
                    }
                    if !matches!(
                        self.punct_byte(index),
                        b'*' | b'(' | b')' | b'[' | b']' | b','
                    ) {
                        return false;
                    }
                }
                _ => return false,
            }
        }
        if !typeish {
            return false;
        }
        // Content that cannot be a plain expression (declarator punctuation, a
        // struct/union/enum specifier, two or more words, or a lone type keyword)
        // forces the cast reading before a following `(`; a lone plain word reads
        // as a call target unless the inner group is itself a cast.
        let forced = forced || words > 1 || (words == 1 && has_type_keyword);
        let after = self.sig(close + 1);
        if after >= self.tokens.len() {
            return false;
        }
        // `(T *)&x`, `(unsigned int)-1`: no expression ends in `*` or is a type keyword.
        let certain = self
            .prev_sig(close)
            .is_some_and(|last| self.punct(last, b'*') || is_type_keyword(self.text_at(last)));
        match self.tokens[after].kind {
            Tok::Word => !is_control_word(self.text_at(after)),
            Tok::Number | Tok::Str | Tok::Rune => true,
            // A following `(` opens the cast operand: with type-only content that
            // cannot be an expression (`(char *)(x)`) this group is a cast; with a
            // lone word (`(T)(x)`) the grammar reads a call unless the inner group
            // is itself a cast with an operand after it (`(T)(U)x`).
            Tok::Punct if self.punct_byte(after) == b'(' => {
                if forced {
                    return true;
                }
                match self.matching(after, b'(', b')') {
                    // `(T)(size_t)(x)` calls `(T)` in the grammar.
                    Ok(close2) => {
                        self.is_cast_paren(after, close2) && !self.punct(self.sig(close2 + 1), b'(')
                    }
                    Err(()) => false,
                }
            }
            // `+`, `-`, `*`, `&` after `)` read as binary continuations of a
            // parenthesized expression, never as a cast operand.
            Tok::Punct => match self.punct_byte(after) {
                b'!' => !self.punct(after + 1, b'='),
                b'~' | b'{' => true,
                b'*' | b'&' | b'+' | b'-' => certain,
                _ => false,
            },
            _ => false,
        }
    }

    /// Whether the group's content alone reads as a type list, ignoring context:
    /// used when the recursive verdict cycles back to a group already on the stack.
    fn content_typeish(&self, open: usize, close: usize) -> bool {
        let mut typeish = false;
        for index in open + 1..close {
            match self.tokens[index].kind {
                Tok::Word => {
                    let word = self.text_at(index);
                    if is_control_word(word) {
                        return false;
                    }
                    if is_type_keyword(word)
                        || matches!(word, "struct" | "union" | "enum")
                        || !is_keywordish(word)
                    {
                        typeish = true;
                    }
                }
                Tok::Number | Tok::LineComment | Tok::BlockComment => {}
                Tok::Punct => {
                    if !matches!(
                        self.punct_byte(index),
                        b'*' | b'(' | b')' | b'[' | b']' | b','
                    ) {
                        return false;
                    }
                }
                _ => return false,
            }
        }
        typeish
    }
}

/// Grows the declaration's type-token byte range (storage and `typedef` excluded).
fn extend_type(range: &mut Option<(usize, usize)>, start: usize, end: usize) {
    if let Some(existing) = range {
        existing.1 = end;
    } else {
        *range = Some((start, end));
    }
}

/// Statement keywords that never carry a reference and never open a call.
fn is_control_word(word: &str) -> bool {
    matches!(
        word,
        "if" | "else"
            | "while"
            | "for"
            | "do"
            | "switch"
            | "case"
            | "default"
            | "return"
            | "goto"
            | "sizeof"
            | "break"
            | "continue"
            | "_Alignof"
            | "__alignof__"
            | "__alignof"
            | "_Generic"
    )
}

/// Words that are never plain identifiers in expression position.
pub fn is_keywordish(word: &str) -> bool {
    is_type_keyword(word)
        || is_qualifier_or_storage(word)
        || is_control_word(word)
        || matches!(
            word,
            "struct"
                | "union"
                | "enum"
                | "asm"
                | "__asm__"
                | "__asm"
                | "__attribute__"
                | "__declspec"
                | "_Pragma"
                | "defined"
        )
}

fn is_qualifier(word: &str) -> bool {
    matches!(
        word,
        "const"
            | "volatile"
            | "restrict"
            | "_Restrict"
            | "__restrict"
            | "__restrict__"
            | "__const"
            | "__const__"
            | "__volatile__"
            | "__extension__"
            | "_Atomic"
    )
}

fn is_qualifier_or_storage(word: &str) -> bool {
    is_qualifier(word)
        || matches!(
            word,
            "static"
                | "extern"
                | "auto"
                | "register"
                | "inline"
                | "__inline"
                | "__inline__"
                | "_Noreturn"
                | "_Thread_local"
                | "thread_local"
                | "__thread"
        )
}

/// The grammar's single-token `primitive_type` words (minus the sizing words `signed`,
/// `unsigned`, `long`, `short`, which form `sized_type_specifier` around a type): a
/// specifier sequence holding one of these plus another type word or specifier cannot
/// parse in the grammar, so the skim bails to the engine there.
fn is_primitive_word(word: &str) -> bool {
    matches!(
        word,
        "bool"
            | "char"
            | "int"
            | "float"
            | "double"
            | "void"
            | "_Bool"
            | "size_t"
            | "ssize_t"
            | "ptrdiff_t"
            | "intptr_t"
            | "uintptr_t"
            | "charptr_t"
            | "nullptr_t"
            | "max_align_t"
            | "int8_t"
            | "int16_t"
            | "int32_t"
            | "int64_t"
            | "uint8_t"
            | "uint16_t"
            | "uint32_t"
            | "uint64_t"
            | "char8_t"
            | "char16_t"
            | "char32_t"
            | "char64_t"
    )
}

/// All type-keyword words of a specifier sequence, sizing words included.
pub fn is_type_keyword(word: &str) -> bool {
    matches!(
        word,
        "void"
            | "char"
            | "short"
            | "int"
            | "long"
            | "float"
            | "double"
            | "signed"
            | "unsigned"
            | "__signed__"
            | "_Bool"
            | "_Complex"
            | "bool"
            | "size_t"
            | "ssize_t"
            | "ptrdiff_t"
            | "intptr_t"
            | "uintptr_t"
            | "charptr_t"
            | "nullptr_t"
            | "max_align_t"
            | "int8_t"
            | "int16_t"
            | "int32_t"
            | "int64_t"
            | "uint8_t"
            | "uint16_t"
            | "uint32_t"
            | "uint64_t"
            | "char8_t"
            | "char16_t"
            | "char32_t"
            | "char64_t"
    )
}

/// Whether a specifier sequence the skim accepted would not parse in the grammar
/// (exactly one type specifier may appear, modifiers around it): two type words, a
/// type word beside a primitive word, two primitives, or a struct/union/enum specifier
/// beside any other type.
fn spec_bail(type_words: usize, prim_words: usize, struct_specs: usize, kw_types: usize) -> bool {
    type_words > 1
        || prim_words > 1
        || (type_words >= 1 && prim_words >= 1)
        || struct_specs > 1
        || (struct_specs >= 1 && (type_words + prim_words + kw_types) > 0)
}

impl<'a> Skim<'a> {
    /// The leading comment block of the file, mirroring the engine's file doc.
    fn file_doc(&self) -> String {
        let mut lines: Vec<String> = Vec::new();
        for token in &self.tokens {
            if !matches!(token.kind, Tok::LineComment | Tok::BlockComment) {
                break;
            }
            let text = token_text(self.src, token);
            if text.starts_with("#!") {
                continue;
            }
            lines.push(super::strip_comment(
                text.trim_start_matches("//!").trim_start_matches("/*!"),
            ));
        }
        facts::clip_space(&lines.join(" "), 400)
    }

    /// Folds the skim's raw candidates into `Parsed` facts with the engine's assembly
    /// rules for C: sorted definitions with parents, folded and filtered references
    /// (definition names and builtins drop out), value-reference dedup per scope,
    /// declaration and return bindings, struct fields and environment reads.
    fn assemble(mut self, path: &str, hooks: &Hooks) -> Parsed {
        let doc = self.file_doc();
        let src = self.src;
        self.defs
            .sort_by_key(|def| (def.start, std::cmp::Reverse(def.end)));
        let defs = std::mem::take(&mut self.defs);
        let ranges: Vec<(usize, usize)> = defs.iter().map(|def| (def.start, def.end)).collect();
        let mut parents: Vec<Option<usize>> = vec![None; defs.len()];
        let mut stack: Vec<usize> = Vec::new();
        for (index, def) in defs.iter().enumerate() {
            while stack.last().is_some_and(|&top| ranges[top].1 <= def.start) {
                stack.pop();
            }
            parents[index] = stack.last().copied();
            stack.push(index);
        }
        let scope_of = |position: usize| -> Option<usize> {
            let after = ranges.partition_point(|range| range.0 <= position);
            let mut candidate = after.checked_sub(1)?;
            loop {
                if ranges[candidate].0 <= position && position < ranges[candidate].1 {
                    return Some(candidate);
                }
                candidate = parents[candidate]?;
            }
        };
        let context = FileContext {
            path,
            package: None,
        };
        let mut line_starts: Vec<usize> = vec![0];
        for (index, &byte) in src.as_bytes().iter().enumerate() {
            if byte == b'\n' {
                line_starts.push(index + 1);
            }
        }
        let line_at =
            |position: usize| line_starts.partition_point(|&start| start <= position) as u32;
        let mut def_name_starts: Vec<usize> = defs.iter().map(|def| def.name_start).collect();
        def_name_starts.sort_unstable();
        def_name_starts.dedup();
        let mut symbols: Vec<Symbol> = Vec::with_capacity(defs.len());
        let mut kinds: Vec<SymKind> = Vec::with_capacity(defs.len());
        for (index, def) in defs.into_iter().enumerate() {
            let parent = parents[index];
            let parent_is_type = parent.is_some_and(|p| kinds[p].is_type());
            let parent_is_fn =
                parent.is_some_and(|p| matches!(kinds[p], SymKind::Fn | SymKind::Method));
            let mut kind = def.kind;
            if kind == SymKind::Fn && parent_is_type && !parent_is_fn {
                kind = SymKind::Method;
            }
            let owner: String = if def.owner.is_empty() {
                parent
                    .filter(|&p| kind == SymKind::Method && kinds[p].is_type())
                    .map_or_else(String::new, |p| symbols[p].name.to_string())
            } else {
                def.owner.clone()
            };
            if kind == SymKind::Fn
                && !owner.is_empty()
                && def.name.as_str() == owner.rsplit("::").next().unwrap_or(owner.as_str())
            {
                kind = SymKind::Method;
            }
            let node_text = src.get(def.start..def.end).unwrap_or_default();
            let inherited = parent.map_or(0, |p| symbols[p].flags & facts::FLAG_TEST);
            let definition = Definition {
                node_kind: "",
                kind,
                name: &def.name,
                text: node_text,
                decorations: "",
                test_declaration: false,
                inherited,
                parent: parent.map(|p| (kinds[p], symbols[p].exported)),
                in_trait_impl: false,
                export_wrapper: false,
            };
            let exported = (hooks.exported)(&definition);
            let flags = (hooks.flags)(&definition, &context) | inherited;
            let prefix = (hooks.signature_prefix)(kind, node_text);
            let header = {
                let raw = match def.body_brace {
                    Some(brace) => src.get(def.start..brace).unwrap_or_default(),
                    None => {
                        let text = src.get(def.start..def.end).unwrap_or_default();
                        let upto = text
                            .as_bytes()
                            .iter()
                            .position(|&byte| byte == b'{' || byte == b'\n')
                            .unwrap_or(text.len());
                        &text[..upto]
                    }
                };
                let text = engine::tidy_brackets(&facts::normalize_space(raw));
                text.trim_end_matches(|ch: char| ch == '{' || ch == ';' || ch.is_whitespace())
                    .trim_end_matches(" =")
                    .to_owned()
            };
            let joined;
            let signature_input: &str = if prefix.is_empty() {
                &header
            } else {
                joined = format!("{prefix}{header}");
                &joined
            };
            let signature = facts::clip(
                &engine::compact_parameters(signature_input, &def.name, 160),
                160,
            );
            symbols.push(Symbol {
                kind: Some(kind),
                name: def.name.into(),
                parent: parent.and_then(|p| u32::try_from(p).ok()),
                owner: owner.into(),
                line: line_at(if kind == SymKind::Alias {
                    def.name_start
                } else {
                    def.start
                }),
                end_line: line_at(
                    (def.start + src[def.start..def.end].trim_ascii_end().len())
                        .saturating_sub(1)
                        .max(def.start),
                ),
                signature: signature.into(),
                doc: def.doc.into(),
                terms: String::new().into(),
                exported,
                flags,
            });
            kinds.push(kind);
        }
        // References: fold by name byte under the engine priority, then filter.
        fn priority(kind: RefKind) -> u8 {
            match kind {
                RefKind::Inherit | RefKind::Implement => 3,
                RefKind::Call => 2,
                RefKind::Value => 0,
                _ => 1,
            }
        }
        let mut refs = std::mem::take(&mut self.refs);
        refs.sort_by_key(|raw| raw.byte);
        let mut folded: Vec<RawRef> = Vec::with_capacity(refs.len());
        for raw in refs {
            match folded.last_mut() {
                Some(existing) if existing.byte == raw.byte => {
                    if priority(raw.kind) >= priority(existing.kind) {
                        existing.kind = raw.kind;
                        existing.name = raw.name;
                        existing.arity = raw.arity;
                        existing.line = raw.line;
                        if raw.qualifier.is_some() {
                            existing.qualifier = raw.qualifier;
                        }
                    }
                }
                _ => folded.push(raw),
            }
        }
        let local_functions: crate::domain::hash::FastSet<&str> = symbols
            .iter()
            .filter(|symbol| symbol.kind == Some(SymKind::Fn))
            .map(|symbol| symbol.name.as_ref())
            .collect();
        let mut rows: Vec<(Ref, usize)> = Vec::with_capacity(folded.len());
        for raw in folded {
            if def_name_starts.binary_search(&raw.byte).is_ok() {
                continue;
            }
            if raw.qualifier.is_none()
                && (hooks.builtin)(&raw.name)
                && !local_functions.contains(raw.name.as_str())
            {
                continue;
            }
            let scope = scope_of(raw.byte).and_then(|s| u32::try_from(s).ok());
            rows.push((
                Ref {
                    kind: raw.kind,
                    name: raw.name.into(),
                    qualifier: raw.qualifier.map(crate::domain::name::Name::from),
                    scope,
                    line: raw.line,
                    byte: u32::try_from(raw.byte).unwrap_or(NO_BYTE),
                    arity: raw.arity,
                },
                raw.byte,
            ));
        }
        rows.sort_by(|a, b| {
            (
                a.0.line,
                &a.0.name,
                a.0.kind,
                &a.0.qualifier,
                a.0.scope,
                a.1,
            )
                .cmp(&(
                    b.0.line,
                    &b.0.name,
                    b.0.kind,
                    &b.0.qualifier,
                    b.0.scope,
                    b.1,
                ))
        });
        let mut seen_values: crate::domain::hash::FastSet<(&str, Option<&str>, Option<u32>)> =
            crate::domain::hash::FastSet::default();
        let mut keep: Vec<bool> = vec![true; rows.len()];
        for (index, (reference, _)) in rows.iter().enumerate() {
            if reference.kind == RefKind::Value
                && !seen_values.insert((
                    reference.name.as_ref(),
                    reference.qualifier.as_ref().map(|q| q.as_ref()),
                    reference.scope,
                ))
            {
                keep[index] = false;
            }
        }
        let mut facts_refs: Vec<Ref> = Vec::with_capacity(rows.len());
        for ((reference, _), keep_row) in rows.into_iter().zip(keep) {
            if keep_row {
                facts_refs.push(reference);
            }
        }
        self.imports.sort_by(|a, b| {
            (a.line, &a.spec, &a.names, &a.alias, a.reexport, a.type_only).cmp(&(
                b.line,
                &b.spec,
                &b.names,
                &b.alias,
                b.reexport,
                b.type_only,
            ))
        });
        let mut facts_bindings: Vec<Binding> =
            Vec::with_capacity(self.bindings.len() + self.returns.len());
        for (position, type_name) in &self.returns {
            if let Some(scope) = scope_of(*position)
                && let Ok(scope_u32) = u32::try_from(scope)
            {
                facts_bindings.push(Binding {
                    scope: Some(scope_u32),
                    name: String::new().into(),
                    type_name: type_name.clone().into(),
                    line: symbols[scope].line,
                    visibility: None,
                    value_byte: NO_BYTE,
                    declared: true,
                });
            }
        }
        for binding in &self.bindings {
            if binding.type_name.is_empty() {
                continue;
            }
            facts_bindings.push(Binding {
                scope: scope_of(binding.position).and_then(|s| u32::try_from(s).ok()),
                name: binding.name.clone().into(),
                type_name: binding.type_name.clone().into(),
                line: binding.line,
                visibility: None,
                value_byte: u32::try_from(binding.position).unwrap_or(NO_BYTE),
                declared: true,
            });
        }
        facts_bindings.sort_by(|a, b| {
            (
                a.line,
                &a.name,
                &a.type_name,
                a.scope,
                a.visibility.as_ref().map(|range| (range.start, range.end)),
                a.value_byte,
                a.declared,
            )
                .cmp(&(
                    b.line,
                    &b.name,
                    &b.type_name,
                    b.scope,
                    b.visibility.as_ref().map(|range| (range.start, range.end)),
                    b.value_byte,
                    b.declared,
                ))
        });
        facts_bindings.dedup();
        let mut grouped: Vec<Fields> = Vec::new();
        self.raw_fields.sort_by_key(|field| field.position);
        for field in &self.raw_fields {
            let Some(mut owner) = scope_of(field.position) else {
                continue;
            };
            while !kinds[owner].is_type() {
                match parents[owner] {
                    Some(parent) => owner = parent,
                    None => break,
                }
            }
            if !kinds[owner].is_type() {
                continue;
            }
            let owner_u32 = owner as u32;
            match grouped.iter_mut().find(|group| group.owner == owner_u32) {
                Some(group) => {
                    group.names.push(FieldName::Text(field.name.clone()));
                    group.types.push(field.type_name.clone());
                }
                None => grouped.push(Fields {
                    owner: owner_u32,
                    names: vec![FieldName::Text(field.name.clone())],
                    types: vec![field.type_name.clone()],
                }),
            }
        }
        let mut facts_envs: Vec<EnvRead> = Vec::new();
        for env in &self.raw_envs {
            if env.text.is_empty() {
                continue;
            }
            facts_envs.push(EnvRead {
                name: env
                    .text
                    .strip_prefix('"')
                    .and_then(|rest| rest.strip_suffix('"'))
                    .unwrap_or(&env.text)
                    .into(),
                scope: scope_of(env.byte).and_then(|s| u32::try_from(s).ok()),
                line: env.line,
                access: EnvAccess::Read,
            });
        }
        facts_envs.sort_by(|a, b| {
            (a.line, &a.name, a.scope, a.access).cmp(&(b.line, &b.name, b.scope, b.access))
        });
        Parsed {
            facts: Facts {
                doc,
                symbols,
                imports: std::mem::take(&mut self.imports),
                refs: facts_refs,
                bindings: facts_bindings,
                fields: grouped,
                envs: facts_envs,
                coverage: Coverage::Complete,
                ..Facts::default()
            },
            spans: ranges,
            identities: Vec::new(),
            incomplete: false,
        }
    }
}

#[cfg(all(test, feature = "lang-c"))]
#[allow(clippy::expect_used)]
mod tests {
    use super::super::support::first_difference;
    use crate::domain::facts::Coverage;
    use crate::domain::filetype::FileType;
    use crate::extract::engine::{self, Parsed};
    use std::path::PathBuf;

    /// Marks a file that the grammar itself reports as unreadable: no witness against the skim.
    const GRAMMAR_FAILED: &str = "grammar failed: ";

    /// The bytes both paths read.
    fn readable(source: &[u8]) -> Vec<u8> {
        let masked = crate::extract::lang::c::mask_platform_macros(source)
            .unwrap_or_else(|| source.to_vec());
        crate::extract::c_specifiers::rewrite(&masked, false).map_or(masked, |(bytes, _)| bytes)
    }

    /// The engine side of the oracle, mirroring the dispatch for a C file: platform-macro
    /// mask, grammar pack, SQL post-parse, before the shared tails both paths receive.
    fn engine_parsed(path: &str, source: &[u8]) -> Parsed {
        let masked = readable(source);
        let (pack, language, query) =
            crate::extract::lang::lookup_for_source(FileType::C, path, Some(&masked))
                .expect("C pack");
        let post_parse = [crate::extract::sql::post_parse as engine::PostParse];
        engine::extract_with_post_parse(
            &language,
            query,
            &pack.hooks,
            path,
            &masked,
            false,
            &post_parse,
        )
    }

    fn check(path: &str, source: &[u8]) -> Result<bool, String> {
        let masked = readable(source);
        let (pack, _, _) =
            crate::extract::lang::lookup_for_source(FileType::C, path, Some(&masked))
                .expect("C pack");
        let Some(fast) = super::extract(path, &masked, false, true, &pack.hooks) else {
            return Ok(false);
        };
        let engine = engine_parsed(path, source);
        match first_difference(&fast, &engine) {
            None => Ok(true),
            Some(_) if engine.facts.coverage != Coverage::Complete => {
                Err(format!("{GRAMMAR_FAILED}{path}"))
            }
            Some(diff) => Err(format!("{path}: {diff}")),
        }
    }

    const MATCH_FIXTURES: &[&str] = &[
        "FOO int f(void) {}\n",
        "void (*f) (void);\n",
        "int f(void) {\n  int n = 0;\n#ifdef X\n  n |= go(n);\n  *n = 1;\n#endif\n  if (n) return L'x' == TRUE;\n  return (U)(size_t)(n - 1);\n}\n",
        "enum kind of(const M *m) { return m->kind; }\nvoid each(void (*)(void *), char **, int n);\n",
        "PHP_FUNCTION(sum) {\n  go(1);\n}\nint PRIV(add)(int a) { return PRIV(add)(a - 1); }\nTEMPLATE(Type) = { A, B };\n",
        "void f(int *a, int n) {\n  if (n) *a = n;\n  if (!n && a[0]++ < 9 || n++ > MAX) *a = *a = 0;\n  n = (n == KIND) ? n : 1;\n}\n",
        "void f(void *p) {\n  g((T **)&p, (unsigned int)-X);\n  (*callback)(p, SIZE);\n  s = (T){p, size, 0};\n  n = sizeof(T) * count + offsetof(T, a);\n}\n",
        "const M m = { .id = KIND, .run = &go, [IDX] = VALUE, };\nstatic int t[8][64] = {{0}};\n",
        "static STACK_OF(T) *make(const STACK_OF(T) *in) {\n  STACK_OF(T) *all = (STACK_OF(T) *)in;\n  alignas(16) char b[SIZE + 1];\n  return all;\n}\n",
        "#ifdef __cplusplus\nextern \"C\" {\n#endif\nMEM_STATIC int f(void) { return 1; }\n#ifdef __cplusplus\n}\n#endif\n",
        "int a; // about a\nint b;\n/* about f */\nint f(void) {\n#ifdef X\n  int local = 0;\n#endif\n  return 0;\n}\n#define LONG do { \\\n } while (0) \\\n\nint c;\n",
        "Handle get_value(State *s) { return s->handle; }\n",
        "#ifdef ENABLE\n#define MARK /* no action */\n#endif\nint after;\n",
        "#define EMPTY(x) /* unused */\n#define NEXT(x) run(x)\nint after;\n",
        "int add(void);\nint counter = 0;\nstatic unsigned long total;\n",
        "struct Empty {};\n",
        "enum Color { RED, GREEN = 2, BLUE };\n",
        "typedef int Count;\ntypedef char *Name;\n",
        "#include <stdio.h>\n#include \"local.h\"\n#define LIMIT 42\n#define MAX(a, b) ((a) > (b) ? (a) : (b))\n",
        "mytype make(void) {}\nint plain(void) {}\n",
        "struct Point {};\nstruct Point origin;\n",
        "extern int errno;\nconst char *label = \"x\";\n",
        "unsigned long hash(void);\n",
        "int add(int a, char *b);\nint sub(int a, int b) {}\n",
        "typedef struct {} Hidden;\n",
        "typedef struct {\n  int x;\n  char *label;\n} RanState;\n",
        "typedef enum {\n  RED,\n  GREEN\n} Color;\n",
        "typedef union {\n  int i;\n  float f;\n} Value;\n",
        "typedef struct { int x; } *PointPtr;\n",
        "int f(void) { return 1; }\n",
        "int f(int x) { return x; }\n",
        "int calls(void) { sink(1); }\n",
        "struct S { int field; char *label; unsigned flags : 3; };\n",
        "int f(void) { int x = 1; return x + 2; }\n",
        "int g(int a) { if (a > 0) { return a; } return -a; }\n",
        "char *env(void) { return getenv(\"HOME\"); }\n",
        "struct S { int field; };\nint use(void) { struct S s; return s.field; }\n",
        "int arr(void) { int t[] = {1, 2}; return t[0]; }\n",
        "int a, b = 2, *p;\n",
        "static const int tbl[] = {1, 2};\n",
        "int f(void) { int x = 1, y = 2; return x + y; }\n",
        "typedef int A, *B;\n",
        "struct S { int a, b; };\n",
        "struct S { int f; };\nint h(struct S *s) { return s->f(); }\n",
        "// Doc sentence here. Second sentence.\nint documented;\n",
        "/* Multi\n   line doc. */\nint x;\n",
        "// Unrelated.\n\nint y;\n",
        "size_t f(void) {}\nsize_t counted;\n",
        "int f(void) { int get = 1; return get ? 2 : 3; }\n",
        "int f(void) { int mask = 0; mask <<= 1; return mask; }\n",
        "int f(int a) { return a > 0 && a < 9; }\n",
        "#define LONG_MACRO(a) \\\n  ((a) + 1)\nint after;\n",
        "#define TRAIL 1 /* trailing */\nint after;\n",
        "void f(void) { int x = sizeof(FOO); }\n",
        "void f(void) { int x = sizeof(struct S *); }\n",
        "void f(void) { int x = sizeof(FOO *); }\n",
        "int f(void) { return cast(FOO, 1); }\n",
        "void f(void) { int y = (T)(U)x; }\n",
        "void f(void) { int y = (T)(x); }\n",
        "void f(void) { g((char *)(blk + 1)); }\n",
        "void f(void) { g(D, int, X); }\n",
        "void f(void) { g(D, unsigned, X); }\n",
        "void f(void) { goto done; done: return; }\n",
        "void f(void) { return int; }\n",
        "void f(void) { int y = x + int; }\n",
        "typedef void (*Pfunc)(void);\n",
        "const char *(f) (lua_State *L, int idx);\n",
        "void f(void) { le *= 2; }\n",
        "static int **getgclist(int *o) { return 0; }\n",
        "int **make(void);\n",
        "void f(int **pp, char **names) { int **local = pp; }\n",
        "struct S { int **values; };\n",
        "typedef int **IntPtr;\n",
    ];

    const BAIL_FIXTURES: &[&str] = &[
        "int café;\n",
        "int f(void) { return FOO BAR; }\n",
        "void f(void) { g(D, unsigned short, X); }\n",
        "void f(void) { g(D, const int, X); }\n",
        "lua_State *(f) (void) { return 0; }\n",
    ];

    #[test]
    fn typedef_name_line_is_the_declarator_line() {
        let parsed = engine_parsed(
            "fixture.c",
            b"typedef struct {\n  int x;\n} RanState;\ntypedef enum {\n  RED\n} Color;\n",
        );
        let mut lines = Vec::new();
        for symbol in &parsed.facts.symbols {
            if symbol.name == "RanState" || symbol.name == "Color" {
                lines.push((symbol.name, symbol.line));
            }
        }
        assert_eq!(
            lines,
            vec![
                ("RanState".to_owned().into(), 3),
                ("Color".to_owned().into(), 6)
            ]
        );
        let parsed = engine_parsed_cpp("fixture.cc", b"typedef struct {\n  int x;\n} Point;\n");
        let mut found = None;
        for symbol in &parsed.facts.symbols {
            if symbol.name == "Point" {
                found = Some(symbol.line);
            }
        }
        assert_eq!(found, Some(3));
    }

    #[test]
    fn differential_oracle_c_fixtures_match() {
        let mut diffs = Vec::new();
        for (index, source) in MATCH_FIXTURES.iter().enumerate() {
            match check("fixture.c", source.as_bytes()) {
                Ok(true) => {}
                Ok(false) => diffs.push(format!("fixture {index}: unexpected bail")),
                Err(diff) => diffs.push(format!("fixture {index}: {diff}")),
            }
        }
        assert!(diffs.is_empty(), "{}", diffs.join("\n"));
    }

    #[test]
    fn differential_oracle_c_fixtures_bail() {
        let mut diffs = Vec::new();
        for (index, source) in BAIL_FIXTURES.iter().enumerate() {
            match check("fixture.c", source.as_bytes()) {
                Ok(true) => diffs.push(format!("fixture {index}: skim matched, expected bail")),
                Ok(false) => {}
                Err(diff) => diffs.push(format!("fixture {index}: {diff}")),
            }
        }
        assert!(diffs.is_empty(), "{}", diffs.join("\n"));
    }

    const CPP_MATCH_FIXTURES: &[&str] = &[
        "#define EMPTY(x) /* unused */\n#define NEXT(x) run(x)\nint after;\n",
        "class A : public B {};\n",
        "typedef struct {\n  int x;\n} Point;\n",
        "typedef enum {\n  A,\n  B\n} Kind;\n",
        "class A : public ns::B<T> {};\n",
        "struct S { virtual ~S(); };\n",
        "void f(void) { delete p; }\n",
        "void f(void) { x = static_cast<size_t>(y); }\n",
        "struct S { S(int a) : x_(a), y_(B()) {} int x_; };\n",
        "using Alias = ns::Thing<int>;\n",
        "using ns::Thing;\n",
        "void f(void) { auto* p = new ns::Thing(1, 2); }\n",
        "void f(void) { ns::g(x); y = ns::v; }\n",
        "void f(void) { g<T>(x); }\n",
        "void f(void) { try { g(); } catch (const E& e) { h(e); } }\n",
        "namespace ns { int x; }\n",
        "namespace ns { int x = 1; }\n",
        "void AP::M(void) { }\n",
        "std::string f(void) { return g(); }\n",
        "void f(void) { auto p = new int[3]; }\n",
        "void f(void) { throw E(); }\n",
        "extern \"C\" { int x; }\n",
        "extern \"C\" { int x = 1; }\n",
        "void f(void) { auto* p = new Thing(1); }\n",
        "void f(void) { auto p = new Thing; }\n",
        "void f(void) { Thing* p = new Thing(1); }\n",
        "void AP::M(void);\n",
        "int AP::M(void) { return 1; }\n",
        "void f(void) { auto p = 1; }\n",
        "void f(void) { auto p = Thing(1); }\n",
        "void AP::M();\n",
        "void AP::M(int x);\n",
        "void f(void);\n",
        "int f(void) { return 1; }\n",
        "AP::M(void) { }\n",
        "void f(void) { auto p; }\n",
        "void f(void) { auto* p; }\n",
        "void f(void) { int p = 1; }\n",
        "void f(void) { a::b::c(x); }\n",
        "void f(void) { g(a::b::c); }\n",
        "void f(void) { x = a::b::c; }\n",
        "void f(void) { std::numeric_limits<uint64_t>::max(); }\n",
        "uint64_t f(void) { return std::numeric_limits<uint64_t>::max(); }\n",
        "int x;\n",
        "int x = 1;\n",
        "void f(void) {\n#define M 1\n}\n",
        "void f(void) { int v; ::g(&v); }\n",
        "class A { uint32_t seed_; };\n",
        "class A { uint32_t seed_; public: explicit A(uint32_t s) : seed_(s) {} };\n",
        "void f(void) { g(&v); }\n",
        "#define M \\\n  x\nint f(void) { return 1; }\n",
        "void f(void) { a::b::c<T>(x); }\n",
        "void f(void) { p = *a::b::c; }\n",
        "void f(void) {\n// Process one byte at a time.\n#define STEP1 \\\n  do { \\\n    int c = (l & 0xff) ^ *p++; \\\n    l = tbl[c] ^ (l >> 8); \\\n  } while (0)\n}\n",
        "template <int N>\nuint32_t f(const uint8_t* p) { return N; }\n",
        "template <typename T, int N>\nT f(T x) { return x; }\n",
        "template <unsigned int N>\nvoid f(void) { }\n",
        "template <int N = 4>\nvoid f(void) { }\n",
        "template <typename T = int>\nvoid f(void) { }\n",
        "class A { template <int N> void m(void) { } };\n",
        "template <int* P>\nvoid f(void) { }\n",
        "template <Foo<int> X>\nvoid f(void) { }\n",
        "void f(void) { g(Row{a, b}); }\n",
        "void f(void) { g(ns::Row{a}); }\n",
        "void f(void) { g(a::b::Row{a}); }\n",
        "void f(void) { return Row{a}; }\n",
        "void f(void) { g(Foo<int>{a}); }\n",
        "a::b::Row r;\n",
        "void f(void) { a::b::Row r; }\n",
        "a::b::Row f(void) { }\n",
        "void f(void) { auto* p = new a::b::Thing(); }\n",
        "class A : public a::b::B {};\n",
        "void f(void) { g(Foo<a::b::T>); }\n",
        "void f(void) { g(Foo<int>); }\n",
        "void f(void) { g(Foo<a::T>); }\n",
        "void f(void) { x = Foo<a::b::T>; }\n",
        "void f(void) { auto* p = new ns::Thing<int>(); }\n",
        "void f(void) { auto* p = new Thing<int>(); }\n",
        "int **get(void) { return 0; }\n",
        "int **AP::M(int **p) { return p; }\n",
        "int *&ref(int **p) { return *p; }\n",
        "class A { int **p; int **get(void); };\n",
        "void f(int **pp, int *&ref) { int **local = pp; int *&alias = ref; }\n",
        "typedef int **IntPtr;\n",
        "struct DBImpl::CompactionState { int x; };\n",
        "class A { public: ~A(); };\nA::~A() {}\n",
        "class Version::LevelFileNumIterator : public Iterator {};\n",
        "DBImpl::DBImpl(const Options& o) {}\n",
        "void f(void* raw, Store p) {\n  static_cast<Store*>(raw)->open();\n  std::move(p).self().open();\n  dynamic_cast<const Store<int>*>(raw)->all[2].open();\n  ns::make(raw)->open();\n}\n",
    ];

    const CPP_BAIL_FIXTURES: &[&str] = &[
        "void A::B::M();\n",
        "ns::AP::M(void) { }\n",
        "void f(void) { static_assert(1, \"x\"); }\n",
        "void f(void) { Row r{a}; }\n",
    ];

    #[test]
    fn differential_oracle_cpp_fixtures_match() {
        let mut diffs = Vec::new();
        for (index, source) in CPP_MATCH_FIXTURES.iter().enumerate() {
            match check_cpp("fixture.cc", source.as_bytes()) {
                Ok(true) => {}
                Ok(false) => diffs.push(format!("fixture {index}: unexpected bail")),
                Err(diff) => diffs.push(format!("fixture {index}: {diff}")),
            }
        }
        assert!(diffs.is_empty(), "{}", diffs.join("\n"));
    }

    #[test]
    fn differential_oracle_cpp_fixtures_bail() {
        let mut diffs = Vec::new();
        for (index, source) in CPP_BAIL_FIXTURES.iter().enumerate() {
            match check_cpp("fixture.cc", source.as_bytes()) {
                Ok(true) => diffs.push(format!("fixture {index}: skim matched, expected bail")),
                Ok(false) => {}
                Err(diff) => diffs.push(format!("fixture {index}: {diff}")),
            }
        }
        assert!(diffs.is_empty(), "{}", diffs.join("\n"));
    }

    fn corpus_c_files() -> Vec<PathBuf> {
        let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let clone_root = manifest.join("research/corpora/lua");
        let root = if let Some(root) = std::env::var_os("C_PROBE_ROOT") {
            Some(PathBuf::from(root))
        } else if clone_root.is_dir() {
            Some(clone_root)
        } else {
            let snapshots = manifest.join(".cache/corpus-snapshots");
            std::fs::read_dir(&snapshots).ok().and_then(|entries| {
                let mut found = None;
                for entry in entries.flatten() {
                    let candidate = entry.path().join("source/source");
                    if candidate.join("lapi.c").is_file() || candidate.join("src/lapi.c").is_file()
                    {
                        found = Some(candidate);
                        break;
                    }
                }
                found
            })
        };
        let Some(root) = root else {
            return Vec::new();
        };
        fn walk(dir: &std::path::Path, out: &mut Vec<PathBuf>) {
            let Ok(entries) = std::fs::read_dir(dir) else {
                return;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    walk(&path, out);
                } else if matches!(path.extension().and_then(|e| e.to_str()), Some("c" | "h")) {
                    out.push(path);
                }
            }
        }
        let mut files = Vec::new();
        walk(&root, &mut files);
        files.sort();
        files
    }

    fn engine_parsed_cpp(path: &str, source: &[u8]) -> Parsed {
        let masked = crate::extract::lang::c::mask_platform_macros(source)
            .unwrap_or_else(|| source.to_vec());
        let (pack, language, query) =
            crate::extract::lang::lookup_for_source(FileType::Cpp, path, Some(&masked))
                .expect("Cpp pack");
        let post_parse = [crate::extract::sql::post_parse as engine::PostParse];
        engine::extract_with_post_parse(
            &language,
            query,
            &pack.hooks,
            path,
            &masked,
            false,
            &post_parse,
        )
    }

    fn check_cpp(path: &str, source: &[u8]) -> Result<bool, String> {
        let masked = crate::extract::lang::c::mask_platform_macros(source)
            .unwrap_or_else(|| source.to_vec());
        let (pack, _, _) =
            crate::extract::lang::lookup_for_source(FileType::Cpp, path, Some(&masked))
                .expect("Cpp pack");
        let engine = engine_parsed_cpp(path, source);
        match super::extract_mode(path, &masked, false, true, &pack.hooks, true) {
            None => Ok(false),
            Some(fast) => match first_difference(&fast, &engine) {
                None => Ok(true),
                Some(diff) => Err(format!("{path}: {diff}")),
            },
        }
    }

    #[test]
    fn differential_oracle_c_corpus_sample() -> std::io::Result<()> {
        let files: Vec<PathBuf> = corpus_c_files().into_iter().take(48).collect();
        if files.is_empty() {
            eprintln!("C sample: local Lua corpus unavailable, checking repository C files");
            let root =
                std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/languages/c");
            return compare_c_files(
                &["main.c", "store.h", "pointers.c"].map(|name| root.join(name)),
            );
        }
        compare_c_files(&files)
    }

    #[test]
    #[ignore = "full C corpus differential (68 files), run explicitly"]
    fn differential_oracle_c_corpus_full() -> std::io::Result<()> {
        let files = corpus_c_files();
        assert!(!files.is_empty(), "full C comparison needs the Lua corpus");
        compare_c_files(&files)
    }

    fn compare_c_files(files: &[PathBuf]) -> std::io::Result<()> {
        let mut identical = 0usize;
        let mut unreadable = 0usize;
        let mut diffs = Vec::new();
        for path in files {
            let source = std::fs::read(path)?;
            let name = path.to_string_lossy().into_owned();
            match check(&name, &source) {
                Ok(true) => identical += 1,
                Ok(false) => {}
                Err(diff) if diff.starts_with(GRAMMAR_FAILED) => unreadable += 1,
                Err(diff) => diffs.push(diff),
            }
        }
        let total = files.len();
        let bail = total - identical - unreadable - diffs.len();
        eprintln!(
            "c differential: {total} files, {identical} identical, {unreadable} beyond the grammar, {bail} bail ({:.1}%), {} diffs shown",
            bail as f64 * 100.0 / total as f64,
            diffs.len()
        );
        assert!(diffs.is_empty(), "{}", diffs.join("\n"));
        Ok(())
    }
}
