//! Zig types that a function returns (`fn Pool(T: type) type`), result types, fields, and the
//! types of values and captures: `var pool = try Pool(u8).init(1)`, `for (rows) |*row|`.

use super::constant_reads::{Scopes, line_symbol, value};
use super::engine::Spans;
use super::fast::lexer::{Lexer, Tok, Token};
use super::token_text::TokenText;
use crate::domain::facts::{
    self, Binding, Facts, FieldName, Fields, NO_BYTE, Ref, RefKind, SymKind, Symbol,
};
use crate::domain::hash::{FastMap, FastSet};
use crate::domain::name::Name;

struct Words<'t>(TokenText<'t>);

impl<'t> std::ops::Deref for Words<'t> {
    type Target = TokenText<'t>;

    fn deref(&self) -> &TokenText<'t> {
        &self.0
    }
}

pub(super) fn add(path: &str, source: &str, spans: &Spans, facts: &mut Facts) {
    // A line `\\text` belongs to a string of several lines and holds no code.
    let mut code = String::with_capacity(source.len());
    for line in source.split_inclusive('\n') {
        if line.trim_start().starts_with("\\\\") {
            code.extend(
                line.bytes()
                    .map(|byte| if byte == b'\n' { '\n' } else { ' ' }),
            );
        } else {
            code.push_str(line);
        }
    }
    // `!headers.has(name)`: the grammar takes the sign for a part of the receiver.
    for reference in &mut facts.refs {
        let qualifier = reference.qualifier.as_deref();
        if let Some(receiver) = qualifier.and_then(|text| text.strip_prefix('!')) {
            reference.qualifier = Some(receiver.trim_start().into());
        }
    }
    let tokens: Vec<Token> = Lexer::new(code.as_bytes())
        .filter(|token| !matches!(token.kind, Tok::LineComment | Tok::BlockComment))
        .collect();
    let words = Words(TokenText {
        text: &code,
        tokens,
    });
    type_functions(facts);
    let scopes = Scopes::new(spans);
    words.functions(spans, facts);
    let whole = words.file_type(path, facts);
    words.fields(&scopes, whole, facts);
    words.literals(&scopes, facts);
    let elements = words.elements();
    let mut bindings: Vec<Binding> = Vec::new();
    for at in 0..words.tokens.len() {
        match words.at(at) {
            "const" | "var" if words.is_word(at + 1) => {
                let name = at + 1;
                let typed = (words.at(name + 1) == ":")
                    .then(|| words.written_type(name + 2))
                    .flatten();
                if let Some((written, _)) = typed {
                    bindings.push(words.binding(&scopes, name, written, true, None));
                } else if words.at(name + 1) == "="
                    // `const Row = store.Row;` names a type, no value.
                    && !words.at(name).starts_with(|ch: char| ch.is_ascii_uppercase())
                    && let Some((path, end)) = words.path(name + 2)
                {
                    let done = matches!(words.at(end), ";" | "catch" | "orelse");
                    let made = words.at(end) == "{"
                        && !path.ends_with(')')
                        && !matches!(
                            path.as_str(),
                            "struct"
                                | "enum"
                                | "union"
                                | "opaque"
                                | "error"
                                | "if"
                                | "switch"
                                | "blk"
                                | "for"
                                | "while"
                                | "comptime"
                        );
                    if made {
                        bindings.push(words.binding(&scopes, name, path, true, None));
                    } else if done && let Some(written) = path_type(&path) {
                        bindings.push(words.binding(&scopes, name, written, false, None));
                    }
                }
            }
            "if" | "while" | "for" if words.at(at + 1) == "(" => {
                bindings.extend(words.capture(at, &scopes, &elements));
            }
            _ => {}
        }
    }
    words.instances(&scopes, facts);
    // `const len = self.len;` reads like `const Row = store.Row;` for the grammar query.
    let modules: FastSet<Name> = facts
        .imports
        .iter()
        .filter(|import| import.names.is_empty())
        .filter_map(|import| import.alias)
        .collect();
    facts.imports.retain(|import| {
        let written = |name: &Name| name.starts_with(|ch: char| ch.is_ascii_uppercase());
        import.names.is_empty()
            || import.spec.contains('.')
            || modules.contains(&import.spec)
            || import.alias.as_ref().is_some_and(written)
    });
    let (own_file, owners) = words.own_names(spans, &scopes, &facts.symbols);
    for import in &mut facts.imports {
        if !import.names.is_empty() && own_file.is_some_and(|name| import.spec == name) {
            import.spec = facts::ZIG_OWN_FILE.into();
        }
    }
    // The grammar takes the type of `const row: Row = .init()` for the name.
    let found: FastSet<(u32, Name)> = bindings
        .iter()
        .map(|found| (found.line, found.name))
        .collect();
    facts.bindings.retain(|known| {
        !known.type_name.starts_with('.') && !found.contains(&(known.line, known.name))
    });
    facts.bindings.extend(bindings);
    if owners.is_empty() {
        return;
    }
    let symbols = &facts.symbols;
    // `Tree.Node`: a file can have several types of one name.
    let path_of = |at: u32| {
        let mut path = symbols[at as usize].name.to_string();
        let mut around = symbols[at as usize].parent;
        while let Some(outer) = around.and_then(|outer| symbols.get(outer as usize))
            && outer.kind().is_type()
        {
            path = format!("{}.{path}", outer.name);
            around = outer.parent;
        }
        path
    };
    let own = |scope: Option<u32>, byte: u32, path: &str| {
        let (head, rest) = path.split_at(path.find('.').unwrap_or(path.len()));
        let named = owners.get(head)?;
        // A result has no byte of its own, its function has.
        let byte = if byte == NO_BYTE {
            let span = scope.and_then(|scope| spans.get(scope as usize));
            span.map_or(0, |&(start, _)| start)
        } else {
            byte as usize
        };
        let owner = innermost(named, byte)?;
        let mut class = scope;
        while let Some(at) = class
            && let Some(symbol) = symbols.get(at as usize)
            && !symbol.kind().is_type()
        {
            class = symbol.parent;
        }
        let word = match owner {
            // The resolver takes `Self` for the innermost type.
            Owner::Type(at) if class == Some(at) => "Self",
            Owner::Type(at) => return Some(format!("{}{rest}", path_of(at))),
            Owner::File if head != "Self" || class.is_none() || class == whole => return None,
            Owner::File => {
                whole.map_or(facts::ZIG_OWN_FILE, |at| symbols[at as usize].name.as_str())
            }
            Owner::Unnamed => "@Unnamed",
        };
        (word != head).then(|| format!("{word}{rest}"))
    };
    outer_fields(&mut facts.fields, spans, &owners, path_of);
    for binding in &mut facts.bindings {
        if let Some(path) = own(
            binding.scope,
            binding.value_byte,
            binding.type_name.as_str(),
        ) {
            binding.type_name = path.into();
        }
    }
    for reference in &mut facts.refs {
        if let Some(qualifier) = reference.qualifier
            && let Some(path) = own(reference.scope, reference.byte, qualifier.as_str())
        {
            reference.qualifier = Some(path.into());
        }
    }
}

