//! Tokens of Julia. Texts are cut at `$name` and `$(..)`, whose code is read as tokens, too; every
//! opening token knows its partner. Whether `'` transposes or quotes is told by what stands in
//! front of it.

use std::ops::Range;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Name,
    /// A reserved word.
    Word,
    Number,
    Char,
    /// The opening quote of a string.
    Text,
    /// The same of a command, or of a text with a name in front: `r"a"`.
    Quoted,
    /// `$` inside of a text; a name or a bracket follows.
    Insert,
    /// The closing quote with the letters behind it.
    End,
    /// An operator with its dot, `,`, `;`, `:`, `@` or `.`.
    Sign,
    /// `(`, `[` or `{`.
    Open,
    Close,
    /// `'` behind a value.
    Prime,
    Line,
}

#[derive(Clone, Copy, Debug)]
pub struct Token {
    pub kind: Kind,
    pub start: u32,
    pub end: u32,
    /// The other bracket or quote of a pair, else the token itself.
    pub partner: u32,
}

pub struct Tokens {
    pub list: Vec<Token>,
    pub comments: Vec<Range<usize>>,
}

/// A text that is being read; code of an insert can stand in between.
struct Open {
    token: usize,
    quote: u8,
    length: usize,
    raw: bool,
}

struct Reader<'a> {
    text: &'a str,
    src: &'a [u8],
    pos: usize,
    list: Vec<Token>,
    comments: Vec<Range<usize>>,
    /// Open brackets, and whether one stands for an insert.
    brackets: Vec<(usize, bool)>,
    texts: Vec<Open>,
}

/// Operators of ASCII signs, longest first. One of the second list can have a dot in front.
const PLAIN: [&str; 6] = ["...", "..", "::", ":=", "->", "$="];
const DOTTED: [&str; 45] = [
    "<-->", ">>>=", "-->", "<--", ">>>", ">>=", "<<=", "===", "!==", "//=", "||", "&&", "==", "!=",
    "<=", ">=", "=>", "<:", ">:", "<<", ">>", "|>", "<|", "++", "+=", "-=", "*=", "/=", "\\=",
    "^=", "%=", "|=", "&=", "//", "+", "-", "*", "/", "\\", "^", "%", "&", "|", "<", ">",
];
const SINGLE: [&str; 3] = ["=", "!", "~"];

