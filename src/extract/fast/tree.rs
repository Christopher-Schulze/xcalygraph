//! A small syntax tree for the readers of languages whose facts hang on places in a tree: the
//! reader closes nodes over what it has read, `assemble` turns the places that the reader picks
//! into the facts of the tree-sitter engine (`engine::assemble`). The kinds and fields are those
//! of the grammar, so a reader states its query against the same shapes.

use super::lexer::Token;
use crate::domain::facts::{
    self, Binding, Coverage, EnvAccess, EnvRead, Facts, FieldName, Fields, Import, Ref, RefKind,
    SymKind, Symbol,
};
use crate::domain::hash::FastSet;
use crate::domain::name::Name;
use crate::extract::engine::{self, Definition, FileContext, Hooks, Parsed};

/// What stands between the tokens: comments and, in some languages, directives.
#[derive(Clone, Copy)]
pub struct Extra {
    pub kind: &'static str,
    pub start: u32,
    pub end: u32,
    pub line: u32,
}

/// The tokens of a file without its extras.
pub struct Tokens {
    pub toks: Vec<Token>,
    pub extras: Vec<Extra>,
}

impl Tokens {
    pub fn comments(&self) -> Vec<std::ops::Range<usize>> {
        self.extras
            .iter()
            .filter(|extra| extra.kind == "comment")
            .map(|extra| extra.start as usize..extra.end as usize)
            .collect()
    }
}

/// A condition of the preprocessor. Each choice leaves out the bytes that it names.
pub struct Condition {
    pub start: u32,
    pub choices: Vec<Vec<(u32, u32)>>,
    /// The first choice keeps one of several branches.
    pub several: bool,
    /// It stands inside of a statement, so the first choice is the least that helps.
    pub cuts: bool,
    /// The opening directive as written, in small letters: equal conditions choose alike.
    pub key: String,
}

/// The tokens outside of the bytes that these choices leave out; 0 leaves out nothing.
fn without(tokens: &Tokens, conditions: &[Condition], choices: &[usize]) -> Tokens {
    let mut dropped: Vec<(u32, u32)> = Vec::new();
    for (at, condition) in conditions.iter().enumerate() {
        if choices[at] > 0 {
            dropped.extend(condition.choices[choices[at] - 1].iter().copied());
        }
    }
    dropped.sort_unstable();
    dropped.dedup_by(|next, last| {
        let touches = next.0 <= last.1;
        if touches {
            last.1 = last.1.max(next.1);
        }
        touches
    });
    // The end of a statement without a width of its own belongs to what stands in front of it.
    let stays = |start: u32, end: u32| {
        let Some(at) = dropped
            .partition_point(|&(from, _)| from <= start)
            .checked_sub(1)
        else {
            return true;
        };
        let (from, to) = dropped[at];
        start >= to || end == start && start == from
    };
    Tokens {
        toks: tokens
            .toks
            .iter()
            .filter(|token| stays(token.start, token.end))
            .copied()
            .collect(),
        extras: tokens
            .extras
            .iter()
            .filter(|extra| stays(extra.start, extra.end))
            .copied()
            .collect(),
    }
}

/// How many conditions in front of an error may be its cause.
const NEAR_CONDITIONS: usize = 12;
/// How many conditions are judged one by one. A file with more of them gets its first branches.
const SINGLE_CHOICES: usize = 8;
const MOST_ATTEMPTS: usize = 150;
/// How many readings may bring branches back.
const MOST_READINGS: usize = 100;
/// How many tokens all attempts together may read: a large broken file is given up soon.
const MOST_TOKENS: usize = 4_000_000;

