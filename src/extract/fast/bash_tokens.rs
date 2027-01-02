//! Characters, words and expansions of a shell script. What a byte means depends on the command
//! around it (`)` closes a substitution, a pattern or a function head), so the reader of the
//! commands in `bash` asks for one token at a time, and a substitution asks it for commands.

use super::bash::{Case, Getopts, OptionLoop, RawCall, RawDef, Setting, Trap};
use crate::extract::operators::Operators;

pub(super) type Bail<T> = Result<T, ()>;

const MAX_DEPTH: usize = 200;
/// `((` opens arithmetic or two subshells; so many wrong guesses end a damaged file.
const MAX_RETRIES: usize = 512;

/// What a word is made of; only the first part is kept.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Part {
    Text,
    /// `'a'`
    Single,
    /// `"a"`
    Double,
    /// `$a`, `${a}`
    Variable,
    /// `$'a'`, `$"a"`, a substitution or arithmetic.
    Computed,
}

/// How a word treats its brackets.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Mode {
    Plain,
    Argument,
    /// `@(a|b)*`
    Pattern,
    /// `^(a|b c)+$` behind `=~`
    Regex,
}

#[derive(Clone, Copy)]
pub(super) struct Word {
    pub(super) start: usize,
    pub(super) end: usize,
    pub(super) parts: usize,
    pub(super) first: Part,
}

struct Heredoc {
    delimiter: Vec<u8>,
    quoted: bool,
    strips_tabs: bool,
}

/// A read of a variable. `at` is where its expansion starts.
pub(super) struct Read {
    pub(super) start: u32,
    pub(super) end: u32,
    pub(super) at: u32,
    pub(super) owner: Option<u32>,
    /// `$a` or `${a}`; a name in arithmetic or with a subscript is no read of the environment.
    pub(super) expansion: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Around {
    Function,
    /// A subshell or substitution.
    Shell,
    /// Runs only sometimes: a branch or loop.
    Branch,
    Command,
}

/// What stands around a command, from the inside out.
pub(super) struct Frame {
    pub(super) around: Around,
    pub(super) outer: Option<u32>,
    /// The end of a subshell, or of a command in a pipeline.
    pub(super) end: Option<u32>,
    /// It stands behind `&&` or `||`.
    pub(super) conditional: bool,
    /// The end of the statement when `&` follows it.
    pub(super) background: Option<u32>,
}

/// What the reader knows about the place it stands at. A copy taken in front of a construct
/// restores all of it.
#[derive(Clone, Copy)]
pub(super) struct Place {
    pub(super) limit: usize,
    pub(super) depth: usize,
    /// Backticks around this place.
    ticks: u8,
    /// The innermost backticks stand in double quotes, where `\"` is a quote.
    quoted_ticks: bool,
    /// Text of a here document: quotes mean nothing.
    heredoc: bool,
    in_substitution: bool,
    /// A subscript: `[limit]` may be the key of a map, so its bare names say nothing.
    keys: bool,
    /// In a subshell or substitution.
    pub(super) nested: bool,
    pub(super) owner: Option<u32>,
    pub(super) frame: Option<u32>,
    /// The loop whose condition stands here.
    pub(super) condition: Option<u32>,
    /// The `getopts` loop whose `case` is looked for here.
    pub(super) cases: Option<u32>,
}

#[derive(Default)]
pub(super) struct Log<'a> {
    pub(super) defs: Vec<RawDef<'a>>,
    pub(super) calls: Vec<RawCall>,
    pub(super) reads: Vec<Read>,
    pub(super) comments: Vec<(u32, u32)>,
    pub(super) frames: Vec<Frame>,
    /// Names whose reads are no reads of the environment.
    pub(super) assigned: Vec<&'a str>,
    /// Names that `read`, arithmetic and the like set.
    pub(super) written: Vec<&'a str>,
    pub(super) settings: Vec<Setting<'a>>,
    pub(super) traps: Vec<Trap<'a>>,
    pub(super) getopts: Vec<Getopts<'a>>,
    pub(super) cases: Vec<Case<'a>>,
    pub(super) loops: Vec<OptionLoop<'a>>,
}

impl Log<'_> {
    fn sizes(&self) -> [usize; 12] {
        [
            self.defs.len(),
            self.calls.len(),
            self.reads.len(),
            self.comments.len(),
            self.frames.len(),
            self.assigned.len(),
            self.written.len(),
            self.settings.len(),
            self.traps.len(),
            self.getopts.len(),
            self.cases.len(),
            self.loops.len(),
        ]
    }

    fn truncate(&mut self, sizes: [usize; 12]) {
        let [
            defs,
            calls,
            reads,
            comments,
            frames,
            assigned,
            written,
            settings,
            traps,
            getopts,
            cases,
            loops,
        ] = sizes;
        self.defs.truncate(defs);
        self.calls.truncate(calls);
        self.reads.truncate(reads);
        self.comments.truncate(comments);
        self.frames.truncate(frames);
        self.assigned.truncate(assigned);
        self.written.truncate(written);
        self.settings.truncate(settings);
        self.traps.truncate(traps);
        self.getopts.truncate(getopts);
        self.cases.truncate(cases);
        self.loops.truncate(loops);
    }
}

