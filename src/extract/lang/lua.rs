//! Lua: `local function` is private, `require` paths as imports; `.toc` file lists.

use super::Pack;
use crate::domain::facts::{self, Facts, Import};
use crate::domain::filetype::FileType;
use crate::domain::name::Name;
use crate::extract::engine::{self, Hooks, ImportExpansion};

#[cfg(grammar_patched_lua)]
fn language(_path: &str) -> tree_sitter::Language {
    crate::extract::grammars::lua()
}

#[cfg(not(grammar_patched_lua))]
fn language(_path: &str) -> tree_sitter::Language {
    tree_sitter_lua::LANGUAGE.into()
}

pub static PACK: Pack = Pack {
    suffixes: &[],
    file_type: FileType::Lua,
    language,
    query: include_str!("../queries/lua.scm"),
    hooks: Hooks {
        exported: |definition| !definition.text.trim_start().starts_with("local"),
        signature_prefix: |_, _| "",
        flags: |_, _| 0,
        expand_import: ImportExpansion::Text(engine::single_import),
        builtin: |name| {
            matches!(
                name,
                "print"
                    | "require"
                    | "pairs"
                    | "ipairs"
                    | "type"
                    | "tostring"
                    | "tonumber"
                    | "error"
                    | "assert"
                    | "pcall"
                    | "select"
                    | "setmetatable"
                    | "getmetatable"
                    | "rawget"
                    | "rawset"
                    | "unpack"
                    | "next"
            )
        },
    },
};

/// The end of the parameters of `M.open = function(a) .. end`, of a field or a local that holds a
/// function.
pub fn head_end(node: tree_sitter::Node) -> Option<usize> {
    if !matches!(
        node.kind(),
        "assignment_statement" | "variable_declaration" | "field"
    ) {
        return None;
    }
    let mut value = node;
    while value.kind() != "function_definition" {
        value = value.named_child(value.named_child_count().checked_sub(1)? as u32)?;
    }
    value
        .child_by_field_name("parameters")
        .map(|parameters| parameters.end_byte())
}

