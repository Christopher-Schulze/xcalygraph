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
        exported: |definition| {
            let text = definition.text.trim_start();
            !text.starts_with("local") && !text.starts_with("const ")
        },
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

/// A value that a name gets, as far as later uses of the name depend on it.
#[derive(Clone, Copy)]
pub(in crate::extract) enum Given<'a> {
    Name(&'a str),
    /// `row.open`
    Member(&'a str, &'a str),
    /// `require "rows"`
    Loaded(&'a str),
    /// `require("rows").open`
    LoadedMember(&'a str, &'a str),
    /// `Row(1)`
    Made(&'a str),
    /// `rows.new(1)`
    MadeMember(&'a str, &'a str),
    /// `require("rows").new(1)`
    MadeLoaded(&'a str, &'a str),
    /// `pcall(require, "rows")`, which gives the module to the second name.
    Tried(&'a str),
    /// `{ __index = Row }`
    Indexed(&'a str),
    /// `setmetatable({}, Row)` or `setmetatable({}, { __index = Row })`: an object of `Row`.
    Object(&'a str),
    Function,
    Other,
}

/// What the name at `index` gets from the values behind `=`.
pub(in crate::extract) fn given_at<'a>(
    value: impl Fn(usize) -> Option<Given<'a>>,
    index: usize,
) -> Given<'a> {
    match value(index) {
        Some(Given::Tried(_)) => Given::Other,
        Some(given) => given,
        // `local ok, rows = pcall(require, "rows")`
        None => match index.checked_sub(1).and_then(value) {
            Some(Given::Tried(spec)) => Given::Loaded(spec),
            _ => Given::Other,
        },
    }
}

/// What gets a value: the left side of `=` or the name of a function.
#[derive(Clone, Copy)]
pub(in crate::extract) enum Target<'a> {
    Name(&'a str),
    /// `table.field`, with the table when it is a plain name.
    Member(Option<&'a str>, &'a str),
    Other,
}

/// What a file does to its names, in the order of the scopes; the numbers are source bytes.
pub(in crate::extract) enum Step<'a> {
    /// `function name`, in front of its [`Step::Function`].
    Declared {
        start: usize,
        name_end: usize,
        local: bool,
        target: Target<'a>,
    },
    /// The start of a function, and its end.
    Function(usize),
    FunctionEnd(usize),
    /// `return row`, except for `nil` and `false`.
    Returned(Given<'a>),
    /// `if` and `while`
    Branch,
    BranchEnd(usize),
    /// The start of `elseif` (false) or `else` (true).
    Arm(usize, bool),
    /// `for` and `repeat`, which hold names of their own.
    Loop,
    LoopEnd(usize),
    /// The statements of a body, except those of `repeat`.
    Block,
    BlockEnd(usize),
    /// Parameters or the names of `for .. in`, and the end of their list or head.
    Names(smallvec::SmallVec<[&'a str; 4]>, usize),
    /// The name of `for i = 1, 2`, and the end of that head.
    Counter(&'a str, usize),
    Assign {
        start: usize,
        end: usize,
        local: bool,
        pairs: smallvec::SmallVec<[(Target<'a>, Given<'a>); 1]>,
    },
}

/// Binds the uses of a file that was read without a syntax tree. `returned` is the start of the
/// `return` that ends the file and the name behind it.
pub(in crate::extract) fn bind<'a>(
    source: &'a [u8],
    parsed: &'a mut engine::Parsed,
    returned: Option<(usize, Option<&'a str>)>,
    steps: Vec<Step<'a>>,
) {
    if let Some((start, _)) = returned {
        mark_returned_functions(parsed, start);
    }
    let returned = returned.and_then(|(_, name)| name);
    let Some(mut pass) = Scopes::new(source, parsed, returned) else {
        return;
    };
    let mut frames = Vec::new();
    for step in steps {
        match step {
            Step::Declared {
                start,
                name_end,
                local,
                target,
            } => pass.declared(start, name_end, local, target),
            Step::Function(start) => {
                pass.advance(start);
                pass.enter();
                pass.flow.enter();
                frames.push(pass.locals.len());
            }
            Step::Branch => pass.flow.enter(),
            Step::Arm(start, last) => {
                pass.advance(start);
                pass.flow.next_arm(last);
            }
            Step::Loop => {
                pass.flow.enter();
                frames.push(pass.locals.len());
            }
            Step::Block => frames.push(pass.locals.len()),
            Step::BranchEnd(end) => {
                pass.advance(end);
                pass.flow.path.pop();
            }
            Step::BlockEnd(end) | Step::LoopEnd(end) | Step::FunctionEnd(end) => {
                pass.advance(end);
                if let Some(start) = frames.pop() {
                    pass.leave(start);
                }
                if !matches!(step, Step::BlockEnd(_)) {
                    pass.flow.path.pop();
                }
                if matches!(step, Step::FunctionEnd(_)) {
                    pass.exit(end);
                }
            }
            Step::Returned(given) => pass.returns(given),
            Step::Names(names, end) => {
                pass.advance(end);
                for name in names {
                    pass.parameter(name);
                }
            }
            Step::Counter(name, end) => {
                pass.advance(end);
                pass.local(name, Name::default());
            }
            Step::Assign {
                start,
                end,
                local,
                pairs,
            } => pass.assign(start, end, local, &pairs),
        }
    }
    pass.advance(source.len());
    pass.leave(0);
    pass.finish();
}

/// The table that a file returns names its functions for others, not for the file itself.
fn mark_returned_functions(parsed: &mut engine::Parsed, returned: usize) {
    let first = parsed.spans.partition_point(|&(start, _)| start < returned);
    for symbol in parsed.facts.symbols.iter_mut().skip(first) {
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

/// Visit binding boundaries in source order using the existing parse tree.
/// Only uses of lexical locals need a stored fact. The variable stack dies here.
pub fn scope_bindings(
    source: &[u8],
    root: tree_sitter::Node,
    parsed: &mut engine::Parsed,
    _: bool,
) {
    let returned = root
        .named_child(root.named_child_count().saturating_sub(1) as u32)
        .filter(|n| n.kind() == "return_statement")
        .and_then(|n| n.named_child(0))
        .and_then(|values| values.named_child(0))
        .filter(|id| id.kind() == "identifier")
        .and_then(|id| id.utf8_text(source).ok());
    let returns = root
        .named_child(root.named_child_count().saturating_sub(1) as u32)
        .filter(|last| last.kind() == "return_statement");
    if let Some(last) = returns {
        mark_returned_functions(parsed, last.start_byte());
    }
    let Some(mut pass) = Scopes::new(source, parsed, returned) else {
        return;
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
            pass.enter();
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
                "return_statement" => {
                    if let Some(given) = pass.given_back(finished) {
                        pass.returns(given);
                    }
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
                    pass.exit(finished.end_byte());
                }
            }
            if cursor.goto_next_sibling() {
                break;
            }
            if !cursor.goto_parent() {
                pass.finish();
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

/// A function whose body is read.
struct Open {
    /// The number of locals around it.
    locals: usize,
    /// How calls name it: `#3`, `open` or `M.open`; empty for a function without a name yet.
    name: Name,
    /// The object that every `return` so far gives back, empty for anything else.
    gives: Option<Name>,
}

struct Scopes<'a> {
    source: &'a [u8],
    refs: &'a mut [facts::Ref],
    symbols: &'a mut [facts::Symbol],
    returned: Option<&'a str>,
    /// The file declares a function `unpack` itself.
    unpacks: bool,
    identities: &'a mut Option<Box<[facts::SourceIdentity]>>,
    /// What the file assigns to members, `?` for anything but one function.
    members: Vec<(String, String)>,
    position: usize,
    spans: &'a [(usize, usize)],
    symbol: usize,
    active: crate::domain::hash::FastMap<&'a str, Option<usize>>,
    locals: Vec<Local<'a>>,
    flow: Flow,
    closures: Vec<Open>,
    /// The name of the function that starts next.
    declaring: Name,
    /// The end of the last function without a name, and what it gives back.
    finished: Option<(usize, Name)>,
    /// The object that a function gives back, `(=Row)`, per name of the function.
    results: crate::domain::hash::FastMap<Name, Name>,
}

impl<'a> Scopes<'a> {
    /// `None` when the file uses and returns no name.
    fn new(
        source: &'a [u8],
        parsed: &'a mut engine::Parsed,
        returned: Option<&'a str>,
    ) -> Option<Self> {
        let facts = &mut parsed.facts;
        if facts.refs.is_empty() && returned.is_none() {
            return None;
        }
        facts.refs.sort_by_key(|reference| reference.byte);
        let unpacks = facts.symbols.iter().any(|symbol| symbol.name == *"unpack");
        Some(Scopes {
            unpacks,
            source,
            refs: &mut facts.refs,
            symbols: &mut facts.symbols,
            returned,
            identities: &mut facts.source_identities,
            members: Vec::new(),
            position: 0,
            spans: &parsed.spans,
            symbol: 0,
            active: crate::domain::hash::FastMap::default(),
            locals: Vec::new(),
            flow: Flow::default(),
            closures: Vec::new(),
            declaring: Name::default(),
            finished: None,
            results: crate::domain::hash::FastMap::default(),
        })
    }

    fn finish(self) {
        let Scopes {
            identities,
            members,
            ..
        } = self;
        // A member that gets another value elsewhere keeps both lines and names no function.
        let functions: crate::domain::hash::FastSet<&str> = members
            .iter()
            .filter(|(_, value)| value != "?")
            .map(|(member, _)| member.as_str())
            .collect();
        if functions.is_empty() {
            return;
        }
        let lines: String = members
            .iter()
            .filter(|(member, _)| functions.contains(member.as_str()))
            .map(|(member, value)| format!("{member}\t{value}\n"))
            .collect();
        let mut known = identities.take().unwrap_or_default().into_vec();
        known.push(facts::SourceIdentity {
            kind: facts::SourceIdentityKind::LuaMembers,
            index: 0,
            identity: lines,
        });
        known.sort_by_key(|identity| (identity.kind, identity.index));
        *identities = Some(known.into_boxed_slice());
    }

    fn enter(&mut self) {
        self.closures.push(Open {
            locals: self.locals.len(),
            name: std::mem::take(&mut self.declaring),
            gives: None,
        });
    }

    fn exit(&mut self, end: usize) {
        let Some(open) = self.closures.pop() else {
            return;
        };
        let gives = open.gives.unwrap_or_default();
        if open.name.is_empty() {
            self.finished = Some((end, gives));
        } else {
            self.note_result(open.name, gives);
        }
    }

    /// Two functions of one name that give back different things say nothing.
    fn note_result(&mut self, function: Name, gives: Name) {
        self.results
            .entry(function)
            .and_modify(|known| {
                if *known != gives {
                    *known = Name::default();
                }
            })
            .or_insert(gives);
    }

    fn returns(&mut self, given: Given<'a>) {
        if self.closures.is_empty() {
            return;
        }
        let value = self.value(given);
        let object = match value.split_once('=') {
            _ if value.starts_with("(@") => value,
            Some((_, class)) if value.starts_with('(') => format!("(={class}").into(),
            _ => Name::default(),
        };
        if let Some(open) = self.closures.last_mut() {
            open.gives = Some(match open.gives {
                Some(known) if known != object => Name::default(),
                _ => object,
            });
        }
    }

    /// The first value of a `return`, unless it is `nil` or `false`.
    fn given_back(&self, node: tree_sitter::Node) -> Option<Given<'a>> {
        let list = *parts(node).first()?;
        let value = *parts(list).first()?;
        (!matches!(value.kind(), "nil" | "false")).then(|| self.given(value))
    }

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
                    } else if let Some(choices) = member_of_each(&local.value, &reference.name) {
                        reference.qualifier =
                            Some(format!("{}{choices}", facts::LUA_LOCAL_PREFIX).into());
                    }
                } else if let Some((head, _)) = receiver.as_str().split_once(':')
                    && let Some(&Some(index)) = self.active.get(head.trim_end())
                {
                    // `parser:option("-a"):args(1)` behind `local parser = cli.new()`
                    let local = &mut self.locals[index];
                    self.flow.settle(local);
                    if local.value.starts_with("(@") {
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
                } else if let Some(spec) = required(receiver.as_str())
                    && self.active.get("require").copied().flatten().is_none()
                {
                    // `require "rows".open()`
                    reference.qualifier = Some(
                        format!("{}@{spec}/{}", facts::LUA_LOCAL_PREFIX, reference.name).into(),
                    );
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
                    // `new_row():open()` with `local function new_row()`
                    let function = match self.active.get(owner) {
                        Some(&Some(index)) if member.is_empty() => self.locals[index].value,
                        _ => Name::default(),
                    };
                    let function = if function.is_empty() {
                        value.as_str()
                    } else {
                        function.as_str()
                    };
                    let object =
                        object_of(&self.results, function).unwrap_or_else(|| format!("({value})"));
                    reference.qualifier = Some(
                        format!("{}{object}{}", facts::LUA_LOCAL_PREFIX, reference.name).into(),
                    );
                }
                continue;
            }
            let Some(&Some(index)) = self.active.get(reference.name.as_str()) else {
                // The global function of Lua 5.1, which 5.2 moved to `table`.
                if reference.name == *"unpack" && !self.unpacks {
                    reference.qualifier = Some(Name::from(facts::LUA_LOCAL_PREFIX));
                }
                continue;
            };
            let local = &mut self.locals[index];
            self.flow.settle(local);
            if self.closures.last().is_some_and(|open| index < open.locals) {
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
                self.parameter(name);
            }
        }
    }

    fn parameter(&mut self, name: &'a str) {
        self.local(name, Name::default());
        if let Some(local) = self.locals.last_mut() {
            local.parameter = true;
        }
    }

    fn function(&mut self, node: tree_sitter::Node) {
        let Some(id) = node.child_by_field_name("name") else {
            return;
        };
        let target = match self.identifier(id) {
            Some(name) => Target::Name(name),
            None => {
                let field = id
                    .child_by_field_name("field")
                    .or_else(|| id.child_by_field_name("method"))
                    .and_then(|field| self.identifier(field));
                Target::Member(self.table(id), field.unwrap_or_default())
            }
        };
        let local = node.child(0).is_some_and(|child| child.kind() == "local");
        self.declared(node.start_byte(), id.end_byte(), local, target);
    }

    /// `table` of `table.field` when it is a plain name.
    fn table(&self, node: tree_sitter::Node) -> Option<&'a str> {
        node.child_by_field_name("table")
            .and_then(|table| self.identifier(table))
    }

    fn declared(&mut self, start: usize, name_end: usize, local: bool, target: Target<'a>) {
        // The assembler and the cursor both visit declarations in byte order.
        while self
            .spans
            .get(self.symbol)
            .is_some_and(|&(first, _)| first < start)
        {
            self.symbol += 1;
        }
        let matched = self
            .spans
            .get(self.symbol)
            .is_some_and(|&(first, _)| first == start);
        self.declaring = match target {
            Target::Name(name) if local || matches!(self.active.get(name), Some(Some(_))) => {
                if matched {
                    format!("#{}", self.symbol).into()
                } else {
                    Name::default()
                }
            }
            Target::Name(name) => name.into(),
            Target::Member(Some(table), field) => format!("{table}.{field}").into(),
            _ => Name::default(),
        };
        match target {
            Target::Name(name) => {
                self.advance(name_end);
                let value = if matched {
                    Name::from(format!("#{}", self.symbol))
                } else {
                    Name::default()
                };
                if local {
                    self.local(name, value);
                } else if let Some(&Some(index)) = self.active.get(name) {
                    self.write(index, value);
                }
            }
            Target::Member(Some(table), _)
                if matched && self.returned.is_some_and(|returned| returned != table) =>
            {
                if let Some(symbol) = self.symbols.get_mut(self.symbol) {
                    symbol.flags |= facts::FLAG_LUA_OTHER_TABLE;
                }
            }
            _ => {}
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
        let assignment = if local {
            parts(node).first().copied()
        } else {
            Some(node)
        };
        let mut pairs = smallvec::SmallVec::<[(Target, Given); 1]>::new();
        if let Some(assignment) = assignment {
            let inner = parts(assignment);
            // `local a, b` has no values and is the list of its names.
            let (names, values) = if assignment.kind() == "variable_list" {
                (inner, NodeList::new())
            } else if let [names, values, ..] = inner.as_slice() {
                (parts(*names), parts(*values))
            } else {
                (NodeList::new(), NodeList::new())
            };
            let names = names.iter().filter(|name| name.kind() != "attribute");
            for (index, &name) in names.enumerate() {
                let given = given_at(
                    |index| values.get(index).map(|&value| self.given(value)),
                    index,
                );
                pairs.push((self.target(name), given));
            }
        }
        self.assign(node.start_byte(), node.end_byte(), local, &pairs);
    }

    fn target(&self, node: tree_sitter::Node) -> Target<'a> {
        if let Some(name) = self.identifier(node) {
            return Target::Name(name);
        }
        let field = node
            .child_by_field_name("field")
            .and_then(|field| self.identifier(field));
        match field {
            Some(field) if node.kind() == "dot_index_expression" => {
                Target::Member(self.table(node), field)
            }
            _ => Target::Other,
        }
    }

    fn assign(&mut self, start: usize, end: usize, local: bool, pairs: &[(Target<'a>, Given<'a>)]) {
        self.advance(end);
        let mut pending = smallvec::SmallVec::<[(&str, Name); 4]>::new();
        for &(target, given) in pairs {
            let function = matches!(given, Given::Function);
            let name = match target {
                Target::Name(name) => name,
                Target::Member(Some(table), field) => {
                    self.assign_member(start, table, field, given);
                    continue;
                }
                _ => continue,
            };
            if !local && !matches!(self.active.get(name), Some(Some(_))) {
                // `d = Date()` or `T = require "pl.tablex"` of a script: the file reads its global
                // like a local.
                let made = self.value(given);
                if made.starts_with(['(', '@']) {
                    pending.push((name, made));
                }
                continue;
            }
            let constant = (local && self.closures.is_empty())
                .then(|| self.constant(start, name))
                .flatten();
            let alias = constant
                .or_else(|| {
                    let assigned = function.then(|| self.assigned(start, name));
                    assigned.flatten()
                })
                .unwrap_or_else(|| self.value(given));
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
        // `M.new = function() return setmetatable({}, Row) end`
        if let (&[(target, Given::Function)], Some((at, gives))) = (pairs, self.finished.take())
            && at == end
        {
            let function = match target {
                Target::Name(name) => self.value(Given::Name(name)),
                Target::Member(Some(table), field) => format!("{table}.{field}").into(),
                _ => Name::default(),
            };
            if !function.is_empty() && !function.contains(facts::LUA_LOCAL_SEPARATOR) {
                self.note_result(function, gives);
            }
        }
    }

    /// `Other.open = function` beside `return M`, and `M.open = open`, which gives a function to
    /// others.
    fn assign_member(&mut self, start: usize, table: &str, field: &str, given: Given<'a>) {
        // `Map.keys = tablex.keys`
        let value = self.value(given);
        let function = self.flow.path.is_empty()
            && !matches!(given, Given::Function)
            && (value.starts_with('#')
                || value.starts_with('@') && !value.ends_with('/')
                || value.contains('.') && !value.contains(['(', '@', facts::LUA_LOCAL_SEPARATOR]));
        let shared = u8::from(self.returned == Some(table));
        let value = if function { value.as_str() } else { "?" };
        self.members
            .push((format!("{shared}\t{table}\t{field}"), value.to_owned()));
        let Some(returned) = self.returned else {
            return;
        };
        if returned != table {
            let index = self.spans.partition_point(|&(first, _)| first < start);
            if matches!(given, Given::Function)
                && self.spans.get(index).is_some_and(|span| span.0 == start)
                && let Some(symbol) = self.symbols.get_mut(index)
            {
                symbol.flags |= facts::FLAG_LUA_OTHER_TABLE;
            }
            return;
        }
        if self.flow.path.is_empty()
            && let Given::Name(value) = given
            && field == value
            && let Some(&Some(index)) = self.active.get(value)
            && let Some(symbol) = self
                .read(index)
                .strip_prefix('#')
                .and_then(|index| index.parse::<usize>().ok())
            && let Some(definition) = self.symbols.get_mut(symbol)
            && definition.name.as_str() == field
        {
            definition.exported = true;
        }
    }

    /// The text that `require "rows"` loads; `require` can be another function by now.
    fn loads(&mut self, spec: &str) -> bool {
        let known = self.active.get("require").copied().flatten();
        !spec.contains(['\u{1e}', '\u{1f}'])
            && known
                .is_none_or(|index| matches!(self.read(index).as_str(), "require" | "_G.require"))
    }

    /// The value in a form that needs no tree.
    fn given(&self, node: tree_sitter::Node) -> Given<'a> {
        let callee = match node.kind() {
            "function_definition" => return Given::Function,
            "function_call" => node.child_by_field_name("name"),
            _ => return self.plain(node),
        };
        match callee.map(|callee| (callee.kind(), self.plain(callee))) {
            Some(("identifier", Given::Name(name))) => match self.plain(node) {
                Given::Loaded(spec) => Given::Loaded(spec),
                _ => self
                    .tried(node, name)
                    .map(Given::Tried)
                    .or_else(|| self.object(node, name).map(Given::Object))
                    .unwrap_or(Given::Made(name)),
            },
            Some(("dot_index_expression", Given::Member(table, field))) => {
                Given::MadeMember(table, field)
            }
            Some(("dot_index_expression", Given::LoadedMember(spec, field))) => {
                Given::MadeLoaded(spec, field)
            }
            _ => Given::Other,
        }
    }

    /// `name`, `require "rows"` and a member of either.
    fn plain(&self, node: tree_sitter::Node) -> Given<'a> {
        if let Some(name) = self.identifier(node) {
            return Given::Name(name);
        }
        if let Some(spec) = self.spec(node) {
            return Given::Loaded(spec);
        }
        if node.kind() != "dot_index_expression" {
            return Given::Other;
        }
        let field = node
            .child_by_field_name("field")
            .and_then(|field| self.identifier(field));
        let (Some(table), Some(field)) = (node.child_by_field_name("table"), field) else {
            return Given::Other;
        };
        match (self.identifier(table), self.spec(table)) {
            (Some(name), _) => Given::Member(name, field),
            (None, Some(spec)) => Given::LoadedMember(spec, field),
            _ => Given::Other,
        }
    }

    /// `rows` of `pcall(require, "rows")`
    fn tried(&self, call: tree_sitter::Node, name: &str) -> Option<&'a str> {
        let arguments = parts(call.child_by_field_name("arguments")?);
        let [loader, spec] = arguments.as_slice() else {
            return None;
        };
        if name != "pcall" || self.identifier(*loader)? != "require" {
            return None;
        }
        spec.child_by_field_name("content")?
            .utf8_text(self.source)
            .ok()
    }

    /// `Row` of `setmetatable({}, Row)` and `setmetatable({}, { __index = Row })`
    fn object(&self, call: tree_sitter::Node, name: &str) -> Option<&'a str> {
        let arguments = parts(call.child_by_field_name("arguments")?);
        let [_, class] = arguments.as_slice() else {
            return None;
        };
        if name != "setmetatable" {
            return None;
        }
        if class.kind() != "table_constructor" {
            return self.identifier(*class);
        }
        let indexed = parts(*class).into_iter().rev().find(|field| {
            field
                .child_by_field_name("name")
                .is_some_and(|name| self.identifier(name) == Some("__index"))
        })?;
        self.identifier(indexed.child_by_field_name("value")?)
    }

    fn spec(&self, call: tree_sitter::Node) -> Option<&'a str> {
        if call.kind() != "function_call"
            || self.identifier(call.child_by_field_name("name")?)? != "require"
        {
            return None;
        }
        call.child_by_field_name("arguments")?
            .named_child(0)?
            .child_by_field_name("content")?
            .utf8_text(self.source)
            .ok()
    }

    fn value(&mut self, given: Given<'a>) -> Name {
        match given {
            Given::Name(name) => self
                .active
                .get(name)
                .copied()
                .flatten()
                .map_or_else(|| Name::from(name), |index| self.read(index)),
            Given::Loaded(spec) if self.loads(spec) => format!("@{spec}/").into(),
            Given::Loaded(_) => self.made(Given::Name("require")),
            Given::LoadedMember(spec, field) if self.loads(spec) => {
                format!("@{spec}/{field}").into()
            }
            Given::Member(owner, field) => {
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
                format!("{owner}.{field}").into()
            }
            Given::Made(name) => self.made(Given::Name(name)),
            Given::MadeMember(owner, field) => self.made(Given::Member(owner, field)),
            Given::MadeLoaded(spec, field) => self.made(Given::LoadedMember(spec, field)),
            Given::Object(table) => {
                let class = self.value(Given::Name(table));
                if class.starts_with('@') && class.ends_with('/') {
                    format!("({class})").into()
                } else {
                    format!("(={table})").into()
                }
            }
            Given::LoadedMember(..)
            | Given::Tried(_)
            | Given::Indexed(_)
            | Given::Function
            | Given::Other => Name::default(),
        }
    }

    /// `Date(2024)`, `xml.new("a")`: an object of whatever that makes.
    fn made(&mut self, callee: Given<'a>) -> Name {
        let made = self.value(callee);
        let plain = !made.is_empty() && !made.contains(['(', facts::LUA_LOCAL_SEPARATOR]);
        if plain {
            object_of(&self.results, &made)
                .unwrap_or_else(|| format!("({made})"))
                .into()
        } else {
            Name::default()
        }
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

type NodeList<'tree> = smallvec::SmallVec<[tree_sitter::Node<'tree>; 4]>;

