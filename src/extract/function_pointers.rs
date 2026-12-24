//! Which functions the pointers of a C, C++ or Objective-C file hold: `.open = disk_open`,
//! `ops->open = disk_open`, `hook = on_visit`, `each(on_visit)`. A call through the pointer names
//! only the pointer. Read from the tokens, once for both extraction paths.

use super::fast::lexer::{Lexer, Tok, Token};
use crate::domain::c_parameters;
use crate::domain::facts::{
    Facts, FieldName, Fields, NO_ARITY, Ref, RefKind, SourceIdentity, SourceIdentityKind, SymKind,
};
use crate::domain::hash::{FastMap, FastSet};

const UNPAIRED: usize = usize::MAX;
/// Words that stand before a bracket or a name without being a type or a callee.
const KEYWORDS: [&str; 14] = [
    "return", "if", "while", "for", "switch", "sizeof", "case", "else", "do", "goto", "typeof",
    "_Alignof", "alignof", "defined",
];
const QUALIFIERS: [&str; 8] = [
    "const", "volatile", "static", "extern", "register", "struct", "union", "restrict",
];

/// One function in one pointer.
struct Slot<'s> {
    /// `T` member of a type, `V` variable or member of a variable, `L` variable declared here,
    /// `R` member of a named variable, `A` argument of a call.
    kind: char,
    owner: &'s str,
    /// Name of the member, `#2` for the third one, or the position of the argument.
    member: String,
    /// Token of the function.
    function: usize,
}

struct Reader<'s> {
    source: &'s str,
    tokens: Vec<Token>,
    pairs: Vec<usize>,
    /// Functions of this file.
    callable: FastSet<&'s str>,
    /// Constants, macros and types of this file, which are no functions.
    other: FastSet<&'s str>,
    slots: Vec<Slot<'s>>,
    /// Calls `(*hook)(..)` and `handlers[i](..)`: name token and the bytes of its receiver.
    calls: Vec<(usize, Option<(usize, usize)>)>,
    structs: Vec<Struct<'s>>,
}

/// A struct with members that point to functions.
struct Struct<'s> {
    /// Its tag and its typedef.
    names: Vec<&'s str>,
    /// `table` of `struct { .. } table[] = { .. }`.
    variable: Option<&'s str>,
    members: Vec<&'s str>,
    /// Tokens of the members that point to functions.
    pointers: Vec<usize>,
}

/// Adds the pointers, the uses of their functions and the calls through them.
pub fn add(source: &[u8], facts: &mut Facts) {
    let Ok(source) = std::str::from_utf8(source) else {
        return;
    };
    let names = |wanted: fn(SymKind) -> bool| -> FastSet<String> {
        let symbols = facts.symbols.iter().filter(|it| wanted(it.kind()));
        symbols.map(|symbol| symbol.name.to_string()).collect()
    };
    let callable = names(SymKind::is_callable);
    let other = names(|kind| !kind.is_callable());
    let mut reader = Reader {
        source,
        tokens: code_tokens(source, false),
        pairs: Vec::new(),
        callable: callable.iter().map(String::as_str).collect(),
        other: other.iter().map(String::as_str).collect(),
        slots: Vec::new(),
        calls: Vec::new(),
        structs: Vec::new(),
    };
    if !reader.pair() {
        // Two branches of an `#if` open one bracket each: the first branch alone is whole.
        reader.tokens = code_tokens(source, true);
        if !reader.pair() {
            return;
        }
    }
    reader.read();
    reader.report(facts);
}