/// Visit binding boundaries in source order using the existing parse tree.
/// Only uses of lexical locals need a stored fact. The variable stack dies here.
pub fn scope_bindings(
    source: &[u8],
    root: tree_sitter::Node,
    parsed: &mut engine::Parsed,
    _: bool,
) {
    let facts = &mut parsed.facts;
    let returned = root
        .named_child(root.named_child_count().saturating_sub(1) as u32)
        .filter(|n| n.kind() == "return_statement")
        .and_then(|n| n.named_child(0))
        .and_then(|values| values.named_child(0))
        .filter(|id| id.kind() == "identifier")
        .and_then(|id| id.utf8_text(source).ok());
    // The table that a file returns names its functions for others, not for the file itself.
    let returns = root
        .named_child(root.named_child_count().saturating_sub(1) as u32)
        .filter(|last| last.kind() == "return_statement");
    if let Some(last) = returns {
        let first = parsed
            .spans
            .partition_point(|&(start, _)| start < last.start_byte());
        for symbol in facts.symbols.iter_mut().skip(first) {
            if symbol.parent.is_none()
                && symbol.kind() == facts::SymKind::Fn
                && symbol
                    .signature
                    .strip_prefix(symbol.name.as_str())
                    .is_some_and(|rest| rest.starts_with(" = function"))
            {
                symbol.signature = format!("{{ {} }}", symbol.signature).into();
            }
        }
    }
    if facts.refs.is_empty() && returned.is_none() {
        return;
    }
    facts.refs.sort_by_key(|reference| reference.byte);
    let mut pass = Scopes {
        source,
        refs: &mut facts.refs,
        symbols: &mut facts.symbols,
        returned,
        position: 0,
        spans: &parsed.spans,
        symbol: 0,
        active: crate::domain::hash::FastMap::default(),
        locals: Vec::new(),
        flow: Flow::default(),
        closures: Vec::new(),
    };
    let mut cursor = root.walk();
    let mut frames = vec![("chunk", 0)];
    let mut path = Vec::new();
    let mut functions = memchr::memmem::find_iter(source, b"function").peekable();
    loop {
        let node = cursor.node();
        let kind = node.kind();
        let parent = path.last().copied().unwrap_or("chunk");
        if kind == "function_declaration" {
            pass.function(node);
        }
        if matches!(kind, "function_definition" | "function_declaration") {
            pass.advance(node.start_byte());
            pass.closures.push(pass.locals.len());
        }
        if branches(kind) {
            pass.flow.enter();
        } else if matches!(kind, "elseif_statement" | "else_statement") {
            pass.advance(node.start_byte());
            pass.flow.next_arm(kind == "else_statement");
        }
        match kind {
            "block" if parent == "repeat_statement" => {}
            "block"
            | "repeat_statement"
            | "function_definition"
            | "function_declaration"
            | "for_statement" => {
                frames.push((kind, pass.locals.len()));
            }
            "parameters" => pass.names(node, node.end_byte()),
            _ => {}
        }
        // Only statements can bind names. Expressions need a visit only
        // when they contain a function literal. Consume the byte hints once.
        let descend = match kind {
            "chunk"
            | "block"
            | "function_definition"
            | "function_declaration"
            | "if_statement"
            | "elseif_statement"
            | "else_statement"
            | "while_statement"
            | "repeat_statement"
            | "do_statement"
            | "for_statement"
            | "ERROR" => true,
            "parameters" | "comment" | "string" | "identifier" | "variable_list" => false,
            _ if node.is_named() && node.child_count() != 0 => {
                while functions
                    .next_if(|&offset| offset < node.start_byte())
                    .is_some()
                {}
                functions
                    .peek()
                    .is_some_and(|&offset| offset < node.end_byte())
            }
            _ => false,
        };
        if descend && cursor.goto_first_child() {
            path.push(kind);
            continue;
        }
        loop {
            let finished = cursor.node();
            let kind = finished.kind();
            // The initializer (including any nested function) sees the old bindings.
            match kind {
                "variable_declaration" => pass.assignment(finished, true),
                "assignment_statement" if path.last() != Some(&"variable_declaration") => {
                    pass.assignment(finished, false)
                }
                "for_numeric_clause" => {
                    if let Some(name) = finished.child_by_field_name("name") {
                        pass.advance(finished.end_byte());
                        if let Some(name) = pass.identifier(name) {
                            pass.local(name, Name::default());
                        }
                    }
                }
                "for_generic_clause" => {
                    if let Some(names) = finished.named_child(0) {
                        pass.names(names, finished.end_byte());
                    }
                }
                _ => {}
            }
            if frames.last().is_some_and(|&(owner, _)| owner == kind)
                && let Some((_, start)) = frames.pop()
            {
                pass.advance(finished.end_byte());
                pass.leave(start);
            }
            if branches(kind) {
                pass.advance(finished.end_byte());
                pass.flow.path.pop();
                if matches!(kind, "function_definition" | "function_declaration") {
                    pass.closures.pop();
                }
            }
            if cursor.goto_next_sibling() {
                break;
            }
            if !cursor.goto_parent() {
                return;
            }
            path.pop();
        }
    }
}

fn branches(kind: &str) -> bool {
    matches!(
        kind,
        "if_statement"
            | "while_statement"
            | "for_statement"
            | "repeat_statement"
            | "function_definition"
            | "function_declaration"
    )
}

enum Capture {
    Use(usize),
    Write(Name),
}

struct Local<'a> {
    name: &'a str,
    previous: Option<usize>,
    value: Name,
    captures: Vec<Capture>,
    parameter: bool,
    depth: usize,
    pending: Vec<Pending>,
}

