//! Shared zero-allocation tokenizer for the fast extractors (TASK 227).
//!
//! The lexer turns source bytes into borrowed tokens: words, numbers, string, raw-string and
//! rune literals, comments, and single-byte punctuation. It never allocates and never visits
//! whitespace twice; line numbers are counted during the scan. Language modules skim these
//! tokens and `Bail` on anything they do not understand with certainty, so the lexer may be
//! lenient where a language module validates (non-ASCII word bytes, number shapes).

/// Token class. Punctuation is always one byte; multi-byte operators arrive as consecutive
/// punctuation tokens for the language skim to recombine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tok {
    Word,
    Number,
    Str,
    RawStr,
    Rune,
    Regex,
    LineComment,
    BlockComment,
    Punct,
    /// The `<` that opens or closes a JSX element.
    JsxOpen,
    /// Text between JSX tags.
    JsxText,
}

/// One borrowed token: byte range `[start, end)` in the source and its 1-based start line.
/// `bad` marks an unterminated string, raw string, rune, or block comment; language modules
/// must bail on such a file.
#[derive(Clone, Copy, Debug)]
pub struct Token {
    pub kind: Tok,
    pub start: u32,
    pub end: u32,
    pub line: u32,
    pub bad: bool,
}

/// Whether a `/` may start a regex literal after the previous significant token
/// (TypeScript/JavaScript mode only; the Go mode never scans regexes).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Prev {
    Start,
    Operand,
    Operator,
}

/// Where the scan stands inside JSX.
#[derive(Clone, Copy)]
enum Jsx {
    /// Between `<` and `>`, with the open brackets of its type arguments.
    Tag {
        closing: bool,
        slash: bool,
        angles: usize,
    },
    /// Between the tags of an element.
    Children,
    /// In `{ .. }`, inside as many template substitutions.
    Braces { depth: usize, substitutions: usize },
}

pub struct Lexer<'a> {
    src: &'a [u8],
    pos: usize,
    line: u32,
    /// TypeScript/JavaScript mode: regex literals, template substitutions and JSX elements.
    ts: bool,
    /// Open JSX constructs, outermost first.
    elements: Vec<Jsx>,
    /// Python mode: `#` comments, prefixed and triple-quoted strings, f-strings.
    py: bool,
    /// Rust mode: nested block comments, raw and byte/C strings, char-vs-lifetime quotes.
    rs: bool,
    /// C mode: physical lines counted through backslash-newline splices in literals.
    c: bool,
    /// Erlang mode: `%` line comments and `@` inside atoms.
    erl: bool,
    /// Java mode: `"""` opens a text block, one string token.
    java: bool,
    /// Kotlin mode: nested block comments, `"""` raw strings, backtick
    /// identifiers, `$`-templates split like Python f-strings.
    kt: bool,
    /// Swift mode: nested block comments, `"""` multiline and `#`-raw
    /// strings, `\(`-interpolation split like Kotlin templates.
    sw: bool,
    /// Ruby mode: `#` comments, `=begin`/`=end` block comments, quoted
    /// strings with `#{}` interpolations split into segments, `%` literals
    /// and heredocs rejected as bad, `@`/`$` variables as words, newline
    /// tokens, and `?`/`!` identifier suffixes.
    rb: bool,
    /// Elixir mode: `#` comments, newline tokens, quoted strings with
    /// `#{}` interpolations, triple heredocs, sigils as opaque tokens,
    /// `?x` char literals and qualified aliases as single words.
    el: bool,
    prev: Prev,
    /// TypeScript/JavaScript mode, per open parenthesis: the head of `if`, `while`, `for` or
    /// `with`, behind which a statement and so a regex may start.
    heads: Vec<bool>,
    /// The previous significant token is such a keyword.
    head: bool,
    /// The previous significant token is a dot.
    dot: bool,
    /// Inside a template literal segment (between backticks and `${` opens).
    in_template: bool,
    /// Brace depth per open `${` substitution, innermost last.
    subst_depths: Vec<usize>,
    /// Open f-strings, outermost first; an interpolation of the innermost one is
    /// being scanned exactly when `interp_depths.len() + 1 == fstr_stack.len()`.
    fstr_stack: Vec<PyFStr>,
    /// Brace depth per open f-string interpolation, innermost last.
    interp_depths: Vec<usize>,
    /// Open Kotlin string literals, outermost first; an interpolation of the
    /// innermost one is being scanned exactly when
    /// `interp_depths.len() + 1 == kt_stack.len()`.
    kt_stack: Vec<KtStr>,
    /// Open Swift string literals, outermost first; an interpolation of the
    /// innermost one is being scanned exactly when
    /// `interp_depths.len() == sw_stack.len()`.
    sw_stack: Vec<SwStr>,
    /// Open Ruby double-quoted/backtick string literals, outermost first.
    rb_stack: Vec<RbStr>,
    /// Open Elixir string/charlist literals, outermost first.
    el_stack: Vec<ElStr>,
}

/// One open Python f-string literal: its quote and prefix shape.
#[derive(Clone, Copy)]
struct PyFStr {
    quote: u8,
    triple: bool,
    raw: bool,
}

/// One open Kotlin string literal: raw (`"""`) or regular (`"`).
#[derive(Clone, Copy)]
struct KtStr {
    raw: bool,
    /// Signs in front of a part: two in `$$"""$$name costs $5"""`.
    dollars: u8,
}

/// One open Swift string literal: its `#` count (0 for ordinary strings) and
/// whether it is a `"""` multiline literal.
#[derive(Clone, Copy)]
struct SwStr {
    hashes: u8,
    multiline: bool,
}

/// One open Ruby string literal: its closing quote byte (double quote or
/// backtick); interpolation is always active for both.
#[derive(Clone, Copy)]
struct RbStr {
    quote: u8,
}

/// One open Elixir quoted literal: quote byte and whether it is triple-quoted.
#[derive(Clone, Copy)]
struct ElStr {
    quote: u8,
    triple: bool,
}

impl<'a> Lexer<'a> {
    pub fn new(src: &'a [u8]) -> Self {
        Lexer {
            src,
            pos: 0,
            line: 1,
            ts: false,
            py: false,
            rs: false,
            c: false,
            erl: false,
            java: false,
            kt: false,
            sw: false,
            rb: false,
            el: false,
            prev: Prev::Start,
            heads: Vec::new(),
            head: false,
            dot: false,
            in_template: false,
            elements: Vec::new(),
            subst_depths: Vec::new(),
            fstr_stack: Vec::new(),
            interp_depths: Vec::new(),
            kt_stack: Vec::new(),
            sw_stack: Vec::new(),
            rb_stack: Vec::new(),
            el_stack: Vec::new(),
        }
    }