/// The tokens without the branches that do not fit together: each step leaves one more out, the
/// nearest in front of the error first, and stays where the reader comes further. `read` gives the
/// place where the reader stops, or nothing for a file that it reads.
pub fn fit(
    tokens: &Tokens,
    conditions: &[Condition],
    stop: u32,
    read: impl Fn(&Tokens) -> Option<u32>,
) -> Option<Tokens> {
    super::beyond_grammar();
    let mut choices: Vec<usize> = conditions
        .iter()
        .map(|condition| usize::from(condition.cuts))
        .collect();
    let mut furthest = stop;
    let mut attempts = 0;
    // The conditions that cut a statement first, on their own.
    let mut steps = usize::from(!conditions.iter().any(|condition| condition.cuts));
    loop {
        if steps == 0 {
            let Some(stop) = read(&without(tokens, conditions, &choices)) else {
                return Some(restored(tokens, conditions, choices, &read));
            };
            furthest = stop;
        }
        steps += 1;
        if steps == SINGLE_CHOICES {
            for (at, condition) in conditions.iter().enumerate() {
                if condition.several && choices[at] == 0 {
                    choices[at] = 1;
                }
            }
            let Some(stop) = read(&without(tokens, conditions, &choices)) else {
                return Some(restored(tokens, conditions, choices, &read));
            };
            furthest = stop;
        }
        let before: Vec<usize> = (0..conditions.len())
            .rev()
            .filter(|&at| conditions[at].start <= furthest)
            .collect();
        // The nearest ones and, however far away they open, those around the error.
        let (close, far) = before.split_at(before.len().min(NEAR_CONDITIONS));
        let around = far.iter().filter(|&&at| {
            let whole = conditions[at].choices.last().into_iter().flatten();
            whole
                .clone()
                .any(|&(from, to)| (from..to).contains(&furthest))
        });
        let mut near: Vec<usize> = close.iter().chain(around).copied().collect();
        // `{$ifdef A} try {$else} begin {$endif} .. {$ifdef A} finally {$endif}`: a branch too
        // many is the likelier cause than a branch too few.
        near.sort_by_key(|&at| !(conditions[at].several && choices[at] == 0));
        let mut further = None;
        'search: for at in near {
            let condition = &conditions[at];
            let before = choices[at];
            let alike: Vec<usize> = (0..conditions.len())
                .filter(|&other| {
                    other != at
                        && choices[other] == before
                        && conditions[other].several == condition.several
                        && conditions[other].key == condition.key
                })
                .collect();
            for choice in before + 1..=condition.choices.len() {
                // All equal conditions together, then this one alone.
                for together in [true, false] {
                    if together && alike.is_empty() {
                        continue;
                    }
                    attempts += 1;
                    if attempts > MOST_ATTEMPTS || attempts * tokens.toks.len() > MOST_TOKENS {
                        return None;
                    }
                    choices[at] = choice;
                    for &other in &alike {
                        choices[other] = if together { choice } else { before };
                    }
                    let Some(stop) = read(&without(tokens, conditions, &choices)) else {
                        return Some(restored(tokens, conditions, choices, &read));
                    };
                    if stop > furthest {
                        further = Some(stop);
                        break 'search;
                    }
                }
            }
            choices[at] = before;
        }
        furthest = further?;
    }
}

/// The tokens of choices that fit, with every branch back that fits as well: half of the
/// conditions at a time, so that few of many need few readings.
fn restored(
    tokens: &Tokens,
    conditions: &[Condition],
    mut choices: Vec<usize>,
    read: &impl Fn(&Tokens) -> Option<u32>,
) -> Tokens {
    let chosen: Vec<usize> = (0..conditions.len())
        .filter(|&at| choices[at] > 0)
        .collect();
    let mut readings = 0;
    let mut open = vec![chosen];
    while let Some(part) = open.pop() {
        if part.len() > 1 {
            let (left, right) = part.split_at(part.len() / 2);
            open.push(right.to_vec());
            open.push(left.to_vec());
        }
        readings += 1;
        if readings > MOST_READINGS || readings * tokens.toks.len() > MOST_TOKENS {
            break;
        }
        let mut whole = choices.clone();
        for &at in &part {
            whole[at] = 0;
        }
        if whole != choices && read(&without(tokens, conditions, &whole)).is_none() {
            choices = whole;
            if part.len() > 1 {
                open.truncate(open.len() - 2);
            }
        }
    }
    without(tokens, conditions, &choices)
}

const NONE: u32 = u32::MAX;

