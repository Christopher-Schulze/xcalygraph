//! Tokens of PHP, comments apart. What stands outside of `<?php .. ?>` is one token with the tags
//! around it, and so is a text without expressions. A text with `{$..}` or `${..}` in it is cut
//! there: the first part ends with `{`, the tokens of the expression follow, and the next part
//! starts with `}`. `$name`, `$name[0]` and `$name->field` stay inside their part.

use std::ops::Range;

/// Signs of more than one byte, longest first.
const SIGNS: [&str; 36] = [
    "**=", "...", "<=>", "===", "!==", "<<=", ">>=", "??=", "?->", "**", "->", "=>", "::", "==",
    "!=", "<>", "<=", ">=", "&&", "||", "??", "<<", ">>", "++", "--", "+=", "-=", "*=", "/=", ".=",
    "%=", "&=", "|=", "^=", "|>", "#[",
];

type Bail<T> = Result<T, ()>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Word,
    /// `$name`
    Variable,
    Number,
    /// `'..'` and the text behind `<<<'NAME'`.
    Text,
    /// `".."`, `` `..` `` and the text behind `<<<NAME`, or what an expression leaves of them.
    Part,
    /// From `?>` or the start of the file to the next `<?php`, both included.
    Html,
    Sign,
}

/// Words with a meaning of their own, in any case.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Word {
    /// No word, or the first part of a name like `List\Row`, which has no meaning of its own.
    None,
    /// Any other name.
    Name,
    Abstract,
    And,
    Array,
    As,
    Binary,
    Bool,
    Boolean,
    Break,
    Callable,
    Case,
    Catch,
    Class,
    Clone,
    Const,
    Continue,
    Declare,
    Default,
    Die,
    Do,
    Double,
    Echo,
    Else,
    Elseif,
    Empty,
    Enddeclare,
    Endfor,
    Endforeach,
    Endif,
    Endswitch,
    Endwhile,
    Enum,
    Eval,
    Exit,
    Extends,
    False,
    Final,
    Finally,
    Float,
    Fn,
    For,
    Foreach,
    From,
    Function,
    Global,
    Goto,
    HaltCompiler,
    If,
    Implements,
    Include,
    IncludeOnce,
    Instanceof,
    Insteadof,
    Int,
    Integer,
    Interface,
    Isset,
    Iterable,
    List,
    Match,
    Mixed,
    Namespace,
    Never,
    New,
    Null,
    Object,
    Or,
    Parent,
    Print,
    Private,
    Protected,
    Public,
    Readonly,
    Real,
    Require,
    RequireOnce,
    Return,
    SelfType,
    Set,
    Static,
    String,
    Switch,
    Throw,
    Trait,
    True,
    Try,
    Unset,
    Use,
    Var,
    Void,
    While,
    Xor,
    Yield,
}

