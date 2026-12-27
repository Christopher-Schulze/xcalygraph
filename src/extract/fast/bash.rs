//! Shell reader: recursive descent over the words of `bash_tokens`, with the facts of the
//! tree-sitter engine (`queries/bash.scm` and `lang::bash::post_parse`), or `None` for the engine.
//! It reads sh, bash up to 5.3, ksh and what zsh scripts commonly use beyond them. The grammar
//! knows few function bodies, no `coproc` and no nested backticks, and reads patterns as one leaf.
//! The differential oracle in this file proves parity.

use super::bash_tokens::{Around, Bail, Mode, Part, Shell, Word};
use crate::domain::facts::{
    self, BashSite, Coverage, EnvAccess, EnvRead, Facts, NO_ARITY, Ref, RefKind, SymKind, Symbol,
};
use crate::domain::hash::FastSet;
use crate::extract::engine::{self, Hooks, Parsed};
use crate::extract::lang::bash::{self as language, Arm};
use smallvec::SmallVec;
use std::ops::Range;

/// Extracts shell facts without a syntax tree, or returns `None` for the engine path.
pub fn extract(
    path: &str,
    source: &[u8],
    capture_identities: bool,
    capture_sql: bool,
    hooks: &Hooks,
) -> Option<Parsed> {
    if capture_identities {
        return None;
    }
    let text = std::str::from_utf8(source).ok()?;
    super::reader_starts();
    let shell = match read_script(path, text) {
        Ok(shell) => shell,
        Err(at) => {
            super::given_up(at);
            return None;
        }
    };
    let mut parsed = assemble(&shell, hooks);
    let lines = Lines::new(text);
    let facts = &mut parsed.facts;
    let log = &shell.log;
    for trap in &log.traps {
        let call = language::trap_call(trap.action, lines.of(trap.at as usize), facts);
        facts.refs.extend(call);
    }
    for options in &log.loops {
        language::options(
            options.specification,
            lines.of(options.command as usize),
            &options.cases,
            facts,
            None,
        );
    }
    language::complete(text, &mut parsed, &|byte, owner, definition| {
        site(&shell, byte, owner, definition)
    });
    if capture_sql {
        let comments = log
            .comments
            .iter()
            .map(|&(start, end)| start as usize..end as usize)
            .collect();
        crate::extract::sql::embedded_outside(text, comments, &mut parsed.facts);
    }
    Some(parsed)
}

/// Reads a script in the shell that its first line or its name states. A file for `source` may say
/// neither, so what is no bash is tried as zsh.
pub(super) fn read_script<'a>(path: &str, text: &'a str) -> Result<Shell<'a>, u32> {
    let first = text.lines().next().unwrap_or_default();
    let hashbang = first.starts_with("#!");
    let zsh = if hashbang {
        first.contains("zsh")
    } else {
        path.rsplit('/')
            .next()
            .is_some_and(|name| name.contains("zsh"))
    };
    read(text, zsh).or_else(|at| {
        // Words that only scripts of zsh use.
        let names_zsh = [
            "zsh", "setopt", "autoload", "zmodload", "compdef", "zstyle", "bindkey", "${(",
        ]
        .iter()
        .any(|word| memchr::memmem::find(text.as_bytes(), word.as_bytes()).is_some());
        if zsh || hashbang || !names_zsh {
            return Err(at);
        }
        read(text, true)
    })
}

/// Reads a whole script, or tells where it stopped.
fn read(text: &str, zsh: bool) -> Result<Shell<'_>, u32> {
    let mut shell = Shell::new(text, zsh);
    let whole = shell.statements(true).and_then(|()| shell.linebreak());
    if whole.is_err() || shell.pos < text.len() {
        return Err(shell.pos as u32);
    }
    // The name of a command may hold a substitution, which ends first.
    shell.log.calls.sort_unstable_by_key(|call| call.start);
    shell.log.traps.sort_by_key(|trap| trap.command);
    shell.log.loops.sort_by_key(|options| options.start);
    Ok(shell)
}

/// The names of the commands in a program text outside of its functions, in source order; none
/// when the text is no program.
pub(in crate::extract) fn command_names(program: &str) -> Vec<Range<usize>> {
    let Ok(shell) = read(program, false) else {
        return Vec::new();
    };
    shell
        .log
        .calls
        .iter()
        .filter(|call| call.owner.is_none())
        .map(|call| call.start as usize..call.end as usize)
        .collect()
}

/// `HOME`, `API_TOKEN`: how the variables of the environment are written.
pub(super) fn is_environment(name: &str) -> bool {
    name != "_"
        && name.starts_with(|ch: char| ch.is_ascii_uppercase() || ch == '_')
        && name
            .bytes()
            .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'_')
}

/// Where the lines of a text start.
pub(super) struct Lines(Vec<u32>);

impl Lines {
    pub(super) fn new(text: &str) -> Self {
        Lines(
            memchr::memchr_iter(b'\n', text.as_bytes())
                .map(|at| at as u32)
                .collect(),
        )
    }

    /// The line of a byte, from 1.
    pub(super) fn of(&self, byte: usize) -> u32 {
        self.0.partition_point(|&end| (end as usize) < byte) as u32 + 1
    }
}

pub(super) struct RawDef<'a> {
    name: &'a str,
    start: u32,
    end: u32,
    body: u32,
    owner: Option<u32>,
    frame: Option<u32>,
    /// How many comments stand in front of it.
    comments: usize,
}

pub(super) struct RawCall {
    start: u32,
    end: u32,
    owner: Option<u32>,
    frame: Option<u32>,
}

/// A variable that a command of its own sets or declares.
pub(super) struct Setting<'a> {
    /// Where the command starts.
    pub(super) command: u32,
    /// `readonly`, `local`; empty for `a=1`.
    pub(super) declares: &'a str,
    /// The options of the declaration: `-gr`.
    pub(super) flags: &'a str,
    pub(super) start: u32,
    pub(super) name: &'a str,
    pub(super) has_value: bool,
    /// In a subshell or substitution.
    pub(super) nested: bool,
}

/// `trap action EXIT`
pub(super) struct Trap<'a> {
    command: u32,
    action: &'a str,
    at: u32,
}

/// A `getopts` command in the condition of a loop, with its two texts when both are literal.
pub(super) struct Getopts<'a> {
    condition: u32,
    command: u32,
    literal: Option<(&'a str, &'a str)>,
}

/// A `case` in the body of a `getopts` loop.
pub(super) struct Case<'a> {
    condition: u32,
    variable: Option<&'a str>,
    arms: Vec<Arm>,
}

/// `while getopts 'ab:' option`
pub(super) struct OptionLoop<'a> {
    start: u32,
    command: u32,
    specification: &'a str,
    cases: Vec<Vec<Arm>>,
}

const DECLARATIONS: [&str; 5] = ["declare", "typeset", "export", "readonly", "local"];