pub struct Node<'a> {
    pub kind: &'a str,
    /// The field of the parent that it fills, or nothing.
    pub field: &'static str,
    pub start: u32,
    pub end: u32,
    pub line: u32,
    parent: u32,
    /// Its place among the children of the parent.
    at: u32,
    /// Its children in `Tree::pool`.
    first: u32,
    count: u32,
    /// A keyword or sign is no named node.
    pub named: bool,
    extra: bool,
}

/// Where a node starts.
#[derive(Clone, Copy)]
pub struct Mark {
    stack: usize,
    pub start: u32,
    line: u32,
}

pub struct Builder<'a> {
    text: &'a str,
    extras: &'a [Extra],
    nodes: Vec<Node<'a>>,
    kids: Vec<u32>,
    /// Finished nodes without a parent.
    stack: Vec<u32>,
    /// The extra that comes next.
    extra: usize,
    /// Where the token ends that was read last.
    end: u32,
}

impl<'a> Builder<'a> {
    pub fn new(text: &'a str, tokens: &'a Tokens) -> Self {
        Builder {
            text,
            extras: &tokens.extras,
            nodes: Vec::with_capacity(tokens.toks.len() + tokens.extras.len()),
            kids: Vec::with_capacity(tokens.toks.len() + tokens.extras.len()),
            stack: Vec::new(),
            extra: 0,
            end: 0,
        }
    }

    fn push(&mut self, node: Node<'a>) {
        self.stack.push(self.nodes.len() as u32);
        self.nodes.push(node);
    }

    /// Places the extras in front of a byte.
    fn flush(&mut self, before: u32) {
        while let Some(extra) = self.extras.get(self.extra).filter(|x| x.start < before) {
            self.extra += 1;
            self.push(Node {
                kind: extra.kind,
                field: "",
                start: extra.start,
                end: extra.end,
                line: extra.line,
                parent: NONE,
                at: 0,
                first: 0,
                count: 0,
                named: true,
                extra: true,
            });
        }
    }

    /// Takes a token that no fact hangs on.
    pub fn pass(&mut self, token: &Token) {
        self.flush(token.start);
        self.end = token.end;
    }

    /// Takes the extra that comes next into the node that is open.
    pub fn take_extra(&mut self) {
        if let Some(extra) = self.extras.get(self.extra) {
            self.end = extra.end;
            self.flush(extra.end);
        }
    }

    /// Takes a token as a node.
    pub fn leaf(&mut self, token: &Token, kind: &'a str, named: bool) {
        self.pass(token);
        self.push(Node {
            kind,
            field: "",
            start: token.start,
            end: token.end,
            line: token.line,
            parent: NONE,
            at: 0,
            first: 0,
            count: 0,
            named,
            extra: false,
        });
    }

    /// A node starts with this token.
    pub fn mark(&mut self, token: &Token) -> Mark {
        self.flush(token.start);
        Mark {
            stack: self.stack.len(),
            start: token.start,
            line: token.line,
        }
    }

    /// Closes a node over everything since its mark. Extras behind its last token stay outside.
    pub fn close(&mut self, mark: Mark, kind: &'a str) {
        let behind = self.stack[mark.stack..].iter().rev().take_while(|&&node| {
            let node = &self.nodes[node as usize];
            node.extra && node.start >= self.end
        });
        let to = self.stack.len() - behind.count();
        let first = self.kids.len();
        let node = self.nodes.len() as u32;
        for at in mark.stack..to {
            let kid = self.stack[at];
            self.nodes[kid as usize].parent = node;
            self.nodes[kid as usize].at = (at - mark.stack) as u32;
            self.kids.push(kid);
        }
        self.nodes.push(Node {
            kind,
            field: "",
            start: mark.start,
            end: self.end,
            line: mark.line,
            parent: NONE,
            at: 0,
            first: first as u32,
            count: (to - mark.stack) as u32,
            named: true,
            extra: false,
        });
        if to > mark.stack {
            self.stack[mark.stack] = node;
            self.stack.drain(mark.stack + 1..to);
        } else {
            self.stack.insert(mark.stack, node);
        }
    }

