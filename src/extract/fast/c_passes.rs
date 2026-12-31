//! Passes over the tokens of C and C++ that run behind either extraction path (`lang::c`): calls of
//! operators, constructors and member initializers, and arguments that are bare names.

use super::lexer::{Lexer, Tok, Token};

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
                // `next()`, `Row(1)`, `Row{}`
                if depth == 1 && current != "[" {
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

fn token_text<'a>(src: &'a str, token: &Token) -> &'a str {
    src.get(token.start as usize..token.end as usize)
        .unwrap_or_default()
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