pub const ARROWS: &str = "←→↔↚↛↞↠↢↣↦↤↮⇎⇍⇏⇐⇒⇔⇴⇶⇷⇸⇹⇺⇻⇼⇽⇾⇿⟵⟶⟷⟹⟺⟻⟼⟽⟾⟿⤀⤁⤂⤃⤄⤅⤆⤇⤌⤍⤎⤏⤐⤑⤔⤕⤖⤗⤘⤝⤞⤟⤠⥄⥅⥆⥇⥈⥊⥋⥎⥐⥒⥓⥖⥗⥚⥛⥞⥟⥢⥤⥦⥧⥨⥩⥪⥫⥬⥭⥰⧴⬱⬰⬲⬳⬴⬵⬶⬷⬸⬹⬺⬻⬼⬽⬾⬿⭀⭁⭂⭃⥷⭄⥺⭇⭈⭉⭊⭋⭌￩￫⇜⇝↜↝↩↪↫↬↼↽⇀⇁⇄⇆⇇⇉⇋⇌⇚⇛⇠⇢↷↶↺↻";
pub const COMPARISONS: &str = "≥≤≡≠≢∈∉∋∌⊆⊈⊂⊄⊊∝∊∍∥∦∷∺∻∽∾≁≃≂≄≅≆≇≈≉≊≋≌≍≎≐≑≒≓≖≗≘≙≚≛≜≝≞≟≣≦≧≨≩≪≫≬≭≮≯≰≱≲≳≴≵≶≷≸≹≺≻≼≽≾≿⊀⊁⊃⊅⊇⊉⊋⊏⊐⊑⊒⊜⊩⊬⊮⊰⊱⊲⊳⊴⊵⊶⊷⋍⋐⋑⋕⋖⋗⋘⋙⋚⋛⋜⋝⋞⋟⋠⋡⋢⋣⋤⋥⋦⋧⋨⋩⋪⋫⋬⋭⋲⋳⋴⋵⋶⋷⋸⋹⋺⋻⋼⋽⋾⋿⟈⟉⟒⦷⧀⧁⧡⧣⧤⧥⩦⩧⩪⩫⩬⩭⩮⩯⩰⩱⩲⩳⩵⩶⩷⩸⩹⩺⩻⩼⩽⩾⩿⪀⪁⪂⪃⪄⪅⪆⪇⪈⪉⪊⪋⪌⪍⪎⪏⪐⪑⪒⪓⪔⪕⪖⪗⪘⪙⪚⪛⪜⪝⪞⪟⪠⪡⪢⪣⪤⪥⪦⪧⪨⪩⪪⪫⪬⪭⪮⪯⪰⪱⪲⪳⪴⪵⪶⪷⪸⪹⪺⪻⪼⪽⪾⪿⫀⫁⫂⫃⫄⫅⫆⫇⫈⫉⫊⫋⫌⫍⫎⫏⫐⫑⫒⫓⫔⫕⫖⫗⫘⫙⫷⫸⫹⫺⊢⊣⟂⫪⫫";
pub const RANGES: &str = "…⁝⋮⋱⋰⋯";
pub const SUMS: &str = "−¦⊕⊖⊞⊟∪∨⊔±∓∔∸≏⊎⊻⊽⋎⋓⟇⧺⧻⨈⨢⨣⨤⨥⨦⨧⨨⨩⨪⨫⨬⨭⨮⨹⨺⩁⩂⩅⩊⩌⩏⩐⩒⩔⩖⩗⩛⩝⩡⩢⩣";
pub const PRODUCTS: &str =
    "⌿÷··⋅∘×∩∧⊗⊘⊙⊚⊛⊠⊡⊓∗∙∤⅋≀⊼⋄⋆⋇⋉⋊⋋⋌⋏⋒⟑⦸⦼⦾⦿⧶⧷⨇⨰⨱⨲⨳⨴⨵⨶⨷⨸⨻⨼⨽⩀⩃⩄⩋⩍⩎⩑⩓⩕⩘⩚⩜⩞⩟⩠⫛⊍▷⨝⟕⟖⟗⨟";
pub const POWERS: &str = "↑↓⇵⟰⟱⤈⤉⤊⤋⤒⤓⥉⥌⥍⥏⥑⥔⥕⥘⥙⥜⥝⥠⥡⥣⥥⥮⥯￪￬";
const ASSIGNMENTS: &str = "≔⩴≕";
const PREFIXES: &str = "¬√∛∜";

/// The tokens of `text`, or the byte where they stop to be Julia.
pub fn tokens(text: &str) -> Result<Tokens, usize> {
    let mut reader = Reader {
        text,
        src: text.as_bytes(),
        pos: 0,
        list: Vec::with_capacity(text.len() / 4),
        comments: Vec::new(),
        brackets: Vec::new(),
        texts: Vec::new(),
    };
    while reader.pos < reader.src.len() {
        if reader.token().is_err() {
            return Err(reader.pos.min(text.len()));
        }
    }
    if let Some(&(open, _)) = reader.brackets.last() {
        return Err(reader.list[open].start as usize);
    }
    Ok(Tokens {
        list: reader.list,
        comments: reader.comments,
    })
}

/// A sign that is an operator outside of ASCII.
fn is_operator(ch: char) -> bool {
    !ch.is_ascii()
        && [
            COMPARISONS,
            PRODUCTS,
            SUMS,
            ARROWS,
            POWERS,
            RANGES,
            PREFIXES,
            ASSIGNMENTS,
        ]
        .iter()
        .any(|class| class.contains(ch))
}

/// `₁`, `′` and `ᵀ` make another operator of the one in front.
pub fn is_suffix(ch: char) -> bool {
    matches!(ch, '²' | '³' | '¹' | '′'..='‷' | '⁗' | '⁰'..='ₜ' | 'ʰ'..='ˣ' | 'ᴬ'..='ᵪ' | 'ᶛ'..='ᶿ' | 'ⱼ' | 'ⱽ' | '\u{300}'..='\u{36f}')
}