impl Word {
    pub fn of(text: &str) -> Self {
        let mut buffer = [0u8; 15];
        let Some(lower) = buffer.get_mut(..text.len()) else {
            return Self::Name;
        };
        lower.copy_from_slice(text.as_bytes());
        lower.make_ascii_lowercase();
        match &*lower {
            b"abstract" => Self::Abstract,
            b"and" => Self::And,
            b"array" => Self::Array,
            b"as" => Self::As,
            b"binary" => Self::Binary,
            b"bool" => Self::Bool,
            b"boolean" => Self::Boolean,
            b"break" => Self::Break,
            b"callable" => Self::Callable,
            b"case" => Self::Case,
            b"catch" => Self::Catch,
            b"class" => Self::Class,
            b"clone" => Self::Clone,
            b"const" => Self::Const,
            b"continue" => Self::Continue,
            b"declare" => Self::Declare,
            b"default" => Self::Default,
            b"die" => Self::Die,
            b"do" => Self::Do,
            b"double" => Self::Double,
            b"echo" => Self::Echo,
            b"else" => Self::Else,
            b"elseif" => Self::Elseif,
            b"empty" => Self::Empty,
            b"enddeclare" => Self::Enddeclare,
            b"endfor" => Self::Endfor,
            b"endforeach" => Self::Endforeach,
            b"endif" => Self::Endif,
            b"endswitch" => Self::Endswitch,
            b"endwhile" => Self::Endwhile,
            b"enum" => Self::Enum,
            b"eval" => Self::Eval,
            b"exit" => Self::Exit,
            b"extends" => Self::Extends,
            b"false" => Self::False,
            b"final" => Self::Final,
            b"finally" => Self::Finally,
            b"float" => Self::Float,
            b"fn" => Self::Fn,
            b"for" => Self::For,
            b"foreach" => Self::Foreach,
            b"from" => Self::From,
            b"function" => Self::Function,
            b"global" => Self::Global,
            b"goto" => Self::Goto,
            b"__halt_compiler" => Self::HaltCompiler,
            b"if" => Self::If,
            b"implements" => Self::Implements,
            b"include" => Self::Include,
            b"include_once" => Self::IncludeOnce,
            b"instanceof" => Self::Instanceof,
            b"insteadof" => Self::Insteadof,
            b"int" => Self::Int,
            b"integer" => Self::Integer,
            b"interface" => Self::Interface,
            b"isset" => Self::Isset,
            b"iterable" => Self::Iterable,
            b"list" => Self::List,
            b"match" => Self::Match,
            b"mixed" => Self::Mixed,
            b"namespace" => Self::Namespace,
            b"never" => Self::Never,
            b"new" => Self::New,
            b"null" => Self::Null,
            b"object" => Self::Object,
            b"or" => Self::Or,
            b"parent" => Self::Parent,
            b"print" => Self::Print,
            b"private" => Self::Private,
            b"protected" => Self::Protected,
            b"public" => Self::Public,
            b"readonly" => Self::Readonly,
            b"real" => Self::Real,
            b"require" => Self::Require,
            b"require_once" => Self::RequireOnce,
            b"return" => Self::Return,
            b"self" => Self::SelfType,
            b"set" => Self::Set,
            b"static" => Self::Static,
            b"string" => Self::String,
            b"switch" => Self::Switch,
            b"throw" => Self::Throw,
            b"trait" => Self::Trait,
            b"true" => Self::True,
            b"try" => Self::Try,
            b"unset" => Self::Unset,
            b"use" => Self::Use,
            b"var" => Self::Var,
            b"void" => Self::Void,
            b"while" => Self::While,
            b"xor" => Self::Xor,
            b"yield" => Self::Yield,
            _ => Self::Name,
        }
    }

    /// No version of PHP takes the word for the name of a class, function or constant.
    pub fn is_hard(self) -> bool {
        matches!(
            self,
            Self::Array
                | Self::Die
                | Self::Empty
                | Self::Eval
                | Self::Exit
                | Self::HaltCompiler
                | Self::Isset
                | Self::List
                | Self::Unset
        ) || self.is_reserved() && !matches!(self, Self::Fn | Self::Match | Self::Readonly)
    }

    /// The grammar keeps the word from being a name in most places.
    pub fn is_reserved(self) -> bool {
        matches!(
            self,
            Self::Abstract
                | Self::And
                | Self::As
                | Self::Break
                | Self::Callable
                | Self::Case
                | Self::Catch
                | Self::Class
                | Self::Clone
                | Self::Const
                | Self::Continue
                | Self::Declare
                | Self::Default
                | Self::Do
                | Self::Echo
                | Self::Else
                | Self::Elseif
                | Self::Enddeclare
                | Self::Endfor
                | Self::Endforeach
                | Self::Endif
                | Self::Endswitch
                | Self::Endwhile
                | Self::Extends
                | Self::Final
                | Self::Finally
                | Self::Fn
                | Self::For
                | Self::Foreach
                | Self::Function
                | Self::Global
                | Self::Goto
                | Self::If
                | Self::Implements
                | Self::Include
                | Self::IncludeOnce
                | Self::Instanceof
                | Self::Insteadof
                | Self::Interface
                | Self::Match
                | Self::Namespace
                | Self::New
                | Self::Or
                | Self::Print
                | Self::Private
                | Self::Protected
                | Self::Public
                | Self::Readonly
                | Self::Require
                | Self::RequireOnce
                | Self::Return
                | Self::Static
                | Self::Switch
                | Self::Throw
                | Self::Trait
                | Self::Try
                | Self::Use
                | Self::Var
                | Self::While
                | Self::Xor
                | Self::Yield
        )
    }