    /// Query-only Groovy block lookup. Reuse Kotlin's interpolation stack and accept
    /// slash literals only at unambiguous operand starts. Reject division,
    /// dollar-slashy and multiline slash syntax rather than pairing across it.
    pub fn groovy_blocks(src: &'a [u8]) -> impl Iterator<Item = Token> + 'a {
        let mut lexer = Self {
            kt: true,
            ..Self::new(src)
        };
        let mut operand = true;
        std::iter::from_fn(move || {
            let mut token = lexer.next()?;
            let start = token.start as usize;
            match token.kind {
                Tok::LineComment | Tok::BlockComment => return Some(token),
                Tok::Rune if src[start..].starts_with(b"'''") => {
                    lexer.pos = start;
                    token = lexer.py_string(start, false, false);
                }
                Tok::Punct if src[start] == b'/' => {
                    if operand {
                        lexer.pos = start;
                        token = lexer.regex_token();
                    } else {
                        token.bad = true;
                    }
                }
                _ => {}
            }
            operand = matches!(src[start], b'=' | b'(' | b'[' | b',' | b':');
            Some(token)
        })
    }

    /// Python mode: `#` line comments, string prefixes (`r`, `b`, `u`, `f` and
    /// their pairs), triple-quoted literals, and f-strings split into literal
    /// segments (`Tok::Str`, the opening `{` rides at the end of its segment),
    /// interpolation expression tokens, and `}` punctuation tokens.
    #[cfg(feature = "lang-python")]
    pub fn new_py(src: &'a [u8]) -> Self {
        Lexer {
            py: true,
            ..Lexer::new(src)
        }
    }

    /// Rust mode: nested block comments; `r".."`, `r#".."#`, `br#".."#` raw strings and
    /// `b".."`, `c".."` quoted strings (newlines allowed, counted); `b'.'` byte chars; a
    /// lone `'` before an identifier is lifetime punctuation, a closed `'x'` a rune token.
    #[cfg(feature = "lang-rust")]
    pub fn new_rs(src: &'a [u8]) -> Self {
        Lexer {
            rs: true,
            ..Lexer::new(src)
        }
    }

    /// C mode: the base scan (line/block comments, quoted strings, char literals) with
    /// physical lines counted through backslash-newline splices inside literals.
    #[cfg(any(feature = "lang-c", feature = "lang-cpp"))]
    pub fn new_c(src: &'a [u8]) -> Self {
        Lexer {
            c: true,
            ..Lexer::new(src)
        }
    }

    /// Erlang mode: `%` line comments; `@` continues an atom word.
    #[cfg(feature = "lang-erlang")]
    pub fn new_erl(src: &'a [u8]) -> Self {
        Lexer {
            erl: true,
            ..Lexer::new(src)
        }
    }

    /// Kotlin mode: nested block comments; regular and `"""` raw strings with
    /// `$`-templates split into literal segments (the `${` rides at the end of
    /// its segment, the closing `}` at the start of the next) around
    /// interpolation expression tokens; backtick identifiers as single words.
    #[cfg(feature = "lang-kotlin")]
    pub fn new_kt(src: &'a [u8]) -> Self {
        Lexer {
            kt: true,
            ..Lexer::new(src)
        }
    }

    /// Swift mode: nested block comments; regular, `"""` multiline and
    /// `#`-raw string literals with `\(` interpolations split into literal
    /// segments (the `\(` rides at the end of its segment, the closing `)`
    /// at the start of the next) around interpolation expression tokens;
    /// backtick identifiers as single words.
    #[cfg(feature = "lang-swift")]
    pub fn new_sw(src: &'a [u8]) -> Self {
        Lexer {
            sw: true,
            ..Lexer::new(src)
        }
    }

    /// Ruby mode: `#` line comments and `=begin`/`=end` block comments;
    /// single-quoted strings without escapes beyond `\\`/`\'`; double-quoted
    /// and backtick strings split at `#{}` interpolations; newline
    /// punctuation tokens; `%` literals, heredocs and regex interpolation
    /// marked bad so the skim bails to the engine.
    #[cfg(feature = "lang-ruby")]
    pub fn new_rb(src: &'a [u8]) -> Self {
        Lexer {
            rb: true,
            ..Lexer::new(src)
        }
    }

    /// Elixir mode: `#` line comments, newline tokens, double/single quoted
    /// strings and heredocs split at `#{` interpolations, sigils as opaque
    /// tokens (lowercase interpolated sigils parsed by the skim), `?x` char
    /// literals, and qualified aliases (`Plug.HTML`) as one word.
    #[cfg(feature = "lang-elixir")]
    pub fn new_el(src: &'a [u8]) -> Self {
        Lexer {
            el: true,
            ..Lexer::new(src)
        }
    }

    /// A Rust raw string from `start` (its prefix) with `hashes` `#` bytes: `self.pos` is
    /// just past the opening quote; consumes through the closing `"` plus `hashes` `#`.
    fn rs_raw_string(&mut self, start: usize, hashes: usize) -> Token {
        let line = self.line;
        let mut bad = true;
        while let Some(&byte) = self.src.get(self.pos) {
            if byte == b'\n' {
                self.line += 1;
                self.pos += 1;
            } else if byte == b'"'
                && (0..hashes).all(|h| self.src.get(self.pos + 1 + h) == Some(&b'#'))
            {
                self.pos += 1 + hashes;
                bad = false;
                break;
            } else {
                self.pos += 1;
            }
        }
        self.emit(Tok::RawStr, start, line, bad)
    }

    /// A Rust quoted string (`"` or `b"` or `c"`) from `start`: `self.pos` is on the
    /// opening quote. Newlines are literal content and counted.
    fn rs_quoted(&mut self, start: usize) -> Token {
        let line = self.line;
        self.pos += 1;
        let mut bad = true;
        while let Some(&byte) = self.src.get(self.pos) {
            match byte {
                b'\\' => {
                    self.pos += 1;
                    if self.src.get(self.pos) == Some(&b'\n') {
                        self.line += 1;
                    }
                    self.pos += 1;
                }
                b'"' => {
                    self.pos += 1;
                    bad = false;
                    break;
                }
                b'\n' => {
                    self.line += 1;
                    self.pos += 1;
                }
                _ => {
                    self.pos += 1;
                }
            }
        }
        self.emit(Tok::Str, start, line, bad)
    }

    /// One Rust `'` token: an escaped char literal scans to its closing quote; a single
    /// character followed by `'` is a rune; anything else is lifetime punctuation.
    fn rs_rune_or_lifetime(&mut self) -> Token {
        let start = self.pos;
        let line = self.line;
        match self.src.get(self.pos + 1) {
            Some(b'\\') => {
                self.pos += 1;
                let mut bad = true;
                while let Some(&byte) = self.src.get(self.pos) {
                    match byte {
                        b'\\' => {
                            self.pos += 2;
                        }
                        b'\'' => {
                            self.pos += 1;
                            bad = false;
                            break;
                        }
                        b'\n' => break,
                        _ => {
                            self.pos += 1;
                        }
                    }
                }
                self.emit(Tok::Rune, start, line, bad)
            }
            Some(&next) => {
                let len = match next {
                    0x00..=0x7f => 1,
                    0xc0..=0xdf => 2,
                    0xe0..=0xef => 3,
                    _ => 4,
                };
                if self.src.get(self.pos + 1 + len) == Some(&b'\'') {
                    self.pos += 2 + len;
                    self.emit(Tok::Rune, start, line, false)
                } else {
                    self.pos += 1;
                    self.emit(Tok::Punct, start, line, false)
                }
            }
            None => {
                self.pos += 1;
                self.emit(Tok::Punct, start, line, false)
            }
        }
    }

    /// `1.` without a fraction, unlike the range `1..`, the call `1.max(x)` and the index `x.0.y`.
    fn ends_float(&self, start: usize) -> bool {
        let next = self.src.get(self.pos + 1);
        !next.is_some_and(|&byte| byte == b'.' || is_word_start(byte))
            && (start == 0 || self.src[start - 1] != b'.')
            && self.src[start..self.pos]
                .iter()
                .all(|byte| byte.is_ascii_digit() || *byte == b'_')
    }

    /// A Rust word-position token: raw/byte/C string prefixes and `r#` raw identifiers
    /// are recognized before the plain word scan.
    fn rs_word(&mut self) -> Token {
        let start = self.pos;
        let line = self.line;
        let at = |index: usize| self.src.get(index).copied();
        let first = at(start).unwrap_or_default();
        let mut hash_at = start + 1;
        let mut prefixed = true;
        match first {
            b'r' => {}
            b'b' | b'c' => {
                if at(hash_at) == Some(b'r') {
                    hash_at += 1;
                } else if at(hash_at) == Some(b'"') {
                    self.pos = hash_at;
                    return self.rs_quoted(start);
                } else if first == b'b' && at(hash_at) == Some(b'\'') {
                    // Byte char `b'x'` or `b'\n'`: scan to the closing quote.
                    self.pos = hash_at + 1;
                    let mut bad = true;
                    while let Some(&byte) = self.src.get(self.pos) {
                        match byte {
                            b'\\' => {
                                self.pos += 2;
                            }
                            b'\'' => {
                                self.pos += 1;
                                bad = false;
                                break;
                            }
                            b'\n' => break,
                            _ => {
                                self.pos += 1;
                            }
                        }
                    }
                    return self.emit(Tok::Rune, start, line, bad);
                } else {
                    prefixed = false;
                }
            }
            _ => {
                prefixed = false;
            }
        }
        if prefixed {
            let mut hashes = 0usize;
            while at(hash_at + hashes) == Some(b'#') {
                hashes += 1;
            }
            if hashes > 0 || first == b'r' || hash_at > start + 1 {
                match at(hash_at + hashes) {
                    Some(b'"') => {
                        self.pos = hash_at + hashes + 1;
                        return self.rs_raw_string(start, hashes);
                    }
                    Some(next) if hashes > 0 && first == b'r' && is_word_start(next) => {
                        // Raw identifier `r#name`: one word token including the prefix.
                        self.pos = hash_at + hashes + 1;
                        while self.src.get(self.pos).is_some_and(|&b| is_word_part(b)) {
                            self.pos += 1;
                        }
                        return self.emit(Tok::Word, start, line, false);
                    }
                    _ => {}
                }
            }
        }
        self.pos = start + 1;
        while self.src.get(self.pos).is_some_and(|&b| is_word_part(b)) {
            self.pos += 1;
        }
        self.emit(Tok::Word, start, line, false)
    }

    /// TypeScript/JavaScript mode: `/re/flags` literals become `Tok::Regex` tokens
    /// where the previous significant token permits a regex, and template literals
    /// are split at `${` substitutions (segment tokens are `RawStr`, the `${` rides
    /// at the end of the opening segment, substitution braces are ordinary tokens,
    /// and the closing `}` switch resumes segment scanning).
    #[cfg(any(test, feature = "lang-javascript", feature = "lang-typescript"))]
    pub fn new_ts(src: &'a [u8]) -> Self {
        // `#!/usr/bin/env node` is a line of its own, not a comment; the grammar skips a byte
        // order mark.
        let pos = if src.starts_with(b"#!") {
            memchr::memchr(b'\n', src).unwrap_or(src.len())
        } else if src.starts_with(b"\xef\xbb\xbf") {
            3
        } else {
            0
        };
        Lexer {
            ts: true,
            pos,
            ..Lexer::new(src)
        }
    }

    /// Java mode.
    #[cfg(any(test, feature = "lang-java"))]
    pub fn new_java(src: &'a [u8]) -> Self {
        Lexer {
            java: true,
            ..Lexer::new(src)
        }
    }

    /// A text block from its quotes on.
    fn text_block(&mut self) -> Token {
        let start = self.pos;
        let line = self.line;
        self.pos += 3;
        while let Some(&byte) = self.src.get(self.pos) {
            if self.src[self.pos..].starts_with(b"\"\"\"") {
                self.pos += 3;
                return self.emit(Tok::Str, start, line, false);
            }
            self.line += u32::from(byte == b'\n');
            self.pos +=
                1 + usize::from(byte == b'\\' && self.src.get(self.pos + 1) != Some(&b'\n'));
        }
        self.pos = self.src.len();
        self.emit(Tok::Str, start, line, true)
    }

    /// Whether the `<` here opens an element: `<Row key={id}`, `<br/>`, or `<Row>` with its
    /// `</Row` further on. `<Row>value` states a type, `<T,>(x) => ..` is a function.
    fn opens_element(&self) -> bool {
        /// Words that start a type.
        const TYPES: [&[u8]; 8] = [
            b"const",
            b"keyof",
            b"typeof",
            b"unique",
            b"readonly",
            b"new",
            b"abstract",
            b"infer",
        ];
        if self.prev == Prev::Operand {
            return false;
        }
        let rest = &self.src[self.pos + 1..];
        let part = |byte: &u8| is_word_part(*byte) || matches!(byte, b'$' | b'-' | b'.' | b':');
        let length = rest.iter().take_while(|byte| part(byte)).count();
        let (name, behind) = rest.split_at(length);
        let Some(first) = name.first() else {
            return rest.first() == Some(&b'>');
        };
        if !is_word_start(*first) && *first != b'$' || TYPES.contains(&name) {
            return false;
        }
        let trim = |bytes: &'a [u8]| bytes.trim_ascii_start();
        let mut behind = trim(behind);
        if behind.first() == Some(&b'<') {
            // `<Table<Row> rows={rows}>`
            let mut depth = 0usize;
            let end = behind.iter().position(|byte| {
                match byte {
                    b'<' => depth += 1,
                    b'>' => depth -= 1,
                    _ => {}
                }
                depth == 0
            });
            let Some(end) = end else { return false };
            behind = trim(&behind[end + 1..]);
        }
        match behind.first() {
            Some(b'/' | b'{') => true,
            Some(b'>') => {
                let closing = [b"</".as_slice(), name].concat();
                memchr::memmem::find(behind, &closing).is_some()
            }
            Some(byte) if is_word_start(*byte) => match behind.strip_prefix(b"extends") {
                Some(more) => matches!(trim(more).first(), Some(b'=' | b'/' | b'>')),
                None => true,
            },
            _ => false,
        }
    }

    /// The `&` starts a character reference that is none: `&nbsp;` and `&#160;` are, `a && b` and
    /// `a & b` start none.
    fn broken_reference(&self, at: usize) -> bool {
        let rest = &self.src[at + 1..];
        if !rest
            .first()
            .is_some_and(|next| next.is_ascii_alphabetic() || *next == b'#')
        {
            return false;
        }
        let Some(end) = rest.iter().take(31).position(|byte| *byte == b';') else {
            return true;
        };
        !match &rest[..end] {
            [b'#', b'x' | b'X', digits @ ..] => {
                (1..=6).contains(&digits.len()) && digits.iter().all(u8::is_ascii_hexdigit)
            }
            [b'#', digits @ ..] => {
                (1..=5).contains(&digits.len()) && digits.iter().all(u8::is_ascii_digit)
            }
            name => name.iter().all(u8::is_ascii_alphabetic),
        }
    }

    /// One token of a tag: a name with its dashes, a string without escapes, or a sign.
    fn tag_token(&mut self) -> Token {
        let start = self.pos;
        let line = self.line;
        let byte = self.src[start];
        self.pos += 1;
        if let Some(Jsx::Tag { slash, .. }) = self.elements.last_mut()
            && byte != b'>'
        {
            *slash = byte == b'/';
        }
        match byte {
            b'"' | b'\'' => {
                let mut bad = false;
                loop {
                    match self.src.get(self.pos) {
                        None => {
                            bad = true;
                            break;
                        }
                        Some(&b'\n') => self.line += 1,
                        Some(&b'&') => bad |= self.broken_reference(self.pos),
                        Some(quote) if *quote == byte => {
                            self.pos += 1;
                            break;
                        }
                        Some(_) => {}
                    }
                    self.pos += 1;
                }
                self.emit(Tok::Str, start, line, bad)
            }
            _ if is_word_start(byte) || byte == b'$' => {
                while self
                    .src
                    .get(self.pos)
                    .is_some_and(|b| is_word_part(*b) || matches!(b, b'$' | b'-'))
                {
                    self.pos += 1;
                }
                self.emit(Tok::Word, start, line, false)
            }
            b'{' => {
                self.elements.push(Jsx::Braces {
                    depth: 1,
                    substitutions: self.subst_depths.len(),
                });
                self.emit(Tok::Punct, start, line, false)
            }
            b'>' => {
                let mut whole = false;
                match self.elements.last_mut() {
                    Some(Jsx::Tag { angles, .. }) if *angles > 0 => *angles -= 1,
                    Some(&mut Jsx::Tag { closing, slash, .. }) => {
                        self.elements.pop();
                        if closing {
                            self.elements.pop();
                        } else if !slash {
                            self.elements.push(Jsx::Children);
                        }
                        whole = closing || slash;
                    }
                    _ => {}
                }
                let token = self.emit(Tok::Punct, start, line, false);
                if whole {
                    self.prev = Prev::Operand;
                }
                token
            }
            _ => {
                if let (b'<', Some(Jsx::Tag { angles, .. })) = (byte, self.elements.last_mut()) {
                    *angles += 1;
                }
                self.emit(Tok::Punct, start, line, false)
            }
        }
    }

    /// Text, the next tag or `{` between the tags of an element.
    fn child_token(&mut self) -> Option<Token> {
        let start = self.pos;
        let line = self.line;
        let mut bad = false;
        let mut blank = true;
        while let Some(&byte) = self.src.get(self.pos) {
            match byte {
                b'<' | b'{' => break,
                b'>' | b'}' => bad = true,
                b'&' => bad |= self.broken_reference(self.pos),
                b'\n' => self.line += 1,
                _ => {}
            }
            blank &= byte.is_ascii_whitespace();
            self.pos += 1;
        }
        if !blank {
            return Some(self.emit(Tok::JsxText, start, line, bad));
        }
        let (start, line) = (self.pos, self.line);
        let byte = *self.src.get(start)?;
        self.pos += 1;
        if byte == b'{' {
            self.elements.push(Jsx::Braces {
                depth: 1,
                substitutions: self.subst_depths.len(),
            });
            return Some(self.emit(Tok::Punct, start, line, false));
        }
        let rest = &self.src[self.pos..];
        let closing = rest.iter().find(|byte| !byte.is_ascii_whitespace()) == Some(&b'/');
        self.elements.push(Jsx::Tag {
            closing,
            slash: false,
            angles: 0,
        });
        Some(self.emit(Tok::JsxOpen, start, line, false))
    }

    fn regex_allowed(&self) -> bool {
        (self.ts || self.rb) && self.prev != Prev::Operand
    }

    fn note(&mut self, kind: Tok, start: usize, end: usize) {
        if matches!(kind, Tok::LineComment | Tok::BlockComment) {
            return;
        }
        let head = std::mem::replace(&mut self.head, false);
        let dot = std::mem::replace(&mut self.dot, false);
        self.prev = match kind {
            Tok::Word => {
                let word = &self.src[start..end];
                self.head = self.ts && !dot && matches!(word, b"if" | b"while" | b"for" | b"with");
                if matches!(
                    word,
                    b"return"
                        | b"typeof"
                        | b"instanceof"
                        | b"in"
                        | b"of"
                        | b"new"
                        | b"delete"
                        | b"void"
                        | b"case"
                        | b"do"
                        | b"else"
                        | b"yield"
                        | b"await"
                        | b"throw"
                ) || (self.rb
                    && matches!(
                        word,
                        b"if"
                            | b"unless"
                            | b"while"
                            | b"until"
                            | b"when"
                            | b"then"
                            | b"elsif"
                            | b"begin"
                            | b"rescue"
                            | b"ensure"
                            | b"and"
                            | b"or"
                            | b"not"
                    ))
                {
                    Prev::Operator
                } else {
                    Prev::Operand
                }
            }
            Tok::Punct => {
                let byte = self.src[start];
                self.dot = byte == b'.';
                if self.ts && byte == b'(' {
                    self.heads.push(head);
                }
                if self.ts && byte == b')' && self.heads.pop() == Some(true) {
                    Prev::Operator
                } else if matches!(byte, b')' | b']' | b'}') {
                    Prev::Operand
                } else {
                    Prev::Operator
                }
            }
            _ => Prev::Operand,
        };
    }

    fn emit(&mut self, kind: Tok, start: usize, line: u32, bad: bool) -> Token {
        let token = Token {
            kind,
            start: start as u32,
            end: self.pos as u32,
            line,
            bad,
        };
        if self.ts || self.rb {
            self.note(kind, start, self.pos);
        }
        token
    }

    /// One template literal segment: from `start` (the opening backtick, or the
    /// first byte after the `}` that closed a substitution; `self.pos` is the
    /// scan position) up to the closing backtick or the next `${`.
    fn template_segment(&mut self, start: usize) -> Option<Token> {
        if start == self.pos {
            self.src.get(self.pos)?;
        }
        let line = self.line;
        let mut bad = true;
        let mut opened_subst = false;
        while let Some(&byte) = self.src.get(self.pos) {
            match byte {
                b'\\' => {
                    self.pos += 1;
                    if let Some(&escaped) = self.src.get(self.pos) {
                        if escaped == b'\n' {
                            self.line += 1;
                        }
                        self.pos += 1;
                    }
                }
                b'\n' => {
                    self.line += 1;
                    self.pos += 1;
                }
                b'`' => {
                    self.pos += 1;
                    bad = false;
                    self.in_template = false;
                    break;
                }
                b'$' if self.src.get(self.pos + 1) == Some(&b'{') => {
                    self.pos += 2;
                    bad = false;
                    opened_subst = true;
                    self.in_template = false;
                    self.subst_depths.push(1);
                    break;
                }
                _ => {
                    self.pos += 1;
                }
            }
        }
        let token = self.emit(Tok::RawStr, start, line, bad);
        if opened_subst {
            // A substitution starts a fresh expression position: a regex may follow.
            self.prev = Prev::Operator;
        }
        Some(token)
    }

    /// One regex literal with flags, scanned from the opening `/`.
    fn regex_token(&mut self) -> Token {
        let start = self.pos;
        let line = self.line;
        self.pos += 1;
        let mut in_class = false;
        let mut bad = true;
        while let Some(&byte) = self.src.get(self.pos) {
            match byte {
                b'\\' => {
                    if self.src.get(self.pos + 1) == Some(&b'\n') {
                        break;
                    }
                    self.pos += 2;
                }
                b'\n' => break,
                b'[' => {
                    in_class = true;
                    self.pos += 1;
                }
                b']' => {
                    in_class = false;
                    self.pos += 1;
                }
                b'/' if !in_class => {
                    self.pos += 1;
                    while let Some(&flag) = self.src.get(self.pos) {
                        if flag.is_ascii_alphabetic() {
                            self.pos += 1;
                        } else {
                            break;
                        }
                    }
                    bad = false;
                    break;
                }
                _ => {
                    self.pos += 1;
                }
            }
        }
        self.emit(Tok::Regex, start, line, bad)
    }

    /// Whether the next token is an f-string literal segment: an f-string is
    /// open and none of its interpolations is being scanned.
    fn in_py_fstring(&self) -> bool {
        self.py
            && !self.fstr_stack.is_empty()
            && self.fstr_stack.len() == self.interp_depths.len() + 1
    }

    /// At a closing quote run for `ctx` (which ends the literal), consume it
    /// (three bytes for a triple quote) and report the literal as closed.
    fn py_closes(&mut self, ctx: &PyFStr) -> bool {
        if self.src.get(self.pos) != Some(&ctx.quote) {
            return false;
        }
        if ctx.triple {
            if self.src.get(self.pos + 1) == Some(&ctx.quote)
                && self.src.get(self.pos + 2) == Some(&ctx.quote)
            {
                self.pos += 3;
                true
            } else {
                false
            }
        } else {
            self.pos += 1;
            true
        }
    }

    /// One f-string literal segment from `start` (`self.pos` is the scan
    /// position, just past the opening quotes or past the `}` that closed an
    /// interpolation) up to the closing quotes or the next interpolation `{`,
    /// which rides at the end of the segment token.
    fn py_segment(&mut self, start: usize) -> Option<Token> {
        let ctx = *self.fstr_stack.last()?;
        let line = self.line;
        let mut bad = false;
        loop {
            match self.src.get(self.pos) {
                None => {
                    bad = true;
                    self.fstr_stack.pop();
                    break;
                }
                Some(&b'\n') if !ctx.triple => {
                    bad = true;
                    self.fstr_stack.pop();
                    break;
                }
                Some(&b'\n') => {
                    self.line += 1;
                    self.pos += 1;
                }
                Some(&b'\\') => {
                    self.pos += 1;
                    match self.src.get(self.pos) {
                        Some(&escaped) => {
                            if escaped == b'\n' {
                                self.line += 1;
                            }
                            // Only a non-raw escape, an escaped quote or a second backslash
                            // stays inside; a raw backslash before other bytes is literal.
                            if !ctx.raw || escaped == ctx.quote || escaped == b'\\' {
                                self.pos += 1;
                            }
                        }
                        None => {
                            bad = true;
                            self.fstr_stack.pop();
                            break;
                        }
                    }
                }
                Some(&b'{') => {
                    if self.src.get(self.pos + 1) == Some(&b'{') {
                        self.pos += 2;
                    } else {
                        self.pos += 1;
                        self.interp_depths.push(1);
                        break;
                    }
                }
                Some(&b'}') => {
                    if self.src.get(self.pos + 1) == Some(&b'}') {
                        self.pos += 2;
                    } else {
                        // A lone closing brace is invalid inside an f-string.
                        bad = true;
                        self.pos += 1;
                    }
                }
                Some(&byte) if byte == ctx.quote => {
                    let save = self.pos;
                    if self.py_closes(&ctx) {
                        self.fstr_stack.pop();
                        break;
                    }
                    self.pos = save + 1;
                }
                Some(_) => {
                    self.pos += 1;
                }
            }
        }
        Some(self.emit(Tok::Str, start, line, bad))
    }

    /// A whole non-f string or the first segment of an f-string, starting at
    /// `start` (its prefix, if any) with `self.pos` on the opening quote.
    fn py_string(&mut self, start: usize, raw: bool, fstring: bool) -> Token {
        let line = self.line;
        let quote = self.src[self.pos];
        let triple = self.src.get(self.pos + 1) == Some(&quote)
            && self.src.get(self.pos + 2) == Some(&quote);
        self.pos += if triple { 3 } else { 1 };
        let ctx = PyFStr { quote, triple, raw };
        if fstring {
            self.fstr_stack.push(ctx);
            // The first segment includes the prefix and opening quotes.
            return self.py_segment(start).unwrap_or(Token {
                kind: Tok::Str,
                start: start as u32,
                end: self.pos as u32,
                line,
                bad: true,
            });
        }
        let mut bad = false;
        loop {
            match self.src.get(self.pos) {
                None => {
                    bad = true;
                    break;
                }
                Some(&b'\n') if !triple => {
                    bad = true;
                    break;
                }
                Some(&b'\n') => {
                    self.line += 1;
                    self.pos += 1;
                }
                Some(&b'\\') => {
                    self.pos += 1;
                    match self.src.get(self.pos) {
                        Some(&escaped) => {
                            if escaped == b'\n' {
                                self.line += 1;
                            }
                            if !raw || escaped == quote || escaped == b'\\' {
                                self.pos += 1;
                            }
                        }
                        None => {
                            bad = true;
                            break;
                        }
                    }
                }
                Some(&byte) if byte == quote => {
                    let save = self.pos;
                    if self.py_closes(&ctx) {
                        break;
                    }
                    self.pos = save + 1;
                }
                Some(_) => {
                    self.pos += 1;
                }
            }
        }
        self.emit(Tok::Str, start, line, bad)
    }

    /// Whether the next token is a Kotlin string literal segment: a string is
    /// open and none of its interpolations is being scanned.
    fn in_kt_string(&self) -> bool {
        self.kt && !self.kt_stack.is_empty() && self.kt_stack.len() == self.interp_depths.len() + 1
    }

    /// One Kotlin string segment from `start` (`self.pos` is just past the
    /// opening quotes or on the `}` that closed an interpolation, which rides
    /// at the start of this segment) up to the closing quotes or the next
    /// `${`, which rides at the end of this segment.
    fn kt_segment(&mut self, start: usize) -> Option<Token> {
        let ctx = *self.kt_stack.last()?;
        let line = self.line;
        let mut bad = false;
        loop {
            match self.src.get(self.pos) {
                None => {
                    bad = true;
                    self.kt_stack.pop();
                    break;
                }
                Some(&b'\n') if !ctx.raw => {
                    bad = true;
                    self.kt_stack.pop();
                    break;
                }
                Some(&b'\n') => {
                    self.line += 1;
                    self.pos += 1;
                }
                Some(&b'\\') if !ctx.raw => {
                    self.pos += 1;
                    match self.src.get(self.pos) {
                        Some(&escaped) => {
                            if escaped == b'\n' {
                                self.line += 1;
                                bad = true;
                                self.kt_stack.pop();
                                break;
                            }
                            self.pos += 1;
                        }
                        None => {
                            bad = true;
                            self.kt_stack.pop();
                            break;
                        }
                    }
                }
                Some(&b'$')
                    if ctx.dollars > 1
                        && !self.src[self.pos..]
                            .starts_with(&b"$$$$$$$$"[..ctx.dollars as usize]) =>
                {
                    self.pos += 1;
                }
                Some(&b'$') if ctx.dollars > 1 => {
                    self.pos += ctx.dollars as usize - 1;
                    match self.src.get(self.pos + 1) {
                        Some(&b'{') => {
                            self.pos += 2;
                            self.interp_depths.push(1);
                            break;
                        }
                        _ => self.pos += 1,
                    }
                }
                Some(&b'$') => match self.src.get(self.pos + 1) {
                    Some(&b'{') => {
                        self.pos += 2;
                        self.interp_depths.push(1);
                        break;
                    }
                    Some(&next) if is_word_start(next) => {
                        self.pos += 1;
                        while self.src.get(self.pos).is_some_and(|&b| is_word_part(b)) {
                            self.pos += 1;
                        }
                    }
                    // A lone sign is text.
                    _ => self.pos += 1,
                },
                Some(&b'"') => {
                    if ctx.raw
                        && !(self.src.get(self.pos + 1) == Some(&b'"')
                            && self.src.get(self.pos + 2) == Some(&b'"'))
                    {
                        self.pos += 1;
                    } else {
                        self.pos += if ctx.raw { 3 } else { 1 };
                        // The last three of several quotes end the text.
                        while ctx.raw && self.src.get(self.pos) == Some(&b'"') {
                            self.pos += 1;
                        }
                        self.kt_stack.pop();
                        break;
                    }
                }
                Some(_) => {
                    self.pos += 1;
                }
            }
        }
        Some(self.emit(Tok::Str, start, line, bad))
    }

    /// Whether the next token is a Swift string literal segment: a string is
    /// open and none of its interpolations is being scanned.
    fn in_sw_string(&self) -> bool {
        self.sw && !self.sw_stack.is_empty() && self.sw_stack.len() == self.interp_depths.len() + 1
    }

    /// At `at`: a Swift raw-string opening, `#` repeated `hashes` times then
    /// `"` (or `"""`). Returns `(hashes, multiline)` when it matches.
    fn sw_raw_opening(&self, at: usize) -> Option<(u8, bool)> {
        let mut pos = at;
        let mut hashes = 0u8;
        while self.src.get(pos) == Some(&b'#') {
            hashes = hashes.checked_add(1)?;
            pos += 1;
        }
        if hashes == 0 || self.src.get(pos) != Some(&b'"') {
            return None;
        }
        let multiline =
            self.src.get(pos + 1) == Some(&b'"') && self.src.get(pos + 2) == Some(&b'"');
        Some((hashes, multiline))
    }

    /// The end of the Swift regular expression (`/a+/`, `#/a/b/#`) that starts here.
    fn sw_regex_end(&self) -> Option<usize> {
        let rest = &self.src[self.pos..];
        let hashes = rest.iter().take_while(|byte| **byte == b'#').count();
        if rest.get(hashes) != Some(&b'/') {
            return None;
        }
        let body = &rest[hashes + 1..];
        if hashes > 0 {
            let several = matches!(body.first(), Some(b'\n' | b'\r'));
            let end = (0..body.len())
                .take_while(|&at| several || body[at] != b'\n')
                .find(|&at| {
                    body[at] == b'/'
                        && body[at + 1..].len() >= hashes
                        && body[at + 1..at + 1 + hashes].iter().all(|b| *b == b'#')
                })?;
            return Some(self.pos + 2 * hashes + 2 + end);
        }
        // A division has an operand in front of it.
        let before = self.src[..self.pos].trim_ascii_end();
        let line = before.len() < self.pos && self.src[before.len()..self.pos].contains(&b'\n');
        let word = before
            .iter()
            .rposition(|byte| !is_word_part(*byte))
            .map_or(0, |at| at + 1);
        let opens = match before.last() {
            None => true,
            Some(byte) if is_word_part(*byte) => {
                matches!(
                    &before[word..],
                    b"return" | b"in" | b"case" | b"where" | b"try"
                )
            }
            Some(byte) => b"(,=:[{;!&|?".contains(byte),
        };
        if !(opens || line)
            || body
                .first()
                .is_none_or(|byte| byte.is_ascii_whitespace() || b"/*=),".contains(byte))
        {
            return None;
        }
        let mut at = 0;
        let mut depth = 0i32;
        while let Some(&byte) = body.get(at) {
            match byte {
                b'\n' => return None,
                b'\\' => at += 1,
                b'(' => depth += 1,
                b')' => {
                    depth -= 1;
                    if depth < 0 {
                        return None;
                    }
                }
                b'/' if !body[at - 1].is_ascii_whitespace() => return Some(self.pos + at + 2),
                _ => {}
            }
            at += 1;
        }
        None
    }

    /// The `#` count when the bytes at `pos` are `byte` repeated then the
    /// interpolation opener for a raw string with `hashes` hashes: the caller
    /// checks the exact shape. Returns the hashes after a backslash at `pos`.
    fn sw_interp_hashes(&self, pos: usize) -> Option<usize> {
        let mut at = pos + 1;
        let mut hashes = 0usize;
        while self.src.get(at) == Some(&b'#') {
            hashes += 1;
            at += 1;
        }
        (self.src.get(at) == Some(&b'(')).then_some(hashes)
    }

    /// One Swift string segment from `start` (`self.pos` is just past the
    /// opening quotes or on the `)` that closed an interpolation, which rides
    /// at the start of this segment) up to the closing quotes or the next
    /// interpolation opener, which rides at the end of this segment.
    fn sw_segment(&mut self, start: usize) -> Option<Token> {
        let ctx = *self.sw_stack.last()?;
        let line = self.line;
        let mut bad = false;
        loop {
            match self.src.get(self.pos) {
                None => {
                    bad = true;
                    self.sw_stack.pop();
                    break;
                }
                Some(&b'\n') if !ctx.multiline => {
                    bad = true;
                    self.sw_stack.pop();
                    break;
                }
                Some(&b'\n') => {
                    self.line += 1;
                    self.pos += 1;
                }
                Some(&b'\\') => {
                    if ctx.hashes == 0 {
                        match self.src.get(self.pos + 1) {
                            Some(&b'(') => {
                                self.pos += 2;
                                self.interp_depths.push(1);
                                break;
                            }
                            Some(&next) => {
                                // `\\` at the end of a line joins it with the next one.
                                self.line += u32::from(next == b'\n');
                                self.pos += 2;
                            }
                            None => {
                                bad = true;
                                self.sw_stack.pop();
                                break;
                            }
                        }
                    } else if self.sw_interp_hashes(self.pos) == Some(ctx.hashes as usize) {
                        self.pos += 2 + ctx.hashes as usize;
                        self.interp_depths.push(1);
                        break;
                    } else {
                        self.pos += 1;
                    }
                }
                Some(&b'"') => {
                    let quotes = if ctx.multiline { 3 } else { 1 };
                    let closes = (0..quotes).all(|q| self.src.get(self.pos + q) == Some(&b'"'))
                        && (0..ctx.hashes as usize)
                            .all(|h| self.src.get(self.pos + quotes + h) == Some(&b'#'));
                    if closes {
                        self.pos += quotes + ctx.hashes as usize;
                        self.sw_stack.pop();
                        break;
                    }
                    self.pos += 1;
                }
                Some(_) => {
                    self.pos += 1;
                }
            }
        }
        Some(self.emit(Tok::Str, start, line, bad))
    }

    fn in_el_string(&self) -> bool {
        self.el && !self.el_stack.is_empty() && self.el_stack.len() == self.interp_depths.len() + 1
    }

    fn el_segment(&mut self, start: usize) -> Option<Token> {
        let ctx = *self.el_stack.last()?;
        let line = self.line;
        let mut bad = false;
        loop {
            match self.src.get(self.pos) {
                None => {
                    bad = true;
                    self.el_stack.pop();
                    break;
                }
                Some(&b'\\') => {
                    self.pos += 1;
                    match self.src.get(self.pos) {
                        Some(&b'\n') => {
                            self.line += 1;
                            self.pos += 1;
                        }
                        Some(_) => self.pos += 1,
                        None => {
                            bad = true;
                            self.el_stack.pop();
                            break;
                        }
                    }
                }
                Some(&b'\n') => {
                    self.line += 1;
                    self.pos += 1;
                }
                Some(&b'#') if self.src.get(self.pos + 1) == Some(&b'{') => {
                    self.pos += 2;
                    self.interp_depths.push(1);
                    break;
                }
                Some(&byte) if byte == ctx.quote => {
                    if ctx.triple {
                        if self.src.get(self.pos + 1) == Some(&ctx.quote)
                            && self.src.get(self.pos + 2) == Some(&ctx.quote)
                        {
                            self.pos += 3;
                            self.el_stack.pop();
                            break;
                        }
                        self.pos += 1;
                    } else {
                        self.pos += 1;
                        self.el_stack.pop();
                        break;
                    }
                }
                Some(_) => self.pos += 1,
            }
        }
        Some(self.emit(Tok::Str, start, line, bad))
    }

    /// Elixir char literal `?x` or `?\n`: one token, else a plain `?`.
    fn el_char_or_punct(&mut self) -> Token {
        let start = self.pos;
        let line = self.line;
        match self.src.get(start + 1) {
            Some(&b'\\') => {
                self.pos = start + 2;
                if let Some(&next) = self.src.get(self.pos) {
                    let len = if next < 0x80 {
                        1
                    } else if next < 0xe0 {
                        2
                    } else if next < 0xf0 {
                        3
                    } else {
                        4
                    };
                    self.pos += len;
                }
                self.emit(Tok::Rune, start, line, false)
            }
            Some(&next) if !next.is_ascii_whitespace() => {
                let len = if next < 0x80 {
                    1
                } else if next < 0xe0 {
                    2
                } else if next < 0xf0 {
                    3
                } else {
                    4
                };
                self.pos = start + 1 + len;
                self.emit(Tok::Rune, start, line, false)
            }
            _ => {
                self.pos += 1;
                self.emit(Tok::Punct, start, line, false)
            }
        }
    }

    /// Elixir sigil from `~`: opaque token with paired-delimiter nesting;
    /// lowercase sigils with interpolation are marked bad so the engine parses.
    fn el_sigil(&mut self) -> Option<Token> {
        let start = self.pos;
        let line = self.line;
        if start > 0 && matches!(self.src[start - 1], b'=' | b'<') {
            return None;
        }
        let first = *self.src.get(start + 1)?;
        if !first.is_ascii_alphabetic() {
            return None;
        }
        let lower = first.is_ascii_lowercase();
        let mut at = start + 2;
        if !lower {
            while self
                .src
                .get(at)
                .is_some_and(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
            {
                at += 1;
            }
        }
        let mut triple = false;
        let mut open = *self.src.get(at)?;
        let mut content_start = at + 1;
        if matches!(open, b'"' | b'\'')
            && self.src.get(at + 1) == Some(&open)
            && self.src.get(at + 2) == Some(&open)
        {
            triple = true;
            content_start = at + 3;
        }
        let close = match open {
            b'(' => b')',
            b'[' => b']',
            b'{' => b'}',
            b'<' => b'>',
            other => other,
        };
        if !matches!(
            open,
            b'"' | b'\'' | b'(' | b'[' | b'{' | b'<' | b'|' | b'/' | b'`'
        ) {
            return None;
        }
        let mut opening_bad = false;
        if triple && !matches!(self.src.get(content_start), Some(b'\n' | b'\r')) {
            opening_bad = true;
        }
        self.pos = content_start;
        let mut depth = 1usize;
        let mut bad = true;
        let mut bad_close = false;
        while let Some(&byte) = self.src.get(self.pos) {
            if !triple && open != close && byte == open {
                depth += 1;
                self.pos += 1;
            } else if !triple && byte == close {
                depth -= 1;
                self.pos += 1;
                if depth == 0 {
                    bad = false;
                    break;
                }
            } else if triple {
                if byte == close
                    && self.src.get(self.pos + 1) == Some(&close)
                    && self.src.get(self.pos + 2) == Some(&close)
                {
                    let line_start = self.src[..self.pos]
                        .iter()
                        .rposition(|&b| b == b'\n')
                        .map_or(0, |index| index + 1);
                    let clean = self.src[line_start..self.pos]
                        .iter()
                        .all(|b| matches!(b, b' ' | b'\t' | b'\r'));
                    if clean {
                        self.pos += 3;
                        bad = false;
                        break;
                    }
                    bad_close = true;
                    self.pos += 1;
                    continue;
                }
                if byte == b'\\' {
                    self.pos += 1;
                }
                if self.src.get(self.pos) == Some(&b'\n') {
                    self.line += 1;
                }
                self.pos += 1;
            } else if byte == b'\\' {
                self.pos += 1;
                if let Some(&next) = self.src.get(self.pos) {
                    if next == b'\n' {
                        self.line += 1;
                    }
                    self.pos += 1;
                }
            } else {
                if byte == b'\n' {
                    self.line += 1;
                }
                self.pos += 1;
            }
        }
        let _ = &mut open;
        while self
            .src
            .get(self.pos)
            .is_some_and(|b| b.is_ascii_alphanumeric())
        {
            self.pos += 1;
        }
        Some(self.emit(Tok::RawStr, start, line, bad || opening_bad || bad_close))
    }

    fn el_word(&mut self, start: usize) -> Token {
        let line = self.line;
        let first = self.src.get(start).copied().unwrap_or_default();
        let after_atom_colon =
            start > 0 && self.src[start - 1] == b':' && (start < 2 || self.src[start - 2] != b':');
        if first.is_ascii_uppercase() && !after_atom_colon {
            self.pos = start + 1;
            while self.src.get(self.pos).is_some_and(|&b| is_word_part(b)) {
                self.pos += 1;
            }
            while self.src.get(self.pos) == Some(&b'.')
                && self
                    .src
                    .get(self.pos + 1)
                    .is_some_and(|b| b.is_ascii_uppercase())
            {
                self.pos += 2;
                while self.src.get(self.pos).is_some_and(|&b| is_word_part(b)) {
                    self.pos += 1;
                }
            }
            return self.emit(Tok::Word, start, line, false);
        }
        self.pos = start + 1;
        while self.src.get(self.pos).is_some_and(|&b| is_word_part(b)) {
            self.pos += 1;
        }
        if matches!(self.src.get(self.pos), Some(b'?' | b'!')) {
            let suffix_end = self.pos + 1;
            if self
                .src
                .get(suffix_end)
                .is_some_and(|&b| is_word_part(b) || matches!(b, b'?' | b'!'))
            {
                self.pos = suffix_end;
                return self.emit(Tok::Word, start, line, true);
            }
            self.pos += 1;
        }
        self.emit(Tok::Word, start, line, false)
    }

    fn rb_at_line_start(&self, pos: usize) -> bool {
        let mut at = pos;
        while at > 0 {
            at -= 1;
            match self.src[at] {
                b'\n' => return true,
                b' ' | b'\t' | b'\r' => {}
                _ => return false,
            }
        }
        true
    }

    fn in_rb_string(&self) -> bool {
        self.rb && !self.rb_stack.is_empty() && self.rb_stack.len() == self.interp_depths.len() + 1
    }

    /// One Ruby string segment from `start` (the opening quote or the `}`
    /// that closed an interpolation) to the closing quote or the next `#{`.
    fn rb_segment(&mut self, start: usize) -> Option<Token> {
        let ctx = *self.rb_stack.last()?;
        let line = self.line;
        let mut bad = false;
        loop {
            match self.src.get(self.pos) {
                None => {
                    bad = true;
                    self.rb_stack.pop();
                    break;
                }
                Some(&b'\\') => {
                    self.pos += 1;
                    match self.src.get(self.pos) {
                        Some(&b'\n') => {
                            self.line += 1;
                            self.pos += 1;
                        }
                        Some(_) => self.pos += 1,
                        None => {
                            bad = true;
                            self.rb_stack.pop();
                            break;
                        }
                    }
                }
                Some(&b'\n') => {
                    self.line += 1;
                    self.pos += 1;
                }
                Some(&b'#') if self.src.get(self.pos + 1) == Some(&b'{') => {
                    self.pos += 2;
                    self.interp_depths.push(1);
                    break;
                }
                Some(&byte) if byte == ctx.quote => {
                    self.pos += 1;
                    self.rb_stack.pop();
                    break;
                }
                Some(_) => self.pos += 1,
            }
        }
        Some(self.emit(Tok::Str, start, line, bad))
    }

    /// Ruby single-quoted string: literal newlines and only `\\`/`\'` escapes.
    fn rb_single_string(&mut self, start: usize) -> Token {
        let line = self.line;
        self.pos += 1;
        let mut bad = true;
        while let Some(&byte) = self.src.get(self.pos) {
            match byte {
                b'\\' => {
                    self.pos += 1;
                    match self.src.get(self.pos) {
                        Some(&b'\n') => {
                            self.line += 1;
                            self.pos += 1;
                        }
                        Some(_) => self.pos += 1,
                        None => break,
                    }
                }
                b'\n' => {
                    self.line += 1;
                    self.pos += 1;
                }
                b'\'' => {
                    self.pos += 1;
                    bad = false;
                    break;
                }
                _ => self.pos += 1,
            }
        }
        self.emit(Tok::Str, start, line, bad)
    }

    /// Ruby word: identifiers/constants with optional `?`/`!` suffix, or
    /// `@`/`@@`/`$` variables; malformed variable forms are bad tokens.
    fn rb_word(&mut self, start: usize) -> Token {
        let line = self.line;
        let first = self.src.get(start).copied().unwrap_or_default();
        if first == b'@' || first == b'$' {
            self.pos = start + 1;
            let mut ok = true;
            if first == b'@' {
                if self.src.get(self.pos) == Some(&b'@') {
                    self.pos += 1;
                }
                if self
                    .src
                    .get(self.pos)
                    .is_some_and(|b| is_word_start(*b) && *b != b'$')
                {
                    self.pos += 1;
                    while self.src.get(self.pos).is_some_and(|&b| is_word_part(b)) {
                        self.pos += 1;
                    }
                } else {
                    ok = false;
                }
            } else {
                match self.src.get(self.pos) {
                    Some(&b'-') => {
                        self.pos += 1;
                        if self
                            .src
                            .get(self.pos)
                            .is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'_')
                        {
                            self.pos += 1;
                        } else {
                            ok = false;
                        }
                    }
                    Some(b) if b.is_ascii_digit() => {
                        while self.src.get(self.pos).is_some_and(u8::is_ascii_digit) {
                            self.pos += 1;
                        }
                    }
                    Some(&b'!') | Some(&b'@') | Some(&b'&') | Some(&b'`') | Some(&b'\'')
                    | Some(&b'+') | Some(&b'~') | Some(&b'=') | Some(&b'/') | Some(&b'\\')
                    | Some(&b',') | Some(&b';') | Some(&b'.') | Some(&b'<') | Some(&b'>')
                    | Some(&b'*') | Some(&b'$') | Some(&b'?') | Some(&b':') | Some(&b'"') => {
                        self.pos += 1;
                    }
                    Some(b) if is_word_start(*b) => {
                        self.pos += 1;
                        while self.src.get(self.pos).is_some_and(|&b| is_word_part(b)) {
                            self.pos += 1;
                        }
                    }
                    _ => ok = false,
                }
            }
            return self.emit(Tok::Word, start, line, !ok);
        }
        self.pos = start + 1;
        while self.src.get(self.pos).is_some_and(|&b| is_word_part(b)) {
            self.pos += 1;
        }
        if matches!(self.src.get(self.pos), Some(b'?' | b'!')) {
            let next = self.src.get(self.pos + 1).copied();
            let allowed = self.src[self.pos] == b'?' || !matches!(next, Some(b'=' | b'~'));
            if allowed {
                if first.is_ascii_uppercase() {
                    return self.emit(Tok::Word, start, line, true);
                }
                self.pos += 1;
            }
        }
        self.emit(Tok::Word, start, line, false)
    }

    /// At `pos`: a heredoc opener (`<<`, optional `~`/`-`, optional quote,
    /// identifier) with no space after `<<`; collisions with `<<` shift are
    /// deliberately rejected as bad so the engine handles the file.
    fn rb_heredoc_here(&self) -> bool {
        if self.src.get(self.pos) != Some(&b'<') || self.src.get(self.pos + 1) != Some(&b'<') {
            return false;
        }
        let at = self.pos + 2;
        if matches!(self.src.get(at), Some(b'~' | b'-')) {
            return true;
        }
        if matches!(self.src.get(at), Some(b'\'' | b'"' | b'`')) {
            return true;
        }
        self.src
            .get(at)
            .is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'_')
    }