/// The tokens without comments and preprocessor lines, of the first branch of every condition only
/// if `first_branch`.
pub(super) fn code_tokens(source: &str, first_branch: bool) -> Vec<Token> {
    let bytes = source.as_bytes();
    let mut skipped = 0_usize;
    let mut line = 0;
    let mut kept = Vec::new();
    // For each open condition whether a later branch of it is being read.
    let mut later: Vec<bool> = Vec::new();
    for token in Lexer::new_c(bytes) {
        let start = token.start as usize;
        if start < skipped || matches!(token.kind, Tok::LineComment | Tok::BlockComment) {
            continue;
        }
        if bytes[start] == b'#' && token.line != line {
            // `#define A \` goes on behind the line break.
            skipped = start;
            while let Some(end) = memchr::memchr(b'\n', &bytes[skipped..]) {
                skipped += end + 1;
                if !bytes[..skipped - 1].trim_ascii_end().ends_with(b"\\") {
                    break;
                }
            }
            if memchr::memchr(b'\n', &bytes[start..]).is_none() {
                skipped = bytes.len();
            }
            let directive = source[start + 1..skipped].trim_start();
            if directive.starts_with("if") {
                later.push(false);
            } else if directive.starts_with("el") {
                if let Some(later) = later.last_mut() {
                    *later = true;
                }
            } else if directive.starts_with("endif") {
                later.pop();
            }
            continue;
        }
        line = token.line;
        if first_branch && later.contains(&true) {
            continue;
        }
        kept.push(token);
    }
    kept
}