struct Branch {
    depth: usize,
    // At each else or elseif, the first possible child branch of that arm.
    splits: Vec<usize>,
    complete: bool,
}

struct Pending {
    id: usize,
    arm: usize,
    prior: Name,
    choices: String,
    written: usize,
}

impl Pending {
    fn finish(&mut self, value: &mut Name) {
        if self.arm != 0 {
            self.written += 1;
            merge_choices(&mut self.choices, value);
            *value = self.prior;
            self.arm = 0;
        }
    }
}

#[derive(Default)]
struct Flow {
    path: Vec<usize>,
    branches: Vec<Branch>,
}

impl Flow {
    fn enter(&mut self) {
        self.path.push(self.branches.len());
        self.branches.push(Branch {
            depth: self.path.len(),
            splits: Vec::new(),
            complete: false,
        });
    }

    fn next_arm(&mut self, complete: bool) {
        if let Some(&id) = self.path.last() {
            let next = self.branches.len();
            self.branches[id].splits.push(next);
            self.branches[id].complete = complete;
        }
    }

    // Merge on access. Propagating every assigned variable up every nesting
    // level would multiply writes by depth. A pending write spans untouched
    // ancestors in one jump. Branch IDs increase in preorder, so the active
    // prefix preceding a finished branch is its common ancestry with this use.
    fn settle(&self, local: &mut Local) {
        while let Some(last) = local.pending.last_mut() {
            let id = last.id;
            let branch = &self.branches[id];
            if self.path.get(branch.depth - 1) == Some(&id) {
                if last.arm != branch.splits.len() + 1 {
                    last.finish(&mut local.value);
                }
                break;
            }
            let Some(mut pending) = local.pending.pop() else {
                break;
            };
            pending.finish(&mut local.value);
            let common = self.path.partition_point(|&active| active < id);
            let parent = local
                .pending
                .last()
                .map_or(local.depth, |p| self.branches[p.id].depth);
            let depth = common.max(parent);
            // Any skipped enclosing condition can leave the variable untouched.
            if depth + 1 < branch.depth
                || !branch.complete
                || pending.written != branch.splits.len() + 1
            {
                merge_choices(&mut pending.choices, &pending.prior);
            }
            local.value = pending.choices.into();
            if depth == local.depth {
                if !local.captures.is_empty() {
                    local.captures.push(Capture::Write(local.value));
                }
                break;
            }
            let outer = if common > parent {
                self.path[depth - 1]
            } else if let Some(previous) = local.pending.last() {
                previous.id
            } else {
                break;
            };
            let arm = self.branches[outer]
                .splits
                .partition_point(|&start| start <= id)
                + 1;
            local.mark(outer, arm, pending.prior);
        }
    }
}

impl Local<'_> {
    fn mark(&mut self, id: usize, arm: usize, prior: Name) {
        if let Some(p) = self.pending.last_mut().filter(|p| p.id == id) {
            p.arm = arm;
        } else {
            self.pending.push(Pending {
                id,
                arm,
                prior,
                choices: String::new(),
                written: 0,
            });
        }
    }
}

struct Scopes<'a> {
    source: &'a [u8],
    refs: &'a mut [facts::Ref],
    symbols: &'a mut [facts::Symbol],
    returned: Option<&'a str>,
    position: usize,
    spans: &'a [(usize, usize)],
    symbol: usize,
    active: crate::domain::hash::FastMap<&'a str, Option<usize>>,
    locals: Vec<Local<'a>>,
    flow: Flow,
    closures: Vec<usize>,
}