    /// Lowercase `%w`/`%i` word/symbol arrays: one token, contents are
    /// bare strings with no fact captures.
    fn rb_percent_literal(&mut self, start: usize, delim: usize) -> Token {
        let line = self.line;
        let open = self.src.get(delim).copied().unwrap_or(b'(');
        let close = match open {
            b'(' => b')',
            b'[' => b']',
            b'{' => b'}',
            b'<' => b'>',
            other => other,
        };
        let nested = open != close;
        self.pos = delim + 1;
        let mut depth = 1usize;
        let mut bad = true;
        while let Some(&byte) = self.src.get(self.pos) {
            match byte {
                b'\\' => {
                    self.pos += 1;
                    if let Some(&next) = self.src.get(self.pos) {
                        if next == b'\n' {
                            self.line += 1;
                        }
                        self.pos += 1;
                    }
                }
                b'\n' => {
                    self.line += 1;
                    self.pos += 1;
                }
                _ => {
                    if nested && byte == open {
                        depth += 1;
                    } else if byte == close {
                        depth -= 1;
                        if depth == 0 {
                            self.pos += 1;
                            bad = false;
                            break;
                        }
                    }
                    self.pos += 1;
                }
            }
        }
        let letter = self.src.get(start + 1).copied();
        let interpolation = !matches!(letter, Some(b'q'))
            && self.src[start..self.pos]
                .windows(2)
                .any(|pair| pair == b"#{");
        self.emit(Tok::RawStr, start, line, bad || interpolation)
    }