/// Fields that name their type or one around it by `@This()`: `queue: *Self` in a `Reader` inside
/// of the queue. The resolver reads a field without the place it stands at.
fn outer_fields(
    fields: &mut [Fields],
    spans: &Spans,
    owners: &FastMap<&str, Vec<Reach>>,
    path_of: impl Fn(u32) -> String,
) {
    for group in fields {
        let Some(&(start, _)) = spans.get(group.owner as usize) else {
            continue;
        };
        for written in &mut group.types {
            let (head, rest) = written.split_at(written.find('.').unwrap_or(written.len()));
            let Some(named) = owners.get(head) else {
                continue;
            };
            // The braces of the type stand behind its start, so its own name comes first.
            let next = named.partition_point(|reach| reach.start <= start);
            let own = named
                .get(next)
                .map(|reach| reach.owner)
                .filter(|owner| matches!(owner, Owner::Type(at) if *at == group.owner));
            if let Some(Owner::Type(at)) = own.or_else(|| innermost(named, start)) {
                *written = format!("{}{rest}", path_of(at));
            }
        }
    }
}

/// What `const Name = @This();` stands for.
#[derive(Clone, Copy)]
enum Owner {
    File,
    /// A type with a name.
    Type(u32),
    /// `run(struct { const Ctx = @This(); .. })`
    Unnamed,
}