impl<'a> Scopes<'a> {
    fn advance(&mut self, boundary: usize) {
        while let Some(reference) = self.refs.get_mut(self.position) {
            if reference.byte as usize >= boundary {
                break;
            }
            let position = self.position;
            self.position += 1;
            if let Some(receiver) = reference.qualifier {
                if let Some(&Some(index)) = self.active.get(receiver.as_str()) {
                    let local = &mut self.locals[index];
                    self.flow.settle(local);
                    if local.parameter && local.previous.is_some() {
                        reference.qualifier = Some(Name::from(facts::LUA_LOCAL_PREFIX));
                    } else if local.value.starts_with('(')
                        || local.value.starts_with('@') && local.value.ends_with('/')
                    {
                        reference.qualifier = Some(
                            format!(
                                "{}{}{}",
                                facts::LUA_LOCAL_PREFIX,
                                local.value,
                                reference.name
                            )
                            .into(),
                        );
                    }
                } else if let Some(made) = made_by(receiver.as_str()) {
                    let (owner, member) = made.split_once('.').unwrap_or((made, ""));
                    let value = match self.active.get(owner) {
                        Some(&Some(index)) => {
                            let local = &mut self.locals[index];
                            self.flow.settle(local);
                            match local.value.as_str() {
                                spec if spec.starts_with('@') && spec.ends_with('/') => {
                                    format!("{spec}{member}")
                                }
                                "" if local.parameter || local.previous.is_some() => continue,
                                _ => made.to_owned(),
                            }
                        }
                        _ => made.to_owned(),
                    };
                    reference.qualifier = Some(
                        format!("{}({value}){}", facts::LUA_LOCAL_PREFIX, reference.name).into(),
                    );
                }
                continue;
            }
            let Some(&Some(index)) = self.active.get(reference.name.as_str()) else {
                continue;
            };
            let local = &mut self.locals[index];
            self.flow.settle(local);
            if self.closures.last().is_some_and(|&limit| index < limit) {
                local.captures.push(Capture::Use(position));
            }
            reference.qualifier = Some(if local.value.is_empty() {
                Name::from(facts::LUA_LOCAL_PREFIX)
            } else {
                format!("{}{}", facts::LUA_LOCAL_PREFIX, local.value).into()
            });
        }
    }

    fn leave(&mut self, start: usize) {
        for mut local in self.locals.drain(start..).rev() {
            if !local.captures.is_empty() {
                self.flow.settle(&mut local);
            }
            self.active.insert(local.name, local.previous);
            // Closures capture the variable, not a snapshot. Walk its history
            // once backwards, so only later writes can affect a captured use.
            let mut future = String::new();
            for event in local.captures.into_iter().rev() {
                match event {
                    Capture::Write(value) => merge_choices(&mut future, &value),
                    Capture::Use(position) if !future.is_empty() => {
                        let reference = &mut self.refs[position];
                        let mut choices = future.clone();
                        if let Some(value) = reference
                            .qualifier
                            .and_then(|q| q.as_str().strip_prefix(facts::LUA_LOCAL_PREFIX))
                        {
                            merge_choices(&mut choices, value);
                        }
                        reference.qualifier =
                            Some(format!("{}{choices}", facts::LUA_LOCAL_PREFIX).into());
                    }
                    Capture::Use(_) => {}
                }
            }
        }
    }