    /// How many nodes there are.
    pub fn size(&self) -> usize {
        self.nodes.len()
    }

    /// The node that was finished last.
    pub fn last(&self) -> Option<&Node<'a>> {
        let last = self.stack.iter().rev();
        last.map(|&node| &self.nodes[node as usize])
            .find(|node| !node.extra)
    }

    /// Names the field of its parent that the node finished last fills.
    pub fn field(&mut self, field: &'static str) {
        for at in (0..self.stack.len()).rev() {
            let node = &mut self.nodes[self.stack[at] as usize];
            if !node.extra {
                node.field = field;
                return;
            }
        }
    }

    /// The tree of the file under a root of this kind.
    pub fn finish(mut self, kind: &'a str) -> Tree<'a> {
        self.flush(NONE);
        let (start, line) = self
            .stack
            .first()
            .map(|&first| &self.nodes[first as usize])
            .map_or((0, 1), |first| (first.start, first.line));
        self.end = self.text.len() as u32;
        let count = self.stack.len();
        for at in 0..count {
            let kid = self.stack[at];
            self.nodes[kid as usize].parent = self.nodes.len() as u32;
            self.nodes[kid as usize].at = at as u32;
        }
        let first = self.kids.len() as u32;
        self.kids.extend_from_slice(&self.stack);
        self.nodes.push(Node {
            kind,
            field: "",
            start,
            end: self.end,
            line,
            parent: NONE,
            at: 0,
            first,
            count: count as u32,
            named: true,
            extra: false,
        });
        Tree {
            source: self.text,
            nodes: self.nodes,
            pool: self.kids,
        }
    }
}

/// The nodes of a file; children stand in front of their parents, the root is the last one.
pub struct Tree<'a> {
    pub source: &'a str,
    pub nodes: Vec<Node<'a>>,
    /// The children of all nodes, side by side for each.
    pool: Vec<u32>,
}

impl<'a> Tree<'a> {
    pub fn root(&self) -> usize {
        self.nodes.len() - 1
    }

    pub fn kids(&self, node: usize) -> &[u32] {
        let node = &self.nodes[node];
        &self.pool[node.first as usize..(node.first + node.count) as usize]
    }