/// The part of the file in which such a name counts.
struct Reach {
    start: usize,
    end: usize,
    owner: Owner,
    /// The next one around it.
    around: Option<usize>,
}

/// The owner that a name has at a byte.
fn innermost(reaches: &[Reach], byte: usize) -> Option<Owner> {
    let mut at = reaches
        .partition_point(|reach| reach.start <= byte)
        .checked_sub(1);
    while let Some(index) = at
        && reaches[index].end <= byte
    {
        at = reaches[index].around;
    }
    at.map(|index| reaches[index].owner)
}

/// `fn Pool(comptime T: type) type` declares a type, its functions are methods.
fn type_functions(facts: &mut Facts) {
    for index in 0..facts.symbols.len() {
        let symbol = &facts.symbols[index];
        if symbol.kind() == SymKind::Fn && symbol.signature.ends_with(") type") {
            facts.symbols[index].kind = Some(SymKind::Struct);
        }
        let Some(parent) = facts.symbols[index].parent else {
            continue;
        };
        let parent = &facts.symbols[parent as usize];
        if parent.kind().is_type() && facts.symbols[index].kind() == SymKind::Fn {
            let owner = parent.name;
            let symbol = &mut facts.symbols[index];
            symbol.kind = Some(SymKind::Method);
            symbol.owner = owner;
        }
    }
}

/// The type or call that a path of names and calls stands for as a value.
fn path_type(path: &str) -> Option<String> {
    if path.ends_with("()") {
        return Some(path.to_owned());
    }
    (path != "undefined" && path != "null" && !path.starts_with(|ch: char| ch.is_ascii_digit()))
        .then(|| format!("{}{path}", facts::TYPEOF_PREFIX))
}