/// The named children without comments.
fn parts(node: tree_sitter::Node<'_>) -> NodeList<'_> {
    let mut cursor = node.walk();
    node.named_children(&mut cursor)
        .filter(|child| !child.is_extra())
        .collect()
}

/// `(#3=Row)`: the object that a function of the file gives back, when it says which.
fn object_of(results: &crate::domain::hash::FastMap<Name, Name>, function: &str) -> Option<String> {
    let object = results.get(function).filter(|object| !object.is_empty())?;
    Some(match object.strip_prefix("(=") {
        Some(class) => format!("({function}={class}"),
        None => object.to_string(),
    })
}

/// `rows` of the receiver `require "rows"` or `require("rows")`.
fn required(receiver: &str) -> Option<&str> {
    let text = receiver.strip_prefix("require")?.trim();
    let text = match text.strip_prefix('(') {
        Some(inside) => inside.strip_suffix(')')?.trim(),
        None => text,
    };
    let quote = text.chars().next().filter(|ch| matches!(ch, '"' | '\''))?;
    let spec = text.strip_prefix(quote)?.strip_suffix(quote)?;
    let plain = !spec.is_empty() && !spec.contains(['"', '\'', '\u{1e}', '\u{1f}']);
    plain.then_some(spec)
}

/// The member of every module and object that a conditional value can be.
fn member_of_each(value: &str, member: &str) -> Option<String> {
    let mut choices = String::new();
    for one in value
        .strip_prefix(facts::LUA_LOCAL_SEPARATOR)?
        .split(facts::LUA_LOCAL_SEPARATOR)
    {
        if one.starts_with('(') || one.starts_with('@') && one.ends_with('/') {
            merge_choices(&mut choices, &format!("{one}{member}"));
        }
    }
    (!choices.is_empty()).then_some(choices)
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