    /// A type that no class declares.
    pub fn is_type(self) -> bool {
        matches!(
            self,
            Self::Array
                | Self::Bool
                | Self::Callable
                | Self::False
                | Self::Float
                | Self::Int
                | Self::Iterable
                | Self::Mixed
                | Self::Never
                | Self::Null
                | Self::Object
                | Self::String
                | Self::True
                | Self::Void
        )
    }

    /// `(int) $a`
    pub fn is_cast(self) -> bool {
        matches!(
            self,
            Self::Array
                | Self::Binary
                | Self::Bool
                | Self::Boolean
                | Self::Double
                | Self::Float
                | Self::Int
                | Self::Integer
                | Self::Object
                | Self::Real
                | Self::String
                | Self::Unset
                | Self::Void
        )
    }

    /// The class around the code.
    pub fn is_own(self) -> bool {
        matches!(self, Self::Parent | Self::SelfType | Self::Static)
    }

    pub fn is_modifier(self) -> bool {
        self.is_visibility()
            || matches!(
                self,
                Self::Abstract | Self::Final | Self::Readonly | Self::Static | Self::Var
            )
    }

    pub fn is_visibility(self) -> bool {
        matches!(self, Self::Private | Self::Protected | Self::Public)
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Token {
    pub kind: Kind,
    pub word: Word,
    pub start: u32,
    pub end: u32,
}

pub struct Tokens {
    pub tokens: Vec<Token>,
    pub comments: Vec<Range<usize>>,
}

/// What closes a text.
#[derive(Clone, Copy)]
enum Close {
    Quote(u8),
    /// The bytes of the name behind `<<<`.
    Label(usize, usize),
}

/// The head of a text behind `<<<`.
struct Label {
    start: usize,
    end: usize,
    /// `<<<'NAME'`: the text has no expressions.
    plain: bool,
    /// The first byte of the text.
    text: usize,
}

struct Reader<'a> {
    text: &'a str,
    src: &'a [u8],
    pos: usize,
    /// Texts around the expression that is being read, outermost first, and the braces open in it.
    texts: Vec<(Close, usize)>,
    /// Tokens up to the end of the code, behind `__halt_compiler`.
    left: Option<usize>,
    tokens: Vec<Token>,
    comments: Vec<Range<usize>>,
}

/// The tokens of a file, or the byte of the first that PHP does not know.
pub fn tokens(text: &str) -> Result<Tokens, u32> {
    let mut reader = Reader {
        text,
        src: text.as_bytes(),
        pos: 0,
        texts: Vec::new(),
        left: None,
        tokens: Vec::with_capacity(text.len() / 5),
        comments: Vec::new(),
    };
    if !text.is_empty() {
        reader.html(0).map_err(|()| 0u32)?;
    }
    while reader.pos < text.len() && reader.left != Some(0) {
        let start = reader.pos as u32;
        reader.token().map_err(|()| start)?;
    }
    if !reader.texts.is_empty() {
        return Err(text.len() as u32);
    }
    Ok(Tokens {
        tokens: reader.tokens,
        comments: reader.comments,
    })
}

fn is_start(byte: u8) -> bool {
    byte.is_ascii_alphabetic() || byte == b'_' || byte >= 0x80
}

fn is_part(byte: u8) -> bool {
    is_start(byte) || byte.is_ascii_digit()
}

fn is_binary(byte: u8) -> bool {
    matches!(byte, b'0' | b'1')
}

fn is_octal(byte: u8) -> bool {
    matches!(byte, b'0'..=b'7')
}

fn is_decimal(byte: u8) -> bool {
    byte.is_ascii_digit()
}

fn is_hex(byte: u8) -> bool {
    byte.is_ascii_hexdigit()
}

/// `// why?`: the grammar pairs a `?` with the byte behind it, so a last one without a partner
/// takes the line break along.
pub fn ends_open(comment: &str) -> bool {
    let body = comment
        .strip_prefix("//")
        .or_else(|| comment.strip_prefix('#'))
        .unwrap_or_default();
    (body.len() - body.trim_end_matches('?').len()) % 2 == 1
}

impl<'a> Reader<'a> {
    fn byte(&self, index: usize) -> u8 {
        self.src.get(index).copied().unwrap_or(0)
    }