fn starts_name(ch: char) -> bool {
    ch == '_'
        || ch.is_ascii_alphabetic()
        || !ch.is_ascii()
            && !ch.is_whitespace()
            && !ch.is_control()
            && !is_operator(ch)
            && !matches!(ch, '“' | '”' | '‘' | '’' | '\u{feff}' | '′'..='‷')
}

fn goes_on(ch: char) -> bool {
    ch.is_ascii_digit() || ch == '!' || matches!(ch, '′'..='‷') || starts_name(ch)
}

fn is_reserved(word: &str) -> bool {
    matches!(
        word,
        "baremodule"
            | "begin"
            | "break"
            | "catch"
            | "const"
            | "continue"
            | "do"
            | "else"
            | "elseif"
            | "end"
            | "export"
            | "false"
            | "finally"
            | "for"
            | "function"
            | "global"
            | "if"
            | "import"
            | "in"
            | "isa"
            | "let"
            | "local"
            | "macro"
            | "module"
            | "quote"
            | "return"
            | "struct"
            | "true"
            | "try"
            | "using"
            | "where"
            | "while"
    )
}

impl Reader<'_> {
    fn at(&self, offset: usize) -> u8 {
        self.src.get(self.pos + offset).copied().unwrap_or(0)
    }

    fn char_at(&self, at: usize) -> Option<char> {
        self.text.get(at..).and_then(|rest| rest.chars().next())
    }

    fn ahead(&self, at: usize, sign: &str) -> bool {
        self.src
            .get(at..)
            .is_some_and(|rest| rest.starts_with(sign.as_bytes()))
    }

    fn push(&mut self, kind: Kind, start: usize) {
        let partner = self.list.len() as u32;
        self.list.push(Token {
            kind,
            start: start as u32,
            end: self.pos as u32,
            partner,
        });
    }

    /// The token that ends where the next one starts.
    fn touching(&self) -> Option<Token> {
        let last = self.list.last().copied()?;
        (last.end as usize == self.pos).then_some(last)
    }

    fn text_of(&self, token: Token) -> &str {
        &self.text[token.start as usize..token.end as usize]
    }

    fn token(&mut self) -> Result<(), ()> {
        let start = self.pos;
        match self.at(0) {
            b' ' | b'\t' | b'\r' => self.pos += 1,
            b'\n' => {
                self.pos += 1;
                self.push(Kind::Line, start);
            }
            b'#' if self.at(1) == b'=' => return self.block_comment(start),
            b'#' => {
                while self.pos < self.src.len() && self.at(0) != b'\n' {
                    self.pos += 1;
                }
                let end = start + self.text[start..self.pos].trim_end_matches('\r').len();
                self.comments.push(start..end);
            }
            quote @ (b'"' | b'`') => return self.open_text(quote, start),
            b'\'' => return self.prime(start),
            b'0'..=b'9' => return self.number(start),
            b'.' if self.at(1).is_ascii_digit()
                && self.touching().is_none_or(|last| {
                    matches!(last.kind, Kind::Sign | Kind::Open | Kind::Line)
                }) =>
            {
                return self.number(start);
            }
            b'(' | b'[' | b'{' => {
                self.pos += 1;
                self.brackets.push((self.list.len(), false));
                self.push(Kind::Open, start);
            }
            b')' | b']' | b'}' => return self.close(start),
            _ => {
                let first = self.char_at(start).ok_or(())?;
                if starts_name(first) {
                    self.name();
                    let kind = if is_reserved(&self.text[start..self.pos]) {
                        Kind::Word
                    } else {
                        Kind::Name
                    };
                    self.push(kind, start);
                } else {
                    return self.sign(start, first);
                }
            }
        }
        Ok(())
    }

    /// `#= .. =#`, one inside of another, too.
    fn block_comment(&mut self, start: usize) -> Result<(), ()> {
        self.pos += 2;
        let mut depth = 1;
        while depth > 0 {
            (self.pos < self.src.len()).then_some(()).ok_or(())?;
            if self.ahead(self.pos, "=#") {
                depth -= 1;
                self.pos += 2;
            } else if self.ahead(self.pos, "#=") {
                depth += 1;
                self.pos += 2;
            } else {
                self.pos += 1;
            }
        }
        self.comments.push(start..self.pos);
        Ok(())
    }

    fn name(&mut self) {
        let start = self.pos;
        while let Some(ch) = self.char_at(self.pos) {
            // `a != b` without blanks compares.
            if ch == '!' && self.at(1) == b'=' {
                // The grammar takes `a!` for the name.
                super::beyond_grammar_at(start);
                break;
            }
            if !goes_on(ch) {
                break;
            }
            self.pos += ch.len_utf8();
        }
    }

    fn close(&mut self, start: usize) -> Result<(), ()> {
        let (open, insert) = self.brackets.pop().ok_or(())?;
        let pair = match self.src[self.list[open].start as usize] {
            b'(' => b')',
            b'[' => b']',
            _ => b'}',
        };
        (pair == self.at(0)).then_some(()).ok_or(())?;
        self.pos += 1;
        let here = self.list.len();
        self.list[open].partner = here as u32;
        self.push(Kind::Close, start);
        self.list[here].partner = open as u32;
        if insert { self.content() } else { Ok(()) }
    }

    /// `x'` transposes, `'x'` is a character.
    fn prime(&mut self, start: usize) -> Result<(), ()> {
        let transposes = self.touching().is_some_and(|last| match last.kind {
            Kind::Name | Kind::Number | Kind::Close | Kind::Prime | Kind::End | Kind::Char => true,
            // `x[end]'`, `x[end']`, `:end'`
            Kind::Word => matches!(self.text_of(last), "end" | "begin" | "true" | "false"),
            _ => false,
        });
        self.pos += 1;
        if transposes {
            self.push(Kind::Prime, start);
            return Ok(());
        }
        if self.at(0) == b'\\' {
            self.pos += 1;
            let escaped = self.at(0);
            let (most, radix) = match escaped {
                b'x' => (2, 16),
                b'u' => (4, 16),
                b'U' => (8, 16),
                b'0'..=b'7' => (3, 8),
                _ => (0, 0),
            };
            self.pos += usize::from(radix != 8);
            let mut count = 0;
            while count < most && char::from(self.at(0)).is_digit(radix) {
                self.pos += 1;
                count += 1;
            }
            (most == 0 || count > 0).then_some(()).ok_or(())?;
            // `'\xe2\x88\x80'` spells the bytes of one character.
            while self.ahead(self.pos, "\\x") {
                super::beyond_grammar();
                self.pos += 4;
            }
        } else {
            let ch = self.char_at(self.pos).ok_or(())?;
            if ch == '\'' {
                // `'''`
                super::beyond_grammar();
            }
            self.pos += ch.len_utf8();
            // What combines with a letter is part of the character.
            while self
                .char_at(self.pos)
                .is_some_and(|ch| matches!(ch, '\u{300}'..='\u{36f}' | '\u{fe0f}'))
            {
                super::beyond_grammar();
                self.pos += self.char_at(self.pos).map_or(1, char::len_utf8);
            }
        }
        (self.at(0) == b'\'').then_some(()).ok_or(())?;
        self.pos += 1;
        self.push(Kind::Char, start);
        Ok(())
    }

    /// `1_000`, `0xff`, `.5`, `1.`, `2.5e-3`, `1f0`, `0x1p3`
    fn number(&mut self, start: usize) -> Result<(), ()> {
        let based: Option<fn(u8) -> bool> = match (self.at(0), self.at(1)) {
            (b'0', b'x') => Some(|byte| byte.is_ascii_hexdigit()),
            (b'0', b'o') => Some(|byte| matches!(byte, b'0'..=b'7')),
            (b'0', b'b') => Some(|byte| matches!(byte, b'0' | b'1')),
            _ => None,
        };
        let hexadecimal = self.at(1) == b'x' && based.is_some();
        let is_digit: fn(u8) -> bool = match based {
            Some(is_digit) => {
                self.pos += 2;
                (is_digit(self.at(0)) || hexadecimal && self.at(0) == b'.')
                    .then_some(())
                    .ok_or(())?;
                is_digit
            }
            None => |byte| byte.is_ascii_digit(),
        };
        self.digits(is_digit);
        let pointed = self.at(0) == b'.' && self.at(1) != b'.' && (based.is_none() || hexadecimal);
        if pointed {
            self.pos += 1;
            self.digits(is_digit);
        }
        let exponent = if hexadecimal {
            matches!(self.at(0), b'p' | b'P')
        } else {
            based.is_none() && matches!(self.at(0), b'e' | b'E' | b'f')
        };
        let signed = usize::from(matches!(self.at(1), b'+' | b'-'));
        if exponent && self.at(1 + signed).is_ascii_digit() {
            self.pos += 1 + signed;
            while self.at(0).is_ascii_digit() {
                self.pos += 1;
            }
        } else if pointed && self.src[self.pos - 1] == b'.' {
            // `1.*x` and `2.x` can mean two things; Julia takes neither.
            let next = self.char_at(self.pos).unwrap_or(' ');
            (!starts_name(next) && !"+-*/\\^<>=&|%~!÷×⋅≤≥≠∈".contains(next))
                .then_some(())
                .ok_or(())?;
        }
        (!self.at(0).is_ascii_digit() && self.at(0) != b'_')
            .then_some(())
            .ok_or(())?;
        self.push(Kind::Number, start);
        Ok(())
    }

    fn digits(&mut self, is_digit: fn(u8) -> bool) {
        while is_digit(self.at(0)) || self.at(0) == b'_' && is_digit(self.at(1)) {
            self.pos += 1;
        }
    }

    fn sign(&mut self, start: usize, first: char) -> Result<(), ()> {
        let bytes = &self.src[start..];
        let dot = usize::from(first == '.' && !bytes.starts_with(b".."));
        let operator = |signs: &[&str], at: usize| {
            signs
                .iter()
                .find(|sign| self.ahead(start + at, sign))
                .map(|sign| at + sign.len())
        };
        let mut length = operator(&PLAIN, 0)
            .or_else(|| operator(&DOTTED, dot))
            .or_else(|| operator(&SINGLE, dot));
        if length.is_none()
            && let Some(ch) = self.char_at(start + dot)
            && is_operator(ch)
        {
            let end = dot + ch.len_utf8();
            let assigns = matches!(ch, '÷' | '⊻' | '−')
                && self.ahead(start + end, "=")
                && !self.ahead(start + end, "==");
            length = Some(end + usize::from(assigns));
        }
        let length = match length {
            Some(length) => length,
            None if matches!(first, '.' | ',' | ';' | ':' | '@' | '?' | '$') => 1,
            None => return Err(()),
        };
        self.pos += length;
        let sign = &self.text[start..self.pos];
        let plain = matches!(
            sign,
            "." | ".." | "..." | "," | ";" | ":" | "::" | "@" | "?" | "$" | "->" | "&&" | "||"
        ) || is_assignment(sign);
        if !plain {
            while let Some(ch) = self.char_at(self.pos).filter(|ch| is_suffix(*ch)) {
                super::beyond_grammar();
                self.pos += ch.len_utf8();
            }
        }
        self.push(Kind::Sign, start);
        Ok(())
    }

    /// The opening quote at this place, then its text.
    fn open_text(&mut self, quote: u8, start: usize) -> Result<(), ()> {
        let raw = self.touching().is_some_and(|last| last.kind == Kind::Name);
        let length = if self.at(1) == quote && self.at(2) == quote {
            3
        } else {
            1
        };
        self.pos += length;
        self.texts.push(Open {
            token: self.list.len(),
            quote,
            length,
            raw,
        });
        let kind = if raw || quote == b'`' {
            Kind::Quoted
        } else {
            Kind::Text
        };
        self.push(kind, start);
        self.content()
    }

    /// The text up to its end or the next insert.
    fn content(&mut self) -> Result<(), ()> {
        let (quote, length, raw) = match self.texts.last() {
            Some(open) => (open.quote, open.length, open.raw),
            None => return Err(()),
        };
        while self.pos < self.src.len() {
            let byte = self.at(0);
            if byte == b'\\' {
                if !raw {
                    self.escape(quote)?;
                }
                self.pos += 1;
                self.pos += self.char_at(self.pos).map_or(0, char::len_utf8);
            } else if byte == b'$' && !raw {
                let start = self.pos;
                self.pos += 1;
                self.push(Kind::Insert, start);
                let from = self.pos;
                if self.at(0) == b'(' {
                    self.pos += 1;
                    self.brackets.push((self.list.len(), true));
                    self.push(Kind::Open, from);
                    return Ok(());
                }
                self.char_at(from).filter(|ch| starts_name(*ch)).ok_or(())?;
                self.name();
                self.push(Kind::Name, from);
            } else if byte == quote && (length == 1 || self.at(1) == quote && self.at(2) == quote) {
                return self.end_text(length);
            } else {
                self.pos += 1;
            }
        }
        Err(())
    }

    /// Escapes that a text of its own cannot hold: `"\q"`, `"\x"`.
    fn escape(&self, quote: u8) -> Result<(), ()> {
        let next = self.at(1);
        let valid = match next {
            b'x' | b'u' | b'U' => self.at(2).is_ascii_hexdigit(),
            _ => quote == b'`' || next.is_ascii_digit() || b"abefnrtv\\\"'$`\n\r".contains(&next),
        };
        if next == b'x' && !self.at(3).is_ascii_hexdigit() || next == b'\r' {
            super::beyond_grammar();
        }
        (valid && next != b'8' && next != b'9')
            .then_some(())
            .ok_or(())
    }

    fn end_text(&mut self, length: usize) -> Result<(), ()> {
        let start = self.pos;
        self.pos += length;
        let open = self.texts.pop().ok_or(())?;

        if open.raw && self.char_at(self.pos).is_some_and(goes_on) && self.at(0) != b'!' {
            // The flags of `r"a"i`.
            self.name();
        }
        let here = self.list.len();
        self.list[open.token].partner = here as u32;
        self.push(Kind::End, start);
        self.list[here].partner = open.token as u32;
        Ok(())
    }
}