    /// At `pos` (a `=begin` line): scan through the matching `=end` line.
    fn rb_block_comment(&mut self, start: usize) -> Token {
        let line = self.line;
        let mut bad = true;
        while let Some(&byte) = self.src.get(self.pos) {
            self.pos += 1;
            if byte == b'\n' {
                self.line += 1;
                break;
            }
        }
        while self.pos < self.src.len() {
            let line_start = self.pos;
            let mut at = line_start;
            while matches!(self.src.get(at), Some(b' ' | b'\t' | b'*')) {
                at += 1;
            }
            if self.src[at..].starts_with(b"=end") {
                while let Some(&byte) = self.src.get(self.pos) {
                    if byte == b'\n' {
                        break;
                    }
                    self.pos += 1;
                }
                bad = false;
                break;
            }
            while let Some(&byte) = self.src.get(self.pos) {
                self.pos += 1;
                if byte == b'\n' {
                    self.line += 1;
                    break;
                }
            }
        }
        self.emit(Tok::BlockComment, start, line, bad)
    }
}

fn is_word_start(byte: u8) -> bool {
    byte.is_ascii_alphabetic() || byte == b'_' || byte >= 0x80
}

fn is_word_part(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte >= 0x80
}

impl<'a> Iterator for Lexer<'a> {
    type Item = Token;