pub(super) struct Mark {
    pos: usize,
    last: usize,
    place: Place,
    pending: usize,
    sizes: [usize; 12],
}

pub(super) struct Shell<'a> {
    pub(super) text: &'a str,
    src: &'a [u8],
    pub(super) pos: usize,
    /// The end of the last token.
    pub(super) last: usize,
    pub(super) place: Place,
    /// Here documents whose text starts behind the line.
    pending: Vec<Heredoc>,
    retries: usize,
    pub(super) zsh: bool,
    /// `sh` and `dash`: a `'` in `"${a:-it's}"` is text.
    posix: bool,
    /// `!(a)` is a pattern.
    pub(super) extglob: bool,
    pub(super) log: Log<'a>,
}

fn starts_name(byte: Option<u8>) -> bool {
    byte.is_some_and(|byte| byte.is_ascii_alphabetic() || byte == b'_')
}

fn in_name(byte: Option<u8>) -> bool {
    byte.is_some_and(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

fn is_digit(byte: Option<u8>) -> bool {
    byte.is_some_and(|byte| byte.is_ascii_digit())
}

/// `@`, `*`, `#`, `?`, `-`, `$`, `!`
fn is_special(byte: Option<u8>) -> bool {
    byte.is_some_and(|byte| b"@*#?-$!".contains(&byte))
}

impl<'a> Shell<'a> {
    pub(super) fn new(text: &'a str, zsh: bool) -> Self {
        let first = text.lines().next().unwrap_or_default();
        let hashbang = first.starts_with("#!");
        Shell {
            text,
            src: text.as_bytes(),
            pos: 0,
            last: 0,
            place: Place {
                limit: text.len(),
                depth: 0,
                ticks: 0,
                quoted_ticks: false,
                heredoc: false,
                in_substitution: false,
                keys: false,
                nested: false,
                owner: None,
                frame: None,
                condition: None,
                cases: None,
            },
            pending: Vec::new(),
            retries: 0,
            zsh,
            posix: hashbang
                && !["bash", "zsh", "ksh", "bats"]
                    .iter()
                    .any(|shell| first.contains(shell)),
            extglob: zsh || memchr::memmem::find(text.as_bytes(), b"extglob").is_some(),
            log: Log::default(),
        }
    }

    // ---- characters ----

    pub(super) fn at(&self, offset: usize) -> Option<u8> {
        let at = self.pos + offset;
        (at < self.place.limit).then(|| self.src[at])
    }

    pub(super) fn is(&self, sign: &str) -> bool {
        self.src[self.pos.min(self.place.limit)..self.place.limit].starts_with(sign.as_bytes())
    }

    pub(super) fn eat(&mut self, sign: &str) -> bool {
        let found = self.is(sign);
        if found {
            self.pos += sign.len();
            self.last = self.pos;
        }
        found
    }

    pub(super) fn expect(&mut self, sign: &str) -> Bail<()> {
        self.eat(sign).then_some(()).ok_or(())
    }

    /// Steps over a backslash and what it escapes.
    fn escaped(&mut self) -> Bail<()> {
        self.pos += 1;
        let next = self
            .text
            .get(self.pos..)
            .and_then(|rest| rest.chars().next());
        self.pos += next.map_or(0, char::len_utf8);
        (self.pos <= self.place.limit).then_some(()).ok_or(())
    }

    /// `\r` in front of a line end is part of it.
    fn at_return(&self) -> bool {
        self.at(0) == Some(b'\r') && matches!(self.at(1), None | Some(b'\n'))
    }

    /// Nothing, a line end or `;`.
    pub(super) fn at_stop(&self) -> bool {
        matches!(self.at(0), None | Some(b'\n' | b';'))
    }

    pub(super) fn mark(&self) -> Mark {
        Mark {
            pos: self.pos,
            last: self.last,
            place: self.place,
            pending: self.pending.len(),
            sizes: self.log.sizes(),
        }
    }

    pub(super) fn back(&mut self, mark: &Mark) {
        self.pos = mark.pos;
        self.last = mark.last;
        self.place = mark.place;
        self.pending.truncate(mark.pending);
        self.log.truncate(mark.sizes);
    }

    /// Reads arithmetic, or steps back when the brackets turn out to be subshells.
    pub(super) fn try_arithmetic(&mut self, open: usize) -> Bail<bool> {
        let mark = self.mark();
        self.pos += open;
        self.place.keys = false;
        // Outside of the brackets no here document opens, so none is lost.
        let pending = std::mem::take(&mut self.pending);
        let result = self.arithmetic("))");
        self.pending = pending;
        if result.is_ok() {
            self.place.keys = mark.place.keys;
            return Ok(true);
        }
        self.retries += 1;
        if self.retries > MAX_RETRIES {
            return Err(());
        }
        self.back(&mark);
        Ok(false)
    }

    pub(super) fn deeper<T>(&mut self, read: impl FnOnce(&mut Self) -> Bail<T>) -> Bail<T> {
        self.place.depth += 1;
        if self.place.depth > MAX_DEPTH {
            return Err(());
        }
        let result = read(self);
        self.place.depth -= 1;
        result
    }

    // ---- between the words ----

    pub(super) fn blank(&mut self) {
        loop {
            match self.at(0) {
                Some(b' ' | b'\t') => self.pos += 1,
                Some(b'\r') if self.at_return() => self.pos += 1,
                Some(b'\\') if self.at(1) == Some(b'\n') => self.pos += 2,
                Some(b'\\') if self.at(1) == Some(b'\r') && self.at(2) == Some(b'\n') => {
                    self.pos += 3;
                }
                _ => break,
            }
        }
        if self.at(0) == Some(b'#') {
            let start = self.pos;
            self.pos = memchr::memchr(b'\n', &self.src[start..self.place.limit])
                .map_or(self.place.limit, |length| start + length);
            self.log.comments.push((start as u32, self.pos as u32));
        }
    }

    pub(super) fn linebreak(&mut self) -> Bail<()> {
        loop {
            self.blank();
            if self.at(0) != Some(b'\n') {
                return Ok(());
            }
            let before = self.src[..self.pos].trim_ascii_end();
            if !self.pending.is_empty() && matches!(before.last(), Some(b'|' | b'&')) {
                // `cat <<E |` goes on behind the text.
                super::beyond_grammar();
            }
            self.pos += 1;
            for document in std::mem::take(&mut self.pending) {
                self.heredoc(&document)?;
            }
        }
    }

    /// The word at this place when it is written without quotes and expansions.
    pub(super) fn peek(&self) -> &'a str {
        let rest = &self.src[self.pos.min(self.place.limit)..self.place.limit];
        for (length, &byte) in rest.iter().enumerate() {
            let ends = match byte {
                b' ' | b'\t' | b'\n' | b';' | b'&' | b'|' | b'(' | b')' | b'<' | b'>' => true,
                b'\r' => matches!(rest.get(length + 1), None | Some(b'\n')),
                b'\\' if matches!(rest.get(length + 1), Some(b'\n' | b'\r')) => true,
                b'\'' | b'"' | b'`' | b'$' | b'\\' => return "",
                _ => false,
            };
            if ends {
                return &self.text[self.pos..self.pos + length];
            }
        }
        self.text
            .get(self.pos..self.place.limit)
            .unwrap_or_default()
    }

    pub(super) fn eat_word(&mut self, word: &str) -> bool {
        self.peek() == word && self.eat(word)
    }

    /// The word of the grammar that has to come next, also on a later line.
    pub(super) fn expect_word(&mut self, word: &str) -> Bail<()> {
        self.linebreak()?;
        self.eat_word(word).then_some(()).ok_or(())
    }

    // ---- here documents ----

    /// Notes the here document that `<<` opens. Nothing in its delimiter is replaced.
    pub(super) fn opens_heredoc(&mut self, strips_tabs: bool) -> Bail<()> {
        let mark = self.mark();
        let word = self.needed(Mode::Plain)?;
        self.back(&mark);
        self.pos = word.end;
        self.last = word.end;
        let raw = &self.src[word.start..word.end];
        let plain = raw
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'\'' | b'"'));
        if !plain || !matches!(self.at(0), None | Some(b' ' | b'\t' | b'\n')) {
            // `<<E;` and `<<a-b`: the grammar looks for another end.
            super::beyond_grammar();
        }
        let mut delimiter = Vec::with_capacity(raw.len());
        let mut quote = None;
        let mut quoted = false;
        let mut at = 0;
        while let Some(&byte) = raw.get(at) {
            let escapes = byte == b'\\'
                && match quote {
                    None => true,
                    Some(b'"') => {
                        matches!(raw.get(at + 1), Some(b'"' | b'\\' | b'$' | b'`'))
                    }
                    _ => false,
                };
            if escapes {
                quoted = true;
                at += 1;
                delimiter.extend(raw.get(at));
            } else if quote == Some(byte) {
                quote = None;
            } else if quote.is_none() && matches!(byte, b'"' | b'\'') {
                quoted = true;
                quote = Some(byte);
            } else {
                delimiter.push(byte);
            }
            at += 1;
        }
        self.pending.push(Heredoc {
            delimiter,
            quoted,
            strips_tabs,
        });
        Ok(())
    }

    /// The text up to the line of the delimiter; its expansions run.
    fn heredoc(&mut self, document: &Heredoc) -> Bail<()> {
        let delimiter = document.delimiter.as_slice();
        let limit = self.place.limit;
        let mut line = self.pos;
        // A `\` at the end of a line glues the next one to it.
        let mut glued = false;
        let (end, behind) = loop {
            if line >= limit {
                // The shell takes the rest of the file and warns.
                super::beyond_grammar();
                break (limit, limit);
            }
            let line_end =
                memchr::memchr(b'\n', &self.src[line..limit]).map_or(limit, |length| line + length);
            let next = (line_end + 1).min(limit);
            let mut written = &self.src[line..line_end];
            if !delimiter.ends_with(b"\r") {
                written = written.strip_suffix(b"\r").unwrap_or(written);
            }
            let mut tabs = 0;
            if document.strips_tabs {
                tabs = written.iter().take_while(|&&byte| byte == b'\t').count();
                written = &written[tabs..];
            }
            if !glued && let Some(rest) = written.strip_prefix(delimiter) {
                if rest.is_empty() {
                    break (line, next);
                }
                // `EOF)` closes the substitution around it as well.
                if self.place.in_substitution && rest.trim_ascii_start().starts_with(b")") {
                    break (line, line + tabs + delimiter.len());
                }
            }
            let slashes = written
                .iter()
                .rev()
                .take_while(|&&byte| byte == b'\\')
                .count();
            glued = !document.quoted && slashes % 2 == 1;
            line = next;
        };
        if !document.quoted {
            let place = self.place;
            self.place.limit = end;
            self.place.heredoc = true;
            while let Some(step) =
                memchr::memchr3(b'\\', b'$', b'`', &self.src[self.pos.min(end)..end])
            {
                let line = self.src[self.pos..self.pos + step].rsplit(|&byte| byte == b'\n');
                if step > 0 && line.take(1).all(|line| line.trim_ascii().is_empty()) {
                    // `  $rows` at the start of a line is lost for the grammar.
                    super::beyond_grammar();
                }
                self.pos += step;
                match self.src[self.pos] {
                    b'\\' => self.escaped()?,
                    b'`' => {
                        super::beyond_grammar();
                        self.backticks(true)?;
                    }
                    _ => {
                        if self.at(1) == Some(b'_') || self.is("$((") {
                            super::beyond_grammar();
                        }
                        self.dollar(true)?;
                    }
                }
            }
            self.place = place;
        }
        self.pos = behind;
        Ok(())
    }

    // ---- words ----

    /// A word that has to stand here.
    pub(super) fn needed(&mut self, mode: Mode) -> Bail<Word> {
        let word = self.word(mode)?;
        (word.end > word.start).then_some(word).ok_or(())
    }

    /// The length of `<1-5>` or `<->` of zsh, which stands for a number.
    fn number_range(&self) -> usize {
        if !self.zsh || self.at(0) != Some(b'<') {
            return 0;
        }
        let digits = |from: usize| (from..).take_while(|&at| is_digit(self.at(at))).count();
        let dash = 1 + digits(1);
        let end = dash + 1 + digits(dash + 1);
        if self.at(dash) == Some(b'-') && self.at(end) == Some(b'>') {
            end + 1
        } else {
            0
        }
    }

    /// The word at this place, which may be empty.
    pub(super) fn word(&mut self, mode: Mode) -> Bail<Word> {
        let start = self.pos;
        let mut parts = 0;
        let mut first = Part::Text;
        let mut in_text = false;
        while let Some(byte) = self.at(0) {
            let part = match byte {
                b' ' | b'\t' | b'\n' => break,
                b'\r' if self.at_return() => break,
                b'<' | b'>' if self.at(1) == Some(b'(') => {
                    self.pos += 1;
                    self.substitution(true)?;
                    Part::Computed
                }
                b'=' if self.zsh && self.pos == start && self.at(1) == Some(b'(') => {
                    self.pos += 1;
                    self.substitution(true)?;
                    Part::Computed
                }
                b'(' => {
                    let before = (self.pos > start).then(|| self.src[self.pos - 1]);
                    let groups = mode == Mode::Regex
                        || in_text && before.is_some_and(|sign| b"?*+@!".contains(&sign))
                        || self.zsh
                            && self.at(1) != Some(b')')
                            && (before.is_some() || mode != Mode::Plain);
                    if !groups {
                        break;
                    }
                    self.group()?;
                    Part::Text
                }
                b'|' if mode == Mode::Regex => {
                    self.pos += 1;
                    Part::Text
                }
                b'<' if self.number_range() > 0 => {
                    self.pos += self.number_range();
                    Part::Text
                }
                b';' | b'&' | b'|' | b')' | b'<' | b'>' => break,
                b'\\' if self.opens_inner_backticks() => {
                    self.backticks(false)?;
                    Part::Computed
                }
                b'\\' if self.at(1) == Some(b'\n') => {
                    self.pos += 2;
                    continue;
                }
                b'\\' if self.place.quoted_ticks && self.at(1) == Some(b'"') => {
                    super::beyond_grammar();
                    self.double_quoted(true)?;
                    Part::Double
                }
                b'\\' => {
                    self.escaped()?;
                    Part::Text
                }
                b'\'' => {
                    self.single_quoted()?;
                    Part::Single
                }
                b'"' => {
                    self.double_quoted(false)?;
                    Part::Double
                }
                b'`' => {
                    self.backticks(false)?;
                    Part::Computed
                }
                b'$' => self.dollar(false)?,
                _ => {
                    self.pos += 1;
                    Part::Text
                }
            };
            if part == Part::Text && in_text {
                continue;
            }
            in_text = part == Part::Text;
            if parts == 0 {
                first = part;
            }
            parts += 1;
        }
        self.last = self.pos;
        Ok(Word {
            start,
            end: self.pos,
            parts,
            first,
        })
    }

    pub(super) fn written(&self, word: Word) -> &'a str {
        &self.text[word.start..word.end]
    }

    /// The value of a word that is one plain or quoted text.
    pub(super) fn literal(&self, word: Word) -> Option<&'a str> {
        if word.parts != 1 {
            return None;
        }
        let text = self.written(word);
        match word.first {
            Part::Text => (!text.contains(['\\', '{', '}', '[', ']'])).then_some(text),
            Part::Single => text.strip_prefix('\'')?.strip_suffix('\''),
            Part::Double => text
                .strip_prefix('"')?
                .strip_suffix('"')
                .filter(|value| !value.contains(['$', '`', '\\'])),
            _ => None,
        }
    }

    /// `(a|b)` in a pattern.
    pub(super) fn group(&mut self) -> Bail<()> {
        self.pos += 1;
        let mut depth = 1_usize;
        while depth > 0 {
            match self.at(0).ok_or(())? {
                b'\\' => self.escaped()?,
                b'\'' => self.single_quoted()?,
                b'"' => self.double_quoted(false)?,
                b'`' => self.backticks(false)?,
                b'$' => {
                    self.dollar(false)?;
                }
                byte => {
                    depth += usize::from(byte == b'(');
                    depth -= usize::from(byte == b')');
                    self.pos += 1;
                }
            }
        }
        Ok(())
    }

    fn single_quoted(&mut self) -> Bail<()> {
        let start = self.pos + 1;
        let length =
            memchr::memchr(b'\'', self.src.get(start..self.place.limit).ok_or(())?).ok_or(())?;
        self.pos = start + length + 1;
        Ok(())
    }

    /// `"a $b"`; in backticks within quotes also `\"a\"`.
    fn double_quoted(&mut self, escaped: bool) -> Bail<()> {
        self.pos += 1 + usize::from(escaped);
        loop {
            match self.at(0).ok_or(())? {
                b'"' if !escaped => {
                    self.pos += 1;
                    return Ok(());
                }
                b'\\' if escaped && self.at(1) == Some(b'"') => {
                    self.pos += 2;
                    return Ok(());
                }
                b'\\' if self.opens_inner_backticks() => self.backticks(true)?,
                b'\\' => self.escaped()?,
                b'$' => {
                    self.dollar(true)?;
                }
                b'`' => self.backticks(true)?,
                _ => self.pos += 1,
            }
        }
    }

    // ---- substitutions ----

    fn slashes(&self) -> usize {
        self.src[self.pos..self.place.limit]
            .iter()
            .take_while(|&&byte| byte == b'\\')
            .count()
    }

    /// Backslashes in front of the backticks at this depth: none, one, three.
    fn backtick_slashes(&self) -> usize {
        match self.place.ticks {
            0 => 0,
            1 => 1,
            _ => 3,
        }
    }

    fn opens_inner_backticks(&self) -> bool {
        self.place.ticks > 0 && {
            let slashes = self.slashes();
            slashes == self.backtick_slashes() && self.at(slashes) == Some(b'`')
        }
    }

    /// The commands between backticks. Their end is the next backtick of the same depth, whatever
    /// quotes stand between.
    fn backticks(&mut self, quoted: bool) -> Bail<()> {
        let slashes = self.backtick_slashes();
        if self.place.ticks > 2 || self.slashes() != slashes {
            return Err(());
        }
        if slashes > 0 {
            super::beyond_grammar();
        }
        let start = self.pos + slashes + 1;
        let close = memchr::memchr_iter(b'`', self.src.get(start..self.place.limit).ok_or(())?)
            .map(|length| start + length)
            .find(|&tick| {
                let before = self.src[start..tick]
                    .iter()
                    .rev()
                    .take_while(|&&byte| byte == b'\\')
                    .count();
                if slashes == 0 {
                    before.is_multiple_of(2)
                } else {
                    before == slashes
                }
            })
            .ok_or(())?;
        let end = close - slashes;
        self.pos = start;
        let frame = self.inside(|shell| {
            shell.place.limit = end;
            shell.place.ticks += 1;
            shell.place.quoted_ticks = quoted;
            shell.place.in_substitution = false;
            shell.statements(true)?;
            shell.linebreak()?;
            (shell.pos >= end).then_some(()).ok_or(())
        })?;
        self.pos = close + 1;
        self.last = self.pos;
        self.log.frames[frame].end = Some(self.pos as u32);
        Ok(())
    }

    /// Reads commands of a shell of their own and returns its frame.
    fn inside(&mut self, read: impl FnOnce(&mut Self) -> Bail<()>) -> Bail<usize> {
        let place = self.place;
        let pending = std::mem::take(&mut self.pending);
        let frame = self.enter(Around::Shell);
        self.place.quoted_ticks = false;
        self.place.heredoc = false;
        self.place.keys = false;
        self.place.nested = true;
        self.place.condition = None;
        self.deeper(read)?;
        self.place = place;
        // `$(cat <<EOF)` takes its text from the lines behind it.
        let opened = std::mem::replace(&mut self.pending, pending);
        self.pending.extend(opened);
        Ok(frame)
    }

    /// `( commands )` at the bracket.
    pub(super) fn substitution(&mut self, may_be_empty: bool) -> Bail<()> {
        self.pos += 1;
        let frame = self.inside(|shell| {
            shell.place.in_substitution = true;
            shell.statements(may_be_empty)?;
            shell.linebreak()?;
            shell.expect(")")
        })?;
        self.log.frames[frame].end = Some(self.pos as u32);
        Ok(())
    }

    pub(super) fn enter(&mut self, around: Around) -> usize {
        let index = self.log.frames.len();
        self.log.frames.push(Frame {
            around,
            outer: self.place.frame,
            end: None,
            conditional: false,
            background: None,
        });
        self.place.frame = Some(index as u32);
        index
    }

    /// The expansion at `$`.
    fn dollar(&mut self, quoted: bool) -> Bail<Part> {
        let start = self.pos;
        match self.at(1) {
            Some(b'(') => {
                if self.at(2) != Some(b'(') || !self.try_arithmetic(3)? {
                    self.pos += 1;
                    self.substitution(true)?;
                }
                Ok(Part::Computed)
            }
            Some(b'{') => {
                self.braced(quoted)?;
                Ok(Part::Variable)
            }
            Some(b'[') => {
                self.pos += 2;
                self.arithmetic("]")?;
                Ok(Part::Computed)
            }
            Some(b'\'') if !quoted => {
                self.pos += 2;
                loop {
                    match self.at(0).ok_or(())? {
                        b'\'' => break,
                        b'\\' => self.escaped()?,
                        _ => self.pos += 1,
                    }
                }
                self.pos += 1;
                Ok(Part::Computed)
            }
            Some(b'"') if !quoted => {
                self.pos += 1;
                self.double_quoted(false)?;
                Ok(Part::Computed)
            }
            next if starts_name(next) => {
                self.pos += 1;
                self.name();
                self.read_name(start + 1, self.pos, start, true);
                Ok(Part::Variable)
            }
            next if is_digit(next) || is_special(next) => {
                self.pos += 2;
                Ok(Part::Variable)
            }
            // `$` alone on its line is a word; to the grammar the next line goes on with it.
            Some(b'\n') if !quoted => {
                super::beyond_grammar();
                self.pos += 1;
                Ok(Part::Text)
            }
            _ => {
                self.pos += 1;
                Ok(Part::Text)
            }
        }
    }

    pub(super) fn name(&mut self) {
        while in_name(self.at(0)) {
            self.pos += 1;
        }
    }

    pub(super) fn read_name(&mut self, start: usize, end: usize, at: usize, expansion: bool) {
        self.log.reads.push(Read {
            start: start as u32,
            end: end as u32,
            at: at as u32,
            owner: self.place.owner,
            expansion,
        });
    }

    /// `${a}`, `${a:-b}`, `${#a[@]}`, `${ commands; }`
    fn braced(&mut self, quoted: bool) -> Bail<()> {
        let open = self.pos;
        self.pos += 2;
        if matches!(self.at(0), Some(b' ' | b'\t' | b'\n' | b'|')) {
            super::beyond_grammar();
            self.pos += usize::from(self.at(0) == Some(b'|'));
            let place = self.place;
            self.place.quoted_ticks = false;
            self.place.heredoc = false;
            self.place.nested = true;
            self.deeper(|shell| shell.statements(true))?;
            self.linebreak()?;
            self.place = place;
            return self.expect("}");
        }
        if self.zsh && self.at(0) == Some(b'(') {
            self.group()?;
        }
        let next = self.at(1);
        let sign = self.at(0).filter(|sign| {
            matches!(sign, b'!' | b'#')
                && (in_name(next)
                    || matches!(next, Some(b'@' | b'*'))
                    || is_special(next) && self.at(2) == Some(b'}'))
        });
        self.pos += usize::from(sign.is_some());
        let start = self.pos;
        let mut named = starts_name(self.at(0));
        if named {
            self.name();
        } else if is_digit(self.at(0)) {
            while is_digit(self.at(0)) {
                self.pos += 1;
            }
        } else if self.zsh
            && (self.at(0) == Some(b'"')
                || self.at(0) == Some(b'$') && matches!(self.at(1), Some(b'{' | b'(')))
        {
            // `${${rows% }##* }` of zsh changes a value twice.
            super::beyond_grammar();
            if self.at(0) == Some(b'$') {
                self.dollar(quoted)?;
            } else {
                self.double_quoted(false)?;
            }
        } else if is_special(self.at(0)) {
            self.pos += 1;
        } else {
            // `${=rows}` is wrong when it runs, and the grammar reads `rows`.
            super::beyond_grammar();
        }
        let end = self.pos;
        if self.at(0) == Some(b'[') && end > start {
            if named {
                self.read_name(start, end, open, false);
            }
            named = false;
            self.subscript()?;
        }
        let operator = self.at(0);
        // `${!a*}` lists names and reads none.
        let lists =
            sign == Some(b'!') && matches!(operator, Some(b'*' | b'@')) && self.at(1) == Some(b'}');
        if named && lists {
            super::beyond_grammar();
        } else if named {
            self.read_name(start, end, open, true);
        }
        if operator == Some(b':')
            && !matches!(self.at(1), Some(b'-' | b'=' | b'?' | b'+'))
            && !self.zsh
        {
            self.pos += 1;
            if starts_name(self.at(0)) || starts_name(self.at(1)) {
                super::beyond_grammar();
            }
            self.arithmetic("}")?;
            return Ok(());
        }
        let quotes_are_text = self.place.heredoc
            || quoted && self.posix && matches!(operator, Some(b':' | b'-' | b'=' | b'?' | b'+'));
        let pattern = matches!(operator, Some(b'#' | b'%' | b'/' | b'^' | b','));
        let mut hidden = pattern;
        let body = self.pos + 1;
        loop {
            let byte = self.at(0).ok_or(())?;
            // The grammar reads a pattern as one leaf, unless it is a single text in quotes.
            if hidden
                && (matches!(byte, b'$' | b'`')
                    || byte == b'"' && Some(self.src[self.pos - 1]) != operator)
            {
                super::beyond_grammar();
            }
            match byte {
                b'}' => {
                    self.pos += 1;
                    return Ok(());
                }
                b'\\' if self.opens_inner_backticks() => self.backticks(quoted)?,
                b'\\' => self.escaped()?,
                b'\'' if !quotes_are_text => self.single_quoted()?,
                b'"' if !self.place.heredoc => self.double_quoted(false)?,
                b'$' => {
                    self.dollar(quoted)?;
                }
                b'`' => self.backticks(quoted)?,
                _ => {
                    hidden &= !(operator == Some(b'/') && byte == b'/' && self.pos > body);
                    self.pos += 1;
                }
            }
        }
    }

    /// `[1]`, `[key]`, `[$a + 1]`
    pub(super) fn subscript(&mut self) -> Bail<()> {
        let keys = std::mem::replace(&mut self.place.keys, true);
        self.pos += 1;
        self.arithmetic("]")?;
        self.place.keys = keys;
        Ok(())
    }

    /// An arithmetic text up to its end. Only the names, texts and expansions in it matter; returns
    /// how many `;` stand outside of its brackets.
    pub(super) fn arithmetic(&mut self, close: &str) -> Bail<usize> {
        let ending = close.as_bytes()[0];
        let mut open: Vec<u8> = Vec::new();
        let mut separators = 0;
        // `++a` changes `a`.
        let mut steps = false;
        loop {
            let byte = self.at(0).ok_or(())?;
            if open.is_empty() && byte == ending {
                self.expect(close)?;
                return Ok(separators);
            }
            let stepped = std::mem::take(&mut steps);
            match byte {
                b'\\' => self.escaped()?,
                b'\'' => self.single_quoted()?,
                b'"' => self.double_quoted(false)?,
                b'$' => {
                    self.dollar(true)?;
                }
                b'`' => self.backticks(true)?,
                b'(' | b'[' | b'{' => {
                    open.push(match byte {
                        b'(' => b')',
                        b'[' => b']',
                        _ => b'}',
                    });
                    self.pos += 1;
                }
                b')' | b']' | b'}' => {
                    if open.last() == Some(&byte) {
                        open.pop();
                    } else if byte == b')' || byte == ending {
                        return Err(());
                    }
                    self.pos += 1;
                }
                b'0'..=b'9' => {
                    while in_name(self.at(0)) || matches!(self.at(0), Some(b'#' | b'@')) {
                        self.pos += 1;
                    }
                }
                _ if starts_name(Some(byte)) => {
                    let start = self.pos;
                    self.name();
                    if self.place.keys {
                        continue;
                    }
                    self.read_name(start, self.pos, start, false);
                    if stepped || self.sets_here() {
                        self.log.written.push(&self.text[start..self.pos]);
                    }
                }
                b'+' | b'-' if self.at(1) == Some(byte) => {
                    self.pos += 2;
                    steps = true;
                }
                _ => {
                    separators += usize::from(byte == b';' && open.is_empty());
                    self.pos += 1;
                }
            }
        }
    }

    /// Whether `=`, `+=` or `++` follows a name in arithmetic.
    fn sets_here(&self) -> bool {
        let rest = self.src[self.pos..self.place.limit].trim_ascii_start();
        if rest.starts_with(b"++") || rest.starts_with(b"--") {
            return true;
        }
        let signs = rest
            .iter()
            .take(3)
            .take_while(|sign| b"+-*/%<>&^|".contains(sign))
            .count();
        let compares = signs == 1 && matches!(rest[0], b'<' | b'>');
        !compares && rest.get(signs) == Some(&b'=') && rest.get(signs + 1) != Some(&b'=')
    }

    // ---- redirections ----

    /// `2` in `2>a`, `{fd}` in `{fd}>a`: the length of what names the descriptor.
    fn descriptor(&self) -> usize {
        let mut length = 0;
        if self.at(0) == Some(b'{') {
            length = 1;
            while in_name(self.at(length)) {
                length += 1;
            }
            if length == 1 || self.at(length) != Some(b'}') {
                return 0;
            }
            length += 1;
        } else {
            while is_digit(self.at(length)) {
                length += 1;
            }
        }
        if matches!(self.at(length), Some(b'<' | b'>')) {
            length
        } else {
            0
        }
    }

    /// Reads one redirection when it stands here. `Some(true)` is a here document.
    pub(super) fn redirection(&mut self) -> Bail<Option<bool>> {
        static SIGNS: Operators = Operators::new(&[
            "&>>", "&>", "<<<", "<<-", "<<", "<>", "<&", ">>", ">|", ">&", "<", ">",
        ]);
        if !matches!(self.at(0), Some(b'<' | b'>' | b'&' | b'{' | b'0'..=b'9')) {
            return Ok(None);
        }
        if self.number_range() > 0 {
            return Ok(None);
        }
        let start = self.pos;
        let length = self.descriptor();
        self.pos += length;
        let rest = &self.src[self.pos.min(self.place.limit)..self.place.limit];
        let Some(sign) = SIGNS
            .first(rest)
            .filter(|sign| length == 0 || !sign.starts_with('&'))
        else {
            self.pos = start;
            return Ok(None);
        };
        // `<(a)` is a word.
        if length == 0 && matches!(sign, "<" | ">") && self.at(1) == Some(b'(') {
            return Ok(None);
        }
        self.pos += sign.len();
        if self.zsh && sign.starts_with('>') && matches!(self.at(0), Some(b'!' | b'|')) {
            self.pos += 1;
        }
        self.blank();
        if self.descriptor() > 0 {
            return Err(());
        }
        if matches!(sign, "<<" | "<<-") {
            self.opens_heredoc(sign == "<<-")?;
            return Ok(Some(true));
        }
        if sign == "<<<" && self.place.in_substitution {
            // `[ "$(wc <<<"$a")" -eq 1 ]`: the grammar can lose commands further down.
            super::beyond_grammar();
        }
        self.needed(Mode::Argument)?;
        Ok(Some(false))
    }
}