impl<'s> Reader<'s> {
    fn text(&self, at: usize) -> &'s str {
        self.tokens
            .get(at)
            .and_then(|token| self.source.get(token.start as usize..token.end as usize))
            .unwrap_or_default()
    }

    fn is_name(&self, at: usize) -> bool {
        self.tokens
            .get(at)
            .is_some_and(|token| token.kind == Tok::Word)
            && !KEYWORDS.contains(&self.text(at))
    }

    fn pair(&mut self) -> bool {
        if self.tokens.iter().any(|token| token.bad) {
            return false;
        }
        self.pairs = vec![UNPAIRED; self.tokens.len()];
        let mut open: Vec<usize> = Vec::new();
        for at in 0..self.tokens.len() {
            let closes = match self.text(at) {
                "(" | "[" | "{" => {
                    open.push(at);
                    continue;
                }
                ")" => "(",
                "]" => "[",
                "}" => "{",
                _ => continue,
            };
            // Branches of `#if` can open a bracket twice: such a file has no safe reading.
            match open.pop() {
                Some(opener) if self.text(opener) == closes => {
                    self.pairs[opener] = at;
                    self.pairs[at] = opener;
                }
                _ => return false,
            }
        }
        open.is_empty()
    }

    fn before(&self, at: usize) -> &'s str {
        at.checked_sub(1).map_or("", |at| self.text(at))
    }

    fn read(&mut self) {
        for at in 0..self.tokens.len() {
            match self.text(at) {
                "=" if self.text(at + 1) != "="
                    && !matches!(
                        self.before(at),
                        "=" | "!" | "<" | ">" | "+" | "-" | "*" | "/" | "%" | "&" | "|" | "^"
                    ) =>
                {
                    self.assignment(at);
                }
                "(" => self.bracket(at),
                "[" => {
                    let close = self.pairs[at];
                    if self.text(close + 1) == "(" && at > 0 && self.is_name(at - 1) {
                        let receiver = self.receiver(at - 1);
                        let declares = receiver.is_none() && self.types_before(at - 1).is_some();
                        if !declares {
                            self.calls.push((at - 1, receiver));
                        }
                    }
                }
                "{" => self.structure(at),
                _ => {}
            }
        }
    }

    /// `hook = f`, `ops->open = f`, `struct file_ops disk = { .. }`, `int (*pick)(int) = f`.
    fn assignment(&mut self, sign: usize) {
        let Some(mut left) = sign.checked_sub(1) else {
            return;
        };
        let mut array = false;
        let mut declares = false;
        if self.text(left) == ")" {
            // `int (*pick)(int) = f`
            let parameters = self.pairs[left];
            let Some(close) = parameters.checked_sub(1).filter(|&at| self.text(at) == ")") else {
                return;
            };
            left = close - 1;
            declares = true;
        }
        while self.text(left) == "]" {
            array = true;
            let Some(name) = self.pairs[left].checked_sub(1) else {
                return;
            };
            left = name;
        }
        if !self.is_name(left) {
            return;
        }
        let name = self.text(left);
        let member = matches!(self.before(left), "." | ">");
        if self.text(sign + 1) == "{" {
            if !member {
                let declared = self.types_before(left);
                self.initializer(sign + 1, declared, Some(name), array);
            }
            return;
        }
        // A designator belongs to its initializer list.
        if member && self.before(left) == "." && matches!(self.before(left - 1), "{" | "," | "]") {
            return;
        }
        let functions = self.functions(sign + 1);
        if functions.is_empty() {
            return;
        }
        let (kind, owner, member) = if member {
            let Some((start, end)) = self.receiver(left) else {
                return;
            };
            // `ops->open = f`: the type of `ops` is that of its declaration.
            let owner = self.source[start..end].trim();
            if !owner
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
            {
                return;
            }
            ('R', owner, name.to_owned())
        } else {
            let declares = declares || self.types_before(left).is_some();
            (if declares { 'L' } else { 'V' }, name, String::new())
        };
        self.slots
            .extend(functions.into_iter().map(|function| Slot {
                kind,
                owner,
                member: member.clone(),
                function,
            }));
    }

    /// Bytes of the expression in front of the member `at`: `ctx->ops` of `ctx->ops->open`.
    fn receiver(&self, at: usize) -> Option<(usize, usize)> {
        let mut end = match self.before(at) {
            "." => at.checked_sub(2)?,
            ">" if self.before(at - 1) == "-" => at.checked_sub(3)?,
            _ => return None,
        };
        let last = self.tokens[end].end as usize;
        loop {
            while matches!(self.text(end), "]" | ")") {
                end = self.pairs[end];
                if self.before(end) != "]" && !end.checked_sub(1).is_some_and(|at| self.is_name(at))
                {
                    return Some((self.tokens[end].start as usize, last));
                }
                end -= 1;
            }
            end = match self.before(end) {
                "." => end.checked_sub(2)?,
                ">" if self.before(end - 1) == "-" => end.checked_sub(3)?,
                _ => return Some((self.tokens[end].start as usize, last)),
            };
        }
    }

    /// The type word of the declaration of the name at `at`.
    fn types_before(&self, at: usize) -> Option<&'s str> {
        let mut at = at.checked_sub(1)?;
        while matches!(self.text(at), "*") || QUALIFIERS.contains(&self.text(at)) {
            if matches!(self.text(at), "struct" | "union") {
                return None;
            }
            at = at.checked_sub(1)?;
        }
        self.is_name(at).then(|| self.text(at))
    }

    /// The functions that the value at `at` can be: `f`, `&f`, `(cast) f`, `a ? f : g`.
    fn functions(&self, first: usize) -> Vec<usize> {
        let mut found = Vec::new();
        let mut starts = vec![first];
        let mut at = first;
        while !matches!(self.text(at), "" | ";" | "," | "}" | ")" | "]") {
            if self.pairs[at] != UNPAIRED {
                at = self.pairs[at];
            } else if self.text(at) == "?" {
                starts = vec![at + 1];
            } else if self.text(at) == ":" && self.text(at + 1) == ":" {
                // `Env::Default` names a member, not `Env`.
                at += 1;
            } else if self.text(at) == ":" {
                starts.push(at + 1);
            }
            at += 1;
        }
        let end = at;
        for start in starts {
            let mut at = start;
            loop {
                match self.text(at) {
                    "&" => at += 1,
                    // A cast is followed by its operand, a bracket around a value is not.
                    "(" if self.is_name(self.pairs[at] + 1)
                        || matches!(self.text(self.pairs[at] + 1), "&" | "(") =>
                    {
                        at = self.pairs[at] + 1;
                    }
                    "(" if self.pairs[at] == at + 2 => at += 1,
                    _ => break,
                }
            }
            let ends = at + 1 == end
                || matches!(self.text(at + 1), ")" | "}" | "," | ";")
                || self.text(at + 1) == ":" && self.text(at + 2) != ":";
            if self.is_name(at) && ends && self.may_be_function(at) {
                found.push(at);
            }
        }
        found
    }

    fn may_be_function(&self, at: usize) -> bool {
        let name = self.text(at);
        self.callable.contains(name)
            || !self.other.contains(name)
                && name != "NULL"
                && name.bytes().any(|byte| byte.is_ascii_lowercase())
                && !matches!(name, "true" | "false" | "nullptr" | "this" | "nil" | "self")
    }

    /// `{ .open = f, .. }`, `{ f, g }` and `{ { "add", f }, .. }`.
    fn initializer(
        &mut self,
        open: usize,
        declared: Option<&'s str>,
        variable: Option<&'s str>,
        array: bool,
    ) {
        let close = self.pairs[open];
        let mut at = open + 1;
        let mut position = 0_usize;
        while at < close {
            let start = at;
            // `[KIND] = ` and `.name = ` in front of the value.
            let mut value = at;
            let mut name = None;
            if self.text(value) == "[" {
                value = self.pairs[value] + 1;
            }
            if self.text(value) == "." && self.is_name(value + 1) {
                name = Some(self.text(value + 1));
                value += 2;
            }
            if self.text(value) == "=" {
                value += 1;
            }
            let direct = name.is_some() || value == start || array;
            if self.text(value) == "{" {
                // Only the elements of an array have the declared type.
                if array && name.is_none() {
                    self.initializer(value, declared, variable, false);
                }
            } else if direct {
                let designated = name.is_some();
                let member = match name {
                    Some(name) => name.to_owned(),
                    None if array => String::new(),
                    None => format!("#{position}"),
                };
                for function in self.functions(value) {
                    // The third name of a table is mostly data; a function of the file is not.
                    if !designated && !self.callable.contains(self.text(function)) {
                        continue;
                    }
                    if let Some(owner) = declared.filter(|_| !member.is_empty()) {
                        let member = member.clone();
                        self.slots.push(Slot {
                            kind: 'T',
                            owner,
                            member,
                            function,
                        });
                    }
                    if let Some(owner) = variable {
                        let member = match declared {
                            Some(declared) if name.is_none() => format!("{declared}{member}"),
                            _ => member.clone(),
                        };
                        let member = if array && name.is_none() {
                            String::new()
                        } else {
                            member
                        };
                        self.slots.push(Slot {
                            kind: 'V',
                            owner,
                            member,
                            function,
                        });
                    }
                }
            }
            while at < close && self.text(at) != "," {
                if self.pairs[at] != UNPAIRED {
                    at = self.pairs[at];
                }
                at += 1;
            }
            at += 1;
            position += 1;
        }
    }

    /// Calls `each(f)`, `(*hook)(..)` and compound literals `(struct file_ops){ .. }`.
    fn bracket(&mut self, open: usize) {
        let close = self.pairs[open];
        let callee = open.checked_sub(1).filter(|&at| self.is_name(at));
        if let Some(callee) = callee {
            // `int (open)(const char *path)` declares `open`.
            if self.text(close + 1) == "(" {
                return;
            }
            let mut at = open + 1;
            let mut position = 0_usize;
            while at < close {
                let value = at + usize::from(self.text(at) == "&");
                // Functions of the file and names that `report` finds to be parameters.
                if matches!(self.text(value + 1), "," | ")")
                    && self.is_name(value)
                    && !self.other.contains(self.text(value))
                {
                    self.slots.push(Slot {
                        kind: 'A',
                        owner: self.text(callee),
                        member: position.to_string(),
                        function: value,
                    });
                }
                while at < close && self.text(at) != "," {
                    if self.pairs[at] != UNPAIRED {
                        at = self.pairs[at];
                    }
                    at += 1;
                }
                at += 1;
                position += 1;
            }
            return;
        }
        match self.text(close + 1) {
            "{" if self.is_name(close - 1)
                && (open + 1 == close - 1
                    || (open + 1..close - 1).all(|at| QUALIFIERS.contains(&self.text(at))))
                && !KEYWORDS.contains(&self.before(open))
                && self.before(open) != ")" =>
            {
                let declared = self.text(close - 1);
                self.initializer(close + 1, Some(declared), None, false);
            }
            // `int (*open)(..)` declares, `(*open)(..)` calls.
            "(" if self.text(open + 1) == "*"
                && self.is_name(close - 1)
                && !matches!(self.before(open), "*")
                && !(open > 0 && self.is_name(open - 1)) =>
            {
                self.calls.push((close - 1, self.receiver(close - 1)));
            }
            _ => {}
        }
    }

    /// The members of `struct file_ops { .. }` or `typedef struct { .. } command;`.
    fn structure(&mut self, open: usize) {
        let mut head = open;
        let mut names = Vec::new();
        if self.is_name(head.wrapping_sub(1)) && !QUALIFIERS.contains(&self.before(head)) {
            names.push(self.before(head));
            head -= 1;
        }
        if !matches!(self.before(head), "struct" | "union") {
            return;
        }
        let close = self.pairs[open];
        if head >= 2 && self.text(head - 2) == "typedef" && self.is_name(close + 1) {
            names.push(self.text(close + 1));
        }
        let variable = (names.len() < 2 && self.is_name(close + 1))
            .then(|| self.text(close + 1))
            .filter(|name| names.last() != Some(name));
        let mut members = Vec::new();
        let mut pointers = Vec::new();
        let mut at = open + 1;
        while at < close {
            // One declarator ends at a comma or semicolon outside brackets.
            let mut name = None;
            let mut fixed = false;
            while at < close && !matches!(self.text(at), "," | ";") {
                match self.text(at) {
                    "(" if self.text(at + 1) == "*" && !fixed => {
                        let end = self.pairs[at];
                        let inner = (at + 2..end)
                            .find(|&at| self.is_name(at) && !QUALIFIERS.contains(&self.text(at)));
                        if self.text(end + 1) == "(" {
                            pointers.extend(inner);
                        }
                        name = inner;
                        fixed = true;
                    }
                    ":" => fixed = true,
                    _ if self.is_name(at) && !fixed => name = Some(at),
                    _ => {}
                }
                if self.pairs[at] != UNPAIRED {
                    at = self.pairs[at];
                }
                at += 1;
            }
            members.push(name.map_or("", |name| self.text(name)));
            at += 1;
        }
        if !pointers.is_empty() {
            self.structs.push(Struct {
                names,
                variable,
                members,
                pointers,
            });
        }
    }

    fn report(self, facts: &mut Facts) {
        let scope_of = |facts: &Facts, line: u32| -> Option<u32> {
            facts
                .symbols
                .iter()
                .enumerate()
                .filter(|(_, symbol)| {
                    symbol.line <= line
                        && line <= symbol.end_line
                        && !matches!(symbol.kind(), SymKind::Macro)
                })
                .min_by_key(|(_, symbol)| symbol.end_line - symbol.line)
                .and_then(|(index, _)| u32::try_from(index).ok())
        };
        let mut known: FastSet<u32> = facts.refs.iter().map(|reference| reference.byte).collect();
        let mut lines: Vec<String> = Vec::new();
        let mut scopes: FastMap<u32, Option<u32>> = FastMap::default();
        let mut scope =
            |facts: &Facts, line: u32| *scopes.entry(line).or_insert_with(|| scope_of(facts, line));
        let mut refs = Vec::new();
        for slot in &self.slots {
            let token = self.tokens[slot.function];
            let scope = scope(facts, token.line);
            let function = self.text(slot.function);
            // `void on(visit_fn fn) { hook = fn; }`: whatever the callers of `on` pass.
            let callable = scope
                .map(|scope| &facts.symbols[scope as usize])
                .filter(|symbol| symbol.kind().is_callable());
            let enclosing = callable.is_some();
            let passed =
                callable.and_then(|symbol| c_parameters::position(&symbol.signature, function));
            let passed = match passed {
                Some(parameter) if !parameter.may_point => continue,
                passed => passed.map(|parameter| parameter.position),
            };
            // `- (void)put:(Row *)row`
            let is_message_part = |name: &str| {
                callable.is_some_and(|symbol| {
                    symbol.kind() == SymKind::Method
                        && symbol
                            .signature
                            .split(|ch: char| !(ch.is_alphanumeric() || ch == '_'))
                            .any(|word| word == name)
                })
            };
            let is_local = |name: &str| {
                facts
                    .bindings
                    .iter()
                    .any(|it| it.scope.is_some() && it.scope == scope && *it.name == *name)
            };
            if passed.is_none()
                && (slot.kind == 'A' && !self.callable.contains(function)
                    || is_local(function)
                    || is_message_part(function))
            {
                continue;
            }
            if passed.is_none() && known.insert(token.start) {
                refs.push(Ref {
                    kind: RefKind::Value,
                    name: function.into(),
                    qualifier: None,
                    scope,
                    line: token.line,
                    byte: token.start,
                    arity: NO_ARITY,
                });
            }
            let (kind, owner) = match slot.kind {
                'R' => {
                    let declared = facts.bindings.iter().rfind(|binding| {
                        *binding.name == *slot.owner
                            && binding.line <= token.line
                            && (binding.scope.is_none() || binding.scope == scope)
                    });
                    let Some(declared) = declared else { continue };
                    ('T', declared.type_name.to_string())
                }
                // `visit_fn hook;` in the function or its parameters, else a global one.
                'V' | 'L' if enclosing => {
                    let local = slot.kind == 'L' || is_local(slot.owner);
                    (if local { 'L' } else { 'V' }, slot.owner.to_owned())
                }
                'L' => ('V', slot.owner.to_owned()),
                kind => (kind, slot.owner.to_owned()),
            };
            let member = &slot.member;
            // Only a local variable and a parameter belong to one function.
            let place = scope
                .filter(|_| kind == 'L' || passed.is_some())
                .map_or(String::new(), |it| it.to_string());
            let function = passed.map_or(function.to_owned(), |position| format!("@{position}"));
            lines.push(format!("{kind}\t{place}\t{owner}\t{member}\t{function}"));
        }
        for (name, receiver) in &self.calls {
            let token = self.tokens[*name];
            if !known.insert(token.start) {
                continue;
            }
            let qualifier = receiver.map(|(start, end)| self.source[start..end].replace("->", "."));
            refs.push(Ref {
                kind: RefKind::Call,
                name: self.text(*name).into(),
                qualifier: qualifier.map(|text| text.as_str().into()),
                scope: scope(facts, token.line),
                line: token.line,
                byte: token.start,
                arity: NO_ARITY,
            });
        }
        for Struct {
            names,
            variable,
            members,
            pointers,
        } in &self.structs
        {
            let members = members.join(",");
            for name in names {
                lines.push(format!("O\t\t{name}\t\t{members}"));
            }
            if let Some(variable) = variable {
                lines.push(format!("O\t\t={variable}\t\t{members}"));
            }
            let line = self.tokens[pointers[0]].line;
            let owner = facts.symbols.iter().position(|symbol| {
                symbol.kind().is_type()
                    && symbol.line <= line
                    && line <= symbol.end_line
                    && names.contains(&symbol.name.as_str())
            });
            let Some(owner) = owner.and_then(|owner| u32::try_from(owner).ok()) else {
                continue;
            };
            let position = match facts.fields.iter().position(|it| it.owner == owner) {
                Some(position) => position,
                None => {
                    facts.fields.push(Fields {
                        owner,
                        names: Vec::new(),
                        types: Vec::new(),
                    });
                    facts.fields.len() - 1
                }
            };
            let fields = &mut facts.fields[position];
            for &pointer in pointers {
                let name = FieldName::Text(self.text(pointer).to_owned());
                if !fields.names.contains(&name) {
                    fields.names.push(name);
                    fields.types.push(String::new());
                }
            }
        }
        facts.refs.extend(refs);
        lines.sort();
        lines.dedup();
        if !lines.is_empty() {
            let mut all = facts
                .source_identities
                .take()
                .unwrap_or_default()
                .into_vec();
            all.push(SourceIdentity {
                kind: SourceIdentityKind::FunctionPointers,
                index: 0,
                identity: lines.join("\n"),
            });
            all.sort_by_key(|identity| (identity.kind, identity.index));
            facts.source_identities = Some(all.into_boxed_slice());
        }
    }
}