    fn identifier(&self, node: tree_sitter::Node) -> Option<&'a str> {
        (node.kind() == "identifier")
            .then(|| node.utf8_text(self.source).ok())
            .flatten()
    }

    fn names(&mut self, names: tree_sitter::Node, start: usize) {
        self.advance(start);
        for node in names.named_children(&mut names.walk()) {
            if let Some(name) = self.identifier(node) {
                self.local(name, Name::default());
                if let Some(local) = self.locals.last_mut() {
                    local.parameter = true;
                }
            }
        }
    }

    fn function(&mut self, node: tree_sitter::Node) {
        let Some(id) = node.child_by_field_name("name") else {
            return;
        };
        // The assembler and the cursor both visit declarations in byte order.
        while self
            .spans
            .get(self.symbol)
            .is_some_and(|&(start, _)| start < node.start_byte())
        {
            self.symbol += 1;
        }
        let matched = self
            .spans
            .get(self.symbol)
            .is_some_and(|&(start, _)| start == node.start_byte());
        if let Some(name) = self.identifier(id) {
            self.advance(id.end_byte());
            let value = if matched {
                Name::from(format!("#{}", self.symbol))
            } else {
                Name::default()
            };
            if node.child(0).is_some_and(|child| child.kind() == "local") {
                self.local(name, value);
            } else if let Some(&Some(index)) = self.active.get(name) {
                self.write(index, value);
            }
        } else if matched
            && let Some(returned) = self.returned
            && let Some(table) = id
                .child_by_field_name("table")
                .and_then(|n| self.identifier(n))
            && table != returned
            && let Some(symbol) = self.symbols.get_mut(self.symbol)
        {
            symbol.flags |= facts::FLAG_LUA_OTHER_TABLE;
        }
    }

    /// The function that the assignment starting here gives to a name: `open = function(a)`.
    fn assigned(&mut self, start: usize, name: &str) -> Option<Name> {
        let index = self.spans.partition_point(|&(first, _)| first < start);
        if self.spans.get(index)?.0 != start {
            return None;
        }
        let known = matches!(self.active.get(name), Some(Some(_)));
        let symbol = self
            .symbols
            .get_mut(index)
            .filter(|symbol| symbol.kind() == facts::SymKind::Fn && *symbol.name == *name)?;
        // The new value of a local is no global function.
        if known {
            symbol.exported = false;
        }
        Some(Name::from(format!("#{index}")))
    }

    /// The constant whose declaration starts here, in the form that names a local function.
    fn constant(&self, start: usize, name: &str) -> Option<Name> {
        let index = self.spans.partition_point(|&(first, _)| first < start);
        let symbol = self.symbols.get(index)?;
        if self.spans.get(index)?.0 != start || symbol.kind() != facts::SymKind::Const {
            return None;
        }
        // The further names of `local LOW, HIGH = 1, 9` stand behind all other symbols.
        let further = self.spans.len()..self.symbols.len();
        std::iter::once(index)
            .chain(further)
            .find(|&index| {
                let other = &self.symbols[index];
                *other.name == *name && other.end_line == symbol.end_line
            })
            .map(|index| Name::from(format!("#{index}")))
    }

    fn assignment(&mut self, node: tree_sitter::Node, local: bool) {
        self.advance(node.end_byte());
        let assignment = if local {
            let Some(first) = node
                .named_children(&mut node.walk())
                .find(|n| !n.is_extra())
            else {
                return;
            };
            if first.kind() == "variable_list" {
                for id in first.named_children(&mut first.walk()) {
                    if let Some(name) = self.identifier(id) {
                        self.local(name, Name::default());
                    }
                }
                return;
            }
            first
        } else {
            node
        };
        let mut children = assignment.walk();
        let mut parts = assignment
            .named_children(&mut children)
            .filter(|child| !child.is_extra());
        let Some(names) = parts.next() else { return };
        let Some(values) = parts.next() else { return };
        let mut walk = values.walk();
        let mut values = values
            .named_children(&mut walk)
            .filter(|child| !child.is_extra());
        let mut pending = smallvec::SmallVec::<[(&str, Name); 4]>::new();
        for id in names
            .named_children(&mut names.walk())
            .filter(|child| !child.is_extra() && child.kind() != "attribute")
        {
            let value = values.next();
            // `Other.open = function` beside `return M`
            if id.kind() == "dot_index_expression"
                && value.is_some_and(|value| value.kind() == "function_definition")
                && let Some(table) = id
                    .child_by_field_name("table")
                    .and_then(|table| self.identifier(table))
                && self.returned.is_some_and(|returned| returned != table)
            {
                let start = node.start_byte();
                let index = self.spans.partition_point(|&(first, _)| first < start);
                if self.spans.get(index).is_some_and(|span| span.0 == start)
                    && let Some(symbol) = self.symbols.get_mut(index)
                {
                    symbol.flags |= facts::FLAG_LUA_OTHER_TABLE;
                }
            }
            if id.kind() == "dot_index_expression"
                && self.flow.path.is_empty()
                && let Some(table) = id
                    .child_by_field_name("table")
                    .and_then(|t| self.identifier(t))
                && Some(table) == self.returned
                && let Some(field) = id
                    .child_by_field_name("field")
                    .and_then(|f| self.identifier(f))
                && let Some(rhs) = value.and_then(|v| self.identifier(v))
                && field == rhs
                && let Some(&Some(index)) = self.active.get(rhs)
                && let Some(symbol) = self
                    .read(index)
                    .strip_prefix('#')
                    .and_then(|s| s.parse::<usize>().ok())
                && let Some(definition) = self.symbols.get_mut(symbol)
                && definition.name.as_str() == field
            {
                definition.exported = true;
            }
            let Some(name) = self.identifier(id) else {
                continue;
            };
            if !local && !matches!(self.active.get(name), Some(Some(_))) {
                // `d = Date()` of a script: the file reads its global like a local.
                let made = value.map(|value| self.alias(value)).unwrap_or_default();
                if made.starts_with('(') {
                    pending.push((name, made));
                }
                continue;
            }
            let constant = (local && self.closures.is_empty())
                .then(|| self.constant(node.start_byte(), name))
                .flatten();
            let function = value.is_some_and(|value| value.kind() == "function_definition");
            let alias = constant
                .or_else(|| {
                    let assigned = function.then(|| self.assigned(node.start_byte(), name));
                    assigned.flatten()
                })
                .or_else(|| value.map(|v| self.alias(v)))
                .unwrap_or_default();
            pending.push((name, alias));
        }
        for (name, value) in pending {
            if local {
                self.local(name, value);
            } else if let Some(&Some(index)) = self.active.get(name) {
                self.write(index, value);
            } else {
                self.local(name, value);
            }
        }
    }

    fn require(&mut self, call: tree_sitter::Node) -> Option<&'a str> {
        if call.kind() != "function_call"
            || self.identifier(call.child_by_field_name("name")?)? != "require"
            || self
                .active
                .get("require")
                .copied()
                .flatten()
                .is_some_and(|i| !matches!(self.read(i).as_str(), "require" | "_G.require"))
        {
            return None;
        }
        let path = call.child_by_field_name("arguments")?.named_child(0)?;
        let spec = path
            .child_by_field_name("content")?
            .utf8_text(self.source)
            .ok()?;
        (!spec.contains(['\u{1e}', '\u{1f}'])).then_some(spec)
    }

    fn alias(&mut self, node: tree_sitter::Node) -> Name {
        if let Some(name) = self.identifier(node) {
            return self
                .active
                .get(name)
                .copied()
                .flatten()
                .map_or_else(|| Name::from(name), |index| self.read(index));
        }
        if let Some(spec) = self.require(node) {
            return format!("@{spec}/").into();
        }
        // `Date(2024)`, `xml.new("a")`: an object of whatever that makes.
        if node.kind() == "function_call"
            && let Some(callee) = node.child_by_field_name("name")
            && matches!(callee.kind(), "identifier" | "dot_index_expression")
        {
            let made = self.alias(callee);
            let plain = !made.is_empty() && !made.contains(['(', facts::LUA_LOCAL_SEPARATOR]);
            return if plain {
                format!("({made})").into()
            } else {
                Name::default()
            };
        }
        if node.kind() == "dot_index_expression"
            && let Some(table) = node.child_by_field_name("table")
            && let Some(field) = node
                .child_by_field_name("field")
                .and_then(|id| self.identifier(id))
        {
            if let Some(spec) = self.require(table) {
                return format!("@{spec}/{field}").into();
            }
            if let Some(owner) = self.identifier(table) {
                if let Some(&Some(index)) = self.active.get(owner) {
                    if self.locals[index].parameter
                        || self.locals[index].previous.is_some() && self.read(index).is_empty()
                    {
                        return Name::default();
                    }
                    let alias = self.read(index).as_str();
                    if alias.starts_with('@') && alias.ends_with('/') {
                        return format!("{alias}{field}").into();
                    }
                }
                return format!("{owner}.{field}").into();
            }
        }
        Name::default()
    }

    fn local(&mut self, name: &'a str, value: Name) {
        let previous = self.active.insert(name, Some(self.locals.len())).flatten();
        self.locals.push(Local {
            name,
            previous,
            value,
            captures: Vec::new(),
            parameter: false,
            depth: self.flow.path.len(),
            pending: Vec::new(),
        });
    }

    fn read(&mut self, index: usize) -> Name {
        let local = &mut self.locals[index];
        self.flow.settle(local);
        local.value
    }

    fn write(&mut self, index: usize, value: Name) {
        let local = &mut self.locals[index];
        self.flow.settle(local);
        if self.flow.path.len() > local.depth
            && let Some(&id) = self.flow.path.last()
        {
            local.mark(id, self.flow.branches[id].splits.len() + 1, local.value);
        } else if !local.captures.is_empty() {
            local.captures.push(Capture::Write(value));
        }
        local.value = value;
    }
}