/// `=`, `+=`, `.=`, `:=` and their like, which end a value as `==` and `<=` do not.
pub fn is_assignment(sign: &str) -> bool {
    let plain = sign.strip_prefix('.').unwrap_or(sign);
    match plain {
        "~" => true,
        "==" | "===" | "!=" | "!==" | "<=" | ">=" => false,
        _ => {
            plain.ends_with('=')
                || !plain.is_ascii() && ASSIGNMENTS.contains(plain) && !plain.is_empty()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Kind, tokens};

    #[test]
    fn quotes_names_and_operators_are_told_apart() {
        use Kind::{
            Char, Close, End, Insert, Line, Name, Number, Open, Prime, Quoted, Sign, Text, Word,
        };
        for (source, expected) in [
            ("a'b'", vec![Name, Prime, Name, Prime]),
            ("[a 'b']", vec![Open, Name, Char, Close]),
            ("x[end]'", vec![Name, Open, Word, Close, Prime]),
            ("\"a $b $(c(\"d\"))\"", {
                vec![
                    Text, Insert, Name, Insert, Open, Name, Open, Text, End, Close, Close, End,
                ]
            }),
            ("raw\"a\\\"$b\" `$c`", {
                vec![Name, Quoted, End, Quoted, Insert, Name, End]
            }),
            ("a!=b!", vec![Name, Sign, Name]),
            ("1.5e-3x .+ .5", vec![Number, Name, Sign, Number]),
            ("1:n\nα ≤ β₁", {
                vec![Number, Sign, Name, Line, Name, Sign, Name]
            }),
            ("a.b.+c...", { vec![Name, Sign, Name, Sign, Name, Sign] }),
            ("'\\'' '\\u00e9'", vec![Char, Char]),
        ] {
            let found: Vec<Kind> = tokens(source).map_or_else(
                |_| Vec::new(),
                |found| found.list.iter().map(|token| token.kind).collect(),
            );
            assert_eq!(found, expected, "{source}");
        }
        for invalid in [
            "\"a", "'ab'", "(a]", "a)", "1.*x", "2.x", "0b2", "\"$\"", "\"\\q\"", "#= #= =#", "{",
        ] {
            assert!(tokens(invalid).is_err(), "{invalid}");
        }
    }
}