impl Words<'_> {
    /// Result types: `fn load() !?*Row` gives a `Row`.
    fn functions(&self, spans: &Spans, facts: &mut Facts) {
        let mut results: Vec<Binding> = Vec::new();
        for (index, &(start, _)) in spans.iter().enumerate() {
            let Some(symbol) = facts.symbols.get(index) else {
                break;
            };
            if !symbol.kind().is_callable() {
                continue;
            }
            let from = self
                .tokens
                .partition_point(|token| (token.start as usize) < start);
            let Some(open) =
                (from..self.tokens.len().min(from + 8)).find(|&at| self.at(at) == "(" && at > from)
            else {
                continue;
            };
            let Some(mut result) = self.behind(open) else {
                continue;
            };
            while matches!(self.at(result), "align" | "callconv" | "linksection")
                && let Some(behind) = self.behind(result + 1)
            {
                result = behind;
            }
            let Some((written, _)) = self.written_type(result) else {
                continue;
            };
            results.push(Binding {
                scope: u32::try_from(index).ok(),
                name: String::new().into(),
                type_name: written.into(),
                line: symbol.line,
                visibility: None,
                value_byte: NO_BYTE,
                declared: true,
            });
        }
        let known: FastSet<Option<u32>> = results.iter().map(|result| result.scope).collect();
        facts
            .bindings
            .retain(|binding| !binding.name.is_empty() || !known.contains(&binding.scope));
        facts.bindings.extend(results);
    }

    /// `pub const Names = Map([]const u8);` names one form of a type that a function returns.
    fn instances(&self, scopes: &Scopes<'_>, facts: &mut Facts) {
        let upper = |name: &str| name.starts_with(|ch: char| ch.is_ascii_uppercase());
        let mut depth = 0_i32;
        for at in 0..self.tokens.len() {
            match self.at(at) {
                "{" => depth += 1,
                "}" => depth -= 1,
                _ => {}
            }
            if depth != 0
                || self.at(at) != "const"
                || !upper(self.at(at + 1))
                || self.at(at + 2) != "="
            {
                continue;
            }
            let Some((path, end)) = self.path(at + 3) else {
                continue;
            };
            let Some(made) = path.strip_suffix("()").filter(|made| {
                self.at(end) == ";"
                    && !made.contains('(')
                    && made.rsplit('.').next().is_some_and(upper)
            }) else {
                continue;
            };
            let name = self.tokens[at + 1];
            if facts
                .symbols
                .iter()
                .any(|symbol| symbol.name.as_str() == self.at(at + 1))
            {
                continue;
            }
            let mut symbol = line_symbol(
                self.text,
                SymKind::Alias,
                self.at(at + 1),
                self.tokens[at].start as usize,
                name.line,
                '/',
            );
            symbol.exported = at > 0 && self.at(at - 1) == "pub";
            symbol.parent = scopes.at(name.start as usize);
            let scope = u32::try_from(facts.symbols.len()).ok();
            facts.bindings.push(Binding {
                scope,
                name: String::new().into(),
                type_name: made.into(),
                line: name.line,
                visibility: None,
                value_byte: NO_BYTE,
                declared: true,
            });
            facts.symbols.push(symbol);
        }
    }

    /// The names of `@This()`: the one of the file, and all with the part they count in.
    fn own_names(
        &self,
        spans: &Spans,
        scopes: &Scopes<'_>,
        symbols: &[Symbol],
    ) -> (Option<&str>, FastMap<&str, Vec<Reach>>) {
        let mut file = None;
        let mut names: FastMap<&str, Vec<Reach>> = FastMap::default();
        // Open braces with their byte, whether they hold a type, and the names made in them.
        let mut open: Vec<(usize, bool, Vec<&str>)> = Vec::new();
        for at in 0..self.tokens.len() {
            let start = self.tokens[at].start as usize;
            match self.at(at) {
                "{" => open.push((start, self.holds_type(at), Vec::new())),
                "}" => {
                    for name in open.pop().map(|(_, _, made)| made).unwrap_or_default() {
                        // The names of the braces inside have their end.
                        if let Some(reach) = names
                            .get_mut(name)
                            .and_then(|all| all.iter_mut().rev().find(|one| one.end == usize::MAX))
                        {
                            reach.end = start;
                        }
                    }
                }
                "const"
                    if self.at(at + 2) == "="
                        && self.at(at + 3) == "@"
                        && self.at(at + 4) == "This" =>
                {
                    let name = self.at(at + 1);
                    let class = scopes.at(start).filter(|&class| {
                        let from = spans[class as usize].0;
                        let types = open
                            .iter()
                            .filter(|(brace, holds, _)| *holds && *brace >= from);
                        symbols[class as usize].kind().is_type() && types.count() == 1
                    });
                    let (from, owner) = match (open.last_mut(), class) {
                        (None, _) => {
                            file = file.or(Some(name));
                            (0, Owner::File)
                        }
                        (Some((brace, _, made)), class) => {
                            made.push(name);
                            (*brace, class.map_or(Owner::Unnamed, Owner::Type))
                        }
                    };
                    names.entry(name).or_default().push(Reach {
                        start: from,
                        end: usize::MAX,
                        owner,
                        around: None,
                    });
                }
                _ => {}
            }
        }
        for reaches in names.values_mut() {
            reaches.sort_by_key(|reach| reach.start);
            for index in 1..reaches.len() {
                let mut around = Some(index - 1);
                while let Some(outer) = around
                    && reaches[outer].end <= reaches[index].start
                {
                    around = reaches[outer].around;
                }
                reaches[index].around = around;
            }
        }
        (file, names)
    }

    /// Whether the brace at `open` is the one of `struct {`, `enum(u8) {`, `union(enum(u8)) {`.
    fn holds_type(&self, open: usize) -> bool {
        let mut at = open;
        if at > 0 && self.at(at - 1) == ")" {
            let mut depth = 0usize;
            // The type of the tag is short.
            for back in (at.saturating_sub(16)..at).rev() {
                match self.at(back) {
                    ")" => depth += 1,
                    "(" => {
                        depth -= 1;
                        if depth == 0 {
                            at = back;
                            break;
                        }
                    }
                    _ => {}
                }
            }
        }
        at > 0 && matches!(self.at(at - 1), "struct" | "enum" | "union" | "opaque")
    }

    fn is_field(&self, at: usize) -> bool {
        self.at(at + 1) == ":"
            && self.is_word(at)
            && (at == 0 || matches!(self.at(at - 1), "{" | "," | ";" | "}"))
    }

    /// A file with fields is a type: `const Server = @This();`, else named like the file. Its
    /// functions are methods.
    fn file_type(&self, path: &str, facts: &mut Facts) -> Option<u32> {
        let (mut depth, mut field, mut named) = (0_i32, None, None);
        for at in 0..self.tokens.len() {
            match self.at(at) {
                "{" | "(" | "[" => depth += 1,
                "}" | ")" | "]" => depth -= 1,
                "const" if depth == 0 && self.at(at + 2) == "=" && self.at(at + 3) == "@" => {
                    if self.at(at + 4) == "This" && named.is_none() {
                        named = Some(at);
                    }
                }
                _ if depth == 0 && field.is_none() && self.is_field(at) => field = Some(at),
                _ => {}
            }
        }
        let field = field?;
        let stem = path.rsplit('/').next()?.strip_suffix(".zig")?;
        let name = named
            .map(|at| self.at(at + 1))
            .filter(|name| *name != "Self")
            .unwrap_or(stem);
        let token = self.tokens[named.unwrap_or(field)];
        let mut symbol = line_symbol(
            self.text,
            SymKind::Struct,
            name,
            token.start as usize,
            token.line,
            '/',
        );
        symbol.signature = format!("const {name} = {}", facts::ZIG_FILE_TYPE).into();
        symbol.exported = true;
        let whole = u32::try_from(facts.symbols.len()).ok()?;
        for known in &mut facts.symbols {
            if known.parent.is_none()
                && known.kind() == SymKind::Fn
                && known.flags & facts::FLAG_TEST == 0
            {
                known.kind = Some(SymKind::Method);
                known.owner = name.into();
                known.parent = Some(whole);
            }
        }
        facts.symbols.push(symbol);
        Some(whole)
    }

    /// `const row: Row = .init();` and `return .init();` of a function with the result `Row`.
    fn literals(&self, scopes: &Scopes<'_>, facts: &mut Facts) {
        let mut found: Vec<Ref> = Vec::new();
        for at in 1..self.tokens.len() {
            if self.at(at) != "." || !self.is_word(at + 1) || self.at(at + 2) != "(" {
                continue;
            }
            let mut before = at - 1;
            if self.at(before) == "try" && before > 0 {
                before -= 1;
            }
            let start = self.tokens[at + 1].start;
            let scope = scopes.at(start as usize);
            let class = match self.at(before) {
                "return" => {
                    let result = facts.bindings.iter().find(|known| {
                        known.scope == scope && scope.is_some() && known.name.is_empty()
                    });
                    result.map(|known| known.type_name.to_string())
                }
                // `row: Row =`, at most a few words back
                "=" => (before.saturating_sub(16)..before)
                    .rev()
                    .take_while(|&index| !matches!(self.at(index), ";" | "{" | "}" | "=" | ","))
                    .find(|&index| self.at(index) == ":")
                    .and_then(|colon| self.written_type(colon + 1))
                    .map(|(written, _)| written),
                _ => None,
            };
            let Some(class) = class else {
                continue;
            };
            let name = self.at(at + 1);
            facts
                .refs
                .retain(|known| known.byte != start || known.kind != RefKind::Call);
            let mut call = value(name, Some(&class), scope, self.tokens[at + 1].line, start);
            call.kind = RefKind::Call;
            found.push(call);
        }
        facts.refs.extend(found);
    }

    /// Fields of the types that functions return; the grammar query reads those of a `struct`
    /// with a name.
    fn fields(&self, scopes: &Scopes<'_>, whole: Option<u32>, facts: &mut Facts) {
        for at in 0..self.tokens.len() {
            if !self.is_field(at) {
                continue;
            }
            let start = self.tokens[at].start as usize;
            let Some(owner) = scopes
                .at(start)
                .or(whole)
                .filter(|&owner| facts.symbols[owner as usize].kind().is_type())
            else {
                continue;
            };
            let Some((written, _)) = self.written_type(at + 2) else {
                continue;
            };
            let group = match facts.fields.iter_mut().find(|group| group.owner == owner) {
                Some(group) => group,
                None => {
                    facts.fields.push(Fields {
                        owner,
                        names: Vec::new(),
                        types: Vec::new(),
                    });
                    let last = facts.fields.len() - 1;
                    &mut facts.fields[last]
                }
            };
            let name = self.at(at);
            match group
                .names
                .iter()
                .position(|known| known.text() == Some(name))
            {
                Some(known) => group.types[known] = written,
                None => {
                    group.names.push(FieldName::Text(name.to_owned()));
                    group.types.push(written);
                }
            }
        }
    }

    /// The name of the type at `start` without pointers, options, errors and arguments:
    /// `p.Pool` of `Error!?*const p.Pool(u8)`; and the index behind it.
    fn written_type(&self, start: usize) -> Option<(String, usize)> {
        let mut at = start;
        loop {
            match self.at(at) {
                "*" | "?" | "!" => at += 1,
                "const" | "volatile" | "allowzero" | "comptime" => at += 1,
                "[" => at = self.behind(at)?,
                "@" if self.at(at + 1) == "This" => return Some(("Self".to_owned(), at + 4)),
                "@" => return None,
                _ => break,
            }
        }
        let mut path = String::new();
        loop {
            if !self.is_word(at) || matches!(self.at(at), "fn" | "struct" | "enum" | "union") {
                return None;
            }
            path.push_str(self.at(at));
            at += 1;
            if self.at(at) == "(" {
                at = self.behind(at)?;
            }
            // `Error!Row`
            if self.at(at) == "!" && self.at(at + 1) != "=" {
                return self.written_type(at + 1);
            }
            if self.at(at) != "." || !self.is_word(at + 1) {
                return Some((path, at));
            }
            path.push('.');
            at += 1;
        }
    }

    /// The path of names and calls at `start` without arguments, and the index behind it.
    fn path(&self, start: usize) -> Option<(String, usize)> {
        let mut index = start;
        while matches!(self.at(index), "try" | "await" | "&" | "nosuspend") {
            index += 1;
        }
        // `(try load()).row`
        let mut path = String::new();
        loop {
            if !self.is_word(index) {
                return None;
            }
            path.push_str(self.at(index));
            index += 1;
            if self.at(index) == "(" {
                index = self.behind(index)?;
                path.push_str("()");
            }
            while self.at(index) == "." && matches!(self.at(index + 1), "?" | "*") {
                index += 2;
            }
            if self.at(index) != "." || !self.is_word(index + 1) {
                return Some((path, index));
            }
            path.push('.');
            index += 1;
        }
    }

    /// The element type of every name the file declares with one: `rows: []Row`,
    /// `list: std.ArrayList(Row)`.
    fn elements(&self) -> FastMap<&str, Option<String>> {
        let mut elements: FastMap<&str, Option<String>> = FastMap::default();
        for at in 1..self.tokens.len() {
            if self.at(at) != ":" || !self.is_word(at - 1) {
                continue;
            }
            let mut from = at + 1;
            while matches!(self.at(from), "*" | "?" | "const") {
                from += 1;
            }
            if self.at(from) != "[" {
                continue;
            }
            let element = self.written_type(from).map(|(written, _)| written);
            elements
                .entry(self.at(at - 1))
                .and_modify(|known| {
                    if *known != element {
                        *known = None;
                    }
                })
                .or_insert(element);
        }
        elements
    }

    /// `for (rows, 0..) |*row, i|`, `if (load()) |row|`, `while (rows.next()) |row|`.
    fn capture(
        &self,
        word: usize,
        scopes: &Scopes<'_>,
        elements: &FastMap<&str, Option<String>>,
    ) -> Option<Binding> {
        let behind = self.behind(word + 1)?;
        if self.at(behind) != "|" {
            return None;
        }
        let name = behind + 1 + usize::from(self.at(behind + 1) == "*");
        if !self.is_word(name) {
            return None;
        }
        let (path, end) = self.path(word + 2)?;
        let written = if self.at(word) == "for" {
            // `rows[0..n]` has the same elements.
            let end = if self.at(end) == "[" {
                self.behind(end)?
            } else {
                end
            };
            if !matches!(self.at(end), ")" | ",") {
                return None;
            }
            let last = path.trim_end_matches(".items").rsplit('.').next()?;
            elements.get(last).cloned().flatten()?
        } else {
            if self.at(end) != ")" {
                return None;
            }
            path_type(&path)?
        };
        // The name holds to the end of the statement behind it.
        let first = self.tokens[name].start;
        let mut close = name;
        while close < self.tokens.len() && self.at(close) != "|" {
            close += 1;
        }
        let mut end = close + 1;
        while end < self.tokens.len() && !matches!(self.at(end), ";" | "{") {
            end = match self.at(end) {
                "(" | "[" => self.behind(end)?,
                _ => end + 1,
            };
        }
        if self.at(end) == "{" {
            end = self.behind(end)?;
        }
        let last = self
            .tokens
            .get(end)
            .map_or(self.text.len(), |token| token.start as usize);
        let visible = first..u32::try_from(last).unwrap_or(u32::MAX);
        Some(self.binding(scopes, name, written, false, Some(visible)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(code: &str) -> Vec<String> {
        let mut facts = Facts::default();
        add("a.zig", code, &Vec::new(), &mut facts);
        facts
            .bindings
            .iter()
            .map(|binding| format!("{} {}", binding.name, binding.type_name))
            .collect()
    }

    #[test]
    fn values_tell_the_type_of_a_name() {
        for (code, expected) in [
            (
                "var a = try p.Pool(u8).init(1);",
                &["a p.Pool().init()"][..],
            ),
            ("const a: *const p.Pool(u8) = undefined;", &["a p.Pool"]),
            ("const a: Error!?Row = .init();", &["a Row"]),
            ("const a = Row{ .b = 1 };", &["a Row"]),
            ("const a = self.row;", &["a typeof:self.row"]),
            ("const a = b + 1;", &[]),
            ("const a = @intCast(b);", &[]),
            (
                "const s =\n    \\\\\"open\n;\nconst a = load() catch null;",
                &["a load()"],
            ),
            (
                "fn f(rows: []const Row) void { for (rows, 0..) |*a, i| a.b(); }",
                &["a Row"],
            ),
            ("if (load()) |a| a.b();", &["a load()"]),
            ("while (it.next()) |a| { a.b(); }", &["a it.next()"]),
        ] {
            assert_eq!(read(code), expected, "{code}");
        }
    }

    #[test]
    fn cut_code_ends() {
        let code = "fn A(comptime T: type) type { return struct { b: []?*T, c: E!d.F(u8), fn g(h: @This()) callconv(.C) !void { for (h.b[0..]) |*i| { const j = (try i).k orelse return; while (l()) |m| m.n(); } } }; }";
        for end in 0..code.len() {
            read(&code[..end]);
            read(&code[end..]);
        }
    }
}