    fn at(&self, offset: usize) -> u8 {
        self.byte(self.pos + offset)
    }

    fn rest(&self) -> &'a [u8] {
        self.src.get(self.pos..).unwrap_or_default()
    }

    fn slice(&self, start: usize, end: usize) -> &'a str {
        self.text.get(start..end).unwrap_or_default()
    }

    fn push(&mut self, kind: Kind, start: usize, word: Word) {
        self.pos = self.pos.min(self.src.len());
        self.tokens.push(Token {
            kind,
            word,
            start: start as u32,
            end: self.pos as u32,
        });
        self.left = self.left.map(|left| left.saturating_sub(1));
    }

    fn token(&mut self) -> Bail<()> {
        let start = self.pos;
        match (self.at(0), self.at(1)) {
            (b' ' | b'\t' | b'\r' | b'\n' | 0x0b | 0x0c, _) => self.pos += 1,
            (b'$', next) if is_start(next) => {
                self.pos += 1;
                self.word();
                self.push(Kind::Variable, start, Word::None);
            }
            (b'b' | b'B', b'\'' | b'"') => {
                self.pos += 1;
                self.quoted(start)?;
            }
            (b'b' | b'B', b'<') if self.label(start + 1).is_some() => {
                // The grammar knows no prefix here.
                super::beyond_grammar();
                self.heredoc(start, start + 1)?;
            }
            (byte, _) if is_start(byte) => {
                self.word();
                let word = Word::of(self.slice(start, self.pos));
                // `List\Row` is one name, `return \Row` is not.
                let joined = word != Word::Namespace && self.at(0) == b'\\' && is_start(self.at(1));
                self.push(Kind::Word, start, if joined { Word::None } else { word });
                if word == Word::HaltCompiler {
                    self.left = Some(3);
                }
            }
            (b'0'..=b'9', _) => self.number()?,
            (b'.', next) if next.is_ascii_digit() => self.number()?,
            (b'/', b'/') => self.line_comment(2),
            (b'#', next) if next != b'[' => self.line_comment(1),
            (b'/', b'*') => {
                let body = self.src.get(start + 2..).unwrap_or_default();
                let length = memchr::memmem::find(body, b"*/").ok_or(())?;
                self.pos += length + 4;
                self.comments.push(start..self.pos);
            }
            (b'?', b'>') => {
                self.pos += 2;
                self.html(start)?;
            }
            (b'"' | b'\'' | b'`', _) => self.quoted(start)?,
            (b'<', b'<') if self.label(start).is_some() => self.heredoc(start, start)?,
            (b'}', _) if self.texts.last().is_some_and(|&(_, braces)| braces == 0) => {
                self.pos += 1;
                if let Some((close, _)) = self.texts.pop() {
                    self.part(start, close, false)?;
                }
            }
            (byte, _) => self.sign(byte)?,
        }
        Ok(())
    }

    fn sign(&mut self, byte: u8) -> Bail<()> {
        let start = self.pos;
        if let Some((_, braces)) = self.texts.last_mut() {
            match byte {
                b'{' => *braces += 1,
                b'}' => *braces = braces.saturating_sub(1),
                _ => {}
            }
        }
        let rest = self.rest();
        let long = b"*.=<>&|?-+:[".contains(&self.at(1)).then(|| {
            SIGNS
                .iter()
                .find(|sign| rest.starts_with(sign.as_bytes()))
                .map(|sign| sign.len())
        });
        let long = long.flatten();
        if long.is_none() && !b"()[]{};,.:?=<>!+-*/%&|^~@$\\".contains(&byte) {
            return Err(());
        }
        self.pos += long.unwrap_or(1);
        self.push(Kind::Sign, start, Word::None);
        Ok(())
    }

    /// Steps over a name.
    fn word(&mut self) {
        let start = self.pos;
        while is_part(self.at(0)) {
            self.pos += 1;
        }
        let word = self.slice(start, self.pos);
        if !word.is_ascii()
            && word.chars().any(|letter| {
                matches!(
                    letter,
                    '\u{a0}' | '\u{200b}' | '\u{2060}' | '\u{feff}' | '\u{10000}'..
                )
            })
        {
            // PHP takes every such byte for a letter, the grammar does not.
            super::beyond_grammar();
        }
    }

    /// Text up to the next tag. `start` is the `?>` in front of it.
    fn html(&mut self, start: usize) -> Bail<()> {
        while let Some(found) = memchr::memmem::find(self.rest(), b"<?") {
            self.pos += found + 2;
            if self.at(0) == b'=' {
                self.pos += 1;
                self.push(Kind::Html, start, Word::None);
                return Ok(());
            }
            let name = self
                .rest()
                .get(..3)
                .unwrap_or_default()
                .to_ascii_lowercase();
            if name == b"xml" && !is_part(self.at(3)) {
                // `<?xml version="1.0"?>` is text.
                super::beyond_grammar();
                continue;
            }
            if name == b"php" {
                self.pos += 3;
                let ends = self.pos == self.src.len();
                if !ends && !matches!(self.at(0), b' ' | b'\t' | b'\r' | b'\n') {
                    return Err(());
                }
            }
            self.push(Kind::Html, start, Word::None);
            return Ok(());
        }
        self.pos = self.src.len();
        self.push(Kind::Html, start, Word::None);
        Ok(())
    }

    /// `// ..` and `# ..` end at the line or in front of `?>`.
    fn line_comment(&mut self, mark: usize) {
        let start = self.pos;
        let mut end = self.src.len();
        let mut from = start;
        while let Some(found) =
            memchr::memchr3(b'\n', b'\r', b'?', self.src.get(from..).unwrap_or_default())
        {
            let at = from + found;
            if self.byte(at) != b'?' || self.byte(at + 1) == b'>' {
                end = at;
                break;
            }
            from = at + 1;
        }
        self.pos = end;
        let open = ends_open(self.slice(start, end));
        // The grammar pairs each `?` with the byte behind it.
        if open && matches!(self.byte(end), 0 | b'?')
            || mark == 1 && self.byte(start + 1) == b'?' && start + 1 < end
        {
            super::beyond_grammar();
        }
        self.comments.push(start..end);
    }

    /// Digits with single `_` between them.
    fn digits(&mut self, is_digit: fn(u8) -> bool) {
        while is_digit(self.at(0)) || self.at(0) == b'_' && is_digit(self.at(1)) {
            self.pos += 1;
        }
    }

    /// `1_000`, `0xFF`, `0b1`, `0o17`, `017`, `.5`, `1.`, `2.5e-3`
    fn number(&mut self) -> Bail<()> {
        let start = self.pos;
        let digits: Option<fn(u8) -> bool> = match (self.at(0), self.at(1)) {
            (b'0', b'x' | b'X') => Some(is_hex),
            (b'0', b'b' | b'B') => Some(is_binary),
            (b'0', b'o' | b'O') => Some(is_octal),
            _ => None,
        };
        if let Some(is_digit) = digits.filter(|is_digit| is_digit(self.at(2))) {
            self.pos += 2;
            self.digits(is_digit);
            self.push(Kind::Number, start, Word::None);
            return Ok(());
        }
        if self.at(0) != b'.' {
            self.digits(is_decimal);
        }
        let whole = self.pos;
        if self.at(0) == b'.' {
            self.pos += 1;
            if is_decimal(self.at(0)) {
                self.digits(is_decimal);
            }
        }
        if matches!(self.at(0), b'e' | b'E') {
            let sign = usize::from(matches!(self.at(1), b'+' | b'-'));
            if is_decimal(self.at(1 + sign)) {
                self.pos += 1 + sign;
                self.digits(is_decimal);
            }
        }
        // `08` is no octal number.
        if self.pos == whole && self.byte(start) == b'0' {
            let digits = self.src.get(start..whole).unwrap_or_default();
            if digits.iter().any(|digit| matches!(digit, b'8' | b'9')) {
                return Err(());
            }
        }
        self.push(Kind::Number, start, Word::None);
        Ok(())
    }

    /// `<<<NAME`, `<<<"NAME"` or `<<<'NAME'` at `from`, up to the end of its line.
    fn label(&self, from: usize) -> Option<Label> {
        if !self.src.get(from..)?.starts_with(b"<<<") {
            return None;
        }
        let mut at = from + 3;
        while matches!(self.byte(at), b' ' | b'\t') {
            at += 1;
        }
        let quote = Some(self.byte(at)).filter(|byte| matches!(byte, b'"' | b'\''));
        at += usize::from(quote.is_some());
        let start = at;
        if !is_start(self.byte(start)) {
            return None;
        }
        while is_part(self.byte(at)) {
            at += 1;
        }
        let end = at;
        if let Some(quote) = quote {
            if self.byte(at) != quote {
                return None;
            }
            at += 1;
        }
        let text = match (self.byte(at), self.byte(at + 1)) {
            (b'\r', b'\n') => at + 2,
            (b'\r' | b'\n', _) => at + 1,
            _ => return None,
        };
        Some(Label {
            start,
            end,
            plain: quote == Some(b'\''),
            text,
        })
    }

    /// The text behind the `<<<` at `sign`. `start` is its prefix.
    fn heredoc(&mut self, start: usize, sign: usize) -> Bail<()> {
        let label = self.label(sign).ok_or(())?;
        self.pos = label.text;
        if !label.plain {
            return self.part(start, Close::Label(label.start, label.end), true);
        }
        while !self.closes(label.start, label.end) {
            let rest = self.rest();
            let end = memchr::memchr2(b'\n', b'\r', rest).ok_or(())?;
            self.pos += end + 1;
        }
        self.push(Kind::Text, start, Word::None);
        Ok(())
    }

    /// At the start of a line: steps over the name that closes a text.
    fn closes(&mut self, start: usize, end: usize) -> bool {
        let mut at = self.pos;
        while matches!(self.byte(at), b' ' | b'\t') {
            at += 1;
        }
        let label = self.src.get(start..end).unwrap_or_default();
        let behind = at + label.len();
        let closed = self.src.get(at..behind) == Some(label) && !is_part(self.byte(behind));
        if closed {
            self.pos = behind;
        }
        closed
    }

    /// A text from its first quote on. `start` is its prefix.
    fn quoted(&mut self, start: usize) -> Bail<()> {
        let quote = self.at(0);
        self.pos += 1;
        if quote != b'\'' {
            return self.part(start, Close::Quote(quote), false);
        }
        loop {
            let rest = self.rest();
            let found = memchr::memchr2(b'\'', b'\\', rest).ok_or(())?;
            self.pos += found + 1;
            if rest.get(found) == Some(&b'\'') {
                self.push(Kind::Text, start, Word::None);
                return Ok(());
            }
            self.pos += 1;
        }
    }

    /// The rest of a text up to its end or the next expression in it. `fresh`: a line starts here,
    /// which can close the text behind `<<<`.
    fn part(&mut self, start: usize, close: Close, mut fresh: bool) -> Bail<()> {
        loop {
            if fresh
                && let Close::Label(from, to) = close
                && self.closes(from, to)
            {
                break;
            }
            fresh = false;
            if self.pos >= self.src.len() {
                return Err(());
            }
            match (self.at(0), self.at(1)) {
                (byte, _) if matches!(close, Close::Quote(quote) if quote == byte) => {
                    self.pos += 1;
                    break;
                }
                (b'\\', next) => {
                    if next == b'u' && self.at(2) == b'{' && self.at(3) != b'$' {
                        self.code_point()?;
                    }
                    // A line break counts, even behind `\`.
                    self.pos += if matches!(next, b'\n' | b'\r') { 1 } else { 2 };
                }
                (b'\n' | b'\r', _) => {
                    self.pos += 1;
                    fresh = true;
                }
                (b'{', b'$') => {
                    self.pos += 1;
                    self.texts.push((close, 0));
                    break;
                }
                (b'$', b'{') => {
                    self.pos += 2;
                    self.texts.push((close, 0));
                    break;
                }
                (b'$', next) if is_start(next) => {
                    self.pos += 1;
                    self.word();
                    self.simple_access()?;
                }
                _ => self.pos += 1,
            }
        }
        self.push(Kind::Part, start, Word::None);
        Ok(())
    }

    /// `\u{1F600}` has digits.
    fn code_point(&self) -> Bail<()> {
        let digits = self.src.get(self.pos + 3..).unwrap_or_default();
        let length = digits.iter().position(|&byte| !is_hex(byte)).ok_or(())?;
        (length > 0 && digits.get(length) == Some(&b'}'))
            .then_some(())
            .ok_or(())
    }

    /// `[0]`, `[-1]`, `[name]`, `[$name]` or `->name` behind a variable in a text.
    fn simple_access(&mut self) -> Bail<()> {
        if self.at(0) == b'-' && self.at(1) == b'>' && is_start(self.at(2)) {
            self.pos += 2;
            let start = self.pos;
            self.word();
            if Word::of(self.slice(start, self.pos)).is_reserved() {
                super::beyond_grammar();
            }
            return Ok(());
        }
        if self.at(0) != b'[' {
            return Ok(());
        }
        self.pos += 1;
        self.pos += usize::from(matches!(self.at(0), b'-' | b'$'));
        let signed = self.byte(self.pos - 1);
        let start = self.pos;
        self.word();
        let index = self.slice(start, self.pos);
        let number = match index.as_bytes() {
            [b'0', b'x' | b'X', digits @ ..] => {
                !digits.is_empty() && digits.iter().all(u8::is_ascii_hexdigit)
            }
            [b'0', b'b' | b'B', digits @ ..] => {
                !digits.is_empty() && digits.iter().all(|&digit| is_binary(digit))
            }
            digits => !digits.is_empty() && digits.iter().all(u8::is_ascii_digit),
        };
        let name = index.as_bytes().first().is_some_and(|&byte| is_start(byte));
        let fits = match signed {
            b'-' => number,
            b'$' => name,
            _ => number || name,
        };
        if !fits || self.at(0) != b']' {
            return Err(());
        }
        if signed == b'[' && Word::of(index).is_reserved() {
            super::beyond_grammar();
        }
        self.pos += 1;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(source: &str) -> Result<Vec<&str>, u32> {
        let found = tokens(source)?;
        Ok(found
            .tokens
            .iter()
            .filter_map(|token| source.get(token.start as usize..token.end as usize))
            .collect())
    }

    #[test]
    fn code_is_cut_like_the_language_does() -> Result<(), u32> {
        for (source, expected) in [
            ("$a?->b ?? c", vec!["$a", "?->", "b", "??", "c"]),
            ("a ?-1:2", vec!["a", "?", "-", "1", ":", "2"]),
            ("$a[1].'x'", vec!["$a", "[", "1", "]", ".", "'x'"]),
            ("1.5e-3 .5 1. 1_0", vec!["1.5e-3", ".5", "1.", "1_0"]),
            ("0x1F 0b10 0o17 017", vec!["0x1F", "0b10", "0o17", "017"]),
            ("$$a \\B\\c", vec!["$", "$a", "\\", "B", "\\", "c"]),
            ("#[A] # b\nc // d", vec!["#[", "A", "]", "c"]),
            ("a /* b */ ** /**/ c", vec!["a", "**", "c"]),
            ("a // b ?> c <?= d", vec!["a", "?> c <?=", "d"]),
            ("a ?> <?xml?> <?PHP b", vec!["a", "?> <?xml?> <?PHP", "b"]),
            ("a ?>\nb", vec!["a", "?>\nb"]),
            ("$é->ß", vec!["$é", "->", "ß"]),
        ] {
            let code = format!("<?php {source}");
            assert_eq!(texts(&code)?.get(1..), Some(&expected[..]), "{source}");
        }
        assert_eq!(texts("a < b <? c")?, ["a < b <?", "c"]);
        assert_eq!(texts("only text")?, ["only text"]);
        assert!(texts("")?.is_empty());
        Ok(())
    }

    #[test]
    fn texts_are_cut_at_their_expressions() -> Result<(), u32> {
        for (source, expected) in [
            ("'a\\'b\\\\' c", vec!["'a\\'b\\\\'", "c"]),
            (
                "\"$a[0]$a[-1]$a[b]$a[$b]$a->b->c\"",
                vec!["\"$a[0]$a[-1]$a[b]$a[$b]$a->b->c\""],
            ),
            (
                "\"x{$a->b(\"y{$c}\")}z\"",
                vec![
                    "\"x{", "$a", "->", "b", "(", "\"y{", "$c", "}\"", ")", "}z\"",
                ],
            ),
            ("\"${a}\\{$b}\"", vec!["\"${", "a", "}\\{$b}\""]),
            ("`ls {$a}`", vec!["`ls {", "$a", "}`"]),
            ("b'a' B\"b\"", vec!["b'a'", "B\"b\""]),
            (
                "<<<A\n A1 {$b}\n A . 1",
                vec!["<<<A\n A1 {", "$b", "}\n A", ".", "1"],
            ),
            ("<<<'A'\n$b {$c}\nA;", vec!["<<<'A'\n$b {$c}\nA", ";"]),
            ("<<< \"A\"\r\nA;", vec!["<<< \"A\"\r\nA", ";"]),
            (
                "\"{$a[fn() => [1]]}{\"",
                vec![
                    "\"{", "$a", "[", "fn", "(", ")", "=>", "[", "1", "]", "]", "}{\"",
                ],
            ),
        ] {
            let code = format!("<?php {source}");
            assert_eq!(texts(&code)?.get(1..), Some(&expected[..]), "{source}");
        }
        Ok(())
    }

    #[test]
    fn words_mean_something_unless_a_name_goes_on() -> Result<(), u32> {
        let code = "<?php List\\A list RETURN \\a namespace\\b";
        let words: Vec<Word> = tokens(code)?
            .tokens
            .iter()
            .filter(|token| token.kind == Kind::Word)
            .map(|token| token.word)
            .collect();
        assert_eq!(
            words,
            [
                Word::None,
                Word::Name,
                Word::List,
                Word::Return,
                Word::Name,
                Word::Namespace,
                Word::Name
            ]
        );
        Ok(())
    }

    #[test]
    fn code_ends_at_the_halt() -> Result<(), u32> {
        assert_eq!(
            texts("<?php __halt_compiler(); 'open {{ <?php")?,
            ["<?php", "__halt_compiler", "(", ")", ";"]
        );
        Ok(())
    }

    /// Cut code ends, and what is not closed or no PHP is an error.
    #[test]
    fn cut_code_ends() {
        let source = "a<?php $x = \"a${b}{$c[\"d\"]}$e[0]\" . <<<F\n{$g}\nF . <<<'H'\ni\nH . 0x1F . 1.5e3 . '\\'' /* j */ ?> k <?= `l`;";
        for (end, _) in source.char_indices() {
            let _ = tokens(&source[..end]);
        }
        for bad in [
            "'a",
            "\"a",
            "\"{$a",
            "`a",
            "/* a",
            "<<<A\nb",
            "<<<'A'\nb",
            "\"$a[\"",
            "\"$a[]\"",
            "\"$a[b c]\"",
            "\"$a['b']\"",
            "\"$a[1a]\"",
            "\"\\u{x}\"",
            "08",
            "\u{1}",
        ] {
            assert!(tokens(&format!("<?php {bad}")).is_err(), "{bad}");
        }
        assert!(tokens("<?php\\a").is_err());
    }
}