    pub fn text(&self, node: usize) -> &'a str {
        let node = &self.nodes[node];
        self.source
            .get(node.start as usize..node.end as usize)
            .unwrap_or_default()
    }

    pub fn kind(&self, node: usize) -> &'a str {
        self.nodes[node].kind
    }

    /// The first child in this field.
    pub fn child(&self, node: usize, field: &str) -> Option<usize> {
        let kids = self.kids(node).iter();
        kids.map(|&kid| kid as usize)
            .find(|&kid| self.nodes[kid].field == field)
    }

    /// The first child of this kind.
    pub fn child_of(&self, node: usize, kind: &str) -> Option<usize> {
        let kids = self.kids(node).iter();
        kids.map(|&kid| kid as usize)
            .find(|&kid| self.nodes[kid].kind == kind)
    }

    pub fn parent(&self, node: usize) -> Option<usize> {
        let parent = self.nodes[node].parent;
        (parent != NONE).then_some(parent as usize)
    }

    /// The kind of the parent, or nothing for the root.
    pub fn parent_kind(&self, node: usize) -> &'a str {
        self.parent(node)
            .map_or("", |parent| self.nodes[parent].kind)
    }

    /// The named node in front of it under the same parent.
    pub fn before(&self, node: usize) -> Option<usize> {
        let parent = self.parent(node)?;
        let kids = &self.kids(parent)[..self.nodes[node].at as usize];
        kids.iter()
            .rev()
            .map(|&kid| kid as usize)
            .find(|&kid| self.nodes[kid].named)
    }

    fn named_count(&self, node: usize) -> usize {
        let kids = self.kids(node).iter();
        kids.filter(|&&kid| self.nodes[kid as usize].named).count()
    }

    /// The node whose neighbors in front describe a definition (`engine::anchor`).
    fn anchor(&self, node: usize) -> usize {
        let mut anchor = node;
        while let Some(parent) = self.parent(anchor) {
            if self.nodes[parent].line != self.nodes[node].line
                || self.named_count(parent) != 1
                || self.parent(parent).is_none()
            {
                break;
            }
            anchor = parent;
        }
        anchor
    }

    /// The line on which a node ends.
    fn end_line(&self, node: usize) -> u32 {
        let breaks = memchr::memchr_iter(b'\n', self.text(node).as_bytes()).count();
        self.nodes[node].line + breaks as u32
    }

    /// The first sentence of the comments directly above a definition (`engine::doc_comment`).
    fn doc(&self, node: usize) -> String {
        let anchor = self.anchor(node);
        let mut expected = self.nodes[anchor].line;
        let mut lines: Vec<String> = Vec::new();
        let mut current = self.before(anchor).or_else(|| {
            let list = self.parent(anchor)?;
            (self.nodes[list].kind == "statements")
                .then(|| self.before(list))
                .flatten()
        });
        while let Some(before) = current {
            if !self.nodes[before].kind.ends_with("comment") {
                break;
            }
            let end_line = self.end_line(before);
            if end_line + 1 < expected {
                break;
            }
            let text = self.text(before);
            if text.starts_with("//!") || text.starts_with("/*!") {
                break;
            }
            let start = self.nodes[before].start as usize;
            if !engine::trails_code(self.source.as_bytes(), start, end_line, expected) {
                lines.push(super::strip_comment(text));
            }
            expected = self.nodes[before].line;
            current = self.before(before);
        }
        lines.reverse();
        facts::first_sentence(&lines.join(" "))
    }

    /// The comments that open the file (`engine::file_doc`).
    fn file_doc(&self) -> String {
        let lines: Vec<String> = self
            .kids(self.root())
            .iter()
            .map(|&kid| kid as usize)
            .take_while(|&kid| self.nodes[kid].kind.ends_with("comment"))
            .map(|kid| {
                let text = self.text(kid);
                super::strip_comment(text.trim_start_matches("//!").trim_start_matches("/*!"))
            })
            .collect();
        facts::clip_space(&lines.join(" "), 400)
    }

    /// The header of a definition up to its body, or its first line.
    fn signature(&self, node: usize, name: &str) -> String {
        let body = self.child(node, "body").or_else(|| {
            let kids = self.kids(node).iter();
            kids.map(|&kid| kid as usize).find(|&kid| {
                let kind = self.nodes[kid].kind;
                self.nodes[kid].named && kind.ends_with("_body") && kind != "type_body"
            })
        });
        let start = self.nodes[node].start as usize;
        // Pascal has its variables and nested routines between the head and the body.
        let head = (self.nodes[node].kind == "defProc")
            .then(|| self.child(node, "header"))
            .flatten()
            .map(|head| self.nodes[head].end as usize);
        let header = match head.or_else(|| body.map(|body| self.nodes[body].start as usize)) {
            Some(end) => self.source.get(start..end).unwrap_or_default(),
            None => {
                let text = self.text(node);
                text.split(['{', '\n']).next().unwrap_or_default()
            }
        };
        let header = engine::tidy_brackets(&facts::normalize_space(header));
        let header = header
            .trim_end_matches(|ch: char| ch == '{' || ch == ';' || ch.is_whitespace())
            .trim_end_matches(" =");
        facts::clip(&engine::compact_parameters(header, name, 160), 160)
    }
}

pub struct RawDef<'a> {
    pub node: usize,
    /// The node of the name; a use at this place is none.
    pub name: usize,
    pub kind: SymKind,
    pub text: &'a str,
    pub owner: Option<&'a str>,
}

pub struct RawRef<'a> {
    pub kind: RefKind,
    pub node: usize,
    pub name: &'a str,
    pub qualifier: Option<&'a str>,
    pub arity: u8,
}

/// A variable or field with its declared type.
pub struct RawTyped<'a> {
    pub node: usize,
    pub name: &'a str,
    pub type_name: String,
}