    fn next(&mut self) -> Option<Token> {
        if self.ts && self.in_template {
            let start = self.pos;
            return self.template_segment(start);
        }
        let in_tag = matches!(self.elements.last(), Some(Jsx::Tag { .. }));
        if matches!(self.elements.last(), Some(Jsx::Children)) {
            return self.child_token();
        }
        if self.in_py_fstring() {
            let start = self.pos;
            return self.py_segment(start);
        }
        if self.in_kt_string() {
            let start = self.pos;
            return self.kt_segment(start);
        }
        if self.in_sw_string() {
            let start = self.pos;
            return self.sw_segment(start);
        }
        if self.in_rb_string() {
            let start = self.pos;
            return self.rb_segment(start);
        }
        if self.in_el_string() {
            let start = self.pos;
            return self.el_segment(start);
        }
        loop {
            let byte = *self.src.get(self.pos)?;
            match byte {
                b' ' | b'\t' | b'\r' => {
                    self.pos += 1;
                }
                b'\n' if self.rb || self.el => {
                    let start = self.pos;
                    let line = self.line;
                    self.pos += 1;
                    let token = self.emit(Tok::Punct, start, line, false);
                    self.line += 1;
                    return Some(token);
                }
                b'\n' => {
                    self.pos += 1;
                    self.line += 1;
                }
                b'\\'
                    if (self.rb || self.el)
                        && (self.src.get(self.pos + 1) == Some(&b'\n')
                            || (self.src.get(self.pos + 1) == Some(&b'\r')
                                && self.src.get(self.pos + 2) == Some(&b'\n'))) =>
                {
                    self.pos += if self.src.get(self.pos + 1) == Some(&b'\r') {
                        3
                    } else {
                        2
                    };
                    self.line += 1;
                }
                // C line splice between tokens: whitespace (physical lines still count).
                b'\\'
                    if self.c
                        && (self.src.get(self.pos + 1) == Some(&b'\n')
                            || (self.src.get(self.pos + 1) == Some(&b'\r')
                                && self.src.get(self.pos + 2) == Some(&b'\n'))) =>
                {
                    self.pos += if self.src.get(self.pos + 1) == Some(&b'\r') {
                        3
                    } else {
                        2
                    };
                    self.line += 1;
                }
                b'/' if !self.py
                    && !self.rb
                    && !self.el
                    && self.src.get(self.pos + 1) == Some(&b'/') =>
                {
                    let start = self.pos;
                    let line = self.line;
                    self.pos += 2;
                    while let Some(&b) = self.src.get(self.pos) {
                        if b == b'\n' {
                            break;
                        }
                        self.pos += 1;
                    }
                    return Some(self.emit(Tok::LineComment, start, line, false));
                }
                b'/' if !self.py
                    && !self.rb
                    && !self.el
                    && self.src.get(self.pos + 1) == Some(&b'*') =>
                {
                    let start = self.pos;
                    let line = self.line;
                    self.pos += 2;
                    let mut bad = true;
                    let mut depth = 1usize;
                    while let Some(&b) = self.src.get(self.pos) {
                        if b == b'\n' {
                            self.line += 1;
                            self.pos += 1;
                        } else if (self.rs || self.kt || self.sw)
                            && b == b'/'
                            && self.src.get(self.pos + 1) == Some(&b'*')
                        {
                            depth += 1;
                            self.pos += 2;
                        } else if b == b'*' && self.src.get(self.pos + 1) == Some(&b'/') {
                            depth -= 1;
                            self.pos += 2;
                            if depth == 0 {
                                bad = false;
                                break;
                            }
                        } else {
                            self.pos += 1;
                        }
                    }
                    return Some(self.emit(Tok::BlockComment, start, line, bad));
                }
                _ if in_tag => return Some(self.tag_token()),
                b'"' if self.java && self.src[self.pos..].starts_with(b"\"\"\"") => {
                    return Some(self.text_block());
                }
                b'<' if self.ts && self.opens_element() => {
                    let start = self.pos;
                    self.pos += 1;
                    self.elements.push(Jsx::Tag {
                        closing: false,
                        slash: false,
                        angles: 0,
                    });
                    return Some(self.emit(Tok::JsxOpen, start, self.line, false));
                }
                b'/' if self.rb => {
                    let start = self.pos;
                    let line = self.line;
                    if self.src.get(self.pos + 1) == Some(&b'=') {
                        self.pos += 1;
                        return Some(self.emit(Tok::Punct, start, line, false));
                    }
                    if self.regex_allowed() {
                        let mut token = self.regex_token();
                        if let Some(slice) = self.src.get(token.start as usize..token.end as usize)
                            && slice.windows(2).any(|pair| pair == b"#{")
                        {
                            token.bad = true;
                        }
                        return Some(token);
                    }
                    let left_space = self.pos > 0 && self.src[self.pos - 1].is_ascii_whitespace();
                    let right = self.src.get(self.pos + 1).copied();
                    if left_space && right.is_some_and(|b| !b.is_ascii_whitespace() && b != b'=') {
                        self.pos += 1;
                        return Some(self.emit(Tok::Punct, start, line, true));
                    }
                    self.pos += 1;
                    return Some(self.emit(Tok::Punct, start, line, false));
                }
                b'/' if self.regex_allowed() => {
                    return Some(self.regex_token());
                }
                b'%' if self.rb
                    && matches!(self.src.get(self.pos + 1), Some(b'w' | b'i'))
                    && self.src.get(self.pos + 2).is_some_and(|b| {
                        !b.is_ascii_alphanumeric() && !b.is_ascii_whitespace()
                    }) =>
                {
                    let start = self.pos;
                    return Some(self.rb_percent_literal(start, start + 2));
                }
                b'%' if self.rb
                    && (self.regex_allowed()
                        || matches!(self.src.get(self.pos + 1), Some(b'q' | b'Q')))
                    && match self.src.get(self.pos + 1) {
                        Some(b'q' | b'Q') => self.src.get(self.pos + 2).is_some_and(|b| {
                            !b.is_ascii_alphanumeric() && !b.is_ascii_whitespace()
                        }),
                        Some(b) => {
                            !b.is_ascii_alphanumeric() && !b.is_ascii_whitespace() && *b != b'='
                        }
                        None => false,
                    } =>
                {
                    let start = self.pos;
                    let delim = if matches!(self.src.get(self.pos + 1), Some(b'q' | b'Q')) {
                        start + 2
                    } else {
                        start + 1
                    };
                    return Some(self.rb_percent_literal(start, delim));
                }
                b'%' if self.rb
                    && matches!(
                        self.src.get(self.pos + 1),
                        Some(
                            b'q' | b'Q'
                                | b'w'
                                | b'W'
                                | b'i'
                                | b'I'
                                | b'r'
                                | b'x'
                                | b's'
                                | b'('
                                | b'['
                                | b'{'
                                | b'<'
                                | b'/'
                                | b'|'
                                | b'!'
                                | b'~'
                                | b'^'
                                | b'"'
                                | b'\''
                                | b'`'
                        )
                    ) =>
                {
                    let start = self.pos;
                    let line = self.line;
                    self.pos += 1;
                    return Some(self.emit(Tok::Punct, start, line, true));
                }
                b'%' if self.erl => {
                    let start = self.pos;
                    let line = self.line;
                    while let Some(&b) = self.src.get(self.pos) {
                        if b == b'\n' {
                            break;
                        }
                        self.pos += 1;
                    }
                    return Some(self.emit(Tok::LineComment, start, line, false));
                }
                b'=' if self.rb
                    && self.rb_at_line_start(self.pos)
                    && self.src[self.pos..].starts_with(b"=begin") =>
                {
                    let start = self.pos;
                    return Some(self.rb_block_comment(start));
                }
                b'#' if self.el => {
                    let start = self.pos;
                    let line = self.line;
                    while let Some(&b) = self.src.get(self.pos) {
                        if b == b'\n' {
                            break;
                        }
                        self.pos += 1;
                    }
                    return Some(self.emit(Tok::LineComment, start, line, false));
                }
                b'"' | b'\'' if self.el => {
                    let start = self.pos;
                    let triple = self.src.get(self.pos + 1) == Some(&byte)
                        && self.src.get(self.pos + 2) == Some(&byte);
                    self.pos += if triple { 3 } else { 1 };
                    self.el_stack.push(ElStr {
                        quote: byte,
                        triple,
                    });
                    return self.el_segment(start);
                }
                b'~' if self.el => {
                    if let Some(token) = self.el_sigil() {
                        return Some(token);
                    }
                    let start = self.pos;
                    let line = self.line;
                    self.pos += 1;
                    return Some(self.emit(Tok::Punct, start, line, false));
                }
                b'?' if self.el => {
                    return Some(self.el_char_or_punct());
                }
                b'#' if self.rb => {
                    let start = self.pos;
                    let line = self.line;
                    while let Some(&b) = self.src.get(self.pos) {
                        if b == b'\n' {
                            break;
                        }
                        self.pos += 1;
                    }
                    return Some(self.emit(Tok::LineComment, start, line, false));
                }
                _ if self.rb
                    && self.rb_at_line_start(self.pos)
                    && self.src[self.pos..].starts_with(b"__END__")
                    && matches!(self.src.get(self.pos + 7), None | Some(b'\n' | b'\r')) =>
                {
                    self.pos = self.src.len();
                    return None;
                }
                b'<' if self.rb && self.rb_heredoc_here() => {
                    let start = self.pos;
                    let line = self.line;
                    self.pos += 2;
                    return Some(self.emit(Tok::Punct, start, line, true));
                }
                b'"' | b'`' if self.rb => {
                    let start = self.pos;
                    self.pos += 1;
                    self.rb_stack.push(RbStr { quote: byte });
                    return self.rb_segment(start);
                }
                b'\'' if self.rb => {
                    let start = self.pos;
                    return Some(self.rb_single_string(start));
                }
                b'#' if self.py => {
                    let start = self.pos;
                    let line = self.line;
                    while let Some(&b) = self.src.get(self.pos) {
                        if b == b'\n' {
                            break;
                        }
                        self.pos += 1;
                    }
                    return Some(self.emit(Tok::LineComment, start, line, false));
                }
                b'"' | b'\'' if self.py => {
                    let start = self.pos;
                    return Some(self.py_string(start, false, false));
                }
                b'{' if self.el => {
                    if let Some(depth) = self.interp_depths.last_mut() {
                        *depth += 1;
                    }
                    let start = self.pos;
                    let line = self.line;
                    self.pos += 1;
                    return Some(self.emit(Tok::Punct, start, line, false));
                }
                b'}' if self.el => {
                    let start = self.pos;
                    if self.el_stack.len() == self.interp_depths.len()
                        && self.interp_depths.last().is_some_and(|depth| *depth == 1)
                    {
                        self.interp_depths.pop();
                        return self.el_segment(start);
                    }
                    if let Some(depth) = self.interp_depths.last_mut() {
                        *depth -= 1;
                    }
                    let line = self.line;
                    self.pos += 1;
                    return Some(self.emit(Tok::Punct, start, line, false));
                }
                b'{' if self.rb => {
                    if let Some(depth) = self.interp_depths.last_mut() {
                        *depth += 1;
                    }
                    let start = self.pos;
                    let line = self.line;
                    self.pos += 1;
                    return Some(self.emit(Tok::Punct, start, line, false));
                }
                b'}' if self.rb => {
                    let start = self.pos;
                    if self.rb_stack.len() == self.interp_depths.len()
                        && self.interp_depths.last().is_some_and(|depth| *depth == 1)
                    {
                        self.interp_depths.pop();
                        return self.rb_segment(start);
                    }
                    if let Some(depth) = self.interp_depths.last_mut() {
                        *depth -= 1;
                    }
                    let line = self.line;
                    self.pos += 1;
                    return Some(self.emit(Tok::Punct, start, line, false));
                }
                b'{' if self.py => {
                    if let Some(depth) = self.interp_depths.last_mut() {
                        *depth += 1;
                    }
                    let start = self.pos;
                    let line = self.line;
                    self.pos += 1;
                    return Some(self.emit(Tok::Punct, start, line, false));
                }
                b'}' if self.py => {
                    let start = self.pos;
                    let line = self.line;
                    self.pos += 1;
                    let closes = self.interp_depths.last().is_some_and(|depth| *depth == 1);
                    let token = self.emit(Tok::Punct, start, line, false);
                    if closes {
                        self.interp_depths.pop();
                    } else if let Some(depth) = self.interp_depths.last_mut() {
                        *depth -= 1;
                    }
                    return Some(token);
                }
                b'{' if self.kt && !self.kt_stack.is_empty() => {
                    if let Some(depth) = self.interp_depths.last_mut() {
                        *depth += 1;
                    }
                    let start = self.pos;
                    let line = self.line;
                    self.pos += 1;
                    return Some(self.emit(Tok::Punct, start, line, false));
                }
                b'}' if self.kt && !self.kt_stack.is_empty() => {
                    let start = self.pos;
                    if self.kt_stack.len() == self.interp_depths.len()
                        && self.interp_depths.last().is_some_and(|depth| *depth == 1)
                    {
                        self.interp_depths.pop();
                        return self.kt_segment(start);
                    }
                    if let Some(depth) = self.interp_depths.last_mut() {
                        *depth -= 1;
                    }
                    let line = self.line;
                    self.pos += 1;
                    return Some(self.emit(Tok::Punct, start, line, false));
                }
                b'$' if self.kt
                    && self.src.get(self.pos + 1) == Some(&b'$')
                    && self.src[self.pos..]
                        .iter()
                        .take_while(|sign| **sign == b'$')
                        .count()
                        < 8
                    && self.src[self.pos..].iter().find(|sign| **sign != b'$') == Some(&b'"') =>
                {
                    let start = self.pos;
                    while self.src.get(self.pos) == Some(&b'$') {
                        self.pos += 1;
                    }
                    let dollars = (self.pos - start) as u8;
                    let raw = self.src[self.pos..].starts_with(b"\"\"\"");
                    self.pos += if raw { 3 } else { 1 };
                    self.kt_stack.push(KtStr { raw, dollars });
                    return self.kt_segment(start);
                }
                b'"' if self.kt => {
                    let start = self.pos;
                    let raw = self.src.get(self.pos + 1) == Some(&b'"')
                        && self.src.get(self.pos + 2) == Some(&b'"');
                    self.pos += if raw { 3 } else { 1 };
                    self.kt_stack.push(KtStr { raw, dollars: 1 });
                    return self.kt_segment(start);
                }
                b'"' if self.sw => {
                    let start = self.pos;
                    let multiline = self.src.get(self.pos + 1) == Some(&b'"')
                        && self.src.get(self.pos + 2) == Some(&b'"');
                    self.pos += if multiline { 3 } else { 1 };
                    self.sw_stack.push(SwStr {
                        hashes: 0,
                        multiline,
                    });
                    return self.sw_segment(start);
                }
                b'/' | b'#' if self.sw && self.sw_regex_end().is_some() => {
                    let (start, line) = (self.pos, self.line);
                    let end = self.sw_regex_end().unwrap_or(start + 1);
                    self.line += self.src[start..end]
                        .iter()
                        .filter(|byte| **byte == b'\n')
                        .count() as u32;
                    self.pos = end;
                    return Some(self.emit(Tok::Regex, start, line, false));
                }
                // `$0` and `$text`
                b'$' if self.sw && self.src.get(self.pos + 1).is_some_and(|&b| is_word_part(b)) => {
                    let start = self.pos;
                    self.pos += 1;
                    while self.src.get(self.pos).is_some_and(|&b| is_word_part(b)) {
                        self.pos += 1;
                    }
                    return Some(self.emit(Tok::Word, start, self.line, false));
                }
                b'#' if self.sw && self.sw_raw_opening(self.pos).is_some() => {
                    let start = self.pos;
                    let (hashes, multiline) = self.sw_raw_opening(self.pos).unwrap_or((0, false));
                    self.pos += hashes as usize + if multiline { 3 } else { 1 };
                    self.sw_stack.push(SwStr { hashes, multiline });
                    return self.sw_segment(start);
                }
                b'(' if self.sw && !self.sw_stack.is_empty() => {
                    if let Some(depth) = self.interp_depths.last_mut() {
                        *depth += 1;
                    }
                    let start = self.pos;
                    let line = self.line;
                    self.pos += 1;
                    return Some(self.emit(Tok::Punct, start, line, false));
                }
                b')' if self.sw && !self.sw_stack.is_empty() => {
                    let start = self.pos;
                    if self.sw_stack.len() == self.interp_depths.len()
                        && self.interp_depths.last().is_some_and(|depth| *depth == 1)
                    {
                        self.interp_depths.pop();
                        return self.sw_segment(start);
                    }
                    if let Some(depth) = self.interp_depths.last_mut() {
                        *depth -= 1;
                    }
                    let line = self.line;
                    self.pos += 1;
                    return Some(self.emit(Tok::Punct, start, line, false));
                }
                b'`' if self.kt || self.sw => {
                    let start = self.pos;
                    let line = self.line;
                    self.pos += 1;
                    let mut bad = true;
                    while let Some(&b) = self.src.get(self.pos) {
                        if b == b'`' {
                            self.pos += 1;
                            bad = false;
                            break;
                        }
                        if b == b'\n' {
                            break;
                        }
                        self.pos += 1;
                    }
                    return Some(self.emit(Tok::Word, start, line, bad));
                }
                b'`' if self.ts => {
                    let start = self.pos;
                    self.pos += 1;
                    self.in_template = true;
                    return self.template_segment(start);
                }
                b'\'' if self.rs => {
                    return Some(self.rs_rune_or_lifetime());
                }
                b'"' | b'\'' | b'`' => {
                    let (kind, quote) = match byte {
                        b'"' => (Tok::Str, b'"'),
                        b'\'' => (Tok::Rune, b'\''),
                        _ => (Tok::RawStr, b'`'),
                    };
                    let start = self.pos;
                    let line = self.line;
                    self.pos += 1;
                    let mut bad = true;
                    while let Some(&b) = self.src.get(self.pos) {
                        if kind != Tok::RawStr && b == b'\\' {
                            self.pos += 1;
                            if (self.ts || self.rs || self.c)
                                && self.src.get(self.pos) == Some(&b'\n')
                            {
                                self.line += 1;
                            }
                            self.pos += 1;
                        } else if b == quote {
                            self.pos += 1;
                            bad = false;
                            break;
                        } else if b == b'\n' {
                            if kind == Tok::RawStr || (self.rs && kind == Tok::Str) {
                                self.line += 1;
                                self.pos += 1;
                            } else {
                                break;
                            }
                        } else {
                            self.pos += 1;
                        }
                    }
                    return Some(self.emit(kind, start, line, bad));
                }
                // `.5`, where no operand can own the dot.
                b'.' if (self.java || self.ts && self.regex_allowed())
                    && self.src.get(self.pos + 1).is_some_and(u8::is_ascii_digit) =>
                {
                    let start = self.pos;
                    self.pos += 1;
                    while self
                        .src
                        .get(self.pos)
                        .is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'_')
                    {
                        self.pos += 1;
                    }
                    return Some(self.emit(Tok::Number, start, self.line, false));
                }
                _ if self.py && is_word_start(byte) => {
                    let start = self.pos;
                    let line = self.line;
                    self.pos += 1;
                    while self.src.get(self.pos).is_some_and(|&b| is_word_part(b)) {
                        self.pos += 1;
                    }
                    let word = &self.src[start..self.pos];
                    let lowered: Vec<u8> = word.iter().map(u8::to_ascii_lowercase).collect();
                    let prefix = match lowered.as_slice() {
                        b"r" => Some((true, false)),
                        b"b" | b"u" => Some((false, false)),
                        b"f" => Some((false, true)),
                        b"rb" | b"br" => Some((true, false)),
                        b"rf" | b"fr" => Some((true, true)),
                        _ => None,
                    };
                    if let Some((raw, fstring)) = prefix
                        && matches!(self.src.get(self.pos), Some(b'"' | b'\''))
                    {
                        return Some(self.py_string(start, raw, fstring));
                    }
                    return Some(self.emit(Tok::Word, start, line, false));
                }
                _ if self.rs && is_word_start(byte) => {
                    return Some(self.rs_word());
                }
                _ if self.el && is_word_start(byte) => {
                    return Some(self.el_word(self.pos));
                }
                _ if self.rb && (is_word_start(byte) || byte == b'@' || byte == b'$') => {
                    return Some(self.rb_word(self.pos));
                }
                _ if is_word_start(byte) || (self.ts && byte == b'$') => {
                    let start = self.pos;
                    let line = self.line;
                    self.pos += 1;
                    while let Some(&b) = self.src.get(self.pos) {
                        if is_word_part(b)
                            || ((self.ts || self.sw) && b == b'$')
                            || (self.erl && b == b'@')
                        {
                            self.pos += 1;
                        } else {
                            break;
                        }
                    }
                    return Some(self.emit(Tok::Word, start, line, false));
                }
                _ if self.kt && byte.is_ascii_digit() => {
                    let start = self.pos;
                    let line = self.line;
                    self.pos += 1;
                    while let Some(&b) = self.src.get(self.pos) {
                        if b.is_ascii_alphanumeric()
                            || b == b'_'
                            || (b == b'.'
                                && self.src.get(self.pos + 1).is_some_and(u8::is_ascii_digit))
                        {
                            self.pos += 1;
                        } else {
                            break;
                        }
                    }
                    return Some(self.emit(Tok::Number, start, line, false));
                }
                _ if byte.is_ascii_digit() => {
                    let start = self.pos;
                    let line = self.line;
                    self.pos += 1;
                    while let Some(&b) = self.src.get(self.pos) {
                        if b.is_ascii_alphanumeric()
                            || b == b'_'
                            || (b == b'.'
                                && ((!self.rs && !self.erl && !self.sw && !self.rb && !self.el)
                                    || self.src.get(self.pos + 1).is_some_and(u8::is_ascii_digit)
                                    || self.rs && self.ends_float(start)))
                        {
                            self.pos += 1;
                        } else {
                            break;
                        }
                    }
                    return Some(self.emit(Tok::Number, start, line, false));
                }
                b'{' if self.ts => {
                    if let Some(Jsx::Braces {
                        depth,
                        substitutions,
                    }) = self.elements.last_mut()
                        && *substitutions == self.subst_depths.len()
                    {
                        *depth += 1;
                    }
                    if let Some(depth) = self.subst_depths.last_mut() {
                        *depth += 1;
                    }
                    let start = self.pos;
                    let line = self.line;
                    self.pos += 1;
                    return Some(self.emit(Tok::Punct, start, line, false));
                }
                b'}' if self.ts => {
                    let start = self.pos;
                    let line = self.line;
                    self.pos += 1;
                    if let Some(Jsx::Braces {
                        depth,
                        substitutions,
                    }) = self.elements.last_mut()
                        && *substitutions == self.subst_depths.len()
                    {
                        *depth -= 1;
                        if *depth == 0 {
                            self.elements.pop();
                        }
                        // A substitution around the element keeps its own count.
                        return Some(self.emit(Tok::Punct, start, line, false));
                    }
                    let closes = self.subst_depths.last().is_some_and(|depth| *depth == 1);
                    let token = self.emit(Tok::Punct, start, line, false);
                    if closes {
                        self.subst_depths.pop();
                        self.in_template = true;
                    } else if let Some(depth) = self.subst_depths.last_mut() {
                        *depth -= 1;
                    }
                    return Some(token);
                }
                _ => {
                    let start = self.pos;
                    let line = self.line;
                    self.pos += 1;
                    return Some(self.emit(Tok::Punct, start, line, false));
                }
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;

    fn kinds(src: &[u8]) -> Vec<(Tok, u32, bool)> {
        Lexer::new(src)
            .map(|token| (token.kind, token.line, token.bad))
            .collect()
    }

    #[test]
    fn words_strings_comments_and_lines() {
        let src = b"package p // doc\nvar s = \"a\\n\" + `raw`\n/* multi\nline */ x := 'a'\n";
        assert_eq!(
            kinds(src),
            [
                (Tok::Word, 1, false),
                (Tok::Word, 1, false),
                (Tok::LineComment, 1, false),
                (Tok::Word, 2, false),
                (Tok::Word, 2, false),
                (Tok::Punct, 2, false),
                (Tok::Str, 2, false),
                (Tok::Punct, 2, false),
                (Tok::RawStr, 2, false),
                (Tok::BlockComment, 3, false),
                (Tok::Word, 4, false),
                (Tok::Punct, 4, false),
                (Tok::Punct, 4, false),
                (Tok::Rune, 4, false),
            ]
        );
    }

    #[test]
    fn unterminated_literals_are_bad() {
        assert!(Lexer::new(b"\"open").next().is_some_and(|t| t.bad));
        assert!(Lexer::new(b"`open").next().is_some_and(|t| t.bad));
        assert!(Lexer::new(b"/* open").next().is_some_and(|t| t.bad));
        assert!(Lexer::new(b"'a").next().is_some_and(|t| t.bad));
        // A newline ends an interpreted string as bad, not as a longer token.
        let mut lexer = Lexer::new(b"\"a\nb\"");
        assert!(lexer.next().is_some_and(|t| t.bad && t.kind == Tok::Str));
    }

    #[test]
    fn escaped_quote_stays_inside_string() {
        let tokens: Vec<Token> = Lexer::new(b"\"a\\\"b\" c").collect();
        assert_eq!(tokens.len(), 2);
        assert_eq!(tokens[0].kind, Tok::Str);
        assert!(!tokens[0].bad);
    }

    fn kinds_ts(src: &[u8]) -> Vec<(Tok, u32, bool)> {
        Lexer::new_ts(src)
            .map(|token| (token.kind, token.line, token.bad))
            .collect()
    }

    #[test]
    fn ts_regex_after_operators_and_keywords_only() {
        assert_eq!(
            kinds_ts(b"a / b"),
            [
                (Tok::Word, 1, false),
                (Tok::Punct, 1, false),
                (Tok::Word, 1, false)
            ]
        );
        assert_eq!(
            kinds_ts(b"x = /a[/]b/gi"),
            [
                (Tok::Word, 1, false),
                (Tok::Punct, 1, false),
                (Tok::Regex, 1, false)
            ]
        );
        assert_eq!(
            kinds_ts(b"return /x/"),
            [(Tok::Word, 1, false), (Tok::Regex, 1, false)]
        );
        assert_eq!(
            kinds_ts(b"f(a / b)"),
            [
                (Tok::Word, 1, false),
                (Tok::Punct, 1, false),
                (Tok::Word, 1, false),
                (Tok::Punct, 1, false),
                (Tok::Word, 1, false),
                (Tok::Punct, 1, false),
            ]
        );
    }

    #[test]
    fn ts_regex_follows_statement_heads_but_not_calls() {
        let regexes = |src: &[u8]| {
            kinds_ts(src)
                .iter()
                .filter(|token| token.0 == Tok::Regex)
                .count()
        };
        assert_eq!(regexes(b"for (const i of f(r)) /a/.test(i)"), 1);
        assert_eq!(regexes(b"if (a) /b/.test(c); while (d) /e/g.exec(f)"), 2);
        assert_eq!(regexes(b"f(x) / y / z; (a) / b / c; a.if(x) / y / z"), 0);
    }

    #[test]
    fn ts_template_segments_split_substitutions() {
        let tokens: Vec<Token> = Lexer::new_ts(b"`a${b}c${d}e`").collect();
        let texts: Vec<&str> = tokens
            .iter()
            .map(|token| {
                let src = b"`a${b}c${d}e`";
                std::str::from_utf8(&src[token.start as usize..token.end as usize])
                    .unwrap_or_default()
            })
            .collect();
        assert_eq!(
            tokens.iter().map(|token| token.kind).collect::<Vec<_>>(),
            [
                Tok::RawStr,
                Tok::Word,
                Tok::Punct,
                Tok::RawStr,
                Tok::Word,
                Tok::Punct,
                Tok::RawStr,
            ]
        );
        assert_eq!(texts, ["`a${", "b", "}", "c${", "d", "}", "e`"]);
        assert!(tokens.iter().all(|token| !token.bad));
        // A nested template inside a substitution.
        let nested: Vec<Tok> = Lexer::new_ts(b"`a${`b${c}d`}e`")
            .map(|token| token.kind)
            .collect();
        assert_eq!(
            nested,
            [
                Tok::RawStr,
                Tok::RawStr,
                Tok::Word,
                Tok::Punct,
                Tok::RawStr,
                Tok::Punct,
                Tok::RawStr,
            ]
        );
    }

    #[test]
    fn ts_template_lines_are_counted() {
        assert_eq!(
            kinds_ts(b"`a\n${b}\nc` x"),
            [
                (Tok::RawStr, 1, false),
                (Tok::Word, 2, false),
                (Tok::Punct, 2, false),
                (Tok::RawStr, 2, false),
                (Tok::Word, 3, false),
            ]
        );
    }

    /// Lexer throughput over the real Go corpus (sqlc): run with
    /// `scripts/benchmarks/measure-lexer.sh` or `cargo test --release -- --ignored lexer_throughput`.
    #[test]
    #[ignore = "throughput probe; run through scripts/benchmarks/measure-lexer.sh"]
    fn lexer_throughput() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("research/corpora/sqlc");
        let mut files: Vec<std::path::PathBuf> = Vec::new();
        fn walk(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
            let Ok(entries) = std::fs::read_dir(dir) else {
                return;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    if entry.file_name() != ".git" {
                        walk(&path, out);
                    }
                } else if path.extension().is_some_and(|ext| ext == "go") {
                    out.push(path);
                }
            }
        }
        walk(&root, &mut files);
        assert!(!files.is_empty(), "no Go files under {}", root.display());
        let mut corpus: Vec<Vec<u8>> = Vec::new();
        let mut bytes = 0usize;
        for path in &files {
            let content = std::fs::read(path).expect("readable corpus file");
            bytes += content.len();
            corpus.push(content);
        }
        let started = std::time::Instant::now();
        let mut tokens = 0usize;
        for _ in 0..3 {
            for content in &corpus {
                tokens += Lexer::new(content).count();
            }
        }
        let elapsed = started.elapsed();
        let mbps = bytes as f64 * 3.0 / elapsed.as_secs_f64() / 1e6;
        eprintln!(
            "lexer: {} files, {} bytes, {} tokens, {:.1} MB/s",
            files.len(),
            bytes,
            tokens,
            mbps
        );
    }
}

#[cfg(all(test, feature = "lang-swift"))]
mod swift_lines {
    use super::{Lexer, Token};

    /// Values inside of strings of several lines keep the line they stand on.
    #[test]
    fn tokens_know_their_line() {
        let code = "let a = \"\"\"\n  w \\\n  x \\(b(1)\n    .c) y\n  \\(d)\n  \"\"\"\nlet e = \"\\(f)\"\n/* \n */ let g = #\"\"\"\n h \\#(i)\n \"\"\"#\nlet j = 1\n";
        for token in Lexer::new_sw(code.as_bytes()).collect::<Vec<Token>>() {
            let before = &code[..token.start as usize];
            let line = before.matches('\n').count() as u32 + 1;
            let text = &code[token.start as usize..token.end as usize];
            assert_eq!(token.line, line, "{text:?} at {}", token.start);
        }
    }
}