/// `xml.new` of `xml.new 'top' : addtag 'child'` and `Date` of `Date(2024):next()`: the first call
/// of a chain, whose methods give back the object as a rule.
fn made_by(receiver: &str) -> Option<&str> {
    let end = receiver.find(|ch: char| !(ch.is_alphanumeric() || matches!(ch, '_' | '.')))?;
    let (made, rest) = receiver.split_at(end);
    let called = rest.trim_start().starts_with(['(', '\'', '"', '{']);
    let plain = !made.is_empty()
        && made.matches('.').count() < 2
        && !made.starts_with(|ch: char| ch.is_ascii_digit() || ch == '.');
    (called && plain).then_some(made)
}

// Keep inferred choices distinct and bounded even for repeated self-assignments.
// The leading separator signals that a unique residual is still conditional.
fn merge_choices(choices: &mut String, value: &str) {
    for alternative in value.split(facts::LUA_LOCAL_SEPARATOR) {
        if choices.is_empty() {
            choices.push(facts::LUA_LOCAL_SEPARATOR);
        }
        if alternative.is_empty()
            || choices
                .split(facts::LUA_LOCAL_SEPARATOR)
                .any(|s| s == alternative)
        {
            continue;
        }
        if choices.len() + alternative.len() > facts::QUALIFIER_TEXT_BUDGET {
            break;
        }
        if choices.len() > 1 {
            choices.push(facts::LUA_LOCAL_SEPARATOR);
        }
        choices.push_str(alternative);
    }
}

/// Files listed in a `.toc` addon manifest (one path per line, `#` comments and `##` metadata
/// skipped), as imports relative to the manifest.
pub fn toc_imports(text: &str, facts: &mut Facts) {
    for (index, line) in text.lines().enumerate() {
        let path = line.trim();
        if path.is_empty() || path.starts_with('#') {
            continue;
        }
        facts.imports.push(Import {
            spec: path.replace('\\', "/").into(),
            line: index as u32 + 1,
            ..Import::default()
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toc_lists_files_without_metadata() {
        let mut facts = Facts::default();
        toc_imports(
            "## Interface: 110000\n## Title: Store\n\n# core\nLibs\\LibStub\\LibStub.lua\nCore.lua\nUI.xml\n",
            &mut facts,
        );
        let specs: Vec<(u32, &str)> = facts
            .imports
            .iter()
            .map(|import| (import.line, import.spec.as_str()))
            .collect();
        assert_eq!(
            specs,
            [
                (5, "Libs/LibStub/LibStub.lua"),
                (6, "Core.lua"),
                (7, "UI.xml")
            ]
        );
    }
}