/// The places in a tree that state facts.
#[derive(Default)]
pub struct Places<'a> {
    pub defs: Vec<RawDef<'a>>,
    /// At most one use for each name.
    pub refs: Vec<RawRef<'a>>,
    /// Nodes that name a variable: a bare use of the name in the same definition reads it.
    pub locals: Vec<usize>,
    pub bindings: Vec<RawTyped<'a>>,
    pub fields: Vec<RawTyped<'a>>,
    pub imports: Vec<Import>,
    /// Name of a variable of the environment and the call that reads it.
    pub envs: Vec<(&'a str, usize)>,
    pub entry: bool,
}

/// The facts at the places of a tree, as `engine::assemble` states them.
pub fn assemble(tree: &Tree, path: &str, hooks: &Hooks, places: Places) -> Parsed {
    let Places {
        mut defs,
        refs,
        locals,
        bindings,
        mut fields,
        mut imports,
        envs,
        entry,
    } = places;
    let start_of = |node: usize| tree.nodes[node].start as usize;
    defs.sort_by_key(|def| {
        (
            start_of(def.node),
            usize::MAX - tree.nodes[def.node].end as usize,
        )
    });
    let spans: Vec<(usize, usize)> = defs
        .iter()
        .map(|def| (start_of(def.node), tree.nodes[def.node].end as usize))
        .collect();
    let context = FileContext {
        path,
        package: None,
    };
    let mut symbols: Vec<Symbol> = Vec::with_capacity(defs.len());
    let mut around: Vec<usize> = Vec::new();
    for (index, def) in defs.iter().enumerate() {
        while around
            .last()
            .is_some_and(|&top| spans[top].1 <= spans[index].0)
        {
            around.pop();
        }
        let parent = around.last().copied();
        around.push(index);
        let parent_kind = parent.map(|parent| symbols[parent].kind());
        let in_type = parent_kind.is_some_and(SymKind::is_type);
        let kind = if def.kind == SymKind::Fn && in_type {
            SymKind::Method
        } else {
            def.kind
        };
        let owner = match (def.owner, parent) {
            (Some(owner), _) => Name::from(engine::type_name(owner)),
            (None, Some(parent)) if kind == SymKind::Method && in_type => symbols[parent].name,
            _ => Name::default(),
        };
        let inherited = parent.map_or(0, |parent| symbols[parent].flags & facts::FLAG_TEST);
        let definition = Definition {
            node_kind: "",
            kind,
            name: def.text,
            text: tree.text(def.node),
            decorations: "",
            test_declaration: false,
            inherited,
            parent: parent.map(|parent| (symbols[parent].kind(), symbols[parent].exported)),
            in_trait_impl: false,
            export_wrapper: false,
        };
        let exported = (hooks.exported)(&definition);
        let flags = (hooks.flags)(&definition, &context) | inherited;
        // The name of an alias can stand far below its start.
        let line = if def.kind == SymKind::Alias {
            tree.nodes[def.name].line
        } else {
            tree.nodes[def.node].line
        };
        let visible = tree.text(def.node).trim_ascii_end();
        let breaks = memchr::memchr_iter(b'\n', visible.as_bytes()).count();
        symbols.push(Symbol {
            kind: Some(kind),
            name: def.text.into(),
            parent: parent.and_then(|parent| u32::try_from(parent).ok()),
            owner,
            line,
            end_line: tree.nodes[def.node].line + breaks as u32,
            signature: tree.signature(def.node, def.text).into(),
            doc: tree.doc(def.node).into(),
            terms: String::new().into(),
            exported,
            flags,
        });
    }
    let scope_of = |byte: usize| -> Option<u32> {
        let mut candidate = spans
            .partition_point(|&(start, _)| start <= byte)
            .checked_sub(1)?;
        while byte >= spans[candidate].1 {
            candidate = symbols[candidate].parent? as usize;
        }
        u32::try_from(candidate).ok()
    };
    // A function of the file hides a builtin of its name, a method of a class does not.
    let functions: FastSet<&str> = symbols
        .iter()
        .filter(|symbol| match (symbol.kind(), symbol.parent) {
            (SymKind::Fn, _) => true,
            (SymKind::Method, Some(parent)) => symbols[parent as usize].kind() == SymKind::Mod,
            _ => false,
        })
        .map(|symbol| symbol.name.as_str())
        .collect();
    let names: FastSet<usize> = defs.iter().map(|def| def.name).collect();
    let hidden: FastSet<(Option<u32>, &str)> = locals
        .iter()
        .map(|&local| (scope_of(start_of(local)), tree.text(local)))
        .collect();
    let mut found: Vec<Ref> = Vec::with_capacity(refs.len());
    for raw in &refs {
        let bare = raw.qualifier.is_none();
        if names.contains(&raw.node)
            || bare && (hooks.builtin)(raw.name) && !functions.contains(raw.name)
        {
            continue;
        }
        let scope = scope_of(start_of(raw.node));
        if bare
            && matches!(raw.kind, RefKind::Call | RefKind::Value)
            && hidden.contains(&(scope, raw.name))
        {
            continue;
        }
        found.push(Ref {
            kind: raw.kind,
            name: raw.name.into(),
            qualifier: raw.qualifier.map(|qualifier| {
                Name::from(facts::clip_space(qualifier, facts::QUALIFIER_TEXT_BUDGET))
            }),
            scope,
            line: tree.nodes[raw.node].line,
            byte: tree.nodes[raw.node].start,
            arity: raw.arity,
        });
    }
    found.sort_by(|a, b| {
        (a.line, &a.name, a.kind, &a.qualifier, a.scope, a.byte).cmp(&(
            b.line,
            &b.name,
            b.kind,
            &b.qualifier,
            b.scope,
            b.byte,
        ))
    });
    let mut typed: Vec<Binding> = bindings
        .into_iter()
        .filter(|raw| !raw.type_name.is_empty())
        .map(|raw| Binding {
            scope: scope_of(start_of(raw.node)),
            name: raw.name.into(),
            type_name: raw.type_name.into(),
            line: tree.nodes[raw.node].line,
            visibility: None,
            value_byte: tree.nodes[raw.node].start,
            declared: true,
        })
        .collect();
    typed.sort_by(|a, b| {
        (a.line, &a.name, &a.type_name, a.scope, a.value_byte).cmp(&(
            b.line,
            &b.name,
            &b.type_name,
            b.scope,
            b.value_byte,
        ))
    });
    typed.dedup();
    fields.sort_by_key(|field| start_of(field.node));
    let mut grouped: Vec<Fields> = Vec::new();
    for field in fields {
        let mut owner = scope_of(start_of(field.node));
        while let Some(at) = owner.filter(|&at| !symbols[at as usize].kind().is_type()) {
            owner = symbols[at as usize].parent;
        }
        let Some(owner) = owner else {
            continue;
        };
        let name = FieldName::Text(field.name.to_owned());
        match grouped.iter_mut().rev().find(|group| group.owner == owner) {
            Some(group) => {
                group.names.push(name);
                group.types.push(field.type_name);
            }
            None => grouped.push(Fields {
                owner,
                names: vec![name],
                types: vec![field.type_name],
            }),
        }
    }
    let mut reads: Vec<EnvRead> = envs
        .iter()
        .filter(|(name, _)| !name.is_empty())
        .map(|&(name, node)| EnvRead {
            name: name.to_owned(),
            scope: scope_of(start_of(node)),
            line: tree.nodes[node].line,
            access: EnvAccess::Read,
        })
        .collect();
    reads.sort_by(|a, b| (a.line, &a.name, a.scope).cmp(&(b.line, &b.name, b.scope)));
    engine::sort_imports(&mut imports);
    Parsed {
        facts: Facts {
            doc: tree.file_doc(),
            symbols,
            imports,
            refs: found,
            bindings: typed,
            fields: grouped,
            envs: reads,
            entry,
            coverage: Coverage::Complete,
            ..Facts::default()
        },
        spans,
        identities: Vec::new(),
        incomplete: false,
    }
}