/// Words that end the commands in front of them.
fn closes(word: &str) -> bool {
    matches!(
        word,
        "then" | "elif" | "else" | "fi" | "do" | "done" | "esac" | "}"
    )
}

/// Words that open a command of several commands.
fn opens(word: &str) -> bool {
    matches!(
        word,
        "if" | "while" | "until" | "for" | "select" | "case" | "function" | "{" | "[[" | "coproc"
    )
}

/// The grammar takes these for numbers: `12`, `0x1`, `16#f`.
fn is_number(word: &str) -> bool {
    let digits = word.strip_prefix('-').unwrap_or(word);
    digits.starts_with(|ch: char| ch.is_ascii_digit())
        && digits
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() || matches!(byte, b'x' | b'#'))
}

pub(super) fn is_variable(word: &str) -> bool {
    word.starts_with(|ch: char| ch.is_ascii_alphabetic() || ch == '_')
        && word
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

// ---- lists ----

impl<'a> Shell<'a> {
    /// The commands in front of a word or sign that closes them.
    pub(super) fn statements(&mut self, may_be_empty: bool) -> Bail<()> {
        let mut empty = true;
        loop {
            self.linebreak()?;
            if self.at(0).is_none()
                || self.at(0) == Some(b')')
                || self.ends_item()
                || closes(self.peek())
            {
                break;
            }
            let compound = self.statement()?;
            empty = false;
            self.blank();
            match self.at(0) {
                Some(b';') if self.ends_item() => break,
                Some(b';') => self.pos += 1,
                // `&`, and `&!` of zsh
                Some(b'&') => {
                    self.pos += 1;
                    if self.zsh && matches!(self.at(0), Some(b'!' | b'|')) {
                        self.pos += 1;
                        self.blank();
                        self.eat(";");
                    }
                }
                None | Some(b'\n' | b')') => {}
                // `fi done`, and `if [[ a ]] {` of zsh
                _ if self.closes_group() => break,
                _ if compound && (closes(self.peek()) || self.zsh && self.peek() == "{") => break,
                _ => return Err(()),
            }
        }
        (may_be_empty || !empty || self.zsh).then_some(()).ok_or(())
    }

    /// `;;`, `;&`, `;;&`, and `;|` of zsh
    fn ends_item(&self) -> bool {
        self.at(0) == Some(b';')
            && (matches!(self.at(1), Some(b';' | b'&')) || self.zsh && self.at(1) == Some(b'|'))
    }

    /// `a && b | c &`; returns whether it ends with a command that has a closing word.
    fn statement(&mut self) -> Bail<bool> {
        let mut commands: SmallVec<[usize; 4]> = SmallVec::new();
        let mut conditional = false;
        let compound = loop {
            let first = commands.len();
            let compound = self.pipeline(&mut commands)?;
            if conditional {
                for &frame in &commands[first..] {
                    self.log.frames[frame].conditional = true;
                }
            }
            self.blank();
            if !self.is("&&") && !self.is("||") {
                break compound;
            }
            self.pos += 2;
            conditional = true;
            self.linebreak()?;
        };
        if self.at(0) == Some(b'&') {
            if compound {
                // `if a; then source b; fi &`: the grammar misses that all of it runs apart.
                super::beyond_grammar();
            }
            for frame in commands {
                self.log.frames[frame].background = Some(self.last as u32);
            }
        }
        Ok(compound)
    }

    fn pipeline(&mut self, commands: &mut SmallVec<[usize; 4]>) -> Bail<bool> {
        loop {
            let word = self.peek();
            if word == "!" && !(self.extglob && self.at(1) == Some(b'(')) {
                self.expect("!")?;
                self.blank();
                if self.at_stop() && !self.ends_item()
                    || self.at(0) == Some(b'&') && !self.is("&&") && !self.is("&>")
                {
                    return Ok(false);
                }
                continue;
            }
            // In front of a simple command `time` stays a command that runs its argument.
            if word == "time" {
                let mark = self.mark();
                self.expect("time")?;
                self.blank();
                if self.eat_word("-p") {
                    self.blank();
                }
                if self.at(0) == Some(b'(') || opens(self.peek()) || self.peek() == "!" {
                    super::beyond_grammar();
                    continue;
                }
                if self.at(0) == Some(b'|') {
                    return Err(());
                }
                self.back(&mark);
            }
            break;
        }
        let first = commands.len();
        loop {
            let place = self.place;
            let frame = self.enter(Around::Command);
            commands.push(frame);
            let compound = self.deeper(Self::command)?;
            self.place = place;
            let piped = commands.len() > first + 1;
            if piped {
                self.log.frames[frame].end = Some(self.last as u32);
            }
            let end = self.last as u32;
            self.blank();
            if self.is("||") || !self.eat("|") {
                return Ok(compound);
            }
            self.eat("&");
            self.log.frames[frame].end = Some(end);
            self.blank();
            if self.at(0) == Some(b'\n') {
                // The grammar can end the pipeline with the line.
                super::beyond_grammar();
            }
            self.linebreak()?;
        }
    }

    /// One command with its redirections; returns whether a word closes it.
    fn command(&mut self) -> Bail<bool> {
        if self.compound()? {
            self.redirections()?;
            while self.zsh && self.eat_word("always") {
                self.blank();
                self.compound()?.then_some(()).ok_or(())?;
                self.redirections()?;
            }
            return Ok(true);
        }
        match self.peek() {
            "function" => self.function_with_keyword(),
            "coproc" => self.coprocess(),
            _ => self.simple(),
        }
    }

    /// The redirections behind a command; returns how many, and whether one is a here document.
    fn redirections(&mut self) -> Bail<(usize, bool)> {
        let mut found = (0, false);
        loop {
            self.blank();
            let Some(document) = self.redirection()? else {
                return Ok(found);
            };
            found = (found.0 + 1, found.1 || document);
        }
    }
}

// ---- commands of several commands ----

impl<'a> Shell<'a> {
    /// Reads `if`, `{ .. }`, `(( .. ))` and their like when one stands here.
    fn compound(&mut self) -> Bail<bool> {
        if self.zsh && self.is("()") {
            // `() { .. } a b` of zsh runs at once.
            self.pos += 2;
            self.nameless()?;
            return Ok(true);
        }
        if self.at(0) == Some(b'(') {
            if self.at(1) != Some(b'(') || !self.try_arithmetic(2)? {
                self.substitution(false)?;
            }
            return Ok(true);
        }
        let word = self.peek();
        if closes(word) || word == "!" && self.at(1) != Some(b'(') {
            return Err(());
        }
        let start = self.pos;
        match word {
            "{" => self.group_of_commands()?,
            "if" => self.branch(Self::conditional)?,
            "while" | "until" => {
                self.expect(word)?;
                self.branch(|shell| shell.repeated(start))?;
            }
            "for" | "select" => {
                self.expect(word)?;
                let many = word == "for";
                self.branch(|shell| shell.each(many))?;
            }
            "case" => {
                self.expect(word)?;
                self.case()?;
            }
            "[[" => {
                self.expect(word)?;
                self.condition()?;
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    fn branch(&mut self, read: impl FnOnce(&mut Self) -> Bail<()>) -> Bail<()> {
        let place = self.place;
        self.enter(Around::Branch);
        read(self)?;
        self.place = place;
        Ok(())
    }

    /// The body of a function without a name, and its arguments.
    fn nameless(&mut self) -> Bail<()> {
        super::beyond_grammar();
        self.linebreak()?;
        self.compound()?.then_some(()).ok_or(())?;
        loop {
            self.blank();
            if self.at_stop()
                || matches!(self.at(0), Some(b'|' | b'&' | b')'))
                || self.closes_group()
            {
                return Ok(());
            }
            if self.redirection()?.is_none() {
                self.needed(Mode::Argument)?;
            }
        }
    }

    /// `}` ends a command of zsh without a `;` in front of it.
    fn closes_group(&self) -> bool {
        self.zsh && self.peek() == "}"
    }

    fn group_of_commands(&mut self) -> Bail<()> {
        // `@test "empty" { }`: Bats adds commands of its own.
        let test = self.text.as_bytes()[..self.pos]
            .trim_ascii_end()
            .ends_with(b"@t()");
        self.expect_word("{")?;
        self.statements(test)?;
        self.expect_word("}")
    }

    fn conditional(&mut self) -> Bail<()> {
        self.expect("if")?;
        self.statements(false)?;
        self.blank();
        if self.zsh && self.peek() == "{" {
            self.group_of_commands()?;
            self.blank();
            while self.eat_word("elif") {
                self.statements(false)?;
                self.group_of_commands()?;
                self.blank();
            }
            if self.eat_word("else") {
                self.group_of_commands()?;
            }
            return Ok(());
        }
        self.expect_word("then")?;
        self.statements(false)?;
        loop {
            if self.eat_word("elif") {
                self.statements(false)?;
                self.expect_word("then")?;
                self.statements(false)?;
            } else {
                if self.eat_word("else") {
                    self.statements(false)?;
                }
                return self.expect_word("fi");
            }
        }
    }

    /// `do .. done`, or `{ .. }`
    fn body(&mut self) -> Bail<()> {
        self.linebreak()?;
        if self.peek() == "{" {
            super::beyond_grammar();
            return self.group_of_commands();
        }
        self.expect_word("do")?;
        self.statements(false)?;
        self.expect_word("done")
    }

    /// A `while` loop behind its keyword.
    fn repeated(&mut self, start: usize) -> Bail<()> {
        let outer = self.place;
        let own = start as u32;
        self.place.condition = Some(own);
        self.place.cases = None;
        self.statements(false)?;
        self.place.condition = None;
        let mut commands = self
            .log
            .getopts
            .iter()
            .filter(|getopts| getopts.condition == own);
        let options = match (commands.next(), commands.next()) {
            (Some(getopts), None) => getopts
                .literal
                .filter(|(_, variable)| is_variable(variable))
                .map(|texts| (getopts.command, texts)),
            _ => None,
        };
        self.place.cases = options.map(|_| own);
        self.body()?;
        self.place.condition = outer.condition;
        self.place.cases = outer.cases;
        if let Some((command, (specification, variable))) = options {
            let mut cases = Vec::new();
            for case in &mut self.log.cases {
                if case.condition == own && case.variable == Some(variable) {
                    cases.push(std::mem::take(&mut case.arms));
                }
            }
            self.log.loops.push(OptionLoop {
                start: own,
                command,
                specification,
                cases,
            });
        }
        Ok(())
    }

    /// `for a in b; do`, `for a; do`, `for ((a=0; a<1; a++)); do`, behind the keyword.
    fn each(&mut self, many: bool) -> Bail<()> {
        self.blank();
        if self.eat("((") {
            let first = self.log.reads.len();
            (self.arithmetic("))")? == 2).then_some(()).ok_or(())?;
            // The grammar knows only `a=0` as an assignment.
            for read in &self.log.reads[first..] {
                let (start, end) = (read.start as usize, read.end as usize);
                let behind = self.text[end..].trim_start();
                if !read.expansion && behind.starts_with('=') && !behind.starts_with("==") {
                    self.log.assigned.push(&self.text[start..end]);
                }
            }
            self.blank();
            self.eat(";");
        } else {
            let variable = self.needed(Mode::Plain)?;
            if variable.parts != 1 || variable.first != Part::Text {
                return Err(());
            }
            let name = self.written(variable);
            (is_variable(name) || self.zsh && is_number(name))
                .then_some(())
                .ok_or(())?;
            self.log.assigned.push(name);
            self.blank();
            while many
                && self.zsh
                && (is_variable(self.peek()) || is_number(self.peek()))
                && self.peek() != "in"
                && self.peek() != "do"
            {
                // `for key value in ..`
                super::beyond_grammar();
                let variable = self.needed(Mode::Plain)?;
                self.log.assigned.push(self.written(variable));
                self.blank();
            }
            let ends = self.at(0) == Some(b';');
            self.linebreak()?;
            if self.eat_word("in") {
                loop {
                    self.blank();
                    if self.at_stop() {
                        break;
                    }
                    self.needed(Mode::Argument)?;
                }
                self.at(0).map(|_| ()).ok_or(())?;
                self.eat(";");
            } else if ends {
                self.expect(";")?;
            } else if self.zsh && self.at(0) == Some(b'(') {
                self.array()?;
                self.blank();
                self.eat(";");
            }
        }
        self.body()
    }

    /// `case a in b) c;; esac`, behind the keyword.
    /// `(darwin|freebsd)*)` of zsh: the parentheses belong to the pattern.
    fn pattern_group(&mut self) -> Bail<bool> {
        if !self.zsh || self.at(0) != Some(b'(') {
            return Ok(false);
        }
        let mark = self.mark();
        let whole =
            self.group().is_ok() && !matches!(self.at(0), None | Some(b' ' | b'\t' | b'\n' | b';'));
        self.back(&mark);
        Ok(whole)
    }

    fn case(&mut self) -> Bail<()> {
        self.blank();
        let value = self.needed(Mode::Argument)?;
        let value = self.written(value);
        let value = value
            .strip_prefix('"')
            .and_then(|value| value.strip_suffix('"'))
            .unwrap_or(value);
        let variable = value
            .strip_prefix("${")
            .and_then(|value| value.strip_suffix('}'))
            .or_else(|| value.strip_prefix('$'))
            .filter(|name| is_variable(name));
        let lines = self.place.cases.map(|_| Lines::new(self.text));
        let mut arms = Vec::new();
        self.expect_word("in")?;
        loop {
            self.linebreak()?;
            if self.eat_word("esac") {
                break;
            }
            let place = self.place;
            self.enter(Around::Branch);
            let mut arm = Arm::new(lines.as_ref().map_or(0, |lines| lines.of(self.pos)));
            if !self.pattern_group()? && self.eat("(") {
                self.blank();
            }
            loop {
                let pattern = self.needed(Mode::Pattern)?;
                let text = self.written(pattern);
                if text.contains('[') && !text.contains(']') || closes(text) || opens(text) {
                    // `[a)`, `a|do)`
                    super::beyond_grammar();
                }
                if lines.is_some() {
                    if is_number(self.written(pattern)) {
                        super::beyond_grammar();
                    }
                    let plain = pattern.parts == 1 && pattern.first == Part::Text;
                    arm.add(self.written(pattern), self.literal(pattern), plain);
                }
                self.blank();
                if !self.eat("|") {
                    break;
                }
                self.blank();
            }
            self.expect(")")?;
            if self.at(0).is_some_and(|byte| byte.is_ascii_alphanumeric()) {
                // `a)b;;` is one word for the grammar.
                super::beyond_grammar();
            }
            self.statements(true)?;
            self.place = place;
            arms.push(arm);
            let ended =
                [";;&", ";;", ";&"].iter().any(|sign| self.eat(sign)) || self.zsh && self.eat(";|");
            if !ended && self.peek() != "esac" {
                return Err(());
            }
        }
        if let Some(condition) = self.place.cases {
            self.log.cases.push(Case {
                condition,
                variable,
                arms,
            });
        }
        Ok(())
    }

    /// `[[ a == b && ( c ) ]]`, behind the opening word.
    fn condition(&mut self) -> Bail<()> {
        let calls = self.log.calls.len();
        self.alternatives()?;
        if self.log.calls.len() > calls {
            // `[[ <(rows) ]]`: a comparison for the grammar.
            super::beyond_grammar();
        }
        self.expect_word("]]")
    }

    fn alternatives(&mut self) -> Bail<()> {
        loop {
            self.test()?;
            self.blank();
            if !self.eat("&&") && !self.eat("||") {
                return Ok(());
            }
        }
    }

    fn test(&mut self) -> Bail<()> {
        self.linebreak()?;
        let word = self.peek();
        if word == "!" {
            self.expect("!")?;
            return self.deeper(Self::test);
        }
        if self.eat("(") {
            self.deeper(Self::alternatives)?;
            self.linebreak()?;
            self.expect(")")?;
            return self.linebreak();
        }
        if word == "]]" {
            return Err(());
        }
        if let [b'-', letter] = word.as_bytes()
            && b"abcdefghknoprstuvwxzGLNORS".contains(letter)
        {
            self.expect(word)?;
            self.blank();
            return self.operand(Mode::Plain);
        }
        self.needed(Mode::Pattern)?;
        self.blank();
        // `BatsSource` joins `= *` to `==*` for the grammar.
        let sign = if self.is("==*") { "==" } else { self.peek() };
        let mode = match sign {
            "]]" => return Ok(()),
            "=" | "==" | "!=" => Mode::Pattern,
            "=~" => Mode::Regex,
            "-eq" | "-ne" | "-lt" | "-le" | "-gt" | "-ge" | "-nt" | "-ot" | "-ef" => Mode::Plain,
            _ => match self.at(0) {
                None | Some(b')' | b'&' | b'|') => return Ok(()),
                Some(b'<' | b'>') if self.at(1) != Some(b'(') => {
                    self.pos += 1;
                    self.blank();
                    return self.operand(Mode::Plain);
                }
                _ => return Err(()),
            },
        };
        self.expect(sign)?;
        self.blank();
        self.operand(mode)
    }

    fn operand(&mut self, mode: Mode) -> Bail<()> {
        if self.peek() == "]]" {
            return Err(());
        }
        self.needed(mode)?;
        self.linebreak()
    }

    /// `coproc a`, `coproc NAME { a; }`
    fn coprocess(&mut self) -> Bail<bool> {
        super::beyond_grammar();
        self.expect("coproc")?;
        self.blank();
        let place = self.place;
        let frame = self.enter(Around::Shell);
        let opens_here = |shell: &Self| shell.at(0) == Some(b'(') || opens(shell.peek());
        let mut name = "COPROC";
        if !opens_here(self) {
            let mark = self.mark();
            let word = self.word(Mode::Plain)?;
            self.blank();
            if opens_here(self) {
                name = self.written(word);
                is_variable(name).then_some(()).ok_or(())?;
            } else {
                self.back(&mark);
            }
        }
        self.log.written.push(name);
        let compound = self.command()?;
        self.place = place;
        self.log.frames[frame].end = Some(self.last as u32);
        Ok(compound)
    }
}

// ---- functions ----

impl<'a> Shell<'a> {
    /// `function a { b; }`, `function a() ( b )`
    fn function_with_keyword(&mut self) -> Bail<bool> {
        let start = self.pos;
        self.expect("function")?;
        self.blank();
        if self.zsh && self.peek() == "{" {
            self.nameless()?;
            return Ok(true);
        }
        let name = self.needed(Mode::Plain)?;
        if name.parts != 1 || name.first != Part::Text {
            // `function $names { .. }` defines what only the run knows.
            self.zsh.then_some(()).ok_or(())?;
            self.nameless()?;
            return Ok(true);
        }
        self.blank();
        if self.at(0) == Some(b'(') {
            let mark = self.mark();
            self.pos += 1;
            self.blank();
            if !self.eat(")") {
                self.back(&mark);
            }
            self.blank();
        }
        // `function man dman { .. }` of zsh defines both.
        let mut more: SmallVec<[&'a str; 2]> = SmallVec::new();
        while self.zsh && !matches!(self.at(0), None | Some(b'\n' | b'(' | b'{' | b';')) {
            super::beyond_grammar();
            let name = self.needed(Mode::Plain)?;
            more.push(self.written(name));
            self.blank();
        }
        let index = self.log.defs.len();
        let compound = self.function(start, self.written(name))?;
        for name in more {
            let def = RawDef {
                name,
                ..self.log.defs[index]
            };
            self.log.defs.push(def);
        }
        Ok(compound)
    }

    /// The body of a function and its redirections.
    fn function(&mut self, start: usize, name: &'a str) -> Bail<bool> {
        self.linebreak()?;
        let index = self.log.defs.len();
        let place = self.place;
        // Comments between the head and the body say nothing about the function.
        let comments = self
            .log
            .comments
            .partition_point(|&(comment, _)| (comment as usize) < start);
        self.log.defs.push(RawDef {
            name,
            start: start as u32,
            end: 0,
            body: self.pos as u32,
            owner: place.owner,
            frame: place.frame,
            comments,
        });
        self.enter(Around::Function);
        self.place.owner = Some(index as u32);
        self.place.condition = None;
        self.place.cases = None;
        if !self.compound()? {
            // `f() a` of zsh
            self.zsh.then_some(()).ok_or(())?;
            self.command()?;
        }
        let (count, document) = self.redirections()?;
        if count > 1 || document {
            // The grammar gives only the first one to the function.
            super::beyond_grammar();
        }
        self.log.defs[index].end = self.last as u32;
        self.place = place;
        Ok(true)
    }
}

// ---- simple commands ----

impl<'a> Shell<'a> {
    /// `a=1 b "$c" >d`, or the head of a function.
    fn simple(&mut self) -> Bail<bool> {
        let begin = self.pos;
        let first_setting = self.log.settings.len();
        let mut prefixed = false;
        let mut redirected = false;
        loop {
            self.blank();
            if self.redirection()?.is_some() {
                redirected = true;
            } else if !self.assignment(begin, "", redirected)? {
                break;
            }
            prefixed = true;
        }
        if matches!(self.at(0), None | Some(b'\n' | b';' | b'&' | b'|' | b')')) {
            return prefixed.then_some(false).ok_or(());
        }
        // `LANG=C sort` sets it for one command.
        self.log.settings.truncate(first_setting);
        let word = self.needed(Mode::Plain)?;
        let name = self.written(word);
        self.blank();
        if self.at(0) == Some(b'(') && !prefixed {
            let named = word.parts == 1 && word.first == Part::Text;
            (named || self.zsh).then_some(()).ok_or(())?;
            self.pos += 1;
            self.blank();
            self.expect(")")?;
            if !named {
                // `_run_$name() { .. }`
                self.nameless()?;
                return Ok(true);
            }
            return self.function(begin, name);
        }
        let declares = DECLARATIONS.contains(&name);
        let cut = !matches!(name, "[" | "[[") && name.contains(['[', ']', '{', '}'])
            || name.starts_with(['-', '\\'])
            || name.contains("<(")
            || name.contains(">(");
        if cut && word.first == Part::Text {
            // `[-f`, `local{` and `a<(b)` are single words, which the grammar cuts.
            super::beyond_grammar();
        }
        let named = match word.first {
            Part::Text => word.parts > 1 || !is_number(name),
            Part::Single | Part::Double | Part::Variable => true,
            Part::Computed => word.parts > 1,
        };
        if named && !declares && name != "unset" {
            self.log.calls.push(RawCall {
                start: word.start as u32,
                end: word.end as u32,
                owner: self.place.owner,
                frame: self.place.frame,
            });
        }
        if name == "unsetenv" {
            super::beyond_grammar();
        }
        let takes_arrays = declares || matches!(name, "let" | "eval" | "alias");
        let mut arguments: SmallVec<[Word; 4]> = SmallVec::new();
        let mut flags = "";
        loop {
            self.blank();
            if matches!(self.at(0), None | Some(b'\n' | b';' | b'|' | b')'))
                || self.at(0) == Some(b'&') && self.at(1) != Some(b'>')
            {
                break;
            }
            if self.closes_group() {
                super::beyond_grammar();
                break;
            }
            if self.redirection()?.is_some() {
                redirected = true;
                continue;
            }
            if takes_arrays
                && self.assignment(begin, if declares { name } else { "let" }, redirected)?
            {
                // `let a=(1+2)*3`
                self.word(Mode::Argument)?;
                continue;
            }
            let argument = self.needed(Mode::Argument)?;
            if declares {
                let text = self.written(argument);
                if text.starts_with('-') {
                    flags = text;
                } else if is_variable(text) {
                    self.log.assigned.push(text);
                    self.set(begin, name, argument.start, text, false);
                } else {
                    // `export "$name"` names nothing; the grammar takes parts of it for names.
                    super::beyond_grammar();
                }
                if redirected {
                    super::beyond_grammar();
                }
            }
            arguments.push(argument);
        }
        for setting in &mut self.log.settings[first_setting..] {
            setting.flags = flags;
        }
        if redirected && name == "trap" {
            // `trap <a EXIT`: the grammar gives the argument to the redirection.
            super::beyond_grammar();
        }
        self.known_command(name, word.start, &arguments);
        Ok(false)
    }

    /// Commands whose arguments say more than a call.
    fn known_command(&mut self, name: &str, start: usize, arguments: &[Word]) {
        match name {
            "trap" => {
                if let Some(&first) = arguments.first()
                    && let Some(action) = self.literal(first)
                {
                    self.log.traps.push(Trap {
                        command: start as u32,
                        action,
                        at: first.start as u32,
                    });
                }
            }
            "getopts" => {
                let literal = arguments
                    .first()
                    .and_then(|&word| self.literal(word))
                    .zip(arguments.get(1).and_then(|&word| self.literal(word)));
                if let Some((_, variable)) = literal {
                    self.log.written.push(variable);
                }
                self.log.written.extend(["OPTARG", "OPTIND"]);
                if let Some(condition) = self.place.condition {
                    self.log.getopts.push(Getopts {
                        condition,
                        command: start as u32,
                        literal,
                    });
                }
            }
            "read" | "mapfile" | "readarray" => {
                for &word in arguments {
                    let text = self.written(word);
                    if is_variable(text) {
                        self.log.written.push(text);
                    }
                }
            }
            "printf" => {
                if let [option, variable, ..] = arguments
                    && self.written(*option) == "-v"
                {
                    let variable = self.written(*variable);
                    self.log.written.push(variable);
                }
            }
            _ => {}
        }
    }

    fn set(&mut self, command: usize, declares: &'a str, start: usize, name: &'a str, value: bool) {
        self.log.settings.push(Setting {
            command: command as u32,
            declares,
            flags: "",
            start: start as u32,
            name,
            has_value: value,
            nested: self.place.nested,
        });
    }

    /// Reads `a=1`, `a[1]+=2` or `a=(1 2)` when one stands here.
    fn assignment(&mut self, command: usize, declares: &'a str, redirected: bool) -> Bail<bool> {
        let start = self.pos;
        let mark = self.mark();
        self.name();
        let end = self.pos;
        let name = &self.text[start..end];
        if !is_variable(name) {
            self.pos = start;
            return Ok(false);
        }
        let element = self.at(0) == Some(b'[');
        if element {
            self.subscript()?;
        }
        if !self.eat("=") && !self.eat("+=") {
            self.back(&mark);
            return Ok(false);
        }
        if element || declares == "let" {
            self.log.written.push(name);
            self.read_name(start, end, start, false);
        } else {
            self.log.assigned.push(name);
            self.set(command, declares, start, name, true);
        }
        if self.at(0) == Some(b'(') {
            if redirected {
                return Err(());
            }
            self.array()?;
        } else {
            self.word(Mode::Argument)?;
        }
        Ok(true)
    }

    /// `(1 "2" [3]=4)`
    fn array(&mut self) -> Bail<()> {
        self.pos += 1;
        loop {
            self.linebreak()?;
            if self.eat(")") {
                return Ok(());
            }
            if self.at(0) == Some(b'[') {
                let mark = self.mark();
                self.subscript()?;
                if self.eat("=") || self.eat("+=") {
                    self.word(Mode::Argument)?;
                    continue;
                }
                self.back(&mark);
            }
            self.needed(Mode::Argument)?;
        }
    }
}

// ---- facts ----

/// The shell that a `source` or a function definition acts on, by what stands around it.
fn site(shell: &Shell<'_>, byte: u32, owner: Option<u32>, definition: bool) -> BashSite {
    let log = &shell.log;
    let mut site = BashSite {
        byte,
        owner,
        ..BashSite::default()
    };
    let mut frame = if definition {
        log.defs
            .binary_search_by_key(&byte, |def| def.start)
            .ok()
            .and_then(|index| log.defs[index].frame)
    } else {
        log.calls
            .binary_search_by_key(&byte, |call| call.start)
            .ok()
            .and_then(|index| log.calls[index].frame)
    };
    while let Some(index) = frame {
        let around = &log.frames[index as usize];
        match around.around {
            Around::Function => break,
            Around::Branch => site.conditional = true,
            Around::Shell | Around::Command => {
                if around.end.is_some() {
                    site.end = around.end;
                    break;
                }
                site.conditional |= around.conditional;
                if around.background.is_some() {
                    site.end = around.background;
                    break;
                }
            }
        }
        frame = around.outer;
    }
    site
}

/// The comment lines right above a function.
fn doc(shell: &Shell<'_>, def: &RawDef<'_>, lines: &Lines) -> String {
    let source = shell.text.as_bytes();
    let mut next = def.start as usize;
    let mut expected = lines.of(next);
    let mut found: Vec<String> = Vec::new();
    for &(start, end) in shell.log.comments[..def.comments].iter().rev() {
        let (start, end) = (start as usize, end as usize);
        let line = lines.of(start);
        if line + 1 < expected || !source[end..next].trim_ascii().is_empty() {
            break;
        }
        let text = &shell.text[start..end];
        if !engine::trails_code(source, start, line, expected)
            && !(start == 0 && text.starts_with("#!"))
        {
            found.push(super::strip_comment(text));
        }
        expected = line;
        next = start;
    }
    found.reverse();
    facts::first_sentence(&found.join(" "))
}

/// The comments in front of the first command.
fn file_doc(shell: &Shell<'_>) -> String {
    let mut found: Vec<String> = Vec::new();
    let mut behind = 0;
    for &(start, end) in &shell.log.comments {
        let (start, end) = (start as usize, end as usize);
        if !shell.text.as_bytes()[behind..start].trim_ascii().is_empty() {
            break;
        }
        let text = &shell.text[start..end];
        if !text.starts_with("#!") {
            found.push(super::strip_comment(text));
        }
        behind = end;
    }
    facts::clip_space(&found.join(" "), 400)
}

fn assemble(shell: &Shell<'_>, hooks: &Hooks) -> Parsed {
    let text = shell.text;
    let log = &shell.log;
    let lines = Lines::new(text);
    let mut symbols: Vec<Symbol> = Vec::with_capacity(log.defs.len());
    let mut spans = Vec::with_capacity(log.defs.len());
    let mut functions: FastSet<&str> = FastSet::default();
    for def in &log.defs {
        let (start, end) = (def.start as usize, def.end as usize);
        spans.push((start, end));
        functions.insert(def.name);
        let raw = facts::normalize_space(&text[start..def.body as usize]);
        let header = engine::tidy_brackets(&raw);
        let header = header
            .trim_end_matches(|ch: char| ch == '{' || ch == ';' || ch.is_whitespace())
            .trim_end_matches(" =");
        let signature = engine::compact_parameters(header, def.name, 160);
        symbols.push(Symbol {
            kind: Some(SymKind::Fn),
            name: def.name.into(),
            parent: def.owner,
            line: lines.of(start),
            end_line: lines.of(end.saturating_sub(1).max(start)),
            signature: facts::clip(&signature, 160).into(),
            doc: doc(shell, def, &lines).into(),
            exported: true,
            ..Symbol::default()
        });
    }
    let mut refs: Vec<Ref> = Vec::with_capacity(log.calls.len());
    for call in &log.calls {
        let name = &text[call.start as usize..call.end as usize];
        if (hooks.builtin)(name) && !functions.contains(name) {
            continue;
        }
        refs.push(Ref {
            kind: RefKind::Call,
            name: name.into(),
            qualifier: None,
            scope: call.owner,
            line: lines.of(call.start as usize),
            arity: NO_ARITY,
            byte: call.start,
        });
    }
    refs.sort_by(|a, b| {
        (a.line, &a.name, a.scope, a.byte).cmp(&(b.line, &b.name, b.scope, b.byte))
    });
    let assigned: FastSet<&str> = log.assigned.iter().copied().collect();
    let mut envs: Vec<EnvRead> = Vec::new();
    for read in log.reads.iter().filter(|read| read.expansion) {
        let name = &text[read.start as usize..read.end as usize];
        if is_environment(name) && !assigned.contains(name) {
            envs.push(EnvRead {
                name: name.into(),
                scope: read.owner,
                line: lines.of(read.at as usize),
                access: EnvAccess::Read,
            });
        }
    }
    envs.sort_by(|a, b| {
        (a.line, &a.name, a.scope, a.access).cmp(&(b.line, &b.name, b.scope, b.access))
    });
    Parsed {
        facts: Facts {
            doc: file_doc(shell),
            coverage: Coverage::Complete,
            symbols,
            refs,
            envs,
            ..Facts::default()
        },
        spans,
        identities: Vec::new(),
        incomplete: false,
    }
}

#[cfg(test)]
mod differential_oracle {
    use super::super::support::{first_difference, mutations_agree, probe};
    use super::is_environment;
    use crate::domain::facts::{RefKind, SymKind};
    use crate::domain::filetype::FileType;
    use crate::extract::engine::{self, Parsed};
    use crate::extract::lang::{self, bash};
    use std::io::Write;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};
    use std::sync::OnceLock;

    /// What the dispatch hands to both paths.
    fn prepared(path: &str, source: &[u8]) -> Vec<u8> {
        let bats = path
            .ends_with(".bats")
            .then(|| bash::BatsSource::prepare(source))
            .flatten()
            .map(|bats| bats.bytes);
        let source = bats.unwrap_or_else(|| source.to_vec());
        bash::unescape_source_commands(&source).unwrap_or(source)
    }

    fn read(path: &str, source: &[u8]) -> Option<Parsed> {
        super::extract(path, source, false, true, &bash::PACK.hooks)
    }

    /// Whether bash itself takes the script, or `None` without a bash from this decade.
    fn bash_takes(source: &[u8]) -> Option<bool> {
        static KNOWN: OnceLock<bool> = OnceLock::new();
        let known = KNOWN.get_or_init(|| {
            Command::new("bash")
                .args(["-c", "(( BASH_VERSINFO[0] >= 5 ))"])
                .status()
                .is_ok_and(|status| status.success())
        });
        if !known {
            return None;
        }
        let takes = |options: &[&str]| -> Option<bool> {
            let mut child = Command::new("bash")
                .args(options)
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .ok()?;
            // Bash may stop reading at the first mistake.
            let _ = child.stdin.take()?.write_all(source);
            Some(child.wait().ok()?.success())
        };
        let zsh = || {
            let mut child = Command::new("zsh")
                .arg("-n")
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .ok()?;
            let _ = child.stdin.take()?.write_all(source);
            Some(child.wait().ok()?.success())
        };
        Some(takes(&["-n"])? || takes(&["-O", "extglob", "-n"])? || zsh().unwrap_or(true))
    }

    /// The facts are equal, or the grammar rejects a script that bash takes.
    fn check(path: &str, source: &[u8]) -> Result<bool, String> {
        let source = prepared(path, source);
        let Some(parsed) = read(path, &source) else {
            return Ok(false);
        };
        let (pack, language, query) =
            lang::lookup_for_source(FileType::Bash, path, Some(&source)).ok_or("no Bash pack")?;
        let mut stated = engine::extract_with_post_parse(
            &language,
            query,
            &pack.hooks,
            path,
            &source,
            false,
            &[bash::post_parse, crate::extract::sql::post_parse],
        );
        // The dispatch keeps only these.
        stated.facts.envs.retain(|env| is_environment(&env.name));
        if stated.facts.coverage != parsed.facts.coverage {
            return if bash_takes(&source).unwrap_or(true) {
                Ok(true)
            } else {
                Err("reads what bash rejects".to_owned())
            };
        }
        first_difference(&parsed, &stated).map_or(Ok(true), Err)
    }

    const FIXTURES: &[(&str, &str)] = &[
        (
            "functions.sh",
            "#!/bin/bash\n# The file.\n\n# Doc.\nf() { g; }\nfunction h { i \"$X\"; } >o\nfunction k() ( l )\nm()\n{\n  n\n}\n",
        ),
        (
            "branches.sh",
            "if a; then b; elif c; then d; else e; fi\nwhile a; do b; done <f\nuntil a; do b; done\nif (a) then b; fi\n",
        ),
        (
            "loops.sh",
            "for i in a \"$B\"; do c; done\nfor i; do c; done\nfor ((i=0; i<3; i++)); do c $I; done\nselect o in a b\ndo c; done\n",
        ),
        (
            "case.sh",
            "case $x in a|b) c;; (d) e;; \"f g\") h;; esac\ncase \"$x\" in --*) a;; $E) ;; esac\n",
        ),
        (
            "tests.sh",
            "[[ -n $x && ( $a == b* || ! -f \"$F\" ) ]] && c\n[[ $a =~ ^(a|b)+$ ]] || d\n[ -f \"$G\" ] && e\n",
        ),
        (
            "arithmetic.sh",
            "(( x = 1 + $(a) )) && b\necho $((x+1)) $(( (1) )) $[1+2]\nlet y=2\n",
        ),
        (
            "assignments.sh",
            "a=1 B+=2\nc=(1 \"2\" $(d))\nX=1 run a >b 2>&1 <c\necho $B $X $Y\n",
        ),
        (
            "declarations.sh",
            "local -r a=1 b\nexport C=\"$(d)\" E\ndeclare -A m\nunset x\necho $C $E $G\n",
        ),
        (
            "expansions.sh",
            "echo \"$(a \"$(b)\")\" `c \"d\"` ${e:-$F} \"${G:-h}\" ${i#*j} ${#J} ${!K} ${l[@]} ${m/a/b}\n",
        ),
        (
            "heredoc.sh",
            "cat <<E\nx $Y $(b)\nE\ncat <<'F' | a\n$Q\nF\nd\n",
        ),
        (
            "nested.sh",
            "x=$(cat <<E\na ${B}\nE\n)\nc\na <(b) >(c)\ng <<<\"h $I\"\n",
        ),
        (
            "lists.sh",
            "a && b || c | d &\n! f | g\ntime \"h\"\n{ a; b; } | c\n(a; b) >c\n",
        ),
        (
            "traps.sh",
            "a() { b; }\ntrap a EXIT\ntrap 'a' INT\neval 'c; d' e\nrun a\n",
        ),
        (
            "sources.sh",
            ". a.sh\nif b; then source c.sh; fi\n(source d.sh)\ne && . f.sh\n. g.sh &\nh() { source i.sh; }\nh\n",
        ),
        (
            "places.sh",
            "if a; then b() { c; }; fi\n(d() { e; })\nf() { g() { h; }; g; }\n{ . j.sh; } && k\n",
        ),
        (
            "getopts.sh",
            "while getopts 'ab:' o; do\n  case $o in a|x) c;; b) d;; *) e;; esac\ndone\n",
        ),
        (
            "words.sh",
            "echo a\\ b \\\n  c # d\n\"h\" i\nj'k'\n$L m\n'echo' n\n",
        ),
        (
            "sql.sh",
            "psql -c 'SELECT id FROM rows' # 'SELECT id FROM none'\n",
        ),
        (
            "suite.bats",
            "@test \"a b\" {\n  run c\n  [ \"$status\" -eq 0 ]\n}\n",
        ),
    ];

    const GIVEN_UP: &[&str] = &[
        "if a; then\n",
        "a &&\n",
        "#!/bin/bash\nf() a\n",
        "a \"b\n",
        "fi\n",
        "#!/bin/bash\n{ a }\n",
        "a ;; b\n",
        "case a in b) c;;\n",
        "[[ a b ]]\n",
        "echo $(a\n",
        "a > ; b\n",
        "a & & b\n",
        "for ((a; b)); do c; done\n",
    ];

    #[test]
    fn fixtures_match_engine() -> Result<(), String> {
        for (path, source) in FIXTURES {
            match check(path, source.as_bytes()) {
                Ok(true) => {}
                Ok(false) => return Err(format!("given up:\n{source}")),
                Err(difference) => return Err(format!("{path}: {difference}")),
            }
        }
        for source in GIVEN_UP {
            if read("x.sh", source.as_bytes()).is_some() {
                return Err(format!("read:\n{source}"));
            }
        }
        Ok(())
    }

    #[test]
    fn mutations_never_differ() -> Result<(), String> {
        mutations_agree(FIXTURES, b"{}[]()'\";=<|&", check)
    }

    /// The calls outside of words that only name a function, with the function around them.
    fn calls(source: &str) -> Result<Vec<String>, String> {
        let parsed =
            read("x.sh", source.as_bytes()).ok_or_else(|| format!("given up: {source}"))?;
        let facts = &parsed.facts;
        let mut refs: Vec<_> = facts
            .refs
            .iter()
            .filter(|call| call.kind == RefKind::Call && call.qualifier.is_none())
            .collect();
        refs.sort_by_key(|call| call.byte);
        Ok(refs
            .iter()
            .map(|call| match call.scope {
                Some(scope) => format!("{}.{}", facts.symbols[scope as usize].name, call.name),
                None => call.name.to_string(),
            })
            .collect())
    }

    /// Forms that the grammar rejects or misreads still give their facts.
    #[test]
    fn forms_beyond_the_grammar_are_read() -> Result<(), String> {
        for (source, expected) in [
            ("f() for i in a; do b; done\n", &["f.b"][..]),
            ("f() while a; do b; done\n", &["f.a", "f.b"]),
            ("f() case a in b) c;; esac\n", &["f.c"]),
            ("coproc a b\ncoproc N { c; }\n", &["a", "c"]),
            ("time { a; b; }\n", &["a", "b"]),
            ("for i in a; { b; }\n", &["b"]),
            ("a ${b:-$(c)} \"${d#$(e)}\"\n", &["a", "c", "e"]),
            ("a `b \\`c\\``\n", &["a", "b", "c"]),
            ("a \"`b \\\"$(c)\\\"`\"\n", &["a", "b", "c"]),
            ("a <<E\n`b` $((1+2))\nE\nc\n", &["a", "b", "c"]),
            ("a <<$(b)\nx\n$(b)\nc\n", &["a", "c"]),
            (
                "a <<\"E F\" <<-G\n$(x)\nE F\n\t$(b)\n\tG\nc\n",
                &["a", "b", "c"],
            ),
            ("a=$(b <<E\nx\nE)\nc\n", &["b", "c"]),
            ("a $((b); c)\n", &["a", "b", "c"]),
            ("a ${ b; }\n", &["a", "b"]),
            (
                "case a in --*' '*) b;; @(c|d)) e;& f) g;;& esac\nh\n",
                &["b", "e", "g", "h"],
            ),
            (
                "if a;then b;fi;if [[ a =~ (b|c d)$ ]];then c;fi\n",
                &["a", "b", "c"],
            ),
            ("a\r\nif b; then\r\n  c\r\nfi\r\n", &["a", "b", "c"]),
            ("#!/bin/sh\na \"${b:-it's}\"\nc\n", &["a", "c"]),
            ("a {b,c}{1..3} 2>&1 {d}>e &>f\ng\n", &["a", "g"]),
            ("a \\# b # $(c)\n#$(d)\ne\n", &["a", "e"]),
        ] {
            let found = calls(source)?;
            if found != expected {
                return Err(format!("{source}: {found:?}"));
            }
        }
        Ok(())
    }

    /// `source` acts only on the shell it runs in.
    #[test]
    fn sources_know_their_shell() -> Result<(), String> {
        for (source, end, conditional) in [
            (". a.sh\n", None, false),
            ("b && . a.sh\n", None, true),
            ("{ . a.sh; } && b\n", None, false),
            ("if b; then . a.sh; fi\n", None, true),
            ("(. a.sh; b)\n", Some(11), false),
            (". a.sh | b\n", Some(6), false),
            ("b | . a.sh\n", Some(10), false),
            ("b && . a.sh &\n", Some(11), true),
            ("coproc . a.sh\n", Some(13), false),
        ] {
            let parsed =
                read("x.sh", source.as_bytes()).ok_or_else(|| format!("given up: {source}"))?;
            let sites = parsed.facts.source_identities.unwrap_or_default();
            let [site] = &*sites else {
                return Err(format!("{source}: {sites:?}"));
            };
            let site = crate::domain::facts::BashSite::decode(&site.identity).ok_or("no site")?;
            if (site.end, site.conditional) != (end, conditional) {
                return Err(format!("{source}: {:?} {}", site.end, site.conditional));
            }
        }
        Ok(())
    }

    #[test]
    fn options_name_their_arms() -> Result<(), String> {
        let source =
            "while getopts 'ab:c' o; do\n case \"${o}\" in\n  a|x) f;;\n  b) g;;\n esac\ndone\n";
        let parsed = read("x.sh", source.as_bytes()).ok_or("given up")?;
        let options: Vec<(&str, &str, u32)> = parsed
            .facts
            .symbols
            .iter()
            .filter(|symbol| symbol.kind() == SymKind::Option)
            .map(|symbol| (symbol.name.as_str(), symbol.signature.as_str(), symbol.line))
            .collect();
        let expected = [
            ("-a", "arg=none;case=3", 1),
            ("-b", "arg=required;case=4", 1),
            ("-c", "arg=none;case=none", 1),
        ];
        (options == expected)
            .then_some(())
            .ok_or_else(|| format!("{options:?}"))
    }

    fn collect(folder: &Path, files: &mut Vec<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(folder) else {
            return;
        };
        for path in entries.flatten().map(|entry| entry.path()) {
            if path.is_dir() {
                collect(&path, files);
            } else if path
                .extension()
                .is_some_and(|extension| ["sh", "bash", "bats"].iter().any(|own| extension == *own))
            {
                files.push(path);
            }
        }
    }

    /// Every UTF-8 script of the corpora is read, with the facts of the engine wherever the
    /// grammar takes it.
    #[test]
    #[ignore = "needs the local corpus snapshots; run with --ignored"]
    fn corpus_matches_engine() -> Result<(), String> {
        let mut files = Vec::new();
        collect(Path::new(".cache/corpus-snapshots"), &mut files);
        if files.is_empty() {
            return Err("no shell corpus files".to_owned());
        }
        files.sort();
        let mut failures = Vec::new();
        for path in &files {
            let name = path.to_string_lossy();
            let source = std::fs::read(path).map_err(|error| error.to_string())?;
            if std::str::from_utf8(&source).is_err() {
                continue;
            }
            match check(&name, &source) {
                Ok(true) => {}
                Ok(false) if bash_takes(&prepared(&name, &source)) == Some(false) => {}
                Ok(false) => failures.push(format!("given up: {name}")),
                Err(difference) => failures.push(format!("{name}: {difference}")),
            }
        }
        eprintln!("corpus files={} failures={}", files.len(), failures.len());
        failures
            .is_empty()
            .then_some(())
            .ok_or_else(|| failures.join("\n"))
    }

    #[test]
    #[ignore = "measures the projects under READER_PROBE_ROOT; run with --ignored"]
    fn probe_projects() {
        for extension in ["sh", "bash", "bats", "zsh"] {
            probe(extension, check);
        }
    }
}
