//! Generic query-driven extraction: one tree-sitter query per language maps captures to facts.
//!
//! Capture convention (the standard tags names plus extensions):
//! - `@definition.<kind>` with `@name`, optional `@owner` (receiver type of a method);
//!   kinds: function, method, class, struct, interface, trait, enum, type, constant, variable,
//!   macro, module.
//! - `@reference.<kind>` with `@name`, optional `@qualifier`; kinds: call, type, inherit,
//!   implementation.
//! - `@impl` with `@impl.type` and optional `@impl.trait`: methods inside belong to the type.
//! - `@import` with `@import.path` or `@import.tree`, optional `@import.alias`, `@import.name`,
//!   `@import.reexport`.
//! - `@binding` with `@binding.name` and one of `@binding.type` (declared), `@binding.ctor`
//!   (constructed type), `@binding.call` (result of a call), `@binding.range` (element of the
//!   named collection), `@binding.chain` (Rust value recorded as a chain), or only a name for
//!   Rust local shadowing; `@binding.leaf` marks a Rust pattern name typed by its position in
//!   the value.
//! - `@macro.tokens`: an unparsed Rust token group, read by `macro_facts` of the Rust fast path.
//! - `@return` with `@return.type` inside a definition: its declared result type.
//! - `@field` with `@field.name` and `@field.type` inside a type definition.
//! - `@env` with `@env.name`; `@package` for the declared package or namespace.
//! - Captures starting with `_` serve predicates only.

use crate::domain::hash::FastSet as HashSet;
use crate::domain::name::Name;
use std::cell::RefCell;

use tree_sitter::{
    Language, Node, Parser, Query, QueryCapture, QueryCursor, QueryPredicateArg, StreamingIterator,
};

use crate::domain::facts::{
    self, Binding, Coverage, EnvAccess, EnvRead, Facts, FieldName, Fields, Import,
    JuliaCallArgument, Ref, RefKind, SourceIdentity, SourceIdentityKind, SymKind, Symbol,
    VariantField,
};
use crate::domain::hash::FastMap;

/// Language-specific behavior the query cannot express.
pub struct Hooks {
    /// Whether a definition is visible outside its module.
    pub exported: fn(&Definition) -> bool,
    /// Keyword prepended to signatures of definitions whose node omits it (Go `type`, `const`).
    pub signature_prefix: fn(SymKind, &str) -> &'static str,
    /// Test and entry flags of a definition.
    pub flags: fn(&Definition, &FileContext) -> u8,
    /// Expands an `@import.tree` capture into final imports.
    pub expand_import: ImportExpansion,
    /// Unqualified names of builtins and prelude items; references to them are dropped.
    pub builtin: fn(&str) -> bool,
}

pub enum ImportExpansion {
    #[allow(
        dead_code,
        reason = "Text expansion is unused in JS-only or grammar-free builds"
    )]
    Text(fn(&str, u32, bool) -> Vec<Import>),
    #[cfg(any(feature = "lang-typescript", feature = "lang-javascript"))]
    Tree(for<'tree> fn(Node<'tree>, &[u8], u32, bool) -> Vec<Import>),
}

/// What hooks may inspect about a definition.
#[cfg_attr(
    not(all(
        feature = "lang-rust",
        any(feature = "lang-typescript", feature = "lang-javascript")
    )),
    expect(
        dead_code,
        reason = "Definition carries the union of metadata read by Rust and TypeScript hooks"
    )
)]
pub struct Definition<'a> {
    pub kind: SymKind,
    pub name: &'a str,
    /// Source text of the definition node.
    pub text: &'a str,
    /// Text of attribute, decorator and annotation nodes directly before the definition.
    pub decorations: &'a str,
    /// Source-proven test declaration in a JavaScript/TypeScript test-role file.
    pub test_declaration: bool,
    /// Flags inherited from the enclosing definition.
    pub inherited: u8,
    /// Kind and visibility of the enclosing definition.
    pub parent: Option<(SymKind, bool)>,
    /// Inside an implementation of a trait or interface (`impl Trait for T`).
    pub in_trait_impl: bool,
    /// Wrapped by an `export` statement (TypeScript, JavaScript).
    pub export_wrapper: bool,
    /// Grammar node kind of the definition (`test_case_definition`).
    pub node_kind: &'a str,
}

#[cfg_attr(
    not(feature = "lang-go"),
    expect(
        dead_code,
        reason = "FileContext carries the package name used by the Go hook"
    )
)]
pub struct FileContext<'a> {
    pub path: &'a str,
    pub package: Option<&'a str>,
}

/// Default import expansion: the tree text is the module specifier.
#[cfg(any(
    feature = "lang-go",
    feature = "lang-bash",
    feature = "lang-lua",
    feature = "lang-zig",
    feature = "lang-julia",
    feature = "lang-r",
    feature = "lang-ocaml",
    feature = "lang-fortran",
    feature = "lang-pascal",
    feature = "lang-solidity",
    feature = "lang-swift",
    feature = "lang-elixir",
    feature = "lang-erlang",
    feature = "lang-ruby",
    feature = "lang-commonlisp",
    feature = "lang-dart"
))]
pub fn single_import(text: &str, line: u32, reexport: bool) -> Vec<Import> {
    vec![Import {
        spec: unquote(text).into(),
        line,
        reexport,
        ..Import::default()
    }]
}

thread_local! {
    static PARSER: RefCell<Parser> = RefCell::new(Parser::new());
}

#[derive(Default)]
struct RawDef<'tree> {
    node: Option<Node<'tree>>,
    kind: Option<SymKind>,
    name: Name,
    source_identity: Option<String>,
    name_node: usize,
    /// Name node's line for type definitions: the declarator name can sit far
    /// below the node start (`typedef struct { ... } Name;`).
    name_line: u32,
    owner: Option<String>,
    /// Last clause of a multi-clause definition (Elixir `def f(nil)` then `def f(x)`).
    last_clause: Option<Node<'tree>>,
    /// Named `it`, `test` or direct `it.each` callback in a test-role JS/TS file.
    test_declaration: bool,
}

#[derive(Default)]
struct RawRef {
    kind: Option<RefKind>,
    name: Name,
    source_identity: Option<String>,
    qualifier: Option<Name>,
    position: usize,
    line: u32,
    arity: u8,
    julia_arguments: Vec<(u8, String)>,
    /// A JavaScript or TypeScript identifier in any expression: kept when it names an import or
    /// a declaration of the file.
    named: bool,
}

struct AssembledRef {
    reference: Ref,
    identity: Option<String>,
    julia_builtin: bool,
    arguments: Vec<(u8, String)>,
    position: usize,
    node_id: usize,
}

struct LocalCapture<'tree> {
    node: Node<'tree>,
    name: String,
    bounds: Option<(usize, usize, usize)>,
}

#[derive(Clone, Copy)]
struct ScopeContext<'tree> {
    parent: Option<Node<'tree>>,
    frame: Option<usize>,
}

struct ScopeFrame<'tree> {
    node: Node<'tree>,
    parent: Option<usize>,
}

#[derive(Default)]
struct ScopeIndex<'tree> {
    contexts: FastMap<usize, ScopeContext<'tree>>,
    frames: Vec<ScopeFrame<'tree>>,
}

type LocalSpanIndex<'a> = FastMap<&'a str, Vec<(usize, usize)>>;
type LocalDefinitions<'a> = FastMap<(usize, &'a str), Option<u32>>;

impl<'tree> ScopeIndex<'tree> {
    fn build(root: Node<'tree>, targets: &HashSet<usize>, positions: &[usize]) -> Self {
        let mut index = Self::default();
        let mut ancestors = Vec::new();
        let mut scope_stack = Vec::new();
        let mut next_position = 0;
        let mut walk = root.walk();
        loop {
            let node = walk.node();
            while positions
                .get(next_position)
                .is_some_and(|&position| position < node.start_byte())
            {
                next_position += 1;
            }
            // Every target starts at a recorded position, so a subtree without one holds none.
            let pending = positions
                .get(next_position)
                .copied()
                .filter(|&position| position < node.end_byte());
            if node.is_named() && targets.contains(&node.id()) {
                index.contexts.insert(
                    node.id(),
                    ScopeContext {
                        parent: ancestors.last().copied(),
                        frame: scope_stack.last().copied(),
                    },
                );
            }
            if pending.is_some() && node.is_named() && is_scope_context_node(node.kind()) {
                let frame = index.frames.len();
                index.frames.push(ScopeFrame {
                    node,
                    parent: scope_stack.last().copied(),
                });
                scope_stack.push(frame);
            }
            // Children ending at or before the next position hold no position: skip them.
            if let Some(position) = pending
                && walk.goto_first_child_for_byte(position).is_some()
            {
                ancestors.push(node);
                continue;
            }
            loop {
                let leaving = walk.node();
                if walk.goto_next_sibling() {
                    if ancestors
                        .last()
                        .is_some_and(|parent: &Node| parent.id() == leaving.id())
                    {
                        ancestors.pop();
                    }
                    if scope_stack
                        .last()
                        .is_some_and(|&frame| index.frames[frame].node.id() == leaving.id())
                    {
                        scope_stack.pop();
                    }
                    break;
                }
                if !walk.goto_parent() {
                    return index;
                }
                if ancestors
                    .last()
                    .is_some_and(|parent: &Node| parent.id() == leaving.id())
                {
                    ancestors.pop();
                }
                if scope_stack
                    .last()
                    .is_some_and(|&frame| index.frames[frame].node.id() == leaving.id())
                {
                    scope_stack.pop();
                }
            }
        }
    }

    fn local_bounds(&self, node: Node<'tree>) -> Option<(usize, usize, usize)> {
        let mut frame = self.contexts.get(&node.id())?.frame;
        while let Some(index) = frame {
            let current = self.frames[index].node;
            if current.kind() == "catch_clause"
                && current
                    .child_by_field_name("parameter")
                    .is_some_and(|parameter| {
                        parameter.start_byte() <= node.start_byte()
                            && node.end_byte() <= parameter.end_byte()
                    })
                && let Some(body) = current.child_by_field_name("body")
            {
                return Some((body.start_byte(), body.end_byte(), current.id()));
            }
            if current.kind() == "for_in_statement"
                && current
                    .child_by_field_name("left")
                    .is_some_and(|left| left.id() == node.id())
            {
                return Some((current.start_byte(), current.end_byte(), current.id()));
            }
            if matches!(
                current.kind(),
                "function_expression" | "arrow_function" | "generator_function"
            ) {
                return Some((current.start_byte(), current.end_byte(), current.id()));
            }
            if matches!(current.kind(), "function_declaration" | "method_definition") {
                break;
            }
            frame = self.frames[index].parent;
        }
        None
    }

    fn python_list_local_is_lambda_parameter(&self, node: Node<'tree>) -> bool {
        let Some(context) = self.contexts.get(&node.id()) else {
            return false;
        };
        let mut frame = context.frame;
        while let Some(index) = frame {
            let current = self.frames[index].node;
            if current.kind() == "lambda_parameters" {
                return true;
            }
            if matches!(current.kind(), "function_definition" | "lambda" | "module") {
                return false;
            }
            frame = self.frames[index].parent;
        }
        false
    }

    fn python_list_lambda_body(&self, node: Node<'tree>) -> Option<Node<'tree>> {
        let mut frame = self.contexts.get(&node.id())?.frame;
        while let Some(index) = frame {
            let current = self.frames[index].node;
            if current.kind() == "lambda" {
                return current.child_by_field_name("body");
            }
            frame = self.frames[index].parent;
        }
        None
    }

    fn python_list_is_default_value(&self, node_id: usize, position: usize) -> bool {
        let Some(context) = self.contexts.get(&node_id) else {
            return false;
        };
        let Some(list) = context.parent.filter(|parent| parent.kind() == "list") else {
            return false;
        };
        let mut frame = context.frame;
        while let Some(index) = frame {
            let current = self.frames[index].node;
            if current.id() == list.id() {
                frame = self.frames[index].parent;
                break;
            }
            frame = self.frames[index].parent;
        }
        while let Some(index) = frame {
            let current = self.frames[index].node;
            if matches!(
                current.kind(),
                "default_parameter" | "typed_default_parameter"
            ) && current
                .child_by_field_name("value")
                .is_some_and(|value| value.start_byte() <= position && position < value.end_byte())
                && self.frames[index]
                    .parent
                    .is_some_and(|parent| self.frames[parent].node.kind() == "parameters")
            {
                return true;
            }
            if matches!(current.kind(), "function_definition" | "lambda" | "module") {
                return false;
            }
            frame = self.frames[index].parent;
        }
        false
    }
}

fn is_scope_context_node(kind: &str) -> bool {
    matches!(
        kind,
        "list"
            | "default_parameter"
            | "typed_default_parameter"
            | "parameters"
            | "lambda"
            | "lambda_parameters"
            | "function_definition"
            | "module"
            | "statement_block"
            | "program"
            | "function_expression"
            | "function_declaration"
            | "arrow_function"
            | "generator_function"
            | "method_definition"
            | "for_in_statement"
            | "catch_clause"
    )
}

#[derive(Default)]
struct RawImport<'tree> {
    path: Option<String>,
    tree: Option<Node<'tree>>,
    alias: Option<String>,
    names: Vec<String>,
    reexport: bool,
    line: u32,
}

#[derive(Default)]
struct RawBinding {
    name: Option<Name>,
    type_name: Option<Name>,
    declared: bool,
    call: bool,
    try_result: bool,
    position: usize,
    line: u32,
    visibility: Option<std::ops::Range<u32>>,
    /// A JavaScript `x = value` write: it rebinds a declared local and declares nothing itself.
    reassignment: bool,
}

#[derive(Default)]
struct RawField {
    name: Option<FieldName>,
    type_name: String,
    conditional_callee: Option<String>,
    position: usize,
}

#[derive(Default)]
struct RawVariantField {
    variant: Option<Name>,
    index: Option<u32>,
    type_name: String,
    position: usize,
}

/// Byte range of each extracted symbol in the source, aligned with `Facts::symbols`.
pub type Spans = Vec<(usize, usize)>;

/// Transient extraction details; complete signature identities are only captured for diff queries.
#[derive(Default)]
pub struct Parsed {
    pub facts: Facts,
    pub spans: Spans,
    pub identities: Vec<Option<String>>,
    pub incomplete: bool,
}

pub type PostParse = for<'tree> fn(&[u8], Node<'tree>, &mut Parsed, bool);

/// Extracts facts from `source` with the given grammar, compiled query and hooks, plus the
/// syntax-tree byte range of every symbol (for body-word ownership; not stored).
pub fn extract(
    language: &Language,
    query: &Query,
    hooks: &Hooks,
    path: &str,
    source: &[u8],
    capture_identities: bool,
) -> Parsed {
    extract_with_post_parse(
        language,
        query,
        hooks,
        path,
        source,
        capture_identities,
        &[],
    )
}

pub fn extract_with_post_parse(
    language: &Language,
    query: &Query,
    hooks: &Hooks,
    path: &str,
    source: &[u8],
    capture_identities: bool,
    post_parse: &[PostParse],
) -> Parsed {
    PARSER.with(|parser| {
        let mut parser = parser.borrow_mut();
        if parser.set_language(language).is_err() {
            return failed_parse(capture_identities);
        }
        // A NUL-only suffix cannot contain a declaration. Ignore it for strict diff parsing so
        // an otherwise complete source prefix remains usable, while other parse errors fail.
        let parse_source = if capture_identities && source.last() == Some(&0) {
            let end = source
                .iter()
                .rposition(|&byte| byte != 0)
                .map_or(0, |end| end + 1);
            &source[..end]
        } else {
            source
        };
        #[cfg(feature = "lang-typescript")]
        let plain = if super::lang::typescript::is_typescript_path(path) {
            super::lang::typescript::known_syntax(parse_source)
        } else {
            std::borrow::Cow::Borrowed(parse_source)
        };
        #[cfg(feature = "lang-typescript")]
        let parse_source = plain.as_ref();
        #[cfg(feature = "lang-swift")]
        let unmarked = if path.ends_with(".swift") {
            super::lang::swift::without_comment_marks(parse_source)
        } else {
            std::borrow::Cow::Borrowed(parse_source)
        };
        #[cfg(feature = "lang-swift")]
        let parse_source = unmarked.as_ref();
        match parser.parse(parse_source, None) {
            Some(tree) => {
                #[cfg(feature = "lang-typescript")]
                let tree = if tree.root_node().has_error()
                    && super::lang::typescript::is_typescript_path(path)
                {
                    super::lang::typescript::recover_overloads(&mut parser, parse_source)
                        .unwrap_or(tree)
                } else {
                    tree
                };
                #[cfg(any(
                    feature = "lang-c",
                    feature = "lang-cpp",
                    feature = "lang-csharp",
                    feature = "lang-objc"
                ))]
                let tree = first_branches(&mut parser, path, parse_source, &tree).unwrap_or(tree);
                let read = || {
                    let root = tree.root_node();
                    let mut parsed = collect(query, hooks, path, source, root, capture_identities);
                    #[cfg(feature = "lang-typescript")]
                    if matches!(plain, std::borrow::Cow::Owned(_)) {
                        let hidden = super::lang::typescript::hidden_modules(source);
                        parsed.facts.imports.extend(hidden);
                        sort_imports(&mut parsed.facts.imports);
                    }
                    for post_parse in post_parse {
                        post_parse(source, root, &mut parsed, capture_identities);
                    }
                    parsed
                };
                let depth = depth(&tree);
                if depth <= COMMON_DEPTH {
                    return read();
                }
                // The passes over Solidity walk without recursion.
                (depth <= MAX_DEPTH || path.ends_with(".sol"))
                    .then(|| on_deep_stack(read))
                    .flatten()
                    .unwrap_or_else(|| failed_parse(capture_identities))
            }
            None => failed_parse(capture_identities),
        }
    })
}

/// Trees up to this depth are read on the stack of the worker.
const COMMON_DEPTH: usize = 250;
/// Generated sources nest deeper than written ones. Beyond this depth a file counts as failed:
/// the passes over a tree are recursive, and an overflow would end the process, not the file.
const MAX_DEPTH: usize = 10_000;
/// Reserved, not used: the system hands out the pages that a deep tree touches.
const DEEP_STACK: usize = 1 << 30;

fn depth(tree: &tree_sitter::Tree) -> usize {
    let mut cursor = tree.walk();
    let (mut depth, mut deepest) = (1, 1);
    loop {
        if cursor.goto_first_child() {
            depth += 1;
            deepest = deepest.max(depth);
            if deepest > MAX_DEPTH {
                return deepest;
            }
            continue;
        }
        while !cursor.goto_next_sibling() {
            if !cursor.goto_parent() {
                return deepest;
            }
            depth -= 1;
        }
    }
}

fn on_deep_stack(read: impl FnOnce() -> Parsed + Send) -> Option<Parsed> {
    std::thread::scope(|scope| {
        std::thread::Builder::new()
            .stack_size(DEEP_STACK)
            .spawn_scoped(scope, read)
            .ok()?
            .join()
            .ok()
    })
}

/// The one order of imports on both routes.
pub(super) fn sort_imports(imports: &mut [Import]) {
    imports.sort_by(|a, b| {
        (a.line, &a.spec, &a.names, &a.alias, a.reexport, a.type_only).cmp(&(
            b.line,
            &b.spec,
            &b.names,
            &b.alias,
            b.reexport,
            b.type_only,
        ))
    });
}

/// Reads a C-family or C# file with the first branch of each condition alone, where an `#if` that
/// cuts through a statement (`#else` in front of an `else`) costs more than the other branches hold.
#[cfg(any(
    feature = "lang-c",
    feature = "lang-cpp",
    feature = "lang-csharp",
    feature = "lang-objc"
))]
fn first_branches(
    parser: &mut Parser,
    path: &str,
    source: &[u8],
    tree: &tree_sitter::Tree,
) -> Option<tree_sitter::Tree> {
    let root = tree.root_node();
    // A file that breaks early has an error for a root, whatever its language.
    let extension = path.rsplit('.').next().unwrap_or_default();
    let csharp = extension == "cs";
    let c_family = matches!(
        extension,
        "c" | "h"
            | "cc"
            | "cpp"
            | "cxx"
            | "hh"
            | "hpp"
            | "hxx"
            | "inl"
            | "ipp"
            | "tpp"
            | "m"
            | "mm"
    );
    if !root.has_error() || !csharp && !c_family && !is_c_family(root) {
        return None;
    }
    let (single, dropped) = super::preprocessor::first_branches(source, csharp)?;
    let again = parser.parse(&single, None)?;
    // The error of a cut interface is only its head, yet none of its members has an owner then.
    let whole = csharp && !again.root_node().has_error();
    (whole || unread(again.root_node()) + dropped < unread(root)).then_some(again)
}

/// Bytes of a tree inside syntax errors.
#[cfg(any(
    feature = "lang-c",
    feature = "lang-cpp",
    feature = "lang-csharp",
    feature = "lang-objc"
))]
fn unread(node: Node) -> usize {
    if node.is_error() || node.is_missing() {
        return node.byte_range().len().max(1);
    }
    if !node.has_error() {
        return 0;
    }
    let mut cursor = node.walk();
    node.children(&mut cursor).map(unread).sum()
}

/// Where a binding statement sits: its enclosing function or module, and whether it runs only
/// conditionally or repeatedly.
struct BindingPlace {
    owner: usize,
    conditional: bool,
    in_loop: bool,
}

fn binding_place(root: Node, position: usize) -> Option<BindingPlace> {
    // One cursor descent plus cursor-parent reads: unlike `descendant_for_byte_range`
    // plus `Node::parent`, this never re-descends from the root per level. The child
    // may merely start after `position` (a gap between siblings): then the current
    // node is the deepest container, matching `descendant_for_byte_range`.
    let mut cursor = root.walk();
    while cursor.goto_first_child_for_byte(position).is_some() {
        let child = cursor.node();
        if child.start_byte() > position || child.end_byte() <= position {
            cursor.goto_parent();
            break;
        }
    }
    let (mut conditional, mut in_loop) = (false, false);
    loop {
        let node = cursor.node();
        match node.kind() {
            "function_definition"
            | "lambda"
            | "class_definition"
            | "module"
            | "program"
            | "function_declaration"
            | "generator_function_declaration"
            | "function_expression"
            | "generator_function"
            | "arrow_function"
            | "method_definition"
            | "class_body" => {
                return Some(BindingPlace {
                    owner: node.id(),
                    conditional,
                    in_loop,
                });
            }
            "for_statement" | "while_statement" | "for_in_statement" | "do_statement" => {
                conditional = true;
                in_loop = true;
            }
            "if_statement"
            | "elif_clause"
            | "else_clause"
            | "try_statement"
            | "except_clause"
            | "finally_clause"
            | "with_statement"
            | "match_statement"
            | "case_clause"
            | "catch_clause"
            | "switch_statement"
            | "switch_case"
            | "switch_default"
            | "conditional_expression"
            | "ternary_expression" => conditional = true,
            _ => {}
        }
        if !cursor.goto_parent() {
            return None;
        }
    }
}

/// A value bound to a dynamically typed variable is proven only while no other write of a
/// different type can reach its uses: a conditional write after an earlier one may leave the
/// earlier value in place, and a later write inside a loop flows back to the loop's start.
/// Such bindings keep their type but lose the declared (exact) status.
fn unprove_rebound_bindings(root: Node, bindings: &mut FastMap<usize, RawBinding>) {
    let mut by_name: FastMap<&str, Vec<usize>> = FastMap::default();
    for (&key, raw) in bindings.iter() {
        if let Some(name) = raw.name.as_deref() {
            by_name.entry(name).or_default().push(key);
        }
    }
    let mut unproven = Vec::new();
    for keys in by_name.values().filter(|keys| keys.len() > 1) {
        let kind_of = |key: &usize| (&bindings[key].type_name, bindings[key].call);
        if keys.iter().all(|key| kind_of(key) == kind_of(&keys[0])) {
            continue;
        }
        let places: Vec<(usize, BindingPlace)> = keys
            .iter()
            .filter_map(|&key| Some((key, binding_place(root, bindings[&key].position)?)))
            .collect();
        for (key, place) in &places {
            let position = bindings[key].position;
            let reached = places.iter().any(|(other, other_place)| {
                other_place.owner == place.owner
                    && kind_of(other) != kind_of(key)
                    && if bindings[other].position < position {
                        place.conditional
                    } else {
                        other_place.in_loop
                    }
            });
            if reached {
                unproven.push(*key);
            }
        }
    }
    for key in unproven {
        if let Some(raw) = bindings.get_mut(&key) {
            raw.declared = false;
        }
    }
}

/// The Python call whose callee starts at `start` is awaited: the keyword `await` directly
/// precedes it (`x = await f()`), read from the bytes instead of two root descents per binding.
fn awaited_call(source: &[u8], start: usize) -> bool {
    let before = source[..start.min(source.len())].trim_ascii_end();
    before.strip_suffix(b"await").is_some_and(|head| {
        before.len() < start
            && !head
                .last()
                .is_some_and(|byte| byte.is_ascii_alphanumeric() || *byte == b'_' || *byte >= 0x80)
    })
}

/// Limit for languages without shared receiver prefixes.
const FLAT_CHAIN_STEP_BUDGET: usize = 32;

/// Member-call node shapes of one language: the call node with its callee field, the member
/// node with its object and member fields, and the generic-call wrapper with its callee field.
struct ChainKinds {
    call: &'static str,
    callee: &'static str,
    member: &'static str,
    object: &'static str,
    name: &'static str,
    generic: &'static str,
}

fn chain_kinds(path: &str) -> Option<ChainKinds> {
    if path.ends_with(".rs") {
        Some(ChainKinds {
            call: "call_expression",
            callee: "function",
            member: "field_expression",
            object: "value",
            name: "field",
            generic: "generic_function",
        })
    } else if super::bindings::javascript(path) {
        Some(ChainKinds {
            call: "call_expression",
            callee: "function",
            member: "member_expression",
            object: "object",
            name: "property",
            generic: "generic_function",
        })
    } else if path.ends_with(".py") {
        Some(ChainKinds {
            call: "call",
            callee: "function",
            member: "attribute",
            object: "object",
            name: "attribute",
            generic: "generic_function",
        })
    } else {
        None
    }
}

/// Whether `text` is a bare chain step (identifier or `::` path): anything else would need the
/// source-text form with its quoting and bracket rules.
pub(super) fn is_chain_step(text: &str) -> bool {
    !text.is_empty()
        && text.bytes().all(|byte| {
            byte.is_ascii_alphanumeric()
                || matches!(byte, b'_' | b'#' | b'$' | b':')
                || byte >= 0x80
        })
}

/// Callee text when every branch of a conditional expression calls the same callee;
/// anything else (disagreeing branches, non-call branches) keeps no type.
fn agreeing_callee(node: Node, source: &[u8]) -> Option<String> {
    if node.kind() == "call" {
        let function = node.child_by_field_name("function")?;
        return match function.kind() {
            "identifier" | "attribute" => Some(function.utf8_text(source).ok()?.to_owned()),
            _ => None,
        };
    }
    if node.kind() != "conditional_expression" {
        return None;
    }
    let mut cursor = node.walk();
    let branches: Vec<Node> = node.named_children(&mut cursor).collect();
    let [consequence, _, alternative] = branches.as_slice() else {
        return None;
    };
    let first = agreeing_callee(*consequence, source)?;
    let second = agreeing_callee(*alternative, source)?;
    (first == second).then_some(first)
}

/// What gives the Rust member call `call` of `method` the type of its result: the type it names
/// or its callback.
fn rust_callback(call: Node, method: Node, source: &[u8]) -> Option<String> {
    let function = call.child_by_field_name("function")?;
    let arguments = call.child_by_field_name("arguments")?;
    let arguments = arguments.utf8_text(source).ok()?;
    let arguments = arguments.strip_prefix('(')?.strip_suffix(')')?;
    let turbofish = source.get(method.end_byte()..function.end_byte())?;
    let method = method.utf8_text(source).ok()?;
    if function.kind() == "generic_function"
        && let Ok(turbofish) = std::str::from_utf8(turbofish)
        && let Some(named) = crate::domain::rust_text::named_result(method, turbofish, arguments)
    {
        return Some(named);
    }
    if !crate::domain::rust_text::takes_callback(method) {
        return None;
    }
    crate::domain::rust_text::callback_shape(arguments)
}

/// Method field of a Rust call, with or without explicit type arguments.
pub(super) fn rust_method_field(call: Node<'_>) -> Option<Node<'_>> {
    let mut function = call.child_by_field_name("function")?;
    if function.kind() == "generic_function" {
        function = function.child_by_field_name("function")?;
    }
    (function.kind() == "field_expression").then_some(function)
}

/// Share a long Rust receiver with its preceding method reference. Field accesses and try
/// operators between the references belong to this link.
fn rust_chain_link(mut node: Node, source: &[u8]) -> Option<String> {
    let mut fields = smallvec::SmallVec::<[(&str, usize); 4]>::new();
    let mut tries = 0;
    loop {
        match node.kind() {
            "try_expression" => {
                tries += 1;
                node = node.named_child(0)?;
            }
            "await_expression" => node = node.named_child(0)?,
            "field_expression" => {
                let name = node.child_by_field_name("field")?.utf8_text(source).ok()?;
                if !is_chain_step(name) {
                    return None;
                }
                fields.push((name, tries));
                tries = 0;
                node = node.child_by_field_name("value")?;
            }
            "call_expression" => break,
            _ => return None,
        }
    }
    let method = rust_method_field(node)?;
    let inner = method.child_by_field_name("value")?;
    source
        .get(inner.byte_range())?
        .iter()
        .filter(|&&byte| byte & 0xc0 != 0x80)
        .nth(facts::QUALIFIER_TEXT_BUDGET)?;
    let field = method.child_by_field_name("field")?;
    if field.kind() != "field_identifier" {
        return None;
    }
    let byte = field.start_byte();
    let mut link = format!("{}@{byte}:{tries}", facts::CHAIN_QUALIFIER_PREFIX);
    if let Some(callback) = rust_callback(node, field, source) {
        link.push('(');
        link.push_str(&callback);
        link.push(')');
    }
    for (name, tries) in fields.into_iter().rev() {
        link.push(',');
        link.push_str(name);
        for _ in 0..tries {
            link.push('?');
        }
    }
    Some(link)
}

/// Head-first steps for a pure member-call chain. Unsupported syntax keeps the text form.
fn tagged_chain(path: &str, qualifier: Node, source: &[u8]) -> Option<String> {
    tagged_chain_of(path, qualifier, source, 2, usize::MAX)
}

/// Tagged chain of a Rust value that types a variable, behind any `&` and `&mut`.
#[cfg(feature = "lang-rust")]
pub(super) fn rust_value_chain(value: Node, source: &[u8]) -> Option<String> {
    let mut value = value;
    while value.kind() == "reference_expression" {
        value = value.child_by_field_name("value")?;
    }
    if !matches!(
        value.kind(),
        "identifier"
            | "self"
            | "scoped_identifier"
            | "call_expression"
            | "field_expression"
            | "try_expression"
            | "await_expression"
            | "index_expression"
            | "parenthesized_expression"
    ) {
        return None;
    }
    tagged_chain_of("x.rs", value, source, 1, facts::VALUE_CHAIN_STEPS)
}

fn tagged_chain_of(
    path: &str,
    qualifier: Node,
    source: &[u8],
    shortest: usize,
    longest: usize,
) -> Option<String> {
    let kinds = chain_kinds(path)?;
    let rust = path.ends_with(".rs");
    // (name, call, tries), tail first.
    let mut steps: Vec<(String, bool, usize)> = Vec::new();
    let mut callbacks: smallvec::SmallVec<[(usize, String); 1]> = smallvec::SmallVec::new();
    let mut tries = 0usize;
    let mut node = qualifier;
    loop {
        if !rust && steps.len() >= FLAT_CHAIN_STEP_BUDGET || steps.len() >= longest {
            return None;
        }
        let kind = node.kind();
        if kind == kinds.call {
            let mut function = node.child_by_field_name(kinds.callee)?;
            if function.kind() == kinds.generic {
                function = function.child_by_field_name(kinds.callee)?;
            }
            if function.kind() == kinds.member {
                let member = function.child_by_field_name(kinds.name)?;
                if rust && let Some(callback) = rust_callback(node, member, source) {
                    callbacks.push((steps.len(), callback));
                }
                #[cfg(any(feature = "lang-typescript", feature = "lang-javascript"))]
                if super::bindings::javascript(path)
                    && let Some(arguments) = node.child_by_field_name("arguments")
                    && let Some(argument) = arguments
                        .utf8_text(source)
                        .ok()
                        .and_then(|text| text.strip_prefix('(')?.strip_suffix(')'))
                    && let Some(told) = crate::domain::typescript_text::telling_argument(
                        member.utf8_text(source).unwrap_or_default(),
                        argument,
                    )
                {
                    callbacks.push((steps.len(), told));
                }
                steps.push((
                    member.utf8_text(source).unwrap_or_default().into(),
                    true,
                    tries,
                ));
                tries = 0;
                node = function.child_by_field_name(kinds.object)?;
            } else {
                steps.push((
                    function.utf8_text(source).unwrap_or_default().into(),
                    true,
                    tries,
                ));
                break;
            }
        } else if kind == kinds.member {
            let member = node.child_by_field_name(kinds.name)?;
            steps.push((
                member.utf8_text(source).unwrap_or_default().into(),
                false,
                tries,
            ));
            tries = 0;
            node = node.child_by_field_name(kinds.object)?;
        } else if rust && kind == "try_expression" {
            tries += 1;
            node = node.named_child(0)?;
        } else if rust && kind == "await_expression" {
            node = node.named_child(0)?;
        } else if rust && kind == "parenthesized_expression" {
            // `(*x).name()`: the steps go on behind the place.
            node = node.named_child(0)?;
            while node.kind() == "reference_expression"
                || node.kind() == "unary_expression"
                    && node.child(0).is_some_and(|sign| sign.kind() == "*")
            {
                node = node
                    .child_by_field_name("value")
                    .or_else(|| node.named_child(0))?;
            }
        } else if kind == "non_null_expression" && !steps.is_empty() {
            node = node.named_child(0)?;
        } else if !rust
            && kind == "parenthesized_expression"
            && super::bindings::javascript(path)
            && !steps.is_empty()
            && let Some(awaited) = node
                .named_child(0)
                .filter(|inner| inner.kind() == "await_expression")
        {
            // `(await load()).name()`
            node = awaited.named_child(0)?;
        } else if rust && kind == "index_expression" {
            // `x[0]` is an element of `x`, `x[1..]` is `x` again.
            if node.named_child(1).is_none_or(|index| {
                // The grammar reads `x[..=end]` as an assignment to `..`.
                index.kind() != "range_expression" && source[index.start_byte()] != b'.'
            }) {
                steps.push((facts::STEP_INDEX.to_owned(), false, tries));
                tries = 0;
            }
            node = node.named_child(0)?;
        } else {
            steps.push((
                node.utf8_text(source).unwrap_or_default().into(),
                false,
                tries,
            ));
            break;
        }
    }
    if steps.len() < shortest || steps.iter().any(|(name, _, _)| !is_chain_step(name)) {
        return None;
    }
    let mut tagged = String::from(facts::CHAIN_QUALIFIER_PREFIX);
    for (index, (name, call, tries)) in steps.iter().enumerate().rev() {
        if index + 1 < steps.len() {
            tagged.push(',');
        }
        tagged.push_str(name);
        if *call {
            tagged.push('(');
            if let Some((_, callback)) = callbacks.iter().find(|(at, _)| *at == index) {
                tagged.push_str(callback);
            }
            tagged.push(')');
        }
        for _ in 0..*tries {
            tagged.push('?');
        }
    }
    Some(tagged)
}

/// Zero-based place of a tuple field in its declaration list.
fn ordered_field_position(field: Node) -> Option<u32> {
    let parent = field.parent()?;
    let mut cursor = parent.walk();
    let mut position = 0u32;
    for child in parent.children(&mut cursor) {
        if child.id() == field.id() {
            return Some(position);
        }
        if child.is_named()
            && !child.is_extra()
            && child.kind() != "attribute_item"
            && child.kind() != "visibility_modifier"
        {
            position += 1;
        }
    }
    None
}

/// `(#parent? @capture "kind" "grandparent kind"...)`: a pattern rooted at the declaration with
/// this check costs a query far less than one rooted at its container, whose open match
/// follows every child of every container (`scripts/benchmarks/measure-query-cost.sh`).
/// `(#outside? @capture "kind"...)`: no container of the capture has one of the kinds.
fn parents_match(query: &Query, pattern: usize, captures: &[QueryCapture]) -> bool {
    query.general_predicates(pattern).iter().all(|predicate| {
        let [QueryPredicateArg::Capture(index), kinds @ ..] = &*predicate.args else {
            return true;
        };
        let Some(capture) = captures.iter().find(|capture| capture.index == *index) else {
            return true;
        };
        let mut node = capture.node;
        if &*predicate.operator == "outside?" {
            while let Some(parent) = node.parent() {
                if kinds
                    .iter()
                    .any(|kind| matches!(kind, QueryPredicateArg::String(kind) if **kind == *parent.kind()))
                {
                    return false;
                }
                node = parent;
            }
            return true;
        }
        kinds.iter().all(|kind| {
            let QueryPredicateArg::String(kind) = kind else {
                return true;
            };
            match node.parent() {
                Some(parent) if parent.kind() == &**kind => {
                    node = parent;
                    true
                }
                _ => false,
            }
        })
    })
}

fn failed_parse(capture_identities: bool) -> Parsed {
    Parsed {
        facts: Facts {
            coverage: Coverage::Failed,
            ..Facts::default()
        },
        incomplete: capture_identities,
        ..Parsed::default()
    }
}

fn collect(
    query: &Query,
    hooks: &Hooks,
    path: &str,
    source: &[u8],
    root: Node,
    capture_identities: bool,
) -> Parsed {
    let elixir = path.ends_with(".ex") || path.ends_with(".exs");
    let lisp = [".lisp", ".lsp", ".cl", ".asd"]
        .iter()
        .any(|suffix| path.ends_with(suffix));
    let names = query.capture_names();
    // The queries of C, C++ and Objective-C leave it to `declared_kind` what a declarator defines.
    let c_family = names.contains(&"definition.declarator");
    #[cfg(feature = "lang-python")]
    let python_post_parse_capture = names
        .iter()
        .position(|name| *name == "python_post_parse")
        .and_then(|index| u32::try_from(index).ok());
    let text = |node: Node| node.utf8_text(source).unwrap_or_default();
    let return_type = |node: Node| {
        #[cfg(feature = "lang-python")]
        if path.ends_with(".py")
            && let Some(result) = super::lang::python::context_manager_result(node, source)
        {
            return result;
        }
        if path.ends_with(".rs") {
            facts::normalize_space(text(node))
        } else {
            result_type(path, text(node))
        }
    };
    let mut defs: FastMap<usize, RawDef> = FastMap::default();
    let mut test_definitions: Vec<RawDef> = Vec::new();
    let mut setup_suites: FastMap<usize, RawDef> = FastMap::default();
    let mut impls: Vec<(Node, String, Option<String>)> = Vec::new();
    let mut refs: FastMap<usize, RawRef> = FastMap::default();
    #[cfg(feature = "lang-typescript")]
    let mut alias_parameters: FastMap<&str, Vec<std::ops::Range<usize>>> = FastMap::default();
    let mut imports: FastMap<usize, RawImport> = FastMap::default();
    let mut bindings: FastMap<usize, RawBinding> = FastMap::default();
    let mut returns: Vec<(usize, String)> = Vec::new();
    #[cfg(feature = "lang-typescript")]
    let mut call_results: FastMap<usize, Vec<String>> = FastMap::default();
    let mut macro_groups: Vec<usize> = Vec::new();
    #[cfg(feature = "lang-rust")]
    let mut item_macro_groups: Vec<usize> = Vec::new();
    // Only a macro of the same file declares functions, and climbing the tree has its price.
    #[cfg(feature = "lang-rust")]
    let declares_macros =
        path.ends_with(".rs") && memchr::memmem::find(source, b"macro_rules!").is_some();
    let mut fields: FastMap<usize, RawField> = FastMap::default();
    let mut variants: FastMap<usize, RawVariantField> = FastMap::default();
    let mut envs = FastMap::default();
    let mut package = None;
    let mut entry = false;
    // Variables assigned in the file (Bash): their reads are no environment reads.
    let mut assigned: Vec<String> = Vec::new();
    // Local variables and parameters (`@local`): a bare value reference of that name in the same
    // scope reads the local, not a method (Ruby `x = 1; x`).
    let javascript_path = is_javascript_path(path);
    let mut locals: Vec<LocalCapture<'_>> = Vec::new();
    #[cfg(any(feature = "lang-typescript", feature = "lang-javascript"))]
    let mut dynamic_names: Vec<super::lang::typescript::DynamicName> = Vec::new();
    #[cfg(any(feature = "lang-typescript", feature = "lang-javascript"))]
    let mut read_names: Vec<(Node, Name)> = Vec::new();
    #[cfg(feature = "lang-typescript")]
    let mut type_parameters: Vec<std::ops::Range<usize>> = Vec::new();
    let mut python_list_values = HashSet::default();
    let mut python_list_local_captures = Vec::new();
    let mut python_list_lambda_captures = Vec::new();
    let mut python_list_locals: Vec<(usize, String)> = Vec::new();
    let mut python_list_lambdas: Vec<(usize, usize, String)> = Vec::new();
    let mut python_list_globals: Vec<(usize, String)> = Vec::new();
    #[cfg(feature = "lang-python")]
    let mut python_post_parse_nodes = Vec::new();
    #[cfg(any(feature = "lang-typescript", feature = "lang-javascript"))]
    let mut cb_pairs: Vec<(Node, Node)> = Vec::new();
    let mut cursor = QueryCursor::new();
    cursor.set_match_limit(4096);
    let mut matches = cursor.matches(query, root, source);
    while let Some(found) = matches.next() {
        let captures = found.captures();
        if !parents_match(query, found.pattern_index, captures) {
            continue;
        }
        #[cfg(feature = "lang-python")]
        if let Some(index) = python_post_parse_capture
            && let [capture] = captures
            && capture.index == index
        {
            python_post_parse_nodes.push(capture.node);
            continue;
        }
        for capture in captures
            .iter()
            .filter(|capture| names[capture.index as usize] == "assigned")
        {
            assigned.push(text(capture.node).to_owned());
        }
        for capture in captures
            .iter()
            .filter(|capture| names[capture.index as usize] == "python_list_global")
        {
            python_list_globals.push((capture.node.start_byte(), text(capture.node).to_owned()));
        }
        for capture in captures
            .iter()
            .filter(|capture| names[capture.index as usize] == "python_list_value")
        {
            #[cfg(feature = "lang-python")]
            if super::lang::python::annotation_item(capture.node) {
                continue;
            }
            python_list_values.insert(capture.node.id());
        }
        for capture in captures
            .iter()
            .filter(|capture| names[capture.index as usize] == "python_list_local")
        {
            python_list_local_captures.push(capture.node);
        }
        for capture in captures
            .iter()
            .filter(|capture| names[capture.index as usize] == "python_list_lambda")
        {
            python_list_lambda_captures.push(capture.node);
        }
        for capture in captures
            .iter()
            .filter(|capture| names[capture.index as usize] == "local")
        {
            locals.push(LocalCapture {
                node: capture.node,
                name: text(capture.node).to_owned(),
                bounds: None,
            });
        }
        #[cfg(feature = "lang-typescript")]
        type_parameters.extend(
            captures
                .iter()
                .filter(|capture| names[capture.index as usize] == "type.parameters")
                .map(|capture| capture.node.byte_range()),
        );
        #[cfg(any(feature = "lang-typescript", feature = "lang-javascript"))]
        if captures
            .iter()
            .any(|capture| names[capture.index as usize] == "test.declaration")
        {
            let get = |wanted: &str| {
                captures
                    .iter()
                    .find(|capture| names[capture.index as usize] == wanted)
                    .map(|capture| capture.node)
            };
            if let (Some(callee), Some(title), Some(arguments)) = (
                get("test.callee"),
                get("test.title"),
                get("test.declaration").and_then(|node| node.child_by_field_name("arguments")),
            ) {
                let mut walker = arguments.walk();
                let mut children = arguments.named_children(&mut walker);
                let is_direct = matches!(text(callee), "it" | "test");
                let is_each = text(callee) == "each"
                    && get("test.object").is_some_and(|object| text(object) == "it");
                if (is_direct || is_each)
                    && js_test_role(path)
                    && let Some(function) = children.nth(1)
                    && matches!(function.kind(), "function_expression" | "arrow_function")
                    && let Some(name) = super::lang::typescript::string_literal(title, source)
                {
                    test_definitions.push(RawDef {
                        node: Some(function),
                        kind: Some(SymKind::Fn),
                        name: name.into(),
                        name_node: function.id(),
                        test_declaration: true,
                        ..RawDef::default()
                    });
                }
            }
            continue;
        }
        #[cfg(any(feature = "lang-typescript", feature = "lang-javascript"))]
        {
            let cb_capture = |wanted: &str| {
                captures
                    .iter()
                    .find(|capture| names[capture.index as usize] == wanted)
                    .map(|capture| capture.node)
            };
            if let (Some(callee), Some(function)) = (cb_capture("cb.callee"), cb_capture("cb.fn")) {
                cb_pairs.push((callee, function));
            }
        }
        let Some((primary, primary_node)) = captures.iter().find_map(|capture| {
            let name = names[capture.index as usize];
            is_primary(name).then_some((name, capture.node))
        }) else {
            continue;
        };
        if primary == "macro.tokens" {
            macro_groups.push(primary_node.start_byte());
            #[cfg(feature = "lang-rust")]
            if declares_macros && invoked_as_item(primary_node) {
                item_macro_groups.push(primary_node.start_byte());
            }
            continue;
        }
        let get = |wanted: &str| {
            captures
                .iter()
                .find(|capture| names[capture.index as usize] == wanted)
                .map(|capture| capture.node)
        };
        #[cfg(feature = "lang-ocaml")]
        let primary_node = match get("name") {
            Some(name) if path.ends_with(".ml") || path.ends_with(".mli") => {
                super::lang::ocaml::binding_of(primary_node, name)
            }
            _ => primary_node,
        };
        let key = primary_node.id();
        let line = row(primary_node);
        if let Some(kind) = primary.strip_prefix("definition.") {
            let Some(captured_name) = get("name") else {
                continue;
            };
            let (kind, name, derived_owner) = if kind == "declarator" {
                let found = declared_name(captured_name).and_then(|declared| {
                    let kind = declared_kind(primary_node, &declared, source)?;
                    Some((kind, declared.name, declared.owner))
                });
                let Some(found) = found else { continue };
                found
            } else {
                (kind, captured_name, None)
            };
            let Some(name_text) = normalize_captured_name(path, name, text(name)) else {
                continue;
            };
            #[cfg(feature = "lang-typescript")]
            if primary_node.kind() == "type_alias_declaration"
                && super::lang::typescript::is_typescript_path(path)
                && let Some(parameters) = primary_node.child_by_field_name("type_parameters")
            {
                // A type parameter shadows a same-named import even in a multiline header.
                let mut cursor = parameters.walk();
                for parameter in parameters.named_children(&mut cursor) {
                    if let Some(name) = parameter.child_by_field_name("name") {
                        alias_parameters
                            .entry(text(name))
                            .or_default()
                            .push(primary_node.byte_range());
                    }
                }
            }
            #[cfg(any(feature = "lang-typescript", feature = "lang-javascript"))]
            if matches!(primary_node.kind(), "object_pattern" | "array_pattern")
                && is_javascript_path(path)
            {
                let declarator = primary_node.parent();
                let value = declarator.and_then(|node| node.child_by_field_name("value"));
                if value
                    .is_some_and(|value| super::lang::typescript::gives_foreign_names(text(value)))
                    && !declarator.is_some_and(super::lang::typescript::is_exported)
                {
                    continue;
                }
                let mut names = Vec::new();
                super::lang::typescript::pattern_names(primary_node, &mut names);
                for name in names {
                    let entry = defs.entry(name.id()).or_default();
                    entry.node = Some(name);
                    entry.kind = def_kind(kind);
                    entry.name = text(name).into();
                    entry.name_node = name.id();
                }
                continue;
            }
            let entry = defs.entry(key).or_default();
            entry.node = Some(primary_node);
            entry.kind = def_kind(kind);
            entry.name = name_text;
            entry.source_identity =
                source_definition_identity(path, primary_node, &entry.name, source);
            entry.name_node = name.id();
            if kind == "type" {
                entry.name_line = row(name);
            }
            if let Some(owner) = qualified_owner(name, source) {
                entry.owner = Some(owner);
            } else if let Some(owner) = get("owner").or(derived_owner) {
                entry.owner = Some(type_name(text(owner)));
            } else if let Some(owner) = rust_associated_type_owner(primary_node, path, source) {
                entry.owner = Some(owner);
            }
            // A result type captured with the definition (one pattern instead of two).
            if let Some(node) = get("return.type") {
                returns.push((primary_node.start_byte(), return_type(node)));
            }
        } else if let Some(kind) = primary.strip_prefix("reference.") {
            let Some(name) = get("name") else { continue };
            #[cfg(feature = "lang-typescript")]
            let (name, operand_qualifier) = match name.kind() {
                "await_expression" | "unary_expression" | "binary_expression"
                    if super::lang::typescript::is_typescript_path(path) =>
                {
                    let Some(operand) = super::lang::typescript::last_operand(name) else {
                        continue;
                    };
                    operand
                }
                _ => (name, None),
            };
            #[cfg(not(feature = "lang-typescript"))]
            let operand_qualifier = None;
            let Some(name_text) = normalize_captured_name(path, name, text(name)) else {
                continue;
            };
            #[cfg(feature = "lang-rust")]
            let operator = kind == "operator";
            #[cfg(not(feature = "lang-rust"))]
            let operator = false;
            #[cfg(feature = "lang-rust")]
            let (kind, name_text) = if operator {
                let method = get("qualifier").and_then(|operand| {
                    super::lang::rust::operator_call(primary_node, name, operand, source)
                });
                let Some(method) = method else { continue };
                ("call", Name::new(method))
            } else {
                (kind, name_text)
            };
            if path.ends_with(".rs") && kind == "path" {
                let Some(module) = rust_path_module(primary_node, source) else {
                    continue;
                };
                let Some(path_value) = rust_string_literal(text(name)) else {
                    continue;
                };
                let Some((module_path, inline_path)) = rust_module_path_context(module, source)
                else {
                    continue;
                };
                refs.insert(
                    name.id(),
                    RawRef {
                        kind: Some(RefKind::Path),
                        name: path_value.into(),
                        qualifier: Some(
                            facts::rust_module_path_ref_qualifier(&module_path, &inline_path)
                                .into(),
                        ),
                        position: module.start_byte(),
                        line,
                        arity: facts::NO_ARITY,
                        ..RawRef::default()
                    },
                );
                continue;
            }
            if elixir && kind == "call" && in_type_specification(name, source) {
                continue;
            }
            if lisp && kind == "call" && is_slot_specification(name, source) {
                continue;
            }
            // Bounds of a Rust `impl` hold in every function of the block.
            let mut reference_key = name.id();
            if let Some(scope) = get("generic.scope")
                && refs.get(&reference_key).is_some_and(|known| {
                    known.kind == Some(RefKind::Implement) && known.position != scope.start_byte()
                })
            {
                reference_key ^= scope.id().rotate_left(usize::BITS / 2);
            }
            #[cfg(any(feature = "lang-typescript", feature = "lang-javascript"))]
            if kind == "name" {
                read_names.push((primary_node, name_text));
                continue;
            }
            let kind = ref_kind(kind);
            #[cfg(feature = "lang-python")]
            if python_post_parse_capture.is_some()
                && get("python_type_candidate").is_some()
                && !super::lang::python::annotation_item(name)
            {
                continue;
            }
            #[cfg(feature = "lang-python")]
            let kind = if python_post_parse_capture.is_some()
                && kind == Some(RefKind::Value)
                && (primary_node.kind() == "attribute" || get("python_list_value").is_some())
                && super::lang::python::annotation_item(primary_node)
            {
                Some(RefKind::Type)
            } else if python_post_parse_capture.is_some()
                && kind == Some(RefKind::Value)
                && primary_node.kind() == "attribute"
            {
                let Some(access) = super::lang::python::attribute_access(primary_node) else {
                    continue;
                };
                Some(access)
            } else {
                kind
            };
            #[cfg(feature = "lang-rust")]
            if kind == Some(RefKind::Value)
                && path.ends_with(".rs")
                && primary_node.kind() == "identifier"
                && (refs
                    .get(&reference_key)
                    .is_some_and(|known| known.kind.is_some())
                    || !super::lang::rust::names_value(primary_node))
            {
                continue;
            }
            // `run(a.x - b!.y)` reads a difference, no member: see `receiver_start`.
            #[cfg(feature = "lang-typescript")]
            let receiver = get("qualifier")
                .filter(|_| super::lang::typescript::is_typescript_path(path))
                .map(|node| (node, super::lang::typescript::receiver_start(node)))
                .filter(|&(node, start)| start != node.start_byte());
            #[cfg(feature = "lang-typescript")]
            if kind == Some(RefKind::Value) && receiver.is_some() {
                continue;
            }
            let reference = refs.entry(reference_key).or_default();
            if priority(kind) < priority(reference.kind) {
                continue;
            }
            // `Item` in `Iterator<Item = T>` and `Iterator<Item: Bound>` names a member of that
            // trait, `type Item;` declares one: nothing in scope. `_` names nothing at all.
            if path.ends_with(".rs")
                && kind == Some(RefKind::Type)
                && (name_text == "_"
                    || name.parent().is_some_and(|parent| match parent.kind() {
                        "type_binding" | "associated_type" => {
                            parent.child_by_field_name("name").map(|node| node.id())
                                == Some(name.id())
                        }
                        "type_arguments" => name
                            .next_named_sibling()
                            .is_some_and(|bounds| bounds.kind() == "trait_bounds"),
                        _ => false,
                    }))
            {
                continue;
            }
            // A scoped path `a::b::C` is one reference to its leaf: the inner segments are the
            // qualifier, not values of their own. Call and macro positions report through their
            // own captures; use trees resolve as imports, in either capture channel.
            if path.ends_with(".rs")
                && kind == Some(RefKind::Value)
                && primary_node.kind() == "scoped_identifier"
                && rust_scoped_value_is_covered_elsewhere(primary_node)
            {
                continue;
            }
            if path.ends_with(".rs")
                && kind == Some(RefKind::Type)
                && primary_node.kind() == "scoped_identifier"
                && (rust_inside_use_tree(primary_node)
                    || (get("qualifier").is_some()
                        && primary_node.parent().is_some_and(|parent| {
                            matches!(
                                parent.kind(),
                                "scoped_identifier" | "scoped_type_identifier"
                            ) && parent
                                .child_by_field_name("path")
                                .is_some_and(|path| path.id() == primary_node.id())
                        })))
            {
                continue;
            }
            reference.kind = kind;
            reference.named = false;
            reference.arity = match kind {
                Some(RefKind::Call) if operator => facts::RUST_OPERATOR,
                Some(RefKind::Call) if path.ends_with(".jl") => julia_arity(primary_node),
                Some(RefKind::Call) => arity(primary_node),
                // Base lists: the type argument count tells `IRequest` from `IRequest<T>`.
                Some(RefKind::Inherit | RefKind::Implement) => type_argument_count(name),
                _ => facts::NO_ARITY,
            };
            let (reference_name, source_identity) = source_reference_identity(
                path,
                primary_node,
                kind,
                name_text.to_string(),
                source,
                reference.arity,
            );
            reference.name = if path.ends_with(".rs")
                && kind == Some(RefKind::Implement)
                && primary_node.kind() == "trait_bounds"
            {
                type_name(&reference_name).into()
            } else {
                reference_name.into()
            };
            reference.source_identity = source_identity;
            reference.position = if path.ends_with(".rs") && kind == Some(RefKind::Implement) {
                get("generic.scope").map_or(name.start_byte(), |scope| scope.start_byte())
            } else {
                name.start_byte()
            };
            reference.line = row(name);
            if let Some(qualifier) = operand_qualifier.or_else(|| get("qualifier")) {
                #[cfg(feature = "lang-rust")]
                let qualifier = if path.ends_with(".rs") {
                    super::lang::rust::updated_struct(qualifier, source).unwrap_or(qualifier)
                } else {
                    qualifier
                };
                let linked = (path.ends_with(".rs")
                    && kind == Some(RefKind::Call)
                    && qualifier.end_byte() - qualifier.start_byte()
                        > facts::QUALIFIER_TEXT_BUDGET)
                    .then(|| rust_chain_link(qualifier, source))
                    .flatten();
                // `std::chrono::now()`: all scopes in front of the name.
                let scopes = (kind == Some(RefKind::Call)
                    && matches!(qualifier.kind(), "namespace_identifier" | "template_type"))
                .then(|| qualifier.parent())
                .flatten()
                .filter(|scoped| {
                    scoped
                        .parent()
                        .is_some_and(|outer| outer.kind() == "qualified_identifier")
                })
                .and_then(|scoped| scoped.child_by_field_name("name"))
                .and_then(|name| qualified_owner(name, source));
                let qualifier_text = || {
                    if let Some(scopes) = &scopes {
                        return std::borrow::Cow::Owned(scopes.clone());
                    }
                    #[cfg(feature = "lang-typescript")]
                    if let Some((node, start)) = receiver {
                        let text = std::str::from_utf8(&source[start..node.end_byte()]);
                        return std::borrow::Cow::Borrowed(text.unwrap_or_default());
                    }
                    let source_text = match qualifier.parent() {
                        // Kotlin `a.b.Base` lists its names side by side.
                        Some(list) if list.kind() == "user_type" && kind != Some(RefKind::Type) => {
                            std::str::from_utf8(&source[list.start_byte()..qualifier.end_byte()])
                                .unwrap_or_default()
                        }
                        _ => text(qualifier),
                    };
                    let source_text = if path.ends_with(".rs") && kind == Some(RefKind::Type) {
                        source_text.strip_prefix("::").unwrap_or(source_text)
                    } else {
                        source_text
                    };
                    let source_text = if path.ends_with(".py") && qualifier.kind() == "list_splat" {
                        source_text.trim_start_matches('*').trim_start()
                    } else {
                        source_text
                    };
                    #[cfg(feature = "lang-go")]
                    if path.ends_with(".go") {
                        return std::borrow::Cow::Owned(crate::domain::go_text::receiver(
                            source_text,
                        ));
                    }
                    #[cfg(feature = "lang-typescript")]
                    if super::lang::typescript::is_typescript_path(path)
                        && source_text.contains('\\')
                        && let Some(normalized) =
                            super::lang::typescript::normalize_member_qualifier(qualifier, source)
                    {
                        std::borrow::Cow::Owned(normalized)
                    } else {
                        std::borrow::Cow::Borrowed(source_text)
                    }
                    #[cfg(not(feature = "lang-typescript"))]
                    {
                        std::borrow::Cow::Borrowed(source_text)
                    }
                };
                reference.qualifier = Some(
                    linked
                        .unwrap_or_else(|| {
                            let text = qualifier_text();
                            // The path `self::f` is no receiver, unlike `self.f()`.
                            if text == "self"
                                && qualifier
                                    .parent()
                                    .is_some_and(|parent| parent.kind() == "scoped_identifier")
                            {
                                return "self::".to_owned();
                            }
                            if path.ends_with(".go") {
                                return text.into_owned();
                            }
                            #[cfg(feature = "lang-swift")]
                            let text = if path.ends_with(".swift") {
                                super::lang::swift::receiver(&text).to_owned().into()
                            } else {
                                text
                            };
                            if text.len() > facts::QUALIFIER_TEXT_BUDGET
                                && text.chars().nth(facts::QUALIFIER_TEXT_BUDGET).is_some()
                                && let Some(tagged) = tagged_chain(path, qualifier, source)
                            {
                                return tagged;
                            }
                            // Languages whose long chains have no other form.
                            let steps = [
                                ".java", ".kt", ".kts", ".php", ".swift", ".py", ".cs", ".scala",
                                ".groovy", ".dart",
                            ]
                            .iter()
                            .any(|extension| path.ends_with(extension));
                            if steps {
                                facts::clip_receiver(&text, facts::QUALIFIER_TEXT_BUDGET)
                            } else {
                                facts::clip_space(&text, facts::QUALIFIER_TEXT_BUDGET)
                            }
                        })
                        .into(),
                );
            }
            if path.ends_with(".jl")
                && kind == Some(RefKind::Call)
                && reference.qualifier.is_none()
                && let Some(arguments) = get("call.arguments")
            {
                reference.julia_arguments = julia_arguments(arguments, source);
            }
        } else {
            match primary {
                "impl" => {
                    if let Some(target) = get("impl.type") {
                        let tr = get("impl.trait").map(|node| type_name(text(node)));
                        if !impls.iter().any(|(node, _, _)| node.id() == key) {
                            let owner = if path.ends_with(".rs") {
                                impl_owner(text(target))
                            } else if path.ends_with(".swift") {
                                swift_type_path(target, source)
                            } else {
                                type_name(text(target))
                            };
                            impls.push((primary_node, owner, tr));
                        } else if let Some(entry) =
                            impls.iter_mut().find(|(node, _, _)| node.id() == key)
                            && entry.2.is_none()
                        {
                            entry.2 = tr;
                        }
                    }
                }
                "import" => {
                    let entry = imports.entry(key).or_default();
                    entry.line = line;
                    if let Some(node) = get("import.path") {
                        entry.path = Some(unquote(text(node)).to_owned());
                        #[cfg(any(feature = "lang-typescript", feature = "lang-javascript"))]
                        if primary_node.kind() == "call_expression" {
                            dynamic_names.extend(super::lang::typescript::dynamic_names(
                                primary_node,
                                source,
                                unquote(text(node)),
                                line,
                            ));
                        }
                    }
                    if let Some(node) = get("import.tree") {
                        entry.tree = Some(node);
                    }
                    if let Some(node) = get("import.alias") {
                        entry.alias = Some(text(node).to_owned());
                    }
                    for capture in captures
                        .iter()
                        .filter(|c| names[c.index as usize] == "import.name")
                    {
                        let name = text(capture.node).to_owned();
                        if !entry.names.contains(&name) {
                            entry.names.push(name);
                        }
                    }
                    if get("import.reexport").is_some() {
                        entry.reexport = true;
                    }
                }
                "binding" => {
                    let bound_name = get("binding.name").and_then(declared_name);
                    // `int run(int);` binds no value, and `Row(a)` names none.
                    if c_family
                        && !bound_name.as_ref().is_some_and(|declared| {
                            !declared.function
                                && !declared.scoped
                                && declared.name.kind() == "identifier"
                        })
                    {
                        continue;
                    }
                    let calls = bound_name.as_ref().is_some_and(|declared| declared.calls);
                    // `Row *a, b;` binds two names.
                    let key = match &bound_name {
                        Some(declared) if c_family => declared.name.id(),
                        _ => key,
                    };
                    // `const sum = a + b!.size()` is a sum, no call: see `receiver_start`.
                    #[cfg(feature = "lang-typescript")]
                    if super::lang::typescript::is_typescript_path(path)
                        && get("binding.call").is_some_and(|call| {
                            super::lang::typescript::receiver_start(call) != call.start_byte()
                        })
                    {
                        continue;
                    }
                    let entry = bindings.entry(key).or_default();
                    entry.position = primary_node.start_byte();
                    entry.line = line;
                    entry.visibility = super::bindings::visibility(path, primary_node);
                    entry.reassignment = super::bindings::javascript(path)
                        && primary_node.kind() == "assignment_expression";
                    if let Some(declared) = &bound_name {
                        entry.name = Some(Name::new(text(declared.name)));
                    }
                    if let Some(node) = get("binding.type").filter(|node| {
                        // `const x: T = value as U`: the annotation declares the type, the
                        // cast does not override it (fast-skim parity).
                        !(node
                            .parent()
                            .is_some_and(|parent| parent.kind() == "as_expression")
                            && primary_node.child_by_field_name("type").is_some())
                    }) {
                        let type_text = text(node);
                        #[cfg(feature = "lang-typescript")]
                        let kept = super::bindings::javascript(path)
                            .then(|| crate::domain::typescript_text::kept_type(type_text))
                            .flatten();
                        #[cfg(not(feature = "lang-typescript"))]
                        let kept: Option<String> = None;
                        entry.type_name = Some(if calls {
                            // `Row (*make)(void)` has not the type `Row`.
                            Name::new(facts::PATTERN_BINDING)
                        } else if let Some(container) = kept {
                            container.into()
                        } else if node.kind() == "typeof_specifier" {
                            // Objective-C `__typeof__(self) weakSelf`: the binding takes the
                            // type of the argument expression (resolved during resolution).
                            let argument = node
                                .named_child(0)
                                .map(|argument| facts::normalize_space(text(argument)))
                                .unwrap_or_default();
                            format!("{}{argument}", facts::TYPEOF_PREFIX).into()
                        } else if path.ends_with(".jl") {
                            facts::normalize_space(type_text).into()
                        } else if let Some(element) = path
                            .ends_with(".rs")
                            .then(|| super::bindings::rust_element(node, source))
                            .flatten()
                        {
                            match declared_type(path, text(element)) {
                                Some(element) if !element.starts_with("elements:") => {
                                    format!("elements:{element}").into()
                                }
                                _ => Name::new(facts::PATTERN_BINDING),
                            }
                        } else {
                            declared_type(path, type_text)
                                .or_else(|| composite_type_identity(path, type_text))
                                .unwrap_or_else(|| facts::PATTERN_BINDING.to_owned())
                                .into()
                        });
                        entry.declared = true;
                        if path.ends_with(".rs") {
                            entry.call = false;
                            entry.try_result = false;
                        }
                    } else if let Some(node) = get("binding.ctor") {
                        // A constructor call fixes the type as firmly as a declaration.
                        let constructed = constructed_type(path, node, source);
                        if !entry.type_name.as_deref().is_some_and(|declared| {
                            let fixed = is_fixed(primary_node);
                            annotation_kept(path, declared, &constructed, fixed)
                        }) {
                            entry.type_name = Some(constructed.into());
                        }
                        entry.declared = true;
                    } else if let Some(node) = get("binding.range") {
                        entry.type_name = Some(format!("range:{}", text(node)).into());
                    } else if get("binding.pattern").is_some() {
                        #[cfg(feature = "lang-rust")]
                        let coded = if path.ends_with(".rs") {
                            super::lang::rust::wrapped_pattern_binding(primary_node, source)
                                .or_else(|| {
                                    super::lang::rust::variant_pattern_binding(
                                        source,
                                        primary_node,
                                        get("binding.variant")?,
                                    )
                                })
                        } else {
                            None
                        };
                        #[cfg(not(feature = "lang-rust"))]
                        let coded: Option<String> = None;
                        entry.type_name = Some(
                            coded
                                .map(Name::from)
                                .unwrap_or_else(|| Name::new(facts::PATTERN_BINDING)),
                        );
                    } else if let Some(node) = get("binding.call")
                        && (![".rs", ".kt", ".swift"]
                            .iter()
                            .any(|extension| path.ends_with(extension))
                            || !entry.declared)
                        && !entry
                            .type_name
                            .as_deref()
                            .is_some_and(|declared| annotation_kept(path, declared, "", false))
                    {
                        entry.type_name = match (path.ends_with(".py"), primary_node.kind()) {
                            #[cfg(feature = "lang-python")]
                            (true, "with_item") => super::lang::python::context_manager_callee(
                                primary_node,
                                node,
                                source,
                            )
                            .map(|callee| {
                                if callee.ends_with(".__aenter__") {
                                    format!("await:{callee}").into()
                                } else {
                                    Name::from(callee)
                                }
                            }),
                            (true, "assignment") if awaited_call(source, node.start_byte()) => {
                                Some(format!("await:{}", facts::normalize_space(text(node))).into())
                            }
                            _ => Some(called(path, node, source).into()),
                        };
                        entry.call = true;
                        entry.try_result = path.ends_with(".rs")
                            && node
                                .parent()
                                .and_then(|call| call.parent())
                                .is_some_and(|parent| parent.kind() == "try_expression");
                        entry.declared = false;
                    } else if let Some(node) = get("binding.chain") {
                        #[cfg(feature = "lang-rust")]
                        if entry.type_name.is_none() {
                            entry.type_name =
                                super::lang::rust::value_binding(primary_node, node, source)
                                    .map(Name::from);
                        }
                        // A loop variable without a known source binds nothing.
                        if entry.type_name.is_none() && primary_node.kind() == "for_expression" {
                            entry.name = None;
                        }
                        #[cfg(not(feature = "lang-rust"))]
                        let _ = node;
                    } else if get("binding.leaf").is_some() {
                        #[cfg(feature = "lang-rust")]
                        {
                            entry.type_name =
                                super::lang::rust::pattern_binding(primary_node, source)
                                    .map(Name::from);
                        }
                        if entry.type_name.is_none() {
                            entry.name = None;
                        }
                    } else if let Some(node) = get("binding.cond")
                        && let Some(callee) = agreeing_callee(node, source)
                    {
                        // Resolve the callee in the value namespace. Capitalization does
                        // not prove a constructor, especially when a local function shadows it.
                        entry.type_name = Some(callee.into());
                        entry.call = true;
                        entry.declared = false;
                    }
                }
                "return" => {
                    if let Some(node) = get("return.type") {
                        returns.push((primary_node.start_byte(), return_type(node)));
                    }
                }
                #[cfg(feature = "lang-typescript")]
                "return.call" => {
                    let interface = primary_node.parent().and_then(|body| body.parent());
                    if let Some(interface) = interface {
                        let result = primary_node
                            .child_by_field_name("return_type")
                            .filter(|node| node.kind() == "type_annotation")
                            .and_then(|node| node.named_child(0));
                        call_results
                            .entry(interface.start_byte())
                            .or_default()
                            .push(result.map_or_else(String::new, return_type));
                    }
                }
                "return.construct" => {
                    let Some(expr) = get("return.value") else {
                        continue;
                    };
                    if expr.kind() == "identifier"
                        && matches!(text(expr), "nullptr" | "NULL" | "true" | "false")
                    {
                        continue;
                    }
                    let mut current = primary_node;
                    let mut function = None;
                    while let Some(parent) = current.parent() {
                        if parent.kind() == "function_definition" {
                            function = Some(parent);
                            break;
                        }
                        if parent.kind() == "lambda_expression" {
                            break;
                        }
                        current = parent;
                    }
                    let Some(function) = function else {
                        continue;
                    };
                    let Some(declarator) = function.child_by_field_name("declarator") else {
                        continue;
                    };
                    if declarator.kind() != "function_declarator" {
                        continue;
                    }
                    let Some(type_node) = function.child_by_field_name("type") else {
                        continue;
                    };
                    let (name, qualifier) = match type_node.kind() {
                        "type_identifier" => (text(type_node).to_owned(), None),
                        "qualified_identifier" => {
                            let Some(scope) = type_node.child_by_field_name("scope") else {
                                continue;
                            };
                            let Some(name_node) = type_node.child_by_field_name("name") else {
                                continue;
                            };
                            if name_node.kind() != "type_identifier" {
                                continue;
                            }
                            (
                                text(name_node).to_owned(),
                                Some(scope.utf8_text(source).unwrap_or_default().to_owned()),
                            )
                        }
                        _ => continue,
                    };
                    refs.insert(
                        primary_node.id(),
                        RawRef {
                            kind: Some(RefKind::Call),
                            name: name.into(),
                            qualifier: qualifier.map(Into::into),
                            position: primary_node.start_byte(),
                            line: row(expr),
                            arity: facts::NO_ARITY,
                            ..RawRef::default()
                        },
                    );
                }
                "field" => {
                    if primary_node.kind() == "property_signature"
                        && primary_node
                            .parent()
                            .and_then(|body| body.parent())
                            .is_some_and(|interface| {
                                interface.kind() == "interface_declaration" && interface.has_error()
                            })
                    {
                        continue;
                    }
                    // Java and Go permit several field names in one declaration.
                    let mut name = get("field.name");
                    let mut calls = false;
                    if c_family {
                        // `void run();` is a method, `void (*run)();` is a field.
                        let Some(declared) = name.and_then(declared_name).filter(|declared| {
                            // `int : LIMIT;` leaves room without a name.
                            let unnamed = declared
                                .name
                                .prev_sibling()
                                .is_some_and(|before| before.kind() == ":");
                            !declared.function
                                && !unnamed
                                && matches!(declared.name.kind(), "field_identifier" | "identifier")
                        }) else {
                            continue;
                        };
                        (name, calls) = (Some(declared.name), declared.calls);
                    }
                    let position = name
                        .filter(|_| c_family || path.ends_with(".java") || path.ends_with(".go"))
                        .unwrap_or(primary_node);
                    let entry = fields.entry(position.id()).or_default();
                    entry.position = position.start_byte();
                    if path.ends_with(".rs") && name.is_none() {
                        entry.name = ordered_field_position(primary_node)
                            .map(|index| FieldName::Text(index.to_string()));
                    }
                    if let Some(node) = name {
                        if let Some(literal) = get("field.literal") {
                            #[cfg(feature = "lang-typescript")]
                            {
                                entry.name =
                                    super::lang::typescript::simple_property_key(literal, source);
                            }
                            #[cfg(not(feature = "lang-typescript"))]
                            let _ = literal;
                        } else {
                            entry.name = normalize_captured_name(path, node, text(node))
                                .map(|name| FieldName::Text(name.to_string()));
                        }
                    }
                    if let Some(node) = get("field.type").filter(|node| {
                        node.parent()
                            .is_some_and(|parent| parent.kind() == "new_expression")
                            && super::bindings::javascript(path)
                    }) {
                        let constructed = constructed_type(path, node, source);
                        let fixed = is_fixed(primary_node);
                        if !annotation_kept(path, &entry.type_name, &constructed, fixed) {
                            entry.type_name = constructed;
                        }
                    } else if let Some(node) = get("field.type").filter(|_| !calls) {
                        #[cfg(feature = "lang-typescript")]
                        {
                            entry.type_name = if super::lang::typescript::is_typescript_path(path) {
                                super::lang::typescript::field_type(
                                    text(node),
                                    super::lang::typescript::is_optional_field(node),
                                )
                            } else {
                                field_type(path, text(node))
                            };
                        }
                        #[cfg(not(feature = "lang-typescript"))]
                        {
                            entry.type_name = field_type(path, text(node));
                        }
                    }
                    if entry.type_name.is_empty()
                        && let Some(node) = get("field.cond")
                        && let Some(callee) = agreeing_callee(node, source)
                        && !callee.contains('.')
                    {
                        entry.conditional_callee = declared_type(path, &callee);
                    }
                }
                "variant" => {
                    // One tuple field of one enum variant; Rust only, one match per field.
                    if !path.ends_with(".rs") {
                        continue;
                    }
                    let entry = variants.entry(key).or_default();
                    entry.position = primary_node.start_byte();
                    if let Some(node) = get("variant.name") {
                        entry.variant = normalize_captured_name(path, node, text(node));
                    }
                    entry.type_name = declared_type(path, text(primary_node)).unwrap_or_default();
                    entry.index = ordered_field_position(primary_node);
                }
                "env" => {
                    if let Some(node) = get("env.name") {
                        let name = unquote(text(node)).to_owned();
                        let javascript = get("_process").is_some();
                        let (read, write) = if javascript {
                            js_env_access(primary_node)
                        } else {
                            (true, false)
                        };
                        envs.insert(
                            key,
                            RawEnv {
                                name,
                                node: primary_node,
                                line,
                                javascript,
                                read,
                                write,
                                setup: false,
                            },
                        );
                    }
                }
                "entry" => entry = true,
                "package" if package.is_none() => {
                    package = Some(unquote(text(primary_node)).to_owned());
                }
                _ => {}
            }
        }
    }
    drop(matches);
    #[cfg(feature = "lang-typescript")]
    if !type_parameters.is_empty() {
        // Outermost ranges only: a function type can take another one.
        type_parameters.sort_unstable_by_key(|range| (range.start, usize::MAX - range.end));
        type_parameters.dedup_by(|inner, outer| inner.end <= outer.end);
        let runtime = |position: usize| {
            let next = type_parameters.partition_point(|range| range.end <= position);
            type_parameters
                .get(next)
                .is_none_or(|range| !range.contains(&position))
        };
        locals.retain(|local| runtime(local.node.start_byte()));
        bindings.retain(|_, raw| runtime(raw.position));
    }
    #[cfg(any(feature = "lang-typescript", feature = "lang-javascript"))]
    let modules = {
        let mut modules = super::require::read_source(path, source);
        dynamic_names.append(&mut modules.names);
        defs.retain(|_, def| {
            !def.node.is_some_and(|node| {
                node.kind() == "variable_declarator" && modules.binds(node.start_byte())
            })
        });
        // `const run = require("./run")` in a function imports as well.
        locals.retain(|local| !modules.binds(local.node.start_byte()));
        modules
    };
    // Few identifiers name a declaration or an import; the climb to the parent is only for them.
    #[cfg(any(feature = "lang-typescript", feature = "lang-javascript"))]
    if !read_names.is_empty() {
        let mut known: HashSet<&str> = defs.values().map(|def| def.name.as_str()).collect();
        known.extend(dynamic_names.iter().map(|entry| entry.local().as_str()));
        let mut escaped = false;
        for raw in imports.values() {
            known.extend(raw.alias.iter().chain(&raw.names).map(String::as_str));
            let written = raw.tree.map_or("", text);
            escaped |= written.contains('\\');
            known.extend(
                written.split(|ch: char| !(ch.is_alphanumeric() || ch == '_' || ch == '$')),
            );
        }
        for (node, name) in read_names {
            if !(escaped || known.contains(name.as_str())) || refs.contains_key(&node.id()) {
                continue;
            }
            if !super::lang::typescript::names_value(node) {
                continue;
            }
            // `case Kind.FIELD`: the member is read as well.
            if let Some(range) = super::lang::typescript::read_member(source, node.end_byte())
                && let Some(member) = node.parent().and_then(|parent| {
                    let member = parent.child_by_field_name("property")?;
                    (member.byte_range() == range).then_some(member)
                })
                && let std::collections::hash_map::Entry::Vacant(entry) = refs.entry(member.id())
            {
                entry.insert(RawRef {
                    kind: Some(RefKind::Value),
                    name: text(member).into(),
                    qualifier: Some(name),
                    position: member.start_byte(),
                    line: row(member),
                    arity: facts::NO_ARITY,
                    named: true,
                    ..RawRef::default()
                });
            }
            if let std::collections::hash_map::Entry::Vacant(entry) = refs.entry(node.id()) {
                entry.insert(RawRef {
                    kind: Some(RefKind::Value),
                    name,
                    position: node.start_byte(),
                    line: row(node),
                    arity: facts::NO_ARITY,
                    named: true,
                    ..RawRef::default()
                });
            }
        }
    }
    #[cfg(feature = "lang-typescript")]
    if !alias_parameters.is_empty() {
        // Alias declarations cannot nest in a type expression.
        for ranges in alias_parameters.values_mut() {
            ranges.sort_unstable_by_key(|r| r.start);
        }
        refs.retain(|_, raw| {
            raw.kind != Some(RefKind::Type)
                || raw.qualifier.is_some()
                || alias_parameters
                    .get(raw.name.as_str())
                    .is_none_or(|ranges| {
                        let i = ranges.partition_point(|r| r.end <= raw.position);
                        ranges.get(i).is_none_or(|r| !r.contains(&raw.position))
                    })
        });
    }
    #[cfg(any(feature = "lang-typescript", feature = "lang-javascript"))]
    if !cb_pairs.is_empty() {
        typescript_callback_bindings(path, source, &cb_pairs, &mut bindings);
    }
    // List-value scoping only decides list values: without one, or for a binding that names none of
    // them, the scope walk changes nothing.
    let python_list_context = path.ends_with(".py") && !python_list_values.is_empty();
    if python_list_context {
        let names: HashSet<&str> = python_list_values
            .iter()
            .filter_map(|id| refs.get(id))
            .map(|reference| reference.name.as_str())
            .collect();
        let binds_list_name = |node: &Node| {
            let bound = text(*node);
            names.iter().any(|name| bound.contains(name))
        };
        python_list_local_captures.retain(binds_list_name);
        python_list_lambda_captures.retain(binds_list_name);
    } else {
        python_list_local_captures.clear();
        python_list_lambda_captures.clear();
    }
    let javascript_local_context = javascript_path && !locals.is_empty();
    let mut scope_targets = HashSet::default();
    let local_scope_names: HashSet<&str> = if javascript_local_context {
        locals
            .iter()
            .map(|capture| capture.name.as_str())
            .chain(defs.values().filter_map(|definition| {
                definition
                    .node
                    .filter(|node| node.kind() == "function_declaration")
                    .map(|_| definition.name.as_str())
            }))
            .collect()
    } else {
        HashSet::default()
    };
    if python_list_context || javascript_local_context {
        for (&id, reference) in &refs {
            let relevant = if python_list_context {
                python_list_values.contains(&id)
            } else {
                matches!(reference.kind, Some(RefKind::Value | RefKind::Call))
                    && reference.qualifier.is_none()
                    && local_scope_names.contains(reference.name.as_str())
            };
            if relevant {
                scope_targets.insert(id);
            }
        }
    }
    // A local whose name no unqualified reference uses shadows nothing, so it needs no scope.
    let referenced_names: HashSet<&str> = if javascript_local_context {
        refs.values()
            .filter(|reference| {
                matches!(reference.kind, Some(RefKind::Value | RefKind::Call))
                    && reference.qualifier.is_none()
            })
            .map(|reference| reference.name.as_str())
            .chain(
                refs.values()
                    .filter_map(|reference| reference.qualifier.as_deref()),
            )
            .collect()
    } else {
        HashSet::default()
    };
    if javascript_local_context {
        scope_targets.extend(
            locals
                .iter()
                .filter(|capture| referenced_names.contains(capture.name.as_str()))
                .map(|capture| capture.node.id()),
        );
        scope_targets.extend(defs.values().filter_map(|definition| {
            definition
                .node
                .filter(|node| node.kind() == "function_declaration")
                .map(|node| node.id())
        }));
    }
    if python_list_context {
        scope_targets.extend(python_list_values.iter().copied());
        scope_targets.extend(
            python_list_local_captures
                .iter()
                .chain(&python_list_lambda_captures)
                .map(Node::id),
        );
    }
    let scope_index = if scope_targets.is_empty() {
        ScopeIndex::default()
    } else {
        let mut positions: Vec<usize> = refs
            .iter()
            .filter(|(id, _)| scope_targets.contains(id))
            .map(|(_, reference)| reference.position)
            .chain(
                locals
                    .iter()
                    .filter(|capture| scope_targets.contains(&capture.node.id()))
                    .map(|capture| capture.node.start_byte()),
            )
            .chain(python_list_local_captures.iter().map(Node::start_byte))
            .chain(python_list_lambda_captures.iter().map(Node::start_byte))
            .chain(defs.values().filter_map(|definition| {
                definition
                    .node
                    .filter(|node| scope_targets.contains(&node.id()))
                    .map(|node| node.start_byte())
            }))
            .collect();
        positions.sort_unstable();
        positions.dedup();
        ScopeIndex::build(root, &scope_targets, &positions)
    };
    for capture in python_list_local_captures {
        if scope_index.python_list_local_is_lambda_parameter(capture) {
            continue;
        }
        let mut walk = capture.walk();
        'walk: loop {
            let node = walk.node();
            if node.kind() == "identifier" {
                python_list_locals.push((node.start_byte(), text(node).to_owned()));
            }
            if walk.goto_first_child() {
                continue;
            }
            loop {
                if walk.node().id() == capture.id() {
                    break 'walk;
                }
                if walk.goto_next_sibling() {
                    break;
                }
                if !walk.goto_parent() {
                    break 'walk;
                }
            }
        }
    }
    for capture in python_list_lambda_captures {
        let name = if capture.kind() == "identifier" {
            Some(capture)
        } else {
            capture.named_child(0)
        };
        if let (Some(name), Some(body)) = (
            name.filter(|name| name.kind() == "identifier"),
            scope_index.python_list_lambda_body(capture),
        ) {
            python_list_lambdas.push((body.start_byte(), body.end_byte(), text(name).to_owned()));
        }
    }
    if javascript_local_context {
        for capture in &mut locals {
            capture.bounds = scope_index.local_bounds(capture.node);
        }
    }
    let incomplete = capture_identities && (root.has_error() || cursor.did_exceed_match_limit());
    let coverage = if cursor.did_exceed_match_limit() {
        Coverage::MatchLimit
    } else if root.has_error() {
        Coverage::ParseErrors
    } else {
        Coverage::Complete
    };
    let js_bound = |name: &str, position| {
        let encloses = |mut node: Node<'_>| {
            while let Some(parent) = node.parent() {
                if matches!(
                    parent.kind(),
                    "statement_block"
                        | "function_expression"
                        | "function_declaration"
                        | "arrow_function"
                        | "generator_function"
                        | "method_definition"
                        | "catch_clause"
                        | "for_in_statement"
                ) {
                    return (parent.start_byte()..parent.end_byte()).contains(&position);
                }
                node = parent;
            }
            true
        };
        locals
            .iter()
            .any(|local| local.name == name && encloses(local.node))
            || defs
                .values()
                .any(|def| def.name.as_str() == name && def.node.is_some_and(encloses))
            || imports.values().any(|import| {
                import.alias.as_deref() == Some(name)
                    || (import.alias.is_none() && import.names.iter().any(|local| local == name))
            })
    };
    test_definitions.retain(|definition| {
        definition.node.is_some_and(|callback| {
            let callee = callback
                .parent()
                .and_then(|args| args.parent())
                .and_then(|call| call.child_by_field_name("function"));
            let Some(callee) = callee else { return false };
            let name = if callee.kind() == "identifier" {
                text(callee)
            } else {
                "it"
            };
            !js_bound(name, callee.start_byte())
        })
    });
    envs.retain(|_, access| {
        !assigned.contains(&access.name)
            && (!access.javascript || !js_bound("process", access.node.start_byte()))
    });
    if !test_definitions.is_empty() {
        let test_suites: HashSet<_> = test_definitions
            .iter()
            .filter_map(|definition| js_test_suite(definition.node?))
            .map(|suite| suite.id())
            .collect();
        for access in envs
            .values_mut()
            .filter(|access| access.javascript && access.write && !access.read)
        {
            if let Some((suite, title, hook)) = js_setup_suite(access.node, source)
                && test_suites.contains(&suite.id())
                && !js_bound(text(hook), hook.start_byte())
                && !js_bound("describe", suite.start_byte())
            {
                setup_suites.entry(suite.id()).or_insert_with(|| RawDef {
                    node: Some(suite),
                    kind: Some(SymKind::Mod),
                    name: title.into(),
                    name_node: suite.id(),
                    ..RawDef::default()
                });
                access.setup = true;
            }
        }
        let mut env_positions: Vec<_> = envs
            .values()
            .filter(|access| access.javascript)
            .map(|access| access.node.start_byte())
            .collect();
        env_positions.sort_unstable();
        test_definitions.retain(|definition| {
            definition.node.is_some_and(|callback| {
                js_test_suite(callback).is_some_and(|suite| setup_suites.contains_key(&suite.id()))
                    || env_positions
                        .get(
                            env_positions
                                .partition_point(|&position| position < callback.start_byte()),
                        )
                        .is_some_and(|&position| position < callback.end_byte())
            })
        });
    }
    if path.ends_with(".py") || super::bindings::javascript(path) {
        unprove_rebound_bindings(root, &mut bindings);
    }
    test_definitions.extend(setup_suites.into_values());
    #[cfg(feature = "lang-rust")]
    if !macro_groups.is_empty() {
        collect_macro_tokens(source, hooks, &macro_groups, &mut refs, &mut bindings);
    }
    #[cfg(feature = "lang-rust")]
    let generated = generated_definitions(root, source, hooks, &item_macro_groups, &mut defs);
    #[cfg(feature = "lang-typescript")]
    returns.extend(call_results.into_iter().filter_map(|(interface, results)| {
        super::lang::typescript::agreed_result(results.into_iter())
            .map(|result| (interface, result))
    }));
    // The argument that names a function is its declaration, not a use.
    #[cfg(feature = "lang-rust")]
    for function in generated.values() {
        refs.remove(&macro_token_key(function.start));
    }
    #[cfg(feature = "lang-rust")]
    returns.extend(
        generated
            .values()
            .filter_map(|function| Some((function.start as usize, function.result.clone()?))),
    );
    let doc = file_doc(root, source);
    let mut parsed = assemble(Assembly {
        c_family,
        hooks,
        path,
        source,
        capture_identities,
        package,
        defs,
        test_definitions,
        impls,
        refs,
        imports,
        bindings,
        returns,
        fields,
        variants,
        envs,
        scope_index,
        locals,
        #[cfg(any(feature = "lang-typescript", feature = "lang-javascript"))]
        dynamic_names,
        #[cfg(feature = "lang-rust")]
        generated,
        python_list_locals,
        python_list_lambdas,
        python_list_globals,
        #[cfg(feature = "lang-go")]
        go_locals: if path.ends_with(".go") {
            super::lang::go::locals(root, source)
        } else {
            Vec::new()
        },
        #[cfg(feature = "lang-go")]
        go_reads: match std::str::from_utf8(source) {
            Ok(text) if path.ends_with(".go") => super::lang::go::reads(root, text),
            _ => Default::default(),
        },
    });
    #[cfg(feature = "lang-go")]
    if path.ends_with(".go")
        && let Ok(text) = std::str::from_utf8(source)
    {
        super::go_embed::collect(text, &mut parsed);
    }
    #[cfg(any(feature = "lang-typescript", feature = "lang-javascript"))]
    {
        let mut identities = parsed
            .facts
            .source_identities
            .take()
            .map_or_else(Vec::new, |items| items.into_vec());
        super::js_types::add_imports(path, source, &mut parsed.facts.imports);
        modules.finish(
            &mut parsed.facts.symbols,
            &mut parsed.facts.imports,
            &mut identities,
        );
        identities.sort_by_key(|item| (item.kind, item.index));
        parsed.facts.source_identities =
            (!identities.is_empty()).then(|| identities.into_boxed_slice());
    }
    #[cfg(feature = "lang-javascript")]
    if coverage == Coverage::Complete
        && matches!(path.rsplit('.').next(), Some("js" | "jsx" | "mjs" | "cjs"))
    {
        let mut cursor = root.walk();
        let mut objects = root
            .named_children(&mut cursor)
            .filter(|n| n.kind() == "export_statement")
            .filter_map(|n| n.child_by_field_name("value"))
            .filter(|n| n.kind() == "object");
        if let Some(object) = objects.next()
            && objects.next().is_none()
        {
            let mut exposed = DefaultObject::default();
            let mut members = object.walk();
            for member in object.named_children(&mut members) {
                let names = match member.kind() {
                    "comment" => continue,
                    "shorthand_property_identifier" => Some((text(member), text(member))),
                    "pair" => member
                        .child_by_field_name("key")
                        .zip(member.child_by_field_name("value"))
                        .filter(|(k, _)| k.kind() == "property_identifier")
                        .map(|(k, v)| {
                            (
                                text(k),
                                if v.kind() == "identifier" {
                                    text(v)
                                } else {
                                    ""
                                },
                            )
                        }),
                    _ => None,
                };
                exposed.member(names);
            }
            if let Some(identity) = exposed.identity() {
                let mut identities = parsed
                    .facts
                    .source_identities
                    .take()
                    .map_or_else(Vec::new, |items| items.into_vec());
                identities.push(identity);
                identities.sort_by_key(|item| (item.kind, item.index));
                parsed.facts.source_identities = Some(identities.into_boxed_slice());
            }
        }
    }
    #[cfg(any(feature = "lang-typescript", feature = "lang-javascript"))]
    if coverage == Coverage::Complete
        && matches!(
            path.rsplit('.').next(),
            Some("js" | "jsx" | "mjs" | "cjs" | "ts" | "tsx" | "mts" | "cts" | "ets")
        )
        && let Some(values) = member_values(root, source)
    {
        let mut identities = parsed
            .facts
            .source_identities
            .take()
            .map_or_else(Vec::new, |items| items.into_vec());
        identities.push(values);
        identities.sort_by_key(|item| (item.kind, item.index));
        parsed.facts.source_identities = Some(identities.into_boxed_slice());
    }
    #[cfg(feature = "lang-typescript")]
    if super::lang::typescript::is_typescript_path(path) {
        let module_syntax = super::lang::typescript::module_syntax(
            root,
            source,
            path,
            cursor.did_exceed_match_limit(),
        );
        let mut scope =
            super::lang::typescript::file_scope(root, source, cursor.did_exceed_match_limit());
        let augmentations = if scope == "augmentation" {
            super::lang::typescript::augmentation_evidence(root, source, &parsed)
        } else {
            None
        };
        let global_augmentations = super::lang::typescript::global_augmentation_evidence(
            root,
            source,
            path,
            cursor.did_exceed_match_limit(),
            &parsed,
        );
        if augmentations.is_some() {
            scope = "augmentations";
        }
        let ambient = if scope == "augmentation" {
            super::lang::typescript::ambient_declarations(root, source, &parsed)
        } else {
            Vec::new()
        };
        if let Some(entries) = &augmentations {
            for entry in entries {
                if entry.kind == SourceIdentityKind::TypeScriptAugmentation {
                    parsed.facts.symbols[entry.index as usize].flags |=
                        facts::FLAG_TYPESCRIPT_AUGMENTATION;
                }
            }
        }
        let mut identities = parsed
            .facts
            .source_identities
            .take()
            .map_or_else(Vec::new, |items| items.into_vec());
        identities.extend(augmentations.into_iter().flatten());
        identities.extend(ambient);
        let global_scope = match global_augmentations {
            super::lang::typescript::GlobalAugmentationEvidence::Absent => None,
            super::lang::typescript::GlobalAugmentationEvidence::Complete(entries) => {
                identities.extend(entries);
                Some("complete")
            }
            super::lang::typescript::GlobalAugmentationEvidence::Unproven => Some("unproven"),
        };
        identities.push(SourceIdentity {
            kind: SourceIdentityKind::TypeScriptModuleSyntax,
            index: 0,
            identity: module_syntax.to_owned(),
        });
        identities.push(SourceIdentity {
            kind: SourceIdentityKind::TypeScriptScope,
            index: 0,
            identity: scope.to_owned(),
        });
        if let Some(global_scope) = global_scope {
            identities.push(SourceIdentity {
                kind: SourceIdentityKind::TypeScriptGlobalAugmentationScope,
                index: 0,
                identity: global_scope.to_owned(),
            });
        }
        let mut walker = root.walk();
        if root.named_children(&mut walker).any(|node| {
            node.kind() == "export_statement" && node.child_by_field_name("declaration").is_none()
        }) {
            identities.push(SourceIdentity {
                kind: SourceIdentityKind::TypeScriptComplexExports,
                index: 0,
                identity: "complex".to_owned(),
            });
        }
        identities.sort_unstable_by_key(|identity| (identity.kind, identity.index));
        parsed.facts.source_identities = Some(identities.into_boxed_slice());
    }
    parsed.facts.doc = doc;
    parsed.facts.entry |= entry;
    parsed.facts.coverage = coverage;
    parsed.incomplete = incomplete;
    if incomplete {
        parsed.identities.fill(None);
    }
    #[cfg(feature = "lang-python")]
    if path.ends_with(".py") {
        python_post_parse_nodes
            .sort_unstable_by_key(|node| (node.start_byte(), std::cmp::Reverse(node.end_byte())));
        python_post_parse_nodes.dedup_by_key(|node| node.id());
        super::lang::python::post_parse(source, root, &mut parsed, &python_post_parse_nodes);
    }
    parsed
}

/// Read and write participation of a JavaScript environment access.
fn js_env_access(node: Node) -> (bool, bool) {
    let Some(parent) = node.parent() else {
        return (true, false);
    };
    match parent.kind() {
        "update_expression" if parent.child_by_field_name("argument") == Some(node) => (true, true),
        "assignment_expression" if parent.child_by_field_name("left") == Some(node) => {
            (false, true)
        }
        "augmented_assignment_expression" if parent.child_by_field_name("left") == Some(node) => {
            (true, true)
        }
        _ => (true, false),
    }
}

/// Only direct identifier properties prove an exposed local name. A spread or
/// computed key may replace all preceding values. Later properties win.
#[cfg(any(feature = "lang-typescript", feature = "lang-javascript"))]
#[derive(Default)]
pub(super) struct DefaultObject {
    entries: String,
    renamed: bool,
}

#[cfg(any(feature = "lang-typescript", feature = "lang-javascript"))]
impl DefaultObject {
    pub(super) fn member(&mut self, names: Option<(&str, &str)>) {
        let Some((key, value)) = names else {
            self.entries.clear();
            return;
        };
        if key.contains('\\') || value.contains('\\') {
            self.entries.clear();
            return;
        }
        if key == "__proto__" {
            return;
        }
        // The skim also tokenizes these literal values as words.
        let value = match value {
            "true" | "false" | "null" | "undefined" | "this" | "super" => "",
            other => other,
        };
        self.renamed |= !value.is_empty() && key != value;
        self.entries.push_str(key);
        self.entries.push(':');
        self.entries.push_str(value);
        self.entries.push(',');
    }

    pub(super) fn identity(self) -> Option<SourceIdentity> {
        self.renamed.then_some(SourceIdentity {
            kind: SourceIdentityKind::JavaScriptDefaultObject,
            index: 0,
            identity: if self.entries.is_empty() {
                "*".to_owned()
            } else {
                self.entries
            },
        })
    }
}

/// `axios.isCancel = isCancel` at the top level: what a member of a value leads to.
#[cfg(any(feature = "lang-typescript", feature = "lang-javascript"))]
#[derive(Default)]
pub(super) struct MemberValues(String);

#[cfg(any(feature = "lang-typescript", feature = "lang-javascript"))]
impl MemberValues {
    pub(super) fn assign(&mut self, owner: &str, key: &str, value: &str) {
        if matches!(owner, "module" | "exports" | "this" | "super")
            || matches!(
                value,
                "true" | "false" | "null" | "undefined" | "this" | "super"
            )
            || [owner, key, value].iter().any(|name| name.contains('\\'))
        {
            return;
        }
        for part in [owner, ".", key, ":", value, ","] {
            self.0.push_str(part);
        }
    }

    pub(super) fn identity(self) -> Option<SourceIdentity> {
        (!self.0.is_empty()).then_some(SourceIdentity {
            kind: SourceIdentityKind::JavaScriptMemberValues,
            index: 0,
            identity: self.0,
        })
    }
}

#[cfg(any(feature = "lang-typescript", feature = "lang-javascript"))]
fn member_values(root: tree_sitter::Node, source: &[u8]) -> Option<SourceIdentity> {
    let text = |node: tree_sitter::Node| node.utf8_text(source).unwrap_or_default();
    let mut values = MemberValues::default();
    let mut cursor = root.walk();
    for statement in root.named_children(&mut cursor) {
        if statement.kind() != "expression_statement" {
            continue;
        }
        let assigned = || {
            let assignment = statement
                .named_child(0)
                .filter(|node| node.kind() == "assignment_expression")?;
            let value = assignment
                .child_by_field_name("right")
                .filter(|node| node.kind() == "identifier")?;
            let target = assignment
                .child_by_field_name("left")
                .filter(|node| node.kind() == "member_expression")?;
            let owner = target
                .child_by_field_name("object")
                .filter(|node| node.kind() == "identifier")?;
            let key = target
                .child_by_field_name("property")
                .filter(|node| node.kind() == "property_identifier")?;
            Some((text(owner), text(key), text(value)))
        };
        if let Some((owner, key, value)) = assigned() {
            values.assign(owner, key, value);
        }
    }
    values.identity()
}

/// A local variable of unknown type still hides an import and an outer variable of its name:
/// `function close(main) { main.stop() }` says nothing about an imported `main`.
pub(super) fn js_hiding_locals<'a>(
    imports: &[Import],
    bindings: &mut Vec<Binding>,
    refs: &[Ref],
    locals: impl Iterator<Item = (&'a str, usize, u32, Option<(usize, usize, usize)>)>,
    scope_of: &dyn Fn(usize) -> Option<u32>,
) {
    // Imports, and whether they have another name in their module.
    let mut imported: FastMap<Name, bool> = FastMap::default();
    for import in imports {
        if import.reexport || import.type_only || import.names.is_empty() {
            continue;
        }
        match import.alias {
            Some(alias) => {
                imported.insert(alias, true);
            }
            None => imported.extend(import.names.iter().map(|&name| (name, false))),
        }
    }
    // Where an outer variable of the name is visible: disjoint ranges in order.
    let mut outer: FastMap<Name, Vec<std::ops::Range<u32>>> = FastMap::default();
    for binding in bindings.iter().filter(|binding| {
        !binding.name.is_empty() && (binding.scope.is_none() || binding.visibility.is_some())
    }) {
        let visible = outer.entry(binding.name).or_default();
        visible.push(binding.visibility.clone().unwrap_or(0..u32::MAX));
    }
    for visible in outer.values_mut() {
        visible.sort_unstable_by_key(|range| range.start);
        visible.dedup_by(|next, range| {
            let joined = next.start <= range.end;
            if joined {
                range.end = range.end.max(next.end);
            }
            joined
        });
    }
    if imported.is_empty() && outer.is_empty() {
        return;
    }
    // Most files hide nothing, so both sets wait for the first candidate.
    let receivers = std::cell::LazyCell::new(|| -> HashSet<&str> {
        let heads = refs.iter().filter_map(|reference| {
            let qualifier = reference.qualifier.as_deref()?;
            qualifier.split(['.', '?', '!']).next()
        });
        heads.collect()
    });
    let mut taken: Option<HashSet<(Name, u32)>> = None;
    for (name, byte, line, bounds) in locals {
        let value_byte = byte as u32;
        let renamed = imported.get(name).copied();
        let hides = renamed.is_some()
            || outer.get(name).is_some_and(|visible| {
                let next = visible.partition_point(|range| range.end <= value_byte);
                visible
                    .get(next)
                    .is_some_and(|range| range.start <= value_byte)
            });
        if !hides || !receivers.contains(name) {
            continue;
        }
        let scope = scope_of(byte);
        if scope.is_none() && bounds.is_none() {
            continue;
        }
        let local = Name::from(name);
        let taken = taken.get_or_insert_with(|| {
            let known = bindings.iter();
            known
                .map(|binding| (binding.name, binding.value_byte))
                .collect()
        });
        if taken.contains(&(local, value_byte)) {
            continue;
        }
        bindings.push(Binding {
            scope,
            name: local,
            type_name: if renamed == Some(true) {
                Name::default()
            } else {
                facts::HIDING_BINDING.into()
            },
            line,
            visibility: bounds.map(|(start, end, _)| start as u32..end as u32),
            value_byte,
            declared: false,
        });
    }
}

pub(super) fn js_test_role(path: &str) -> bool {
    use crate::domain::filetype::FileType;
    crate::domain::role::is_test_path(
        if [".ts", ".tsx", ".mts", ".cts"]
            .iter()
            .any(|ext| path.ends_with(ext))
        {
            FileType::TypeScript
        } else {
            FileType::JavaScript
        },
        path,
    )
}

struct RawEnv<'tree> {
    name: String,
    node: Node<'tree>,
    line: u32,
    javascript: bool,
    read: bool,
    write: bool,
    setup: bool,
}

fn js_test_suite(test: Node<'_>) -> Option<Node<'_>> {
    let call = test.parent()?.parent()?;
    let statement = call
        .parent()
        .filter(|node| node.kind() == "expression_statement")?;
    let body = statement
        .parent()
        .filter(|node| node.kind() == "statement_block")?;
    body.parent()
        .filter(|suite| suite.child_by_field_name("body") == Some(body))
}

/// Only direct assignments in a setup callback registered directly inside a named suite.
/// Cleanup, callbacks passed to helpers, and assignments in conditional statements stay ordinary writes.
fn js_setup_suite<'tree>(
    access: Node<'tree>,
    source: &[u8],
) -> Option<(Node<'tree>, String, Node<'tree>)> {
    let assignment = access.parent()?;
    let statement = assignment
        .parent()
        .filter(|node| node.kind() == "expression_statement")?;
    let body = statement
        .parent()
        .filter(|node| node.kind() == "statement_block")?;
    let callback = body.parent()?;
    if !matches!(callback.kind(), "function_expression" | "arrow_function")
        || callback.child_by_field_name("body") != Some(body)
    {
        return None;
    }
    let arguments = callback
        .parent()
        .filter(|node| node.kind() == "arguments")?;
    if arguments.named_child_count() != 1 {
        return None;
    }
    let hook = arguments
        .parent()
        .filter(|node| node.kind() == "call_expression")?;
    let callee = hook
        .child_by_field_name("function")
        .filter(|node| node.kind() == "identifier")?;
    if !matches!(
        callee.utf8_text(source).ok()?,
        "before" | "beforeAll" | "beforeEach"
    ) {
        return None;
    }
    let hook_callee = callee;
    let hook_statement = hook
        .parent()
        .filter(|node| node.kind() == "expression_statement")?;
    let suite_body = hook_statement
        .parent()
        .filter(|node| node.kind() == "statement_block")?;
    let suite = suite_body.parent()?;
    if !matches!(suite.kind(), "function_expression" | "arrow_function")
        || suite.child_by_field_name("body") != Some(suite_body)
    {
        return None;
    }
    let arguments = suite.parent().filter(|node| node.kind() == "arguments")?;
    if arguments.named_child_count() != 2 || arguments.named_child(1) != Some(suite) {
        return None;
    }
    let declaration = arguments
        .parent()
        .filter(|node| node.kind() == "call_expression")?;
    let callee = declaration
        .child_by_field_name("function")
        .filter(|node| node.kind() == "identifier")?;
    if callee.utf8_text(source).ok()? != "describe" {
        return None;
    }
    let literal = arguments
        .named_child(0)
        .filter(|node| node.kind() == "string")?;
    let title = literal.utf8_text(source).ok()?;
    let title = title.get(1..title.len().checked_sub(1)?)?;
    (!title.is_empty() && !title.contains('\\')).then(|| (suite, title.to_owned(), hook_callee))
}

/// Whether a token group belongs to a macro that stands among items: in a file, an inline module,
/// an `impl` or a trait.
#[cfg(feature = "lang-rust")]
fn invoked_as_item(group: Node) -> bool {
    let invocation = group
        .parent()
        .filter(|parent| parent.kind() == "macro_invocation");
    let mut outer = invocation.and_then(|node| node.parent());
    if let Some(statement) = outer.filter(|node| node.kind() == "expression_statement") {
        outer = statement.parent();
    }
    outer.is_some_and(|node| matches!(node.kind(), "source_file" | "declaration_list"))
}

/// Adds the functions that Rust macros among the items declare, by the node of their name.
#[cfg(feature = "lang-rust")]
fn generated_definitions<'tree>(
    root: Node<'tree>,
    source: &[u8],
    hooks: &Hooks,
    groups: &[usize],
    defs: &mut FastMap<usize, RawDef<'tree>>,
) -> FastMap<usize, super::fast::rust::GeneratedFunction> {
    let mut generated = FastMap::default();
    if groups.is_empty() {
        return generated;
    }
    for function in super::fast::rust::generated_functions(source, hooks, groups) {
        let (start, end) = (function.start as usize, function.end as usize);
        let Some(node) = root.descendant_for_byte_range(start, end) else {
            continue;
        };
        defs.insert(
            node.id(),
            RawDef {
                node: Some(node),
                kind: Some(SymKind::Fn),
                name: node.utf8_text(source).unwrap_or_default().into(),
                source_identity: Some("rust:item".to_owned()),
                name_node: node.id(),
                ..RawDef::default()
            },
        );
        generated.insert(node.id(), function);
    }
    generated
}

/// Key of what a macro token at `byte` contributes, clear of every node address.
#[cfg(feature = "lang-rust")]
fn macro_token_key(byte: u32) -> usize {
    usize::MAX - byte as usize
}

/// References and typed closure parameters inside macro arguments.
#[cfg(feature = "lang-rust")]
fn collect_macro_tokens(
    source: &[u8],
    hooks: &Hooks,
    groups: &[usize],
    refs: &mut FastMap<usize, RawRef>,
    bindings: &mut FastMap<usize, RawBinding>,
) {
    let found = super::fast::rust::macro_facts(source, hooks, groups);
    let key = macro_token_key;
    for reference in found.references {
        let entry = refs.entry(key(reference.byte)).or_default();
        if priority(Some(reference.kind)) < priority(entry.kind) {
            continue;
        }
        *entry = RawRef {
            kind: Some(reference.kind),
            name: reference.name.into(),
            source_identity: reference.identity,
            qualifier: reference.qualifier.map(Name::from),
            position: reference.byte as usize,
            line: reference.line,
            arity: facts::NO_ARITY,
            ..RawRef::default()
        };
    }
    for parameter in found.parameters {
        bindings.insert(
            key(parameter.byte),
            RawBinding {
                name: Some(parameter.name.into()),
                type_name: Some(parameter.declared.into()),
                declared: true,
                position: parameter.byte as usize,
                line: parameter.line,
                visibility: Some(parameter.visibility),
                ..RawBinding::default()
            },
        );
    }
}

struct Assembly<'a, 'tree> {
    c_family: bool,
    hooks: &'a Hooks,
    path: &'a str,
    source: &'a [u8],
    capture_identities: bool,
    package: Option<String>,
    defs: FastMap<usize, RawDef<'tree>>,
    test_definitions: Vec<RawDef<'tree>>,
    impls: Vec<(Node<'tree>, String, Option<String>)>,
    refs: FastMap<usize, RawRef>,
    imports: FastMap<usize, RawImport<'tree>>,
    bindings: FastMap<usize, RawBinding>,
    returns: Vec<(usize, String)>,
    fields: FastMap<usize, RawField>,
    variants: FastMap<usize, RawVariantField>,
    envs: FastMap<usize, RawEnv<'tree>>,
    scope_index: ScopeIndex<'tree>,
    locals: Vec<LocalCapture<'tree>>,
    #[cfg(any(feature = "lang-typescript", feature = "lang-javascript"))]
    dynamic_names: Vec<super::lang::typescript::DynamicName>,
    /// Functions declared by Rust macros, by the node of their name.
    #[cfg(feature = "lang-rust")]
    generated: FastMap<usize, super::fast::rust::GeneratedFunction>,
    python_list_locals: Vec<(usize, String)>,
    python_list_lambdas: Vec<(usize, usize, String)>,
    python_list_globals: Vec<(usize, String)>,
    #[cfg(feature = "lang-go")]
    go_locals: Vec<super::lang::go::Local>,
    #[cfg(feature = "lang-go")]
    go_reads: (Vec<super::lang::go::Read>, Vec<super::lang::go::Bracketed>),
}

fn assemble(assembly: Assembly) -> Parsed {
    let Assembly {
        c_family,
        hooks,
        path,
        source,
        capture_identities,
        package,
        defs,
        test_definitions,
        impls,
        refs,
        imports,
        mut bindings,
        returns,
        mut fields,
        variants,
        envs,
        scope_index,
        locals,
        #[cfg(any(feature = "lang-typescript", feature = "lang-javascript"))]
        dynamic_names,
        #[cfg(feature = "lang-rust")]
        generated,
        python_list_locals,
        python_list_lambdas,
        python_list_globals,
        #[cfg(feature = "lang-go")]
        go_locals,
        #[cfg(feature = "lang-go")]
        go_reads,
    } = assembly;
    let text = |node: Node| node.utf8_text(source).unwrap_or_default();
    let mut defs: Vec<RawDef> = defs
        .into_values()
        .chain(test_definitions)
        .filter(|def| def.node.is_some())
        .collect();
    #[cfg(any(feature = "lang-typescript", feature = "lang-javascript"))]
    if is_javascript_path(path) {
        // `const { kindOf } = utils` with `import utils`: the names come from the module.
        let owner = |def: &RawDef| {
            let node = def.node?;
            let declarator = super::lang::typescript::pattern_declarator(node)?;
            if super::lang::typescript::is_exported(declarator) {
                return None;
            }
            match super::js_parts::part(path, node, source)?.owner {
                super::js_parts::Owner::Named(owner) => Some(owner),
                super::js_parts::Owner::Object(_) => None,
            }
        };
        if defs.iter().any(|def| owner(def).is_some()) {
            let imports: Vec<Import> = imports
                .values()
                .flat_map(|raw| match (raw.tree, &hooks.expand_import) {
                    (Some(tree), ImportExpansion::Tree(expand)) => {
                        expand(tree, source, raw.line, raw.reexport)
                    }
                    _ => vec![Import {
                        alias: raw.alias.as_deref().map(Into::into),
                        names: raw.names.iter().map(|name| name.as_str().into()).collect(),
                        ..Import::default()
                    }],
                })
                .collect();
            let imported: HashSet<&str> =
                super::lang::typescript::imported_names(&imports).collect();
            defs.retain(|def| !owner(def).is_some_and(|owner| imported.contains(owner.as_str())));
        }
    }
    defs.sort_by_key(|def| {
        def.node.map_or((0, 0), |node| {
            (node.start_byte(), usize::MAX - node.end_byte())
        })
    });
    let def_name_nodes: HashSet<usize> = defs.iter().map(|def| def.name_node).collect();
    let defs = merge_clauses(defs);
    #[cfg(feature = "lang-typescript")]
    let repeated_interfaces = {
        let mut counts: FastMap<(Vec<String>, &str), usize> = FastMap::default();
        if super::lang::typescript::is_typescript_path(path) {
            for def in &defs {
                if def.kind == Some(SymKind::Iface)
                    && def
                        .node
                        .is_some_and(|node| node.kind() == "interface_declaration")
                    && let Some(namespace) = def.node.and_then(|node| {
                        super::lang::typescript::interface_namespace_path(node, source)
                    })
                {
                    *counts.entry((namespace, &def.name)).or_default() += 1;
                }
            }
        }
        counts
    };
    let ranges: Vec<(usize, usize)> = defs
        .iter()
        .filter_map(|def| {
            def.node.map(|node| {
                // Python decorators belong to the decorated definition's scope.
                let start = node
                    .parent()
                    .filter(|parent| parent.kind() == "decorated_definition")
                    .map_or(node.start_byte(), |parent| parent.start_byte());
                (start, def.last_clause.unwrap_or(node).end_byte())
            })
        })
        .collect();
    let context = FileContext {
        path,
        package: package.as_deref(),
    };
    let mut symbols: Vec<Symbol> = Vec::with_capacity(defs.len());
    let mut source_identities = Vec::new();
    let mut identities = Vec::new();
    let mut stack: Vec<usize> = Vec::new();
    for (index, def) in defs.iter().enumerate() {
        let Some(node) = def.node else { continue };
        let (start, _) = ranges[index];
        while let Some(&top) = stack.last() {
            if ranges[top].1 <= start {
                stack.pop();
            } else {
                break;
            }
        }
        let parent = stack.last().copied();
        stack.push(index);
        let mut kind = def.kind.unwrap_or(SymKind::Fn);
        let enclosing_impl = impls
            .iter()
            .filter(|(impl_node, _, _)| {
                impl_node.start_byte() <= start && start < impl_node.end_byte()
            })
            .min_by_key(|(impl_node, _, _)| impl_node.end_byte() - impl_node.start_byte())
            // An item inside a method belongs to that method, not to the type.
            .filter(|(impl_node, _, _)| {
                !path.ends_with(".rs")
                    || parent.is_none_or(|p| ranges[p].0 < impl_node.start_byte())
            });
        let parent_is_type = parent.is_some_and(|p| symbols[p].kind().is_type());
        let parent_is_fn =
            parent.is_some_and(|p| matches!(symbols[p].kind(), SymKind::Fn | SymKind::Method));
        // A C function between the methods of an Objective-C class is a function.
        let c_function = parent.is_some_and(|p| symbols[p].signature.starts_with('@'));
        if kind == SymKind::Fn
            && (enclosing_impl.is_some() || parent_is_type)
            && !parent_is_fn
            && !(c_function && c_family)
        {
            kind = SymKind::Method;
        }
        let owner = def
            .owner
            .clone()
            .or_else(|| {
                enclosing_impl
                    // A type written in a Swift extension has its members itself.
                    .filter(|_| !parent_is_type || !path.ends_with(".swift"))
                    .map(|(_, target, _)| target.clone())
            })
            .or_else(|| {
                parent
                    .filter(|&p| kind == SymKind::Method && symbols[p].kind().is_type())
                    .map(|p| symbols[p].name.to_string())
            })
            .unwrap_or_default();
        // An out-of-line C++ constructor definition (`DBImpl::DBImpl`) is a method, not an
        // unqualified function; call sites name the class type, not the constructor symbol.
        if c_family
            && kind == SymKind::Fn
            && !owner.is_empty()
            && def.name.as_str() == owner.rsplit("::").next().unwrap_or(owner.as_str())
        {
            kind = SymKind::Method;
        }
        // Signature and attributes of a function that a Rust macro declares.
        #[cfg(feature = "lang-rust")]
        let declared = generated
            .get(&node.id())
            .map(|function| (function.signature.as_str(), function.attributes.as_str()));
        #[cfg(not(feature = "lang-rust"))]
        let declared: Option<(&str, &str)> = None;
        let decorations = match declared {
            Some((_, attributes)) => attributes.to_owned(),
            None => decorations(node, source),
        };
        let node_text = declared.map_or_else(|| text(node), |(signature, _)| signature);
        let inherited = parent.map_or(0, |p| symbols[p].flags & facts::FLAG_TEST);
        #[cfg(any(feature = "lang-typescript", feature = "lang-javascript"))]
        let declaration = super::lang::typescript::pattern_declarator(node).unwrap_or(node);
        #[cfg(not(any(feature = "lang-typescript", feature = "lang-javascript")))]
        let declaration = node;
        let definition = Definition {
            node_kind: node.kind(),
            kind,
            name: &def.name,
            text: node_text,
            decorations: &decorations,
            test_declaration: def.test_declaration,
            inherited,
            parent: parent.map(|p| (symbols[p].kind(), symbols[p].exported)),
            in_trait_impl: enclosing_impl.is_some_and(|(_, _, trait_name)| trait_name.is_some()),
            export_wrapper: declaration
                .parent()
                .into_iter()
                .chain(declaration.parent().and_then(|parent| parent.parent()))
                // `export declare const api: Api` has one wrapper more.
                .map(|ancestor| match ancestor.kind() {
                    "ambient_declaration" => ancestor.parent().unwrap_or(ancestor),
                    _ => ancestor,
                })
                .any(|ancestor| ancestor.kind() == "export_statement"),
        };
        let exported = (hooks.exported)(&definition);
        #[cfg(feature = "lang-python")]
        let python_stub =
            kind == SymKind::Method && super::lang::python::is_abstract_stub(node, source);
        #[cfg(not(feature = "lang-python"))]
        let python_stub = false;
        #[cfg(feature = "lang-rust")]
        let rust_cfg_flags = if path.ends_with(".rs") {
            super::lang::rust::platform_cfg_flags(node, source)
        } else {
            0
        };
        #[cfg(not(feature = "lang-rust"))]
        let rust_cfg_flags = 0;
        let flags = (hooks.flags)(&definition, &context)
            | inherited
            | rust_cfg_flags
            | if python_stub {
                facts::FLAG_PYTHON_ABSTRACT_STUB
            } else {
                0
            };
        #[cfg(any(feature = "lang-typescript", feature = "lang-javascript"))]
        let member = super::lang::typescript::is_member_node(node.kind());
        #[cfg(not(any(feature = "lang-typescript", feature = "lang-javascript")))]
        let member = false;
        let prefix = if member {
            ""
        } else {
            (hooks.signature_prefix)(kind, node_text)
        };
        let written = match declared {
            Some((signature, _)) => format!("{prefix}{signature}"),
            None => {
                #[cfg(any(feature = "lang-typescript", feature = "lang-javascript"))]
                let header = is_javascript_path(path)
                    .then(|| script_signature(node, source, kind))
                    .flatten();
                #[cfg(not(any(feature = "lang-typescript", feature = "lang-javascript")))]
                let header = None;
                #[cfg(any(feature = "lang-elixir", feature = "lang-erlang"))]
                let header = header.or_else(|| {
                    let elixir = path.ends_with(".ex") || path.ends_with(".exs");
                    (elixir || node.kind() == "fun_decl").then(|| clause_head(node_text, elixir))
                });
                #[cfg(feature = "lang-lua")]
                let header = header.or_else(|| {
                    let head = super::lang::lua::head_end(node)?;
                    let text = String::from_utf8_lossy(&source[node.start_byte()..head]);
                    Some(tidy_brackets(&facts::normalize_space(&text)))
                });
                let header = header.unwrap_or_else(|| signature(node, source, kind, path));
                format!("{prefix}{header}")
            }
        };
        #[cfg(any(feature = "lang-typescript", feature = "lang-javascript"))]
        let written = if is_javascript_path(path) {
            super::lang::typescript::compact(written, &def.name, 160)
        } else {
            written
        };
        #[cfg(any(feature = "lang-java", feature = "lang-csharp"))]
        let typed = path.ends_with(".java") || path.ends_with(".cs");
        #[cfg(not(any(feature = "lang-java", feature = "lang-csharp")))]
        let typed = false;
        let signature = if path.ends_with(".go") && matches!(kind, SymKind::Fn | SymKind::Method) {
            written
        } else {
            let written = if typed {
                #[cfg(any(feature = "lang-java", feature = "lang-csharp"))]
                {
                    compact_types(&written, &def.name, 160)
                }
                #[cfg(not(any(feature = "lang-java", feature = "lang-csharp")))]
                {
                    written
                }
            } else if path.ends_with(".py") || path.ends_with(".pyi") {
                compact_python_parameters(&written, &def.name, 160)
            } else if [".ex", ".exs", ".erl", ".hrl"]
                .iter()
                .any(|ending| path.ends_with(ending))
            {
                let elixir = path.ends_with(".ex") || path.ends_with(".exs");
                compact_patterns(&written, &def.name, 160, elixir)
            } else {
                if path.ends_with(".rb") {
                    compact_ruby_parameters(&written, &def.name, 160)
                } else {
                    compact_parameters(&written, &def.name, 160)
                }
            };
            facts::clip(&written, 160)
        };
        if capture_identities {
            identities.push(
                def.last_clause
                    .is_none()
                    .then(|| signature_identity(node, source))
                    .flatten(),
            );
        }
        symbols.push(Symbol {
            kind: Some(kind),
            name: def.name,
            parent: parent.and_then(|p| u32::try_from(p).ok()),
            owner: owner.into(),
            line: if def.name_line > 0 {
                def.name_line
            } else {
                row(node)
            },
            end_line: last_line(def.last_clause.unwrap_or(node), source),
            signature: signature.into(),
            doc: match declared {
                Some(_) => String::new().into(),
                None => doc_comment(node, source, path.ends_with(".py")).into(),
            },
            terms: String::new().into(),
            exported,
            flags,
        });
        if let (Some(identity), Ok(index)) = (def.source_identity.as_ref(), u32::try_from(index)) {
            source_identities.push(SourceIdentity {
                kind: SourceIdentityKind::Symbol,
                index,
                identity: identity.clone(),
            });
        }
        #[cfg(feature = "lang-typescript")]
        if super::lang::typescript::is_typescript_path(path)
            && kind == SymKind::Fn
            && parent.is_none()
            && exported
            && matches!(node.kind(), "function_declaration" | "function_signature")
            && let Some(identity) = typescript_callable_identity(node, source)
            && let Ok(index) = u32::try_from(index)
        {
            source_identities.push(SourceIdentity {
                kind: SourceIdentityKind::Symbol,
                index,
                identity,
            });
        }
        #[cfg(feature = "lang-typescript")]
        if kind == SymKind::Iface
            && super::lang::typescript::is_typescript_path(path)
            && let Some(namespace) = super::lang::typescript::interface_namespace_path(node, source)
        {
            let repeated = repeated_interfaces
                .get(&(namespace.clone(), def.name.as_str()))
                .is_some_and(|&count| count > 1);
            let top_level = parent.is_none() && namespace.is_empty();
            if (top_level || exported || repeated)
                && let Some(identity) = signature_identity(node, source)
                && let Ok(index) = u32::try_from(index)
            {
                source_identities.push(SourceIdentity {
                    kind: SourceIdentityKind::InterfaceHeader,
                    index,
                    identity,
                });
                if let Some(identity) =
                    super::lang::typescript::interface_member_identity(node, source)
                {
                    source_identities.push(SourceIdentity {
                        kind: SourceIdentityKind::InterfaceMembers,
                        index,
                        identity,
                    });
                }
            }
        }
    }
    let scope_of = |position: usize| -> Option<u32> {
        let after = ranges.partition_point(|&(start, _)| start <= position);
        let mut candidate = after.checked_sub(1)?;
        loop {
            if ranges[candidate].0 <= position && position < ranges[candidate].1 {
                return u32::try_from(candidate).ok();
            }
            candidate = symbols[candidate].parent? as usize;
        }
    };
    // A builtin name the file defines as a function names that definition: a Python module
    // shadowing `open`, Julia `Base.length(q::Queue)` extending `length` for its type.
    let elixir = path.ends_with(".ex") || path.ends_with(".exs");
    // `String()` of C# calls a method of the class, `String` stays the type of the platform;
    // `fatalError(text, at: 1)` of Swift can be a method of the class as well.
    let own_methods: crate::domain::hash::FastSet<&str> = symbols
        .iter()
        .filter(|symbol| {
            [".cs", ".swift"]
                .iter()
                .any(|ending| path.ends_with(ending))
                && symbol.kind == Some(SymKind::Method)
        })
        .map(|symbol| symbol.name.as_ref())
        .collect();
    let local_functions: crate::domain::hash::FastSet<(&str, bool)> = symbols
        .iter()
        .filter(|symbol| {
            // Functions, and functions of a module (Julia and OCaml module blocks, Elixir
            // `defmodule` with `defp derive`); methods of a class never shadow a builtin call
            // (`len(x)` next to `def len(self)`).
            symbol.kind == Some(SymKind::Fn)
                // `struct Error {}` of a Swift validator, `Error(names)` creates it.
                || (path.ends_with(".swift") && symbol.kind().is_type())
                || (path.ends_with(".rs") && symbol.kind == Some(SymKind::Macro))
                || (symbol.kind == Some(SymKind::Method)
                    && symbol.parent.is_some_and(|parent| {
                        let parent_kind = symbols[parent as usize].kind;
                        (parent_kind == Some(SymKind::Mod) && !path.ends_with(".rs"))
                            || (elixir && parent_kind == Some(SymKind::Class))
                    }))
        })
        .map(|symbol| {
            (
                symbol.name.as_ref(),
                path.ends_with(".rs") && symbol.kind == Some(SymKind::Macro),
            )
        })
        .collect();
    // `use crate::Result` and `type Result<T> = ..` rebind a prelude type for the file.
    #[cfg(feature = "lang-rust")]
    let rebound_types: crate::domain::hash::FastSet<String> = if path.ends_with(".rs") {
        let declared = symbols
            .iter()
            .filter(|symbol| symbol.kind.is_some_and(SymKind::is_type) && symbol.owner.is_empty())
            .map(|symbol| symbol.name.to_string());
        imports
            .values()
            .filter_map(|raw| raw.tree)
            .flat_map(|tree| super::lang::rust::rebound_builtins(text(tree)))
            .map(str::to_owned)
            .chain(declared)
            .collect()
    } else {
        crate::domain::hash::FastSet::default()
    };
    let mut facts_imports: Vec<Import> = imports
        .into_values()
        .flat_map(|raw| match (raw.tree, raw.path) {
            (Some(tree), _) => match hooks.expand_import {
                ImportExpansion::Text(expand) => expand(text(tree), raw.line, raw.reexport),
                #[cfg(any(feature = "lang-typescript", feature = "lang-javascript"))]
                ImportExpansion::Tree(expand) => expand(tree, source, raw.line, raw.reexport),
            },
            (None, Some(path)) => vec![Import {
                spec: path.into(),
                alias: raw.alias.map(Name::from),
                names: raw.names.iter().map(Name::from).collect(),
                line: raw.line,
                reexport: raw.reexport,
                type_only: false,
            }],
            (None, None) => Vec::new(),
        })
        .collect();
    #[cfg(any(feature = "lang-typescript", feature = "lang-javascript"))]
    let mut locals = locals;
    #[cfg(any(feature = "lang-typescript", feature = "lang-javascript"))]
    let mut loaded: Vec<usize> = Vec::new();
    #[cfg(any(feature = "lang-typescript", feature = "lang-javascript"))]
    if !dynamic_names.is_empty() {
        loaded = super::lang::typescript::bind_dynamic_names(
            &dynamic_names,
            &mut facts_imports,
            &symbols,
        );
        let free = |position: usize| loaded.binary_search(&position).is_err();
        locals.retain(|local| free(local.node.start_byte()));
        bindings.retain(|_, raw| free(raw.position));
    }
    #[cfg(any(feature = "lang-typescript", feature = "lang-javascript"))]
    let parts: Vec<super::js_parts::Part> = if super::bindings::javascript(path) {
        let mut parts = Vec::new();
        for local in &locals {
            let Some(part) = super::js_parts::part(path, local.node, source) else {
                continue;
            };
            if let Some(type_name) = part.type_name(path) {
                bindings.insert(
                    local.node.id(),
                    RawBinding {
                        name: Some(part.name.as_str().into()),
                        type_name: Some(type_name.into()),
                        declared: true,
                        position: part.position,
                        line: row(local.node),
                        visibility: part.visible.clone(),
                        ..RawBinding::default()
                    },
                );
            }
            parts.push(part);
        }
        parts
    } else {
        Vec::new()
    };
    sort_imports(&mut facts_imports);
    #[cfg(any(feature = "lang-typescript", feature = "lang-javascript"))]
    let module_values = refs.values().any(|raw| raw.named).then(|| {
        let owners = super::lang::typescript::member_owners(&facts_imports, &symbols);
        let known = super::lang::typescript::module_values(&owners, &symbols);
        (owners, known)
    });
    #[cfg(any(feature = "lang-typescript", feature = "lang-javascript"))]
    let own_names = if super::bindings::javascript(path) {
        super::lang::typescript::own_names(&facts_imports, &symbols)
    } else {
        Default::default()
    };
    let mut facts_refs: Vec<AssembledRef> = refs
        .into_iter()
        .filter(|(name_node, _)| !def_name_nodes.contains(name_node))
        .filter_map(|(node_id, mut raw)| {
            let kind = raw.kind?;
            #[cfg(any(feature = "lang-typescript", feature = "lang-javascript"))]
            if raw.named
                && !module_values.as_ref().is_some_and(|(owners, known)| {
                    match raw.qualifier.as_deref() {
                        Some(head) => owners.contains(head),
                        None => known.contains(raw.name.as_str()),
                    }
                })
            {
                return None;
            }
            let builtin = raw.qualifier.is_none() && (hooks.builtin)(&raw.name);
            // `char('+')`: a type of the language is never called.
            #[cfg(feature = "lang-rust")]
            let builtin = builtin
                && !(kind == RefKind::Call
                    && path.ends_with(".rs")
                    && super::fast::rust::is_primitive(&raw.name));
            #[cfg(any(feature = "lang-typescript", feature = "lang-javascript"))]
            let builtin = builtin && !own_names.contains(raw.name.as_str());
            let local_function = local_functions.contains(&(
                raw.name.as_str(),
                path.ends_with(".rs") && raw.source_identity.as_deref() == Some("rust:macro"),
            ));
            let julia_builtin =
                path.ends_with(".jl") && builtin && !local_function && kind == RefKind::Call;
            #[cfg(feature = "lang-rust")]
            let rebound = matches!(kind, RefKind::Type | RefKind::Value)
                && rebound_types.contains(raw.name.as_str());
            #[cfg(not(feature = "lang-rust"))]
            let rebound = false;
            let own_method = kind == RefKind::Call && own_methods.contains(raw.name.as_str());
            if builtin && !local_function && !julia_builtin && !rebound && !own_method {
                return None;
            }
            let arguments = if julia_builtin {
                std::mem::take(&mut raw.julia_arguments)
            } else {
                Vec::new()
            };
            let mut scope = scope_of(raw.position);
            if path.ends_with(".py")
                && kind == RefKind::Value
                && let Some(current) = scope
                && scope_index
                    .contexts
                    .get(&node_id)
                    .and_then(|context| context.parent)
                    .is_some_and(|parent| parent.kind() == "list")
            {
                let decorator = defs[current as usize]
                    .node
                    .is_some_and(|node| raw.position < node.start_byte());
                let default = scope_index.python_list_is_default_value(node_id, raw.position);
                if decorator || default {
                    scope = symbols[current as usize].parent;
                }
            }
            Some(AssembledRef {
                reference: Ref {
                    kind,
                    name: raw.name,
                    qualifier: raw.qualifier,
                    scope,
                    line: raw.line,
                    byte: u32::try_from(raw.position).unwrap_or(facts::NO_BYTE),
                    arity: raw.arity,
                },
                identity: raw.source_identity,
                julia_builtin,
                arguments,
                position: raw.position,
                node_id,
            })
        })
        .collect();
    if !python_list_locals.is_empty()
        || !python_list_lambdas.is_empty()
        || !python_list_globals.is_empty()
        || fields
            .values()
            .any(|field| field.conditional_callee.is_some())
    {
        let shadowed: HashSet<(Option<u32>, &str)> = python_list_locals
            .iter()
            .map(|(position, name)| (scope_of(*position), name.as_str()))
            .collect();
        let globals: HashSet<(Option<u32>, &str)> = python_list_globals
            .iter()
            .map(|(position, name)| (scope_of(*position), name.as_str()))
            .collect();
        let mut definitions: FastMap<(Option<u32>, &str), u32> = FastMap::default();
        let mut lambdas: FastMap<&str, Vec<(usize, usize)>> = FastMap::default();
        for (start, end, name) in &python_list_lambdas {
            lambdas
                .entry(name.as_str())
                .or_default()
                .push((*start, *end));
        }
        for spans in lambdas.values_mut() {
            spans.sort_unstable();
            let mut end = 0;
            for span in spans {
                end = end.max(span.1);
                span.1 = end;
            }
        }
        for symbol in &symbols {
            if symbol.kind == Some(SymKind::Fn) {
                definitions
                    .entry((symbol.parent, symbol.name.as_ref()))
                    .and_modify(|line| *line = (*line).min(symbol.line))
                    .or_insert(symbol.line);
            }
        }
        for field in fields.values_mut() {
            let Some(callee) = field.conditional_callee.take() else {
                continue;
            };
            if !field.type_name.is_empty() {
                continue;
            }
            let mut scope = scope_of(field.position);
            while let Some(local) = scope {
                if shadowed.contains(&(scope, callee.as_str()))
                    || definitions.contains_key(&(scope, callee.as_str()))
                {
                    break;
                }
                scope = symbols[local as usize].parent;
            }
            if scope.is_none() && !definitions.contains_key(&(None, callee.as_str())) {
                field.type_name = callee;
            }
        }
        facts_refs.retain_mut(|entry| {
            let reference = &entry.reference;
            if reference.kind != RefKind::Value || reference.qualifier.is_some() {
                return true;
            }
            let is_list = scope_index
                .contexts
                .get(&entry.node_id)
                .and_then(|context| context.parent)
                .is_some_and(|node| node.kind() == "list");
            if !is_list {
                return true;
            }
            if lambdas.get(reference.name.as_str()).is_some_and(|spans| {
                let after = spans.partition_point(|span| span.0 <= entry.position);
                after > 0 && entry.position < spans[after - 1].1
            }) {
                return false;
            }
            let mut scope = reference.scope;
            loop {
                if shadowed.contains(&(scope, reference.name.as_str())) {
                    return false;
                }
                if globals.contains(&(scope, reference.name.as_str())) {
                    entry.identity = Some("python-list-global".to_owned());
                    return true;
                }
                if definitions
                    .get(&(scope, reference.name.as_str()))
                    .is_some_and(|line| *line < reference.line)
                {
                    return true;
                }
                let Some(current) = scope else { return true };
                scope = symbols[current as usize].parent;
            }
        });
    }
    #[cfg(feature = "lang-go")]
    if let (reads, bracketed) = go_reads
        && !(go_locals.is_empty() && reads.is_empty())
    {
        let assembled = |reference: Ref| AssembledRef {
            position: reference.byte as usize,
            reference,
            identity: None,
            julia_builtin: false,
            arguments: Vec::new(),
            node_id: 0,
        };
        facts_refs.retain(|entry| {
            // Ascending and disjoint: the outermost expression holds every inner one.
            let after = bracketed.partition_point(|(range, _)| range.start <= entry.position);
            !after
                .checked_sub(1)
                .is_some_and(|index| bracketed[index].0.contains(&entry.position))
        });
        for (_, inner) in bracketed {
            for mut reference in inner {
                let known = reference.qualifier.is_none() && (hooks.builtin)(&reference.name);
                if known && !local_functions.contains(&(reference.name.as_str(), false)) {
                    continue;
                }
                reference.scope = scope_of(reference.byte as usize);
                facts_refs.push(assembled(reference));
            }
        }
        let shadows = super::lang::go::Shadows::new(&go_locals, scope_of);
        facts_refs.retain(|entry| {
            let reference = &entry.reference;
            !matches!(reference.kind, RefKind::Value | RefKind::Call)
                || reference.qualifier.is_some()
                || !shadows.hide(&reference.name, entry.position, reference.scope)
        });
        let taken = facts_refs.iter().map(|entry| entry.position).collect();
        let text = std::str::from_utf8(source).unwrap_or_default();
        if !text.is_empty() {
            let read =
                super::lang::go::read_refs(reads, text, &facts_imports, &shadows, &taken, scope_of);
            facts_refs.extend(read.into_iter().map(assembled));
        }
    }
    if !locals.is_empty() {
        let local_names: crate::domain::hash::FastSet<(Option<u32>, &str)> = locals
            .iter()
            .filter(|capture| capture.bounds.is_none())
            .map(|capture| (scope_of(capture.node.start_byte()), capture.name.as_str()))
            .collect();
        let mut anonymous: LocalSpanIndex<'_> = FastMap::default();
        let mut scoped_locals = HashSet::default();
        for capture in &locals {
            if let Some((start, end, scope)) = capture.bounds {
                anonymous
                    .entry(capture.name.as_str())
                    .or_default()
                    .push((start, end));
                scoped_locals.insert((scope, capture.name.as_str()));
            }
        }
        for spans in anonymous.values_mut() {
            spans.sort_unstable();
            let mut end = 0;
            for span in spans {
                end = end.max(span.1);
                span.1 = end;
            }
        }
        let mut definitions: LocalDefinitions<'_> = FastMap::default();
        let mut lexical_names = HashSet::default();
        if !anonymous.is_empty() {
            let mut counts = FastMap::default();
            for def in &defs {
                if def
                    .node
                    .is_some_and(|node| node.kind() == "function_declaration")
                {
                    *counts.entry(def.name.as_str()).or_insert(0usize) += 1;
                }
            }
            for (index, def) in defs.iter().enumerate() {
                let Some(node) = def
                    .node
                    .filter(|node| node.kind() == "function_declaration")
                else {
                    continue;
                };
                let Some(context) = scope_index.contexts.get(&node.id()) else {
                    continue;
                };
                let Some(block) = context
                    .parent
                    .filter(|node| matches!(node.kind(), "statement_block" | "program"))
                else {
                    continue;
                };
                if counts.get(def.name.as_str()).copied().unwrap_or(0) > 1 {
                    let mut owner = context
                        .frame
                        .filter(|&frame| scope_index.frames[frame].node.id() == block.id())
                        .and_then(|frame| scope_index.frames[frame].parent);
                    while let Some(frame) = owner {
                        let parent = scope_index.frames[frame].node;
                        if matches!(
                            parent.kind(),
                            "function_expression" | "arrow_function" | "generator_function"
                        ) {
                            lexical_names.insert(def.name.as_str());
                            break;
                        }
                        if matches!(parent.kind(), "function_declaration" | "method_definition") {
                            break;
                        }
                        owner = scope_index.frames[frame].parent;
                    }
                }
                let Ok(index) = u32::try_from(index) else {
                    continue;
                };
                definitions
                    .entry((block.id(), def.name.as_str()))
                    .and_modify(|entry| *entry = None)
                    .or_insert(Some(index));
            }
        }
        // A local shadows every unqualified use of its name (`count := rc.Len; count()`); in
        // Ruby only bare names, since `foo(1)` calls the method even when a local `foo` exists.
        let ruby = path.ends_with(".rb");
        #[cfg(any(feature = "lang-typescript", feature = "lang-javascript"))]
        let calls = {
            let bound = |name, position, symbol| super::js_parts::Bound {
                name,
                position,
                symbol,
            };
            let names = locals.iter();
            let names = names.map(|l| bound(l.name.as_str(), l.node.start_byte(), false));
            let symbols = defs.iter().filter_map(|def| {
                let start = def.node?.start_byte();
                Some(bound(def.name.as_str(), start, true))
            });
            let writes = bindings.values().filter(|raw| raw.reassignment);
            let writes =
                writes.filter_map(|raw| Some(bound(raw.name.as_deref()?, raw.position, false)));
            super::js_parts::Calls::new(&parts, names.chain(symbols).chain(writes))
        };
        facts_refs.retain_mut(|entry| {
            #[cfg(any(feature = "lang-typescript", feature = "lang-javascript"))]
            if let Some(identity) = calls.qualify(&mut entry.reference, entry.position) {
                entry.identity.get_or_insert(identity);
                return true;
            }
            let reference = &entry.reference;
            let shadowable = match reference.kind {
                RefKind::Value => true,
                RefKind::Call => !ruby || reference.arity == facts::NO_ARITY,
                _ => false,
            };
            if !shadowable || reference.qualifier.is_some() {
                return true;
            }
            if local_names.contains(&(reference.scope, reference.name.as_str())) {
                return false;
            }
            let shadowed = anonymous.get(reference.name.as_str()).is_some_and(|spans| {
                let after = spans.partition_point(|span| span.0 <= entry.position);
                after > 0 && entry.position < spans[after - 1].1
            });
            if !shadowed && !lexical_names.contains(reference.name.as_str()) {
                return true;
            }
            let mut ancestor = scope_index
                .contexts
                .get(&entry.node_id)
                .and_then(|context| context.frame);
            while let Some(frame) = ancestor {
                let node = scope_index.frames[frame].node;
                if let Some(definition) = definitions.get(&(node.id(), reference.name.as_str())) {
                    if let Some(index) = definition.filter(|_| {
                        entry.identity.is_none() || entry.identity.as_deref() == Some("js:new")
                    }) {
                        entry.identity = Some(format!("js-local:{index}"));
                        return true;
                    }
                    return false;
                }
                if scoped_locals.contains(&(node.id(), reference.name.as_str())) {
                    return false;
                }
                ancestor = scope_index.frames[frame].parent;
            }
            false
        });
    }
    for (impl_node, target, trait_name) in &impls {
        if let Some(trait_name) = trait_name {
            facts_refs.push(AssembledRef {
                reference: Ref {
                    kind: RefKind::Implement,
                    name: Name::new(trait_name),
                    qualifier: Some(match impl_node.child_by_field_name("type") {
                        Some(written)
                            if path.ends_with(".rs")
                                && (target.is_empty() || written.kind() == "reference_type") =>
                        {
                            Name::from(impl_target(written.utf8_text(source).unwrap_or_default()))
                        }
                        _ => Name::new(target),
                    }),
                    scope: None,
                    line: row(*impl_node),
                    byte: u32::try_from(impl_node.start_byte()).unwrap_or(facts::NO_BYTE),
                    arity: facts::NO_ARITY,
                },
                identity: None,
                julia_builtin: false,
                arguments: Vec::new(),
                position: impl_node.start_byte(),
                node_id: impl_node.id(),
            });
        }
    }
    // Lua can shadow or restore a name repeatedly within a single function.
    // Keep every use until its binding is known. The scope walk consumes byte order.
    #[cfg(feature = "lang-lua")]
    let lua = std::ptr::eq(hooks, &super::lang::lua::PACK.hooks);
    #[cfg(not(feature = "lang-lua"))]
    let lua = false;
    if lua {
        facts_refs.sort_unstable_by_key(|entry| (entry.position, entry.reference.kind));
    } else {
        facts_refs.sort_by(|a, b| {
            (
                a.reference.line,
                &a.reference.name,
                a.reference.kind,
                &a.reference.qualifier,
                a.reference.scope,
                a.position,
            )
                .cmp(&(
                    b.reference.line,
                    &b.reference.name,
                    b.reference.kind,
                    &b.reference.qualifier,
                    b.reference.scope,
                    b.position,
                ))
        });
    }
    let mut refs = Vec::with_capacity(facts_refs.len());
    let mut julia_builtin_calls = Vec::new();
    let mut julia_call_arguments = Vec::new();
    for (index, entry) in facts_refs.into_iter().enumerate() {
        if let Ok(reference_index) = u32::try_from(index) {
            if entry.julia_builtin {
                julia_builtin_calls.push(reference_index);
            }
            for (position, binding) in entry.arguments {
                julia_call_arguments.push(JuliaCallArgument {
                    reference: reference_index,
                    position,
                    binding,
                });
            }
            if let Some(identity) = entry.identity {
                source_identities.push(SourceIdentity {
                    kind: SourceIdentityKind::Reference,
                    index: reference_index,
                    identity,
                });
            }
        }
        refs.push(entry.reference);
    }
    #[cfg(feature = "lang-typescript")]
    if repeated_interfaces.values().any(|&count| count > 1) {
        let nodes: Vec<_> = defs.iter().map(|def| def.node).collect();
        let groups =
            super::lang::typescript::interface_groups(&symbols, &source_identities, &nodes, source);
        source_identities.extend(groups);
    }
    source_identities.sort_unstable_by_key(|identity| (identity.kind, identity.index));
    let source_identities =
        (!source_identities.is_empty()).then(|| source_identities.into_boxed_slice());
    // A reassignment counts only beside a declaration of the same name in its scope; one of an
    // outer variable (`root = mkdtemp()` in a callback) must not become a local declaration.
    if bindings.values().any(|raw| raw.reassignment) {
        let declared_locals: HashSet<(Option<u32>, &str)> = bindings
            .values()
            .filter(|raw| !raw.reassignment)
            .filter_map(|raw| Some((scope_of(raw.position), raw.name.as_deref()?)))
            .collect();
        let outer: Vec<usize> = bindings
            .iter()
            .filter(|(_, raw)| {
                raw.reassignment
                    && !raw.name.as_deref().is_some_and(|name| {
                        declared_locals.contains(&(scope_of(raw.position), name))
                    })
            })
            .map(|(&key, _)| key)
            .collect();
        drop(declared_locals);
        for key in outer {
            bindings.remove(&key);
        }
        #[cfg(feature = "lang-typescript")]
        if super::lang::typescript::is_typescript_path(path) {
            let fixed: HashSet<(Option<u32>, Name)> = bindings
                .values()
                .filter(|raw| !raw.reassignment && !raw.call)
                .filter(|raw| {
                    raw.type_name
                        .as_deref()
                        .is_some_and(super::lang::typescript::fixes_type)
                })
                .filter_map(|raw| Some((scope_of(raw.position), raw.name?)))
                .collect();
            bindings.retain(|_, raw| {
                !raw.reassignment
                    || !raw
                        .name
                        .is_some_and(|name| fixed.contains(&(scope_of(raw.position), name)))
            });
        }
    }
    let unknown_writes: HashSet<_> = if path.ends_with(".py") || super::bindings::javascript(path) {
        let typed: HashSet<_> = bindings
            .values()
            .filter_map(|raw| {
                raw.type_name.as_ref().filter(|name| !name.is_empty())?;
                Some((scope_of(raw.position), raw.name.as_deref()?))
            })
            .collect();
        bindings
            .iter()
            .filter_map(|(&key, raw)| {
                (raw.type_name.is_none()
                    && typed.contains(&(scope_of(raw.position), raw.name.as_deref()?)))
                .then_some(key)
            })
            .collect()
    } else {
        HashSet::default()
    };
    let mut facts_bindings: Vec<Binding> = bindings
        .into_iter()
        .filter_map(|(key, raw)| {
            let name = raw.name?;
            let type_name = match raw.type_name.filter(|name| !name.is_empty()) {
                Some(type_name) => type_name,
                None if path.ends_with(".rs") || unknown_writes.contains(&key) => {
                    String::new().into()
                }
                None => return None,
            };
            Some(Binding {
                scope: scope_of(raw.position),
                name,
                type_name: if raw.call {
                    format!("{type_name}(){}", if raw.try_result { "?" } else { "" }).into()
                } else {
                    type_name
                },
                line: raw.line,
                visibility: raw.visibility,
                value_byte: u32::try_from(raw.position).unwrap_or(facts::NO_BYTE),
                declared: raw.declared,
            })
        })
        .collect();
    #[cfg(feature = "lang-go")]
    facts_bindings.extend(super::lang::go::bindings(go_locals, &refs, scope_of));
    #[cfg(any(feature = "lang-typescript", feature = "lang-javascript"))]
    let mut stated = super::js_types::read(path, source, None, &symbols, &scope_of);
    // A name of a loaded module is an import, no value to follow.
    #[cfg(any(feature = "lang-typescript", feature = "lang-javascript"))]
    stated.bindings.retain(|binding| {
        loaded
            .binary_search(&(binding.value_byte as usize))
            .is_err()
    });
    #[cfg(any(feature = "lang-typescript", feature = "lang-javascript"))]
    super::js_types::drop_known(&mut stated.bindings, &facts_bindings);
    #[cfg(any(feature = "lang-typescript", feature = "lang-javascript"))]
    facts_bindings.extend(stated.bindings);
    #[cfg(any(feature = "lang-typescript", feature = "lang-javascript"))]
    refs.extend(stated.refs);
    if !locals.is_empty() && super::bindings::javascript(path) {
        js_hiding_locals(
            &facts_imports,
            &mut facts_bindings,
            &refs,
            locals.iter().map(|local| {
                (
                    local.name.as_str(),
                    local.node.start_byte(),
                    row(local.node),
                    local.bounds,
                )
            }),
            &scope_of,
        );
    }
    for (position, type_name) in returns {
        if let Some(scope) = scope_of(position) {
            facts_bindings.push(Binding {
                scope: Some(scope),
                name: String::new().into(),
                type_name: type_name.into(),
                line: symbols[scope as usize].line,
                visibility: None,
                value_byte: facts::NO_BYTE,
                declared: true,
            });
        }
    }
    facts_bindings.sort_by(|a, b| {
        (
            a.line,
            &a.name,
            &a.type_name,
            a.scope,
            a.visibility.as_ref().map(|range| (range.start, range.end)),
            a.value_byte,
            a.declared,
        )
            .cmp(&(
                b.line,
                &b.name,
                &b.type_name,
                b.scope,
                b.visibility.as_ref().map(|range| (range.start, range.end)),
                b.value_byte,
                b.declared,
            ))
    });
    facts_bindings.dedup();
    let mut grouped: Vec<Fields> = Vec::new();
    let mut raw_fields: Vec<RawField> = fields.into_values().collect();
    #[cfg(any(feature = "lang-typescript", feature = "lang-javascript"))]
    raw_fields.extend(
        stated
            .fields
            .into_iter()
            .map(|(position, name, type_name)| RawField {
                name: Some(FieldName::Text(name)),
                type_name,
                position,
                conditional_callee: None,
            }),
    );
    raw_fields.sort_by_key(|field| field.position);
    for field in raw_fields {
        let (Some(name), Some(mut owner)) = (field.name, scope_of(field.position)) else {
            continue;
        };
        // `self.x = ...` inside a method belongs to the enclosing type.
        while !symbols[owner as usize].kind().is_type() {
            match symbols[owner as usize].parent {
                Some(parent) => owner = parent,
                None => break,
            }
        }
        if !symbols[owner as usize].kind().is_type() {
            #[cfg(any(feature = "lang-typescript", feature = "lang-javascript"))]
            let constructor = super::js_types::is_javascript(path)
                .then(|| super::js_types::constructor(&symbols, owner))
                .flatten();
            #[cfg(not(any(feature = "lang-typescript", feature = "lang-javascript")))]
            let constructor: Option<u32> = None;
            let Some(constructor) = constructor else {
                continue;
            };
            owner = constructor;
        }
        match grouped.iter_mut().find(|group| group.owner == owner) {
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
    let mut variant_fields: Vec<VariantField> = Vec::new();
    for variant in variants.into_values() {
        let (Some(name), Some(index), Some(mut owner)) =
            (variant.variant, variant.index, scope_of(variant.position))
        else {
            continue;
        };
        while symbols[owner as usize].kind() != SymKind::Enum {
            let Some(parent) = symbols[owner as usize].parent else {
                break;
            };
            owner = parent;
        }
        if symbols[owner as usize].kind() != SymKind::Enum {
            continue;
        }
        variant_fields.push(VariantField {
            owner,
            variant: name,
            index,
            type_name: variant.type_name,
        });
    }
    variant_fields.sort_unstable_by(|a, b| {
        (a.owner, &a.variant, a.index).cmp(&(b.owner, &b.variant, b.index))
    });
    let mut facts_envs = Vec::with_capacity(envs.len());
    for RawEnv {
        name,
        node,
        line,
        read,
        write,
        setup,
        ..
    } in envs.into_values()
    {
        if name.is_empty() {
            continue;
        }
        let scope = scope_of(node.start_byte());
        if read && write {
            facts_envs.push(EnvRead {
                name: name.clone(),
                scope,
                line,
                access: EnvAccess::Read,
            });
        }
        facts_envs.push(EnvRead {
            name,
            scope,
            line,
            access: if setup {
                EnvAccess::SetupWrite
            } else if write {
                EnvAccess::Write
            } else {
                EnvAccess::Read
            },
        });
    }
    facts_envs.sort_by(|a, b| {
        (a.line, &a.name, a.scope, a.access).cmp(&(b.line, &b.name, b.scope, b.access))
    });
    let spans = if ranges.len() == symbols.len() {
        ranges
    } else {
        Spans::new()
    };
    mark_local_exports(&facts_imports, &mut symbols);
    let parsed = Parsed {
        facts: Facts {
            package,
            symbols,
            imports: facts_imports,
            refs,
            julia_builtin_calls,
            julia_call_arguments,
            source_identities,
            bindings: facts_bindings,
            envs: facts_envs,
            fields: grouped,
            variant_fields,
            ..Facts::default()
        },
        spans,
        identities,
        incomplete: false,
    };
    #[cfg(any(feature = "lang-typescript", feature = "lang-javascript"))]
    let parsed = {
        let mut parsed = parsed;
        stated.handed.finish(&mut parsed.facts);
        parsed
    };
    parsed
}

pub(super) fn mark_local_exports(imports: &[Import], symbols: &mut [Symbol]) {
    // `export { local }` exports a declaration as firmly as `export class local`.
    for import in imports
        .iter()
        .filter(|import| import.spec.is_empty() && import.reexport)
    {
        for name in &import.names {
            for index in 0..symbols.len() {
                if symbols[index].parent.is_some() || *symbols[index].name != **name {
                    continue;
                }
                symbols[index].exported = true;
                // A function's local declarations are not members of its public API.
                if symbols[index].kind().is_callable() {
                    continue;
                }
                for member in symbols.iter_mut() {
                    if member.parent == Some(index as u32)
                        && !member.name.starts_with('#')
                        && !member.signature.starts_with("private")
                        && !member.signature.starts_with("protected")
                    {
                        member.exported = true;
                    }
                }
            }
        }
    }
}

fn is_primary(name: &str) -> bool {
    name.starts_with("definition.")
        || name.starts_with("reference.")
        || matches!(
            name,
            "impl"
                | "import"
                | "binding"
                | "return"
                | "return.construct"
                | "return.call"
                | "field"
                | "variant"
                | "env"
                | "package"
                | "literal"
                | "macro.tokens"
                | "entry"
        )
}

/// Unwraps a C-family declarator chain captured as `@name` or `@binding.name`: the grammars
/// wrap every `*`, `&`, `(...)` and function suffix in its own node, so a query cannot
/// enumerate arbitrary pointer depth (`char **f()`, `int *&x`). Returns the bound name node,
/// the `Type::` qualifier node of a qualified declarator, whether a `function_declarator` was
/// crossed, and whether the capture was a declarator wrapper at all.
/// Full owner chain of a nested qualified definition (`SkipList<K, C>::Iterator::Valid`):
/// walks the `qualified_identifier` parents of the captured name and joins their scopes.
fn qualified_owner(node: Node, source: &[u8]) -> Option<String> {
    let mut scopes: Vec<&str> = Vec::new();
    let mut current = node;
    while let Some(parent) = current.parent() {
        if parent.kind() != "qualified_identifier" {
            break;
        }
        let name = parent.child_by_field_name("name")?;
        if name.id() != current.id() {
            break;
        }
        // `::ns::load()` starts at the root.
        let Some(scope) = parent.child_by_field_name("scope") else {
            break;
        };
        let text = scope.utf8_text(source).ok()?.trim();
        if text.is_empty() {
            break;
        }
        scopes.push(text);
        current = parent;
    }
    if scopes.is_empty() {
        return None;
    }
    scopes.reverse();
    Some(scopes.join("::"))
}

/// What a declarator gives a name to.
struct Declared<'t> {
    name: Node<'t>,
    owner: Option<Node<'t>>,
    /// The name is a function, not a value whose type holds one: `int (*run)(int)` is a pointer.
    function: bool,
    /// The type of the name holds a function: a pointer to one or a block.
    calls: bool,
    /// `Row::count` names a member of a class.
    scoped: bool,
}

/// Follows a declarator of C, C++ and Objective-C to its name. The layer next to the name tells
/// what the name is. Every other node names itself. `None`: nothing with a name of its own.
fn declared_name(captured: Node) -> Option<Declared> {
    // The declarator stands behind calling conventions and comments.
    fn inner(node: Node) -> Option<Node> {
        let mut walker = node.walk();
        node.named_children(&mut walker)
            .filter(|child| child.kind() != "comment")
            .last()
    }
    let mut node = captured;
    let (mut owner, mut scoped) = (None, false);
    let (mut calls, mut function, mut value) = (false, false, false);
    loop {
        node = match node.kind() {
            "pointer_declarator" | "array_declarator" => {
                (function, value) = (false, true);
                node.child_by_field_name("declarator")?
            }
            "block_pointer_declarator" => {
                (function, value, calls) = (false, true, true);
                node.child_by_field_name("declarator")?
            }
            "reference_declarator" => {
                (function, value) = (false, true);
                inner(node)?
            }
            "function_declarator" => {
                (function, value, calls) = (true, true, true);
                node.child_by_field_name("declarator")?
            }
            "init_declarator" => node.child_by_field_name("declarator")?,
            "attributed_declarator" => node.named_child(0)?,
            // `ROW (a);` calls a macro as often as it declares.
            "parenthesized_declarator" if !value => return None,
            "parenthesized_declarator" => inner(node)?,
            "qualified_identifier" => {
                scoped = true;
                owner = node.child_by_field_name("scope").or(owner);
                node.child_by_field_name("name")?
            }
            _ => break,
        };
    }
    Some(Declared {
        name: node,
        owner,
        function,
        calls: calls && !function,
        scoped,
    })
}

/// The kind of what a declaration of C, C++ and Objective-C defines, `None` for a local variable
/// and for what defines nothing here.
fn declared_kind(node: Node, declared: &Declared, source: &[u8]) -> Option<&'static str> {
    let name = declared.name.kind();
    if declared.function {
        let named = matches!(
            name,
            "identifier" | "field_identifier" | "operator_name" | "destructor_name"
        ) || name == "template_function" && node.kind() != "field_declaration";
        return match node.kind() {
            "function_definition" | "declaration" if named => Some("function"),
            "field_declaration" if named => Some("method"),
            "type_definition" if name == "type_identifier" => Some("type"),
            _ => None,
        };
    }
    match node.kind() {
        "type_definition" if name == "type_identifier" => Some("type"),
        "field_declaration" if name == "field_identifier" => {
            let mut walker = node.walk();
            let words: Vec<&str> = node
                .named_children(&mut walker)
                .filter(|child| {
                    matches!(child.kind(), "storage_class_specifier" | "type_qualifier")
                })
                .filter_map(|child| child.utf8_text(source).ok())
                .collect();
            if !words.contains(&"static") {
                return None;
            }
            let constant = words.iter().any(|word| word.starts_with("const"));
            Some(if constant { "constant" } else { "variable" })
        }
        // `int Row::count = 0;` repeats a member.
        "declaration" if name == "identifier" && !declared.scoped => {
            let mut around = node.parent();
            while let Some(parent) = around {
                if matches!(
                    parent.kind(),
                    "compound_statement" | "function_definition" | "for_statement"
                ) {
                    return None;
                }
                around = parent.parent();
            }
            Some("variable")
        }
        _ => None,
    }
}

fn normalize_captured_name(path: &str, node: Node, name: &str) -> Option<Name> {
    #[cfg(feature = "lang-typescript")]
    if super::lang::typescript::is_typescript_path(path) && node.kind() == "property_identifier" {
        return super::lang::typescript::normalize_identifier_name(name).map(Name::from);
    }
    let _ = (path, node);
    Some(Name::new(name))
}

fn def_kind(kind: &str) -> Option<SymKind> {
    Some(match kind {
        "function" => SymKind::Fn,
        "method" => SymKind::Method,
        "option" => SymKind::Option,
        "class" => SymKind::Class,
        "struct" => SymKind::Struct,
        "interface" => SymKind::Iface,
        "trait" => SymKind::Trait,
        "enum" => SymKind::Enum,
        "type" => SymKind::Alias,
        "constant" => SymKind::Const,
        "variable" => SymKind::Var,
        "macro" => SymKind::Macro,
        "module" => SymKind::Mod,
        _ => return None,
    })
}

fn ref_kind(kind: &str) -> Option<RefKind> {
    Some(match kind {
        "call" => RefKind::Call,
        "type" => RefKind::Type,
        "path" => RefKind::Path,
        "inherit" | "class" => RefKind::Inherit,
        "implementation" | "implement" => RefKind::Implement,
        "value" => RefKind::Value,
        _ => return None,
    })
}

/// Stronger reference kinds win when several patterns capture the same name.
fn priority(kind: Option<RefKind>) -> u8 {
    match kind {
        Some(RefKind::Inherit | RefKind::Implement) => 3,
        Some(RefKind::Call) => 2,
        Some(RefKind::Value) => 0,
        Some(_) => 1,
        None => 0,
    }
}

/// Argument count of a call node: its `arguments` field, else an argument list child (Kotlin
/// `value_arguments`); a trailing lambda counts as an argument.
/// Elixir `@spec`, `@type`, `@callback` attributes: their call syntax names types and the
/// specified function, not calls.
fn in_type_specification(name: Node, source: &[u8]) -> bool {
    let mut current = name;
    for _ in 0..8 {
        let Some(parent) = current.parent() else {
            return false;
        };
        if parent.kind() == "unary_operator" {
            return parent
                .child_by_field_name("operator")
                .is_some_and(|op| op.kind() == "@")
                && parent
                    .child_by_field_name("operand")
                    .and_then(|operand| operand.child_by_field_name("target"))
                    .and_then(|target| target.utf8_text(source).ok())
                    .is_some_and(|attribute| {
                        matches!(
                            attribute,
                            "spec" | "type" | "typep" | "opaque" | "callback" | "macrocallback"
                        )
                    });
        }
        current = parent;
    }
    false
}

/// Common Lisp slot specification `(rows :initarg :rows :accessor rows)`: the list head names a
/// slot, not a called function.
fn is_slot_specification(name: Node, source: &[u8]) -> bool {
    name.next_named_sibling()
        .filter(|next| next.kind() == "kwd_lit")
        .and_then(|next| next.utf8_text(source).ok())
        .is_some_and(|keyword| {
            matches!(
                keyword.to_ascii_lowercase().as_str(),
                ":initarg"
                    | ":initform"
                    | ":accessor"
                    | ":reader"
                    | ":writer"
                    | ":allocation"
                    | ":documentation"
            )
        })
}

/// Consecutive sibling clauses of one function with the same name and parameter count (Elixir
/// `def`/`defp` calls, Erlang `fun_decl`s) become one definition spanning all clauses.
fn merge_clauses(defs: Vec<RawDef<'_>>) -> Vec<RawDef<'_>> {
    let mut merged: Vec<RawDef> = Vec::with_capacity(defs.len());
    for def in defs {
        if let (Some(previous), Some(node)) = (merged.last_mut(), def.node)
            && matches!(node.kind(), "call" | "fun_decl")
            // R `setGeneric("size", ..)` and `setMethod("size", ..)` are two definitions.
            && node.child_by_field_name("function").is_none()
            && previous.name == def.name
            && previous.kind == def.kind
            && previous.last_clause.or(previous.node).and_then(next_clause) == Some(node)
            && previous.node.and_then(clause_parameters) == clause_parameters(node)
        {
            previous.last_clause = Some(node);
            continue;
        }
        merged.push(def);
    }
    merged
}

/// What follows a clause, comments aside.
fn next_clause(node: Node<'_>) -> Option<Node<'_>> {
    let mut next = node.next_named_sibling();
    while let Some(comment) = next.filter(|node| node.kind() == "comment") {
        next = comment.next_named_sibling();
    }
    next
}

/// Parameter count of an Elixir definition call (`def name(a, b) when ...`) or an Erlang
/// function clause.
fn clause_parameters(node: Node) -> Option<usize> {
    if node.kind() == "fun_decl" {
        let clause = node.child_by_field_name("clause")?;
        return Some(clause.child_by_field_name("args")?.named_child_count());
    }
    let mut walker = node.walk();
    let arguments = node
        .named_children(&mut walker)
        .find(|child| child.kind() == "arguments")?;
    let mut head = arguments.named_child(0)?;
    if head.kind() == "binary_operator" {
        head = head.child_by_field_name("left")?;
    }
    if head.kind() != "call" {
        return Some(0);
    }
    let mut inner = head.walk();
    let count = head
        .named_children(&mut inner)
        .find(|child| child.kind() == "arguments")
        .map_or(0, |list| list.named_child_count());
    Some(count)
}

/// Type arguments written after a type name (`Base<A, B>` has two, `Base` none): the type
/// argument list is a sibling of the name in a generic type node (C# `generic_name`, Java
/// `generic_type`, Kotlin `user_type`).
fn type_argument_count(name: Node) -> u8 {
    let mut owner = name.parent();
    // `printer.Box[int]`: the qualified wrapper sits between the name and the generic type.
    while let Some(node) = owner {
        if matches!(node.kind(), "qualified_type" | "scoped_type_identifier") {
            owner = node.parent();
        } else {
            break;
        }
    }
    let Some(parent) = owner else {
        return 0;
    };
    let mut walker = parent.walk();
    let count = parent
        .named_children(&mut walker)
        .find(|child| child.kind().starts_with("type_argument"))
        .map_or(0, |list| {
            let mut inner = list.walk();
            list.named_children(&mut inner)
                .filter(|argument| {
                    // The lines of a Ruby `<<~SQL` stand among the arguments and are none.
                    !argument.kind().contains("comment")
                        && !["attribute_item", "heredoc_body"].contains(&argument.kind())
                })
                .count()
        });
    u8::try_from(count).unwrap_or(facts::NO_ARITY - 1)
}

fn arity(call: Node) -> u8 {
    // Elixir `x |> f(y)`: the pipe passes the first argument.
    if call.kind() == "call"
        && call.parent().is_some_and(|parent| {
            parent.kind() == "binary_operator"
                && parent
                    .child_by_field_name("operator")
                    .is_some_and(|op| op.kind() == "|>")
        })
    {
        return facts::NO_ARITY;
    }
    // Objective-C `[receiver part:a other:b]`: the arguments are direct children.
    if call.kind() == "message_expression" {
        let mut cursor = call.walk();
        let mut count = 0usize;
        if cursor.goto_first_child() {
            loop {
                let node = cursor.node();
                if node.is_named()
                    && cursor.field_name().is_none()
                    && !node.kind().contains("comment")
                {
                    count += 1;
                }
                if !cursor.goto_next_sibling() {
                    break;
                }
            }
        }
        return u8::try_from(count).unwrap_or(facts::NO_ARITY - 1);
    }
    let mut walker = call.walk();
    let lists: Vec<Node> = match call.child_by_field_name("arguments") {
        Some(arguments) => vec![arguments],
        None => call
            .named_children(&mut walker)
            .flat_map(|child| {
                // Swift wraps arguments and trailing closures in a `call_suffix`.
                if child.kind() == "call_suffix" {
                    let mut inner = child.walk();
                    child.named_children(&mut inner).collect::<Vec<_>>()
                } else {
                    vec![child]
                }
            })
            .filter(|child| {
                matches!(
                    child.kind(),
                    "value_arguments"
                        | "argument_list"
                        | "arguments"
                        | "expr_args"
                        | "exprArgs"
                        | "annotated_lambda"
                        | "lambda_literal"
                )
            })
            .collect(),
    };
    // A Groovy closure behind the parentheses is one more value.
    let closure = call
        .child_by_field_name("body")
        .is_some_and(|body| body.kind() == "closure");
    if lists.is_empty() {
        return if closure { 1 } else { facts::NO_ARITY };
    }
    let count: usize = lists
        .iter()
        .map(|list| {
            // A Scala block is one argument, however many statements or cases it has.
            if matches!(
                list.kind(),
                "annotated_lambda" | "lambda_literal" | "block" | "case_block" | "colon_argument"
            ) {
                return 1;
            }
            let mut inner = list.walk();
            let mut mapped = false;
            list.named_children(&mut inner)
                .filter(|argument| {
                    // The lines of a Ruby `<<~SQL` stand among the arguments and are none.
                    !argument.kind().contains("comment")
                        && !["attribute_item", "heredoc_body"].contains(&argument.kind())
                        // All `name: value` of a Groovy call are one map.
                        && (argument.kind() != "map_item" || !std::mem::replace(&mut mapped, true))
                })
                .count()
        })
        .sum::<usize>()
        + usize::from(closure);
    u8::try_from(count).unwrap_or(facts::NO_ARITY - 1)
}

fn julia_arity(call: Node) -> u8 {
    let mut walker = call.walk();
    let Some(arguments) = call
        .named_children(&mut walker)
        .find(|child| child.kind() == "argument_list")
    else {
        return facts::NO_ARITY;
    };
    let mut inner = arguments.walk();
    let mut count = 0usize;
    for argument in arguments.named_children(&mut inner) {
        match argument.kind() {
            // `f(xs...)` passes any number.
            "splat_expression" => return facts::NO_ARITY,
            // `f(row for row in rows if row > 1)` passes one generator.
            "named_argument" | "for_clause" | "if_clause" => {}
            other if other.contains("comment") => {}
            _ => count += 1,
        }
    }
    // `map(xs) do x … end` passes the block as the first argument.
    count += usize::from(julia_block(arguments));
    u8::try_from(count).unwrap_or(facts::NO_ARITY - 1)
}

/// Whether a `do` block follows the arguments of a Julia call.
fn julia_block(arguments: Node) -> bool {
    arguments
        .next_named_sibling()
        .is_some_and(|next| next.kind() == "do_clause")
}

fn julia_arguments(arguments: Node, source: &[u8]) -> Vec<(u8, String)> {
    let mut result = Vec::new();
    let mut position = usize::from(julia_block(arguments));
    let mut walker = arguments.walk();
    for argument in arguments.named_children(&mut walker) {
        if argument.kind() == "named_argument" || argument.kind().contains("comment") {
            continue;
        }
        if matches!(argument.kind(), "for_clause" | "if_clause") {
            // What stands in front of `for` is part of the generator.
            result.retain(|&(at, _)| usize::from(at) + 1 != position);
            continue;
        }
        if position < usize::from(facts::NO_ARITY)
            && argument.kind() == "identifier"
            && let Ok(position) = u8::try_from(position)
            && let Ok(binding) = argument.utf8_text(source)
        {
            result.push((position, binding.to_owned()));
        }
        position += 1;
    }
    result
}

/// Whether `const stores: Map<string, Store> = new Map()` keeps its annotation.
fn annotation_kept(path: &str, declared: &str, constructed: &str, fixed: bool) -> bool {
    #[cfg(feature = "lang-typescript")]
    return super::bindings::javascript(path)
        && crate::domain::typescript_text::annotation_says_more(declared, constructed, fixed);
    #[cfg(not(feature = "lang-typescript"))]
    {
        let _ = (path, declared, constructed, fixed);
        false
    }
}

/// Whether the variable or field of a TypeScript declaration is `const` or `readonly`.
fn is_fixed(node: Node) -> bool {
    let holder = match node.kind() {
        "variable_declarator" => node.parent().unwrap_or(node),
        _ => node,
    };
    let mut walker = holder.walk();
    holder
        .children(&mut walker)
        .any(|child| matches!(child.kind(), "const" | "readonly"))
}

/// The function of a call, in TypeScript with the arguments that may tell what it gives.
fn called(path: &str, function: Node, source: &[u8]) -> String {
    let text = function.utf8_text(source).unwrap_or_default();
    #[cfg(feature = "lang-typescript")]
    if super::lang::typescript::is_typescript_path(path)
        && let Some(rest) = source.get(function.end_byte()..)
    {
        // Longer arguments are never kept.
        let rest = String::from_utf8_lossy(&rest[..rest.len().min(4 * 240)]);
        return crate::domain::typescript_text::called_with(text, &rest);
    }
    #[cfg(not(feature = "lang-typescript"))]
    let _ = path;
    crate::domain::typescript_text::called(text)
}

/// Type of `new Store()`, in TypeScript a standard container with its type arguments.
fn constructed_type(path: &str, constructor: Node, source: &[u8]) -> String {
    let name = constructor.utf8_text(source).unwrap_or_default();
    #[cfg(feature = "lang-typescript")]
    if super::bindings::javascript(path)
        && let Some(container) = constructor
            .parent()
            .and_then(|call| source.get(constructor.start_byte()..call.end_byte()))
            .and_then(|call| std::str::from_utf8(call).ok())
            .and_then(|call| {
                let typed = super::lang::typescript::is_typescript_path(path);
                crate::domain::typescript_text::constructed_type(call, name.len(), typed)
            })
    {
        return container;
    }
    #[cfg(not(feature = "lang-typescript"))]
    let _ = path;
    type_name(name)
}

/// What an alias stands for beyond its header: the parameters of a function type or the arms of
/// a union.
pub(super) fn alias_identity(declaration: &str) -> Option<String> {
    callback_alias(declaration).or_else(|| {
        let declaration = crate::domain::typescript_text::without_comments(declaration);
        let arms = crate::domain::typescript_text::union_alias(&declaration)?;
        Some(format!("{}{arms}", facts::TYPESCRIPT_UNION_ALIAS_PREFIX))
    })
}

/// `type Handler<E>` and `c: Context<E>, next: () => void` of
/// `type Handler<E> = (c: Context<E>, next: () => void) => void`. `None` for every other alias
/// and for lists with comments or literals, whose brackets close nothing.
fn callback_parts(declaration: &str) -> Option<(&str, &str)> {
    let mut depth = 0usize;
    let mut previous = b' ';
    let mut header = None;
    for (at, byte) in declaration.bytes().enumerate() {
        match byte {
            b'\'' | b'"' | b'`' | b'/' => return None,
            b'=' if depth == 0 && header.is_none() => {
                let value = &declaration[at + 1..];
                let list = value.trim_start();
                if !list.starts_with('(') {
                    return None;
                }
                header = Some((at, at + 1 + value.len() - list.len()));
            }
            b'(' | b'[' | b'{' | b'<' => depth += 1,
            b'>' if previous == b'=' => {}
            b')' | b']' | b'}' | b'>' => {
                depth = depth.checked_sub(1)?;
                if depth == 0
                    && let Some((end, open)) = header
                {
                    return declaration[at + 1..]
                        .trim_start()
                        .starts_with("=>")
                        .then(|| (&declaration[..end], &declaration[open + 1..at]));
                }
            }
            _ => {}
        }
        previous = byte;
    }
    None
}

/// The display signature stops at the first newline. Preserve the generic
/// constraints and parameter list of direct callable aliases across files.
fn callback_alias(declaration: &str) -> Option<String> {
    let (header, params) = callback_parts(declaration)?;
    if params
        .split_once(':')
        .is_none_or(|(name, _)| name.trim() == "this")
    {
        return None;
    }
    let generics = header.split_once('<').map_or("", |(_, types)| types);
    Some(format!(
        "ts-params:{}=({})",
        facts::normalize_space(generics),
        facts::normalize_space(params)
    ))
}

fn source_definition_identity(path: &str, node: Node, name: &str, source: &[u8]) -> Option<String> {
    if node.kind() == "type_alias_declaration"
        && let Some(block) = node
            .parent()
            .filter(|parent| parent.kind() == "statement_block")
        && !block.parent().is_some_and(|parent| {
            matches!(
                parent.kind(),
                "internal_module" | "module" | "ambient_declaration"
            )
        })
    {
        return Some(format!(
            "ts-local:{}:{}",
            block.start_byte(),
            block.end_byte()
        ));
    }
    if node.kind() == "type_alias_declaration" {
        return alias_identity(node.utf8_text(source).ok()?);
    }
    if matches!(node.kind(), "function_expression" | "class")
        && let Some(assignment) = node.parent().filter(|parent| {
            parent.kind() == "assignment_expression"
                && parent.child_by_field_name("right") == Some(node)
        })
        && assignment.child_by_field_name("left").is_some_and(|left| {
            left.kind() == "member_expression"
                && left.child_by_field_name("object").is_some_and(|object| {
                    object.kind() == "identifier" && object.utf8_text(source).ok() == Some("module")
                })
                && left
                    .child_by_field_name("property")
                    .is_some_and(|property| property.utf8_text(source).ok() == Some("exports"))
        })
        && node
            .child_by_field_name("name")
            .map_or(node.kind() == "class" && name == "exports", |identifier| {
                identifier.utf8_text(source).ok() == Some(name)
            })
    {
        return Some(format!(
            "js-expression:{}:{}",
            node.start_byte(),
            node.end_byte()
        ));
    }
    if path.rsplit('.').next().is_some_and(|extension| {
        extension.eq_ignore_ascii_case("html") || extension.eq_ignore_ascii_case("htm")
    }) && node.kind() == "function_declaration"
        && let Some(block) = node
            .parent()
            .filter(|parent| parent.kind() == "statement_block")
    {
        return Some(format!(
            "html-local:{}:{}",
            block.start_byte(),
            block.end_byte()
        ));
    }
    if path.ends_with(".rs") {
        return Some(if node.kind() == "macro_definition" {
            "rust:macro".to_owned()
        } else {
            "rust:item".to_owned()
        });
    }
    #[cfg(feature = "lang-python")]
    if path.ends_with(".py") || path.ends_with(".pyi") {
        return super::lang::python::structural_identity(node, source);
    }
    if path.ends_with(".swift")
        && matches!(
            node.kind(),
            "function_declaration" | "protocol_function_declaration" | "init_declaration"
        )
    {
        return swift_definition_identity(node, name, source);
    }
    if matches!(node.kind(), "method_declaration" | "method_definition") {
        return objective_c_definition_identity(node, source);
    }
    None
}

#[cfg(feature = "lang-typescript")]
fn typescript_callable_identity(node: Node, source: &[u8]) -> Option<String> {
    let identity = signature_identity(node, source)?;
    let prefix = match node.kind() {
        "function_declaration" => "function_declaration:",
        "function_signature" => "function_signature:",
        _ => return None,
    };
    let mut signature = identity.strip_prefix(prefix)?;
    if node.kind() == "function_signature" {
        signature = signature.strip_suffix(":1:;").unwrap_or(signature);
    }
    Some(format!(
        "{}{}",
        crate::domain::facts::TYPESCRIPT_CALLABLE_IDENTITY_PREFIX,
        signature
    ))
}

/// `Row.Cell` of the Swift type `Row<Int>.Cell`, whose names stand side by side; `name` is one of
/// them.
fn swift_type_path(name: Node, source: &[u8]) -> String {
    let first = std::iter::successors(Some(name), Node::prev_named_sibling)
        .last()
        .unwrap_or(name);
    let names: Vec<&str> = std::iter::successors(Some(first), Node::next_named_sibling)
        .filter(|node| node.kind() == "type_identifier")
        .map(|node| node.utf8_text(source).unwrap_or_default())
        .collect();
    names.join(".")
}

fn swift_definition_identity(node: Node, name: &str, source: &[u8]) -> Option<String> {
    let mut labels = Vec::new();
    let mut defaulted = Vec::new();
    for index in 0..node.named_child_count() {
        let child_index = u32::try_from(index).ok()?;
        let child = node.named_child(child_index)?;
        if child.kind() == "parameter" {
            let label = child
                .child_by_field_name("external_name")
                .or_else(|| child.child_by_field_name("name"))?
                .utf8_text(source)
                .ok()?
                .to_owned();
            labels.push(label);
            defaulted.push(false);
        } else if node.field_name_for_named_child(child_index) == Some("default_value") {
            *defaulted.last_mut()? = true;
        }
    }
    (!labels.is_empty())
        .then(|| swift_labeled_identity(name, &labels, Some(&defaulted)))
        .flatten()
}

fn swift_call_identity(call: Node, name: &str, source: &[u8], arity: u8) -> Option<String> {
    let mut cursor = call.walk();
    let suffix = call
        .named_children(&mut cursor)
        .find(|child| child.kind() == "call_suffix")?;
    let mut suffix_cursor = suffix.walk();
    let arguments = suffix
        .named_children(&mut suffix_cursor)
        .find(|child| child.kind() == "value_arguments")?;
    let mut arguments_cursor = arguments.walk();
    let labels: Option<Vec<String>> = arguments
        .named_children(&mut arguments_cursor)
        .filter(|argument| argument.kind() == "value_argument")
        .map(|argument| {
            argument
                .child_by_field_name("name")
                .map_or(Some("_".to_owned()), |label| {
                    label.utf8_text(source).ok().map(str::to_owned)
                })
        })
        .collect();
    let labels = labels?;
    if labels.is_empty() || u8::try_from(labels.len()).ok() != Some(arity) {
        return None;
    }
    swift_labeled_identity(name, &labels, None)
}

fn swift_labeled_identity(
    name: &str,
    labels: &[String],
    defaulted: Option<&[bool]>,
) -> Option<String> {
    if labels.is_empty()
        || labels.iter().any(String::is_empty)
        || defaulted.is_some_and(|parameters| parameters.len() != labels.len())
    {
        return None;
    }
    let optional_markers = defaulted.map_or(0, |parameters| {
        parameters
            .iter()
            .filter(|&&is_defaulted| is_defaulted)
            .count()
    });
    let capacity = name.len()
        + labels.iter().map(|label| label.len() + 1).sum::<usize>()
        + optional_markers
        + 2;
    let mut identity = String::with_capacity(capacity);
    identity.push_str(name);
    identity.push('(');
    for (index, label) in labels.iter().enumerate() {
        identity.push_str(label);
        if defaulted.is_some_and(|parameters| parameters[index]) {
            identity.push('?');
        }
        identity.push(':');
    }
    identity.push(')');
    Some(identity)
}

fn objective_c_definition_identity(node: Node, source: &[u8]) -> Option<String> {
    let mut cursor = node.walk();
    let children: Vec<Node> = node.named_children(&mut cursor).collect();
    if !children.iter().any(|child| child.kind() == "method_type") {
        return None;
    }
    let mut identity = String::new();
    for (index, child) in children.iter().enumerate() {
        if child.kind() != "identifier" {
            continue;
        }
        identity.push_str(child.utf8_text(source).ok()?);
        if children
            .get(index + 1)
            .is_some_and(|next| next.kind() == "method_parameter")
        {
            identity.push(':');
        }
    }
    (!identity.is_empty()).then_some(identity)
}

/// The selector of a message: its words, each with a colon if it has arguments.
fn objective_c_message_identity(node: Node, source: &[u8], arity: u8) -> Option<String> {
    if arity == facts::NO_ARITY {
        return None;
    }
    let mut cursor = node.walk();
    let mut identity = String::new();
    for word in node.children_by_field_name("method", &mut cursor) {
        if word.kind() == "identifier" {
            identity.push_str(word.utf8_text(source).ok()?);
            if arity > 0 {
                identity.push(':');
            }
        }
    }
    (!identity.is_empty()).then_some(identity)
}

fn source_reference_identity(
    path: &str,
    node: Node,
    kind: Option<RefKind>,
    name: String,
    source: &[u8],
    arity: u8,
) -> (String, Option<String>) {
    if kind == Some(RefKind::Call)
        && node.kind() == "new_expression"
        && path.rsplit('.').next().is_some_and(|extension| {
            ["js", "jsx", "mjs", "cjs", "ts", "tsx", "mts", "cts", "ets"]
                .iter()
                .any(|candidate| extension.eq_ignore_ascii_case(candidate))
        })
    {
        return (name, Some("js:new".to_owned()));
    }
    if path.ends_with(".rs") && kind == Some(RefKind::Call) {
        let identity = if node.kind() == "macro_invocation" {
            "rust:macro"
        } else {
            "rust:item"
        };
        return (name, Some(identity.to_owned()));
    }
    if path.ends_with(".swift")
        && kind == Some(RefKind::Call)
        && let Some(identity) = swift_call_identity(node, &name, source, arity)
    {
        return (name, Some(identity));
    }
    if node.kind() == "message_expression"
        && kind == Some(RefKind::Call)
        && let Some(identity) = objective_c_message_identity(node, source, arity)
    {
        return (name, Some(identity));
    }
    if node.kind() == "selector_expression"
        && kind == Some(RefKind::Value)
        && let Ok(expression) = node.utf8_text(source)
        && let Some(selector) = expression
            .trim()
            .strip_prefix("@selector(")
            .and_then(|selector| selector.strip_suffix(')'))
            .map(str::trim)
    {
        let base = selector.split(':').next().unwrap_or(selector).trim();
        if !base.is_empty() {
            return (base.to_owned(), Some(selector.to_owned()));
        }
    }
    (name, None)
}

/// Untyped parameters of callbacks passed as call arguments learn their type from the
/// callee's declared callback signature (TASK 263): the synthesized binding links the
/// callee chain with the argument and parameter indexes, mirroring the fast TypeScript
/// extraction. The capture pairs only exist in the TypeScript and JavaScript queries.
#[cfg(any(feature = "lang-typescript", feature = "lang-javascript"))]
fn typescript_callback_bindings(
    path: &str,
    source: &[u8],
    pairs: &[(Node, Node)],
    bindings: &mut FastMap<usize, RawBinding>,
) {
    let text = |node: Node| node.utf8_text(source).unwrap_or_default();
    for &(callee, function) in pairs {
        let (chain, argpos, first) = if callee.kind() == "type_identifier" {
            (
                format!("{}#return,{}", facts::CHAIN_QUALIFIER_PREFIX, text(callee)),
                0,
                None,
            )
        } else if callee.kind() == "function_type" {
            (super::lang::typescript::typed_chain(text(callee)), 0, None)
        } else {
            let chain = match callee.kind() {
                "identifier" => Some(format!("{}{}", facts::CHAIN_QUALIFIER_PREFIX, text(callee))),
                _ => tagged_chain(path, callee, source),
            };
            let Some(chain) = chain else { continue };
            let Some(arguments) = function.parent().filter(|node| node.kind() == "arguments")
            else {
                continue;
            };
            let mut walker = arguments.walk();
            let arguments_children: Vec<Node> = arguments
                .named_children(&mut walker)
                .filter(|child| !child.is_extra())
                .collect();
            let Some(argpos) = arguments_children
                .iter()
                .position(|node| node.id() == function.id())
            else {
                continue;
            };
            (chain, argpos, arguments_children.first().copied().map(text))
        };
        // (outer node for visibility, identifier node for name and position, simple untyped)
        let mut slots: Vec<(Node, Node, bool)> = Vec::new();
        let mut complex = false;
        if let Some(formal) = function.child_by_field_name("parameters") {
            let mut walker = formal.walk();
            for param in formal
                .named_children(&mut walker)
                .filter(|child| !child.is_extra())
            {
                match param.kind() {
                    "required_parameter" | "optional_parameter" => {
                        let mut inner = param.walk();
                        let children: Vec<Node> = param
                            .named_children(&mut inner)
                            .filter(|child| !child.is_extra())
                            .collect();
                        match children.first() {
                            Some(first) if first.kind() == "identifier" => {
                                let typed = children
                                    .iter()
                                    .any(|child| child.kind() == "type_annotation");
                                slots.push((param, *first, !typed));
                            }
                            _ => complex = true,
                        }
                    }
                    "identifier" => slots.push((param, param, true)),
                    "assignment_pattern" => {
                        match param
                            .child_by_field_name("left")
                            .filter(|node| node.kind() == "identifier")
                        {
                            Some(left) => slots.push((param, left, true)),
                            None => complex = true,
                        }
                    }
                    _ => complex = true,
                }
            }
        } else {
            // A single-parameter arrow without parentheses: its first named child is the
            // parameter (function expressions always carry formal parameters).
            let mut walker = function.walk();
            if let Some(param) = function
                .named_children(&mut walker)
                .next()
                .filter(|node| node.kind() == "identifier")
            {
                slots.push((param, param, true));
            }
        }
        if complex {
            // A destructured or rest parameter shifts the simple indexes.
            continue;
        }
        for (index, (outer, ident, simple_untyped)) in slots.iter().enumerate() {
            if !simple_untyped {
                continue;
            }
            let encoded = super::lang::typescript::callback_parameter(&chain, argpos, index, first);
            bindings.insert(
                ident.id(),
                RawBinding {
                    name: Some(Name::new(text(*ident))),
                    type_name: Some(encoded.into()),
                    declared: false,
                    call: false,
                    try_result: false,
                    position: ident.start_byte(),
                    line: row(*ident),
                    visibility: super::bindings::visibility(path, *outer),
                    reassignment: false,
                },
            );
        }
    }
}

fn row(node: Node) -> u32 {
    node.start_position().row as u32 + 1
}

fn rust_path_module<'tree>(attribute_item: Node<'tree>, source: &[u8]) -> Option<Node<'tree>> {
    let mut sibling = attribute_item.next_named_sibling()?;
    while sibling.kind() == "attribute_item" || sibling.kind().contains("comment") {
        sibling = sibling.next_named_sibling()?;
    }
    if sibling.kind() != "mod_item" || sibling.child_by_field_name("body").is_some() {
        return None;
    }
    let (path_attribute, _) = rust_module_path_attribute(sibling, source).ok()??;
    (path_attribute.id() == attribute_item.id()).then_some(sibling)
}

fn rust_module_path_attribute<'tree>(
    module: Node<'tree>,
    source: &[u8],
) -> Result<Option<(Node<'tree>, String)>, ()> {
    let mut current = module.prev_named_sibling();
    let mut found = None;
    while let Some(sibling) = current {
        if sibling.kind().contains("comment") {
            current = sibling.prev_named_sibling();
            continue;
        }
        if sibling.kind() != "attribute_item" {
            break;
        }
        if let Some(value) = rust_path_attribute_value(sibling, source)? {
            if found.is_some() {
                return Err(());
            }
            found = Some(value);
        }
        current = sibling.prev_named_sibling();
    }
    Ok(found)
}

fn rust_path_attribute_value<'tree>(
    attribute_item: Node<'tree>,
    source: &[u8],
) -> Result<Option<(Node<'tree>, String)>, ()> {
    let Some(attribute) = attribute_item.named_child(0) else {
        return Err(());
    };
    if attribute.kind() != "attribute" {
        return Err(());
    }
    let Some(name) = attribute.named_child(0) else {
        return Err(());
    };
    if name.kind() != "identifier" || name.utf8_text(source).map_err(|_| ())? != "path" {
        return Ok(None);
    }
    let Some(value) = attribute.child_by_field_name("value") else {
        return Err(());
    };
    let decoded = rust_string_literal(value.utf8_text(source).map_err(|_| ())?).ok_or(())?;
    Ok(Some((attribute_item, decoded)))
}

fn rust_module_path_context(module: Node, source: &[u8]) -> Option<(String, String)> {
    let mut inline_modules = Vec::new();
    let mut ancestor = module.parent();
    while let Some(node) = ancestor {
        if node.kind() == "mod_item" && node.child_by_field_name("body").is_some() {
            inline_modules.push(node);
        }
        ancestor = node.parent();
    }
    inline_modules.reverse();

    let mut module_path = String::new();
    let mut inline_path = String::new();
    for inline in inline_modules {
        let name = inline.child_by_field_name("name")?.utf8_text(source).ok()?;
        append_module_path(&mut module_path, name);
        let component = match rust_module_path_attribute(inline, source).ok()? {
            Some((_, path)) => path,
            None => name.strip_prefix("r#").unwrap_or(name).to_owned(),
        };
        append_path_expression(&mut inline_path, &component);
    }
    let name = module.child_by_field_name("name")?.utf8_text(source).ok()?;
    append_module_path(&mut module_path, name);
    Some((module_path, inline_path))
}

fn append_module_path(path: &mut String, name: &str) {
    if !path.is_empty() {
        path.push_str("::");
    }
    path.push_str(name);
}

fn append_path_expression(path: &mut String, component: &str) {
    if component.starts_with('/') {
        *path = component.to_owned();
        return;
    }
    if component.is_empty() {
        return;
    }
    if !path.is_empty() && !path.ends_with('/') {
        path.push('/');
    }
    path.push_str(component);
}

fn rust_string_literal(text: &str) -> Option<String> {
    if let Some(raw) = text.strip_prefix('r') {
        let hashes = raw.bytes().take_while(|byte| *byte == b'#').count();
        if raw.as_bytes().get(hashes) != Some(&b'"') {
            return None;
        }
        let prefix_len = 1usize.checked_add(hashes)?.checked_add(1)?;
        let suffix_len = hashes.checked_add(1)?;
        let content_end = text.len().checked_sub(suffix_len)?;
        let closing = text.get(content_end..)?;
        if closing != format!("\"{}", "#".repeat(hashes)) {
            return None;
        }
        return Some(text.get(prefix_len..content_end)?.to_owned());
    }

    let content = text.strip_prefix('"')?.strip_suffix('"')?;
    let mut chars = content.chars().peekable();
    let mut decoded = String::with_capacity(content.len());
    while let Some(character) = chars.next() {
        if character != '\\' {
            decoded.push(character);
            continue;
        }
        match chars.next()? {
            '\'' => decoded.push('\''),
            '"' => decoded.push('"'),
            '\\' => decoded.push('\\'),
            'n' => decoded.push('\n'),
            'r' => decoded.push('\r'),
            't' => decoded.push('\t'),
            '0' => decoded.push('\0'),
            'x' => {
                let high = chars.next()?.to_digit(16)?;
                let low = chars.next()?.to_digit(16)?;
                let value = high.checked_mul(16)?.checked_add(low)?;
                if value > 0x7f {
                    return None;
                }
                decoded.push(char::from_u32(value)?);
            }
            'u' => {
                if chars.next()? != '{' {
                    return None;
                }
                let mut digits = String::new();
                loop {
                    match chars.next()? {
                        '}' if !digits.is_empty() => break,
                        '_' => {}
                        digit if digit.is_ascii_hexdigit() => digits.push(digit),
                        _ => return None,
                    }
                }
                let value = u32::from_str_radix(&digits, 16).ok()?;
                decoded.push(char::from_u32(value)?);
            }
            '\n' => skip_rust_string_continuation(&mut chars),
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                skip_rust_string_continuation(&mut chars);
            }
            _ => return None,
        }
    }
    Some(decoded)
}

fn skip_rust_string_continuation(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) {
    while chars
        .peek()
        .is_some_and(|character| character.is_whitespace())
    {
        chars.next();
    }
}

/// Strips string quotes and backticks.
pub fn unquote(text: &str) -> &str {
    text.trim()
        .trim_matches(|ch| matches!(ch, '"' | '\'' | '`'))
}

/// Bare type name of a type expression: pointers, references, slices, generics and
/// lifetimes removed; qualified names keep their qualifier (`pkg.T`, `a::T`).
/// Whether `=>` appears outside every bracket: a TypeScript function type like
/// `(stream: SSEApi) => Promise<void>`, never a tuple or a parenthesized inner type.
fn has_top_level_arrow(text: &str) -> bool {
    let bytes = text.as_bytes();
    let mut depth = 0i32;
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'=' if bytes.get(index + 1) == Some(&b'>') => {
                if depth == 0 {
                    return true;
                }
                // The arrow's `>` is no bracket close; skip the token as a whole.
                index += 2;
                continue;
            }
            b'(' | b'[' | b'{' | b'<' => depth += 1,
            b')' | b']' | b'}' | b'>' => depth -= 1,
            _ => {}
        }
        index += 1;
    }
    false
}

pub fn type_name(text: &str) -> String {
    // Most types are plain names: nothing below can change them.
    if !text.is_empty()
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
    {
        return text.to_owned();
    }
    let mut text = facts::normalize_space(text);
    if text.starts_with('(') {
        // A parenthesized type with a top-level `=>` is a TypeScript function type, not a
        // tuple: keep it whole so callback parameter types stay readable (`docs/` 263).
        if has_top_level_arrow(&text) {
            return text.to_string();
        }
        text = text
            .trim_start_matches('(')
            .split(',')
            .next()
            .unwrap_or_default()
            .trim_end_matches(')')
            .to_owned();
    }
    let mut rest = text.as_str().trim();
    // `map[K]V` and `chan T` hold values of their element type.
    if let Some(map) = rest.strip_prefix("map[")
        && let Some(close) = map.find(']')
    {
        return type_name(&map[close + 1..]);
    }
    for prefix in ["chan ", "<-chan ", "chan<- "] {
        if let Some(element) = rest.strip_prefix(prefix) {
            return type_name(element);
        }
    }
    // Test only prefixes that can start here. Each match consumes at least one byte.
    while let Some(tail) = match rest.as_bytes().first() {
        Some(b'*' | b'&' | b'?') => Some(&rest[1..]),
        Some(b'[') => rest.split_once(']').map(|(_, tail)| tail),
        Some(b'\'') => Some(rest.split_once(' ').map_or("", |(_, tail)| tail)),
        Some(b'.') => rest.strip_prefix("..."),
        Some(b'm') => rest.strip_prefix("mut "),
        Some(b'd') => rest.strip_prefix("dyn "),
        Some(b'i') => rest.strip_prefix("impl "),
        Some(b'c') => rest
            .strip_prefix("const ")
            .or_else(|| rest.strip_prefix("class ")),
        Some(b'e') => rest.strip_prefix("enum "),
        Some(b's') => rest
            .strip_prefix("struct ")
            .or_else(|| rest.strip_prefix("static ")),
        Some(b'u') => rest
            .strip_prefix("union ")
            .or_else(|| rest.strip_prefix("unsigned ")),
        Some(b'v') => rest.strip_prefix("volatile "),
        _ => None,
    } {
        rest = tail.trim_start();
    }
    if let Some((head, inner)) = rest.split_once('<')
        && RUST_WRAPPERS.contains(&head)
    {
        let mut inner = inner;
        for prefix in ["'_, ", "'a, "] {
            while let Some(tail) = inner.strip_prefix(prefix) {
                inner = tail;
            }
        }
        return type_name(inner);
    }
    let end = rest
        .find(|ch: char| {
            matches!(
                ch,
                '<' | '[' | '(' | '{' | ' ' | ';' | '+' | '|' | ',' | '>'
            )
        })
        .unwrap_or(rest.len());
    // `Heap::<u8> { .. }` names its type arguments with `::<`.
    let name = rest[..end].trim_end_matches(['?', '!']);
    name.strip_suffix("::").unwrap_or(name).to_owned()
}

/// `Row.Cell` of `Row<[Int]>.Cell<A>`.
pub fn without_type_arguments(text: &str) -> String {
    let (mut plain, mut depth, mut before) = (String::with_capacity(text.len()), 0_usize, ' ');
    for ch in text.chars() {
        match ch {
            '<' => depth += 1,
            // The arrow of a function type closes nothing.
            '>' if before != '-' && depth > 0 => depth -= 1,
            _ if depth == 0 => plain.push(ch),
            _ => {}
        }
        before = ch;
    }
    plain
}

/// Owning wrappers of the Rust standard library, transparent in the types of values.
pub const RUST_WRAPPERS: [&str; 12] = [
    "Box",
    "Arc",
    "Rc",
    "RefCell",
    "Mutex",
    "RwLock",
    "Pin",
    "Cow",
    "NonNull",
    "LazyLock",
    "LazyCell",
    "ManuallyDrop",
];

/// Name of the type a Rust `impl` block extends: `impl Trait for Box<T>` extends the wrapper.
pub fn impl_owner(text: &str) -> String {
    text.split_once('<')
        .and_then(|(head, _)| head.trim().rsplit("::").next())
        .filter(|head| RUST_WRAPPERS.contains(head))
        .map_or_else(|| type_name(text), str::to_owned)
}

/// Keep outer borrows on a trait implementation, separate from the method owner.
pub fn impl_target(text: &str) -> String {
    let owner = impl_owner(text);
    if !owner.is_empty() && !text.trim_start().starts_with('&') {
        return owner;
    }
    let mut list = text.trim();
    let mut borrows = 0;
    loop {
        borrows += usize::from(list.starts_with('&'));
        let tail = list.strip_prefix('&').unwrap_or(list).trim_start();
        let tail = tail.strip_prefix("mut ").unwrap_or(tail).trim_start();
        let tail = match tail.strip_prefix('\'') {
            Some(rest) => rest.split_once(' ').map_or("", |(_, tail)| tail),
            None => tail,
        };
        if tail == list {
            break;
        }
        list = tail;
    }
    let target = if owner.is_empty() && list.starts_with('[') {
        facts::normalize_space(list)
    } else {
        owner
    };
    if borrows == 0 || target.is_empty() {
        target
    } else {
        "&".repeat(borrows) + &target
    }
}

/// The impl type or trait around a Rust `type` item: such a type is reachable through its owner only.
fn rust_associated_type_owner(node: Node, path: &str, source: &[u8]) -> Option<String> {
    if !path.ends_with(".rs") || !matches!(node.kind(), "type_item" | "associated_type") {
        return None;
    }
    let container = node.parent()?.parent()?;
    let node_text = |node: Node| std::str::from_utf8(&source[node.byte_range()]).unwrap_or("");
    match container.kind() {
        "impl_item" => {
            let target = container.child_by_field_name("type")?;
            let name = impl_owner(node_text(target));
            if !name.is_empty() {
                return Some(name);
            }
            container
                .child_by_field_name("trait")
                .map(|node| type_name(node_text(node)))
                .filter(|name| !name.is_empty())
                .or_else(|| Some("impl".to_owned()))
        }
        "trait_item" => {
            let name = container.child_by_field_name("name")?;
            Some(type_name(node_text(name)))
        }
        _ => None,
    }
}

/// Top-level parts of a type expression split at `separator`.
fn type_parts(text: &str, separator: u8) -> Vec<&str> {
    let (mut parts, mut depth, mut start) = (Vec::new(), 0_i32, 0);
    let bytes = text.as_bytes();
    for (index, &byte) in bytes.iter().enumerate() {
        match byte {
            b'<' | b'(' | b'[' | b'{' => depth += 1,
            // `=>` of a function type closes nothing.
            b'>' if index > 0 && bytes[index - 1] == b'=' => {}
            b'>' | b')' | b']' | b'}' => depth -= 1,
            _ if byte == separator && depth == 0 => {
                parts.push(text[start..index].trim());
                start = index + 1;
            }
            _ => {}
        }
    }
    parts.push(text[start..].trim());
    parts.retain(|part| !part.is_empty());
    parts
}

/// The alternatives of a union that hold no value, in the syntax of the language.
fn is_null_alternative(path: &str, alternative: &str) -> bool {
    let words: &[&str] = if super::bindings::javascript(path) {
        &["null", "undefined", "void", "never"]
    } else if path.ends_with(".py") || path.ends_with(".pyi") {
        &["None"]
    } else if path.ends_with(".php") {
        &["null", "void"]
    } else {
        &[]
    };
    words.contains(&alternative)
}

/// The one type a declaration proves: `Left | null` is `Left`, a union of two values or a composed
/// type proves none. `Some("elements:T")` for an array left over from such a union.
pub fn declared_type(path: &str, text: &str) -> Option<String> {
    if path.ends_with(".go") {
        return Some(crate::domain::go_text::shape(text));
    }
    // Swift `Row<Int>.Cell` is no `Row`.
    if path.ends_with(".swift") && text.contains(">.") {
        return Some(type_name(&without_type_arguments(text)));
    }
    let normalized = facts::normalize_space(text);
    if path.ends_with(".rs") && full_rust_type(&normalized) {
        return Some(format!("{}{normalized}", facts::FULL_TYPE_PREFIX));
    }
    let mut trimmed = normalized.trim();
    while let Some(inner) = trimmed.strip_prefix('(').and_then(|t| t.strip_suffix(')')) {
        if inner.contains(['(', ')']) {
            break;
        }
        trimmed = inner.trim();
    }
    let alternatives = type_parts(trimmed, b'|');
    let composed = |text: &str| {
        super::bindings::javascript(path)
            && (type_parts(text, b'&').len() > 1 || text.contains(" extends "))
    };
    if alternatives.len() <= 1 {
        if own_generics(path).is_some()
            && trimmed
                .split_once('<')
                .is_some_and(|(head, _)| RUST_WRAPPERS.contains(&head))
        {
            return Some(type_name(&without_type_arguments(trimmed)));
        }
        return (!composed(trimmed)).then(|| type_name(text));
    }
    let values: Vec<&str> = alternatives
        .into_iter()
        .filter(|alternative| !is_null_alternative(path, alternative))
        .collect();
    let [value] = values[..] else {
        return None;
    };
    if composed(value) {
        return None;
    }
    if super::bindings::javascript(path)
        && let Some(element) = value.strip_suffix("[]")
    {
        return Some(format!("elements:{}", type_name(element)));
    }
    Some(type_name(value))
}

#[cfg(not(feature = "lang-typescript"))]
fn composite_type_identity(_: &str, _: &str) -> Option<String> {
    None
}

fn is_csharp(path: &str) -> bool {
    [".cs", ".razor", ".cshtml"]
        .iter()
        .any(|ending| path.ends_with(ending))
}

/// The type of a field; `IReadOnlyList<Row>` of C# keeps its element for `foreach`.
pub fn field_type(path: &str, text: &str) -> String {
    if is_csharp(path) && crate::domain::dotnet_text::element(text).is_some() {
        let kept = facts::normalize_space(text);
        return format!("{}{}", facts::FULL_TYPE_PREFIX, kept.trim_end_matches('?'));
    }
    let text = if is_csharp(path) {
        text.trim_end().trim_end_matches('?')
    } else {
        text
    };
    declared_type(path, text).unwrap_or_default()
}

/// Whether a Rust type keeps its arguments: a tuple, slice, array, standard container, generic type
/// with a named argument (`Table<Entry>`, not `Table<T>`) or owned trait object (`Box<dyn
/// Transport>`, which an `impl Transport for Box<T>` answers for).
fn full_rust_type(text: &str) -> bool {
    if text.len() > facts::QUALIFIER_TEXT_BUDGET * 2 {
        return false;
    }
    if text.split_once('<').is_some_and(|(head, inner)| {
        matches!(head.rsplit("::").next(), Some("Box" | "Arc" | "Rc")) && inner.starts_with("dyn ")
    }) {
        return true;
    }
    let mut rest = text;
    loop {
        let before = rest;
        rest = rest.trim_start_matches(['&', ' ']);
        if rest.starts_with('\'') {
            rest = rest.split_once(' ').map_or("", |(_, tail)| tail);
        }
        for prefix in ["mut ", "dyn ", "impl ", "Box<", "Arc<", "Rc<"] {
            rest = rest.strip_prefix(prefix).unwrap_or(rest);
        }
        if rest == before {
            break;
        }
    }
    if rest.starts_with('[') {
        return true;
    }
    if let Some(tuple) = rest.strip_prefix('(') {
        return tuple.contains(',');
    }
    rest.split_once('<').is_some_and(|(head, inner)| {
        facts::RUST_CONTAINERS.contains(&head.rsplit("::").next().unwrap_or(head))
            || inner
                .split(|ch: char| !ch.is_alphanumeric() && ch != '_')
                .any(|word| word.len() > 1 && word.starts_with(|ch: char| ch.is_ascii_uppercase()))
    })
}

/// Identity of a TypeScript union or intersection of plain names, resolved branch by branch.
#[cfg(feature = "lang-typescript")]
fn composite_type_identity(path: &str, text: &str) -> Option<String> {
    if !path
        .rsplit('.')
        .next()
        .is_some_and(|ext| matches!(ext, "ts" | "tsx" | "mts" | "cts"))
    {
        return None;
    }
    let normalized = facts::normalize_space(text);
    let trimmed = normalized.trim();
    if let Some(function) = crate::domain::typescript_text::kept_function(trimmed) {
        return Some(function);
    }
    let trimmed = trimmed.trim_start_matches('|').trim_start();
    let plain = |part: &&str| {
        !part.is_empty()
            && part
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'$' | b'.'))
    };
    let union = type_parts(trimmed, b'|');
    let (prefix, parts, separator) = if union.len() > 1 {
        let values: Vec<&str> = union
            .into_iter()
            .filter(|part| !is_null_alternative(path, part))
            .collect();
        (facts::TYPESCRIPT_UNION_FIELD_TYPE_PREFIX, values, "|")
    } else {
        (
            facts::TYPESCRIPT_INTERSECTION_FIELD_TYPE_PREFIX,
            type_parts(trimmed, b'&'),
            "&",
        )
    };
    (parts.len() > 1 && parts.iter().all(plain))
        .then(|| format!("{prefix}{}", parts.join(separator)))
}

/// Whether `Option<Row>`, `Result<Row>` and `Box<Row>` are classes of their own in the language of
/// a file, unlike the wrappers of Rust, and whether a call there waits for a `Task<Row>`.
fn own_generics(path: &str) -> Option<bool> {
    let extension = path.rsplit('.').next().unwrap_or_default();
    match extension {
        "java" | "kt" | "kts" | "groovy" | "gradle" => Some(false),
        "cs" => Some(true),
        _ => None,
    }
}

/// Type a call result binds: like [`declared_type`], with `Result` and `Option` unwrapped.
pub fn result_type(path: &str, text: &str) -> String {
    let mut text = facts::normalize_space(text);
    #[cfg(feature = "lang-typescript")]
    if super::lang::typescript::is_typescript_path(path) {
        let settled = text
            .strip_prefix("Promise<")
            .and_then(|inner| inner.strip_suffix('>'))
            .unwrap_or(&text);
        // `Promise<Store> | null` is the store as well.
        if let Some(container) = crate::domain::typescript_text::kept_type(settled)
            .filter(|kept| !kept.contains(":Promise<"))
        {
            return container;
        }
    }
    // `Page | Promise<Page> | null`: one type, whether awaited or not.
    #[cfg(feature = "lang-typescript")]
    if super::lang::typescript::is_typescript_path(path) {
        let parts = type_parts(&text, b'|');
        let mut named = parts
            .iter()
            .map(|part| part.trim())
            .filter(|part| !matches!(*part, "null" | "undefined"))
            .map(|part| {
                part.strip_prefix("Promise<")
                    .and_then(|inner| inner.strip_suffix('>'))
                    .unwrap_or(part)
                    .trim()
            });
        if parts.len() > 1
            && let Some(first) = named.next()
            && named.all(|part| part == first)
        {
            text = first.to_owned();
        }
    }
    let mut wrapped = false;
    let generics = own_generics(path);
    loop {
        let unwrapped = [
            "Result<",
            "Option<",
            "io::Result<",
            "anyhow::Result<",
            "Promise<",
            // C# and VB.NET: `Task<Row>`, awaited before anything is called on it.
            "Task<",
            "ValueTask<",
            // Dart
            "Future<",
            "FutureOr<",
        ]
        .iter()
        .filter(|wrapper| {
            generics.is_none_or(|awaited| awaited && matches!(**wrapper, "Task<" | "ValueTask<"))
        })
        .find_map(|wrapper| text.strip_prefix(wrapper).map(str::to_owned));
        match unwrapped {
            Some(inner) => {
                text = inner;
                wrapped = true;
            }
            None => break,
        }
    }
    if wrapped && type_parts(&text, b'|').len() <= 1 {
        return type_name(&text);
    }
    let closed = if wrapped {
        text.trim_end_matches('>')
    } else {
        &text
    };
    declared_type(path, closed)
        .filter(|name| !name.starts_with("elements:"))
        .unwrap_or_default()
}

/// Definition text up to its body, on one line.
/// Whether a node sits anywhere inside a use tree: nested path segments chain arbitrarily
/// deep (`use a::b::{c::D, e}`), so only the ancestor chain decides.
fn rust_inside_use_tree(node: Node) -> bool {
    let mut current = node;
    while let Some(parent) = current.parent() {
        if matches!(
            parent.kind(),
            "use_declaration" | "scoped_use_list" | "use_wildcard" | "use_as_clause" | "use_list"
        ) {
            return true;
        }
        if parent.kind() != "scoped_identifier" {
            return false;
        }
        current = parent;
    }
    false
}

/// Whether a Rust `scoped_identifier` value reference is a nested path segment, a call or
/// macro function, or part of a use tree: positions with their own extraction channel.
fn rust_scoped_value_is_covered_elsewhere(node: Node) -> bool {
    let mut current = node;
    loop {
        let Some(parent) = current.parent() else {
            return false;
        };
        match parent.kind() {
            // `a::b` inside `a::b::C` is the qualifier of the outer path; inside
            // `scoped_type_identifier` the same segments are a type, never a value.
            "scoped_identifier" | "scoped_type_identifier" => return true,
            // Turbofish wrappers keep value semantics; the position of the wrapper decides.
            "generic_function" => {
                current = parent;
                continue;
            }
            "use_declaration" | "scoped_use_list" | "use_wildcard" | "use_as_clause"
            | "use_list" => return true,
            // `pub(in crate::extract)` restricts visibility to a module; the path is no
            // value use, and the fast path never scans the visibility modifier.
            "visibility_modifier" => return true,
            "macro_invocation" | "generic_type_with_turbofish" => return true,
            "call_expression" => {
                return parent
                    .child_by_field_name("function")
                    .is_some_and(|function| function.id() == current.id());
            }
            _ => return false,
        }
    }
}

/// The head of an Elixir or Erlang definition: up to `do`, `, do:` or `->` outside of brackets and
/// literals, else to the end of its line.
#[cfg(any(feature = "lang-elixir", feature = "lang-erlang"))]
pub(in crate::extract) fn clause_head(text: &str, elixir: bool) -> String {
    let bytes = text.as_bytes();
    let (mut depth, mut at) = (0_usize, 0);
    let word = |at: usize| {
        bytes
            .get(at)
            .is_some_and(|byte| byte.is_ascii_alphanumeric() || *byte == b'_')
    };
    while let Some(&byte) = bytes.get(at) {
        match byte {
            b'"' | b'\'' => {
                at += 1;
                while let Some(&inner) = bytes.get(at) {
                    if inner == byte {
                        break;
                    }
                    at += if inner == b'\\' { 2 } else { 1 };
                }
            }
            b'?' if elixir && (at == 0 || !word(at - 1)) => at += 1,
            b'#' if elixir && depth == 0 => break,
            b'$' if !elixir => at += 1,
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => depth = depth.saturating_sub(1),
            b'-' if !elixir && depth == 0 && bytes.get(at + 1) == Some(&b'>') => break,
            b',' if elixir && depth == 0 && text[at + 1..].trim_start().starts_with("do:") => break,
            b'd' if elixir
                && depth == 0
                && at > 0
                && !word(at - 1)
                && text[at..].starts_with("do")
                && !word(at + 2)
                && bytes.get(at + 2) != Some(&b':') =>
            {
                break;
            }
            b'\n'
                if elixir
                    && depth == 0
                    && !text[at..].trim_start().starts_with("when ")
                    && !text[at..].trim_start().starts_with("do")
                    && !text[..at].trim_end().ends_with(',') =>
            {
                break;
            }
            _ => {}
        }
        at += 1;
    }
    let end = text
        .char_indices()
        .map(|(start, _)| start)
        .find(|&start| start >= at)
        .unwrap_or(text.len());
    tidy_brackets(&facts::normalize_space(&text[..end]))
        .trim()
        .to_owned()
}

/// Where the head of a Julia type, constant or short function `f(x) = x` ends; its braces hold
/// type parameters.
fn julia_header(node: Node) -> Option<usize> {
    let first = node.named_child(0)?;
    let head = match (node.kind(), first.kind()) {
        ("assignment", "call_expression" | "where_expression" | "typed_expression")
        | ("struct_definition" | "abstract_definition", "type_head") => first.end_byte(),
        ("const_statement", "assignment") => node.start_byte(),
        _ => return None,
    };
    Some(head)
}

fn signature(node: Node, source: &[u8], kind: SymKind, path: &str) -> String {
    let start = node.start_byte();
    let mut walker = node.walk();
    // Julia `function f(x::Union{A, B}) where T`: braces are type parameters, the `signature`
    // child ends the header.
    if matches!(node.kind(), "function_definition" | "macro_definition")
        && let Some(header) = node
            .named_children(&mut walker)
            .find(|child| child.kind() == "signature")
    {
        let raw = String::from_utf8_lossy(&source[start..header.end_byte().min(source.len())]);
        return tidy_brackets(&facts::normalize_space(&raw));
    }
    if let Some(header) = julia_header(node) {
        let text = String::from_utf8_lossy(&source[start..node.end_byte().min(source.len())]);
        let line = text
            .as_bytes()
            .iter()
            .skip(header - start)
            .position(|&byte| byte == b'\n')
            .map_or(text.len(), |at| header - start + at);
        let head = tidy_brackets(&facts::normalize_space(
            text.get(..line).unwrap_or_default(),
        ));
        return head
            .trim_end_matches(|ch: char| ch == '{' || ch == ';' || ch.is_whitespace())
            .trim_end_matches(" =")
            .to_owned();
    }
    let body = header_end(node, source, kind);
    let end = body.unwrap_or_else(|| node.end_byte()).max(start);
    let raw = String::from_utf8_lossy(&source[start..end.min(source.len())]);
    if path.ends_with(".go") && matches!(kind, SymKind::Fn | SymKind::Method) {
        if node.has_error()
            && node
                .children(&mut walker)
                .any(|child| child.end_byte() <= end && (child.is_missing() || child.has_error()))
        {
            return "…".to_owned();
        }
        return go_signature(&raw);
    }
    let raw = match body {
        _ if kind == SymKind::Method && raw.starts_with(['-', '+']) => &method_header(&raw),
        Some(_) => raw.as_ref(),
        None if kind.is_callable() && is_c_family_path(path) => prototype_header(&raw),
        None if path.ends_with(".rs") => rust_header(&raw),
        None if declares_without_body(path) => first_header(&raw),
        None => raw.split(['{', '\n']).next().unwrap_or_default(),
    };
    let bare = [".java", ".cs", ".swift"]
        .iter()
        .any(|suffix| path.ends_with(suffix))
        .then(|| without_comments(raw));
    let raw = bare.as_deref().unwrap_or(raw);
    let plain = path.ends_with(".cs").then(|| without_directives(raw));
    let raw = plain.as_deref().unwrap_or(raw);
    let text = if path.ends_with(".rs") {
        tidy_rust_brackets(&facts::normalize_space(raw))
    } else {
        normalized_header(raw, path.ends_with(".py") || path.ends_with(".pyi"))
    };
    text.trim_end_matches(|ch: char| ch == '{' || ch == ';' || ch.is_whitespace())
        .trim_end_matches(" =")
        .to_owned()
}

/// Languages with declarations that have no body: methods of interfaces, abstract ones, prototypes.
fn declares_without_body(path: &str) -> bool {
    use crate::domain::filetype::{Ambiguous, Detection, FileType, detect};
    matches!(
        detect(path.rsplit('/').next().unwrap_or(path)),
        // `.h` and `.m`.
        Detection::Ambiguous(Ambiguous::Header | Ambiguous::M)
            | Detection::Known(
                FileType::C
                    | FileType::Cpp
                    | FileType::ObjC
                    | FileType::CSharp
                    | FileType::Dart
                    | FileType::Groovy
                    | FileType::Java
                    | FileType::Kotlin
                    | FileType::Php
                    | FileType::Rust
                    | FileType::Scala
                    | FileType::Swift
            )
    )
}

fn is_c_family_path(path: &str) -> bool {
    use crate::domain::filetype::{Ambiguous, Detection, FileType, detect};
    matches!(
        detect(path.rsplit('/').next().unwrap_or(path)),
        Detection::Ambiguous(Ambiguous::Header | Ambiguous::M)
            | Detection::Known(FileType::C | FileType::Cpp | FileType::ObjC)
    )
}

/// The header of a function without a body in C and C++, whose result can have a line of its own.
pub(in crate::extract) fn prototype_header(text: &str) -> &str {
    let header = first_header(text);
    let open = match text.find('(') {
        Some(open) if !header.contains('(') => open,
        _ => return header,
    };
    &text[..open + first_header(&text[open..]).len()]
}

/// The header of an item of Rust without a body. `type Rows<T> =` goes on in the next line.
pub(in crate::extract) fn rust_header(text: &str) -> &str {
    let header = first_header(text);
    if header.trim_end().ends_with('=') && !text.contains('{') {
        return text;
    }
    header
}

/// The header of a declaration without a body: its annotations and the line behind them, up to a
/// brace. A parameter list goes on over the ends of lines.
pub(in crate::extract) fn first_header(text: &str) -> &str {
    let bytes = text.as_bytes();
    let line = || text.split(['{', '\n']).next().unwrap_or_default();
    let closing = |open: usize| {
        let mut depth = 0_usize;
        let mut at = open;
        while at < bytes.len() {
            match bytes[at] {
                b'(' | b'[' => depth += 1,
                b')' | b']' => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(at + 1);
                    }
                }
                b'"' => at = quoted(bytes, at)?,
                _ => {}
            }
            at += 1;
        }
        None
    };
    let blank = |mut at: usize| {
        while bytes.get(at).is_some_and(u8::is_ascii_whitespace) {
            at += 1;
        }
        at
    };
    let mut at = 0;
    loop {
        let next = match bytes.get(at) {
            Some(b'@') if !text[at..].starts_with("@interface") => {
                let word = |byte: &u8| byte.is_ascii_alphanumeric() || b"_.:$".contains(byte);
                let name = bytes[at + 1..].iter().take_while(|byte| word(byte)).count();
                let mut end = at + 1 + name;
                // `@Native<Int Function(Int)>()`
                if bytes.get(end) == Some(&b'<') {
                    let mut depth = 0_usize;
                    let close = bytes[end..].iter().position(|&byte| {
                        depth += usize::from(byte == b'<');
                        depth -= usize::from(byte == b'>');
                        depth == 0
                    });
                    end += close.map_or(0, |close| close + 1);
                }
                match bytes.get(end) {
                    Some(b'(') => closing(end),
                    _ => (name > 0).then_some(end),
                }
            }
            Some(b'#') if bytes.get(at + 1) == Some(&b'[') => closing(at + 1),
            Some(b'[') => closing(at),
            _ => None,
        };
        let Some(next) = next.map(blank).filter(|&next| next < bytes.len()) else {
            break;
        };
        at = next;
    }
    let (mut depth, mut value) = (0_usize, false);
    while at < bytes.len() {
        match bytes[at] {
            b'(' | b'[' if !value => depth += 1,
            b')' | b']' => depth = depth.saturating_sub(1),
            b'=' if depth == 0 => value = true,
            b'{' | b'\n' if depth == 0 => return &text[..at],
            b'"' => match quoted(bytes, at) {
                Some(end) => at = end,
                None => return line(),
            },
            _ => {}
        }
        at += 1;
    }
    if depth == 0 { text } else { line() }
}

/// A declaration of C# without `#if FEATURE` and `#endif` between its lines.
pub(in crate::extract) fn without_directives(header: &str) -> std::borrow::Cow<'_, str> {
    let directive = |line: &str| {
        let word = line.trim_start().strip_prefix('#');
        word.is_some_and(|word| {
            word.trim_start()
                .starts_with(|ch: char| ch.is_ascii_lowercase())
        })
    };
    if !header.contains('#') || !header.lines().any(directive) {
        return header.into();
    }
    let kept = header.split_inclusive('\n').filter(|line| !directive(line));
    kept.collect::<String>().into()
}

/// A header of Java or C# without its comments, whose commas would count as parameters.
pub(in crate::extract) fn without_comments(header: &str) -> std::borrow::Cow<'_, str> {
    if !header.contains("//") && !header.contains("/*") {
        return header.into();
    }
    let bytes = header.as_bytes();
    let mut kept = String::with_capacity(header.len());
    let (mut from, mut at) = (0, 0);
    while at < bytes.len() {
        let length = match bytes[at] {
            b'"' => {
                at = quoted(bytes, at).map_or(bytes.len(), |end| end + 1);
                continue;
            }
            b'/' if bytes.get(at + 1) == Some(&b'/') => header[at..].find('\n'),
            b'/' if bytes.get(at + 1) == Some(&b'*') => {
                header[at..].find("*/").map(|close| close + 2)
            }
            _ => {
                at += 1;
                continue;
            }
        };
        kept.push_str(&header[from..at]);
        kept.push(' ');
        at = length.map_or(bytes.len(), |length| at + length);
        from = at;
    }
    kept.push_str(&header[from..]);
    kept.into()
}

/// The end quote of the string that starts at `open`, on the same line.
fn quoted(bytes: &[u8], open: usize) -> Option<usize> {
    let mut at = open + 1;
    while at < bytes.len() {
        match bytes[at] {
            b'\\' => at += 1,
            b'"' => return Some(at),
            b'\n' => return None,
            _ => {}
        }
        at += 1;
    }
    None
}

/// The head of an Objective-C method, whose selector may stand on several lines.
pub(super) fn method_header(text: &str) -> String {
    use super::fast::lexer::{Lexer, Tok};
    let mut head = String::new();
    let mut from = 0;
    for token in Lexer::new(text.as_bytes()) {
        let (start, end) = (token.start as usize, token.end as usize);
        if matches!(token.kind, Tok::LineComment | Tok::BlockComment) {
            head.push_str(&text[from..start]);
            from = end;
        } else if matches!(&text[start..end], "{" | ";") {
            head.push_str(&text[from..start]);
            return head;
        }
    }
    head.push_str(&text[from..]);
    head
}

/// The parameter list and results form one Go contract. A clipped suffix can turn a
/// callback's result into the enclosing function's result. Keep the whole header or
/// mark it unavailable. A method without a body can still span several lines.
pub(in crate::extract) fn go_signature(raw: &str) -> String {
    const LIMIT: usize = 512;
    let mut cleaned = String::new();
    let mut start = 0;
    if raw.contains('/') {
        use super::fast::lexer::{Lexer, Tok};
        for token in Lexer::new(raw.as_bytes()) {
            if matches!(token.kind, Tok::LineComment | Tok::BlockComment) {
                cleaned.push_str(&raw[start..token.start as usize]);
                cleaned.push(' ');
                start = token.end as usize;
            }
        }
    }
    let header = if start == 0 {
        raw
    } else {
        cleaned.push_str(&raw[start..]);
        &cleaned
    };
    let text = tidy_brackets(&facts::normalize_space(header));
    if text.len() > LIMIT && text.chars().nth(LIMIT).is_some() {
        return "…".to_owned();
    }
    text
}

/// Strip Python comments before folding newlines. Otherwise the comment
/// becomes part of the next parameter or consumes the signature budget.
pub(in crate::extract) fn normalized_header(raw: &str, python: bool) -> String {
    if python && raw.contains('#') {
        #[cfg(feature = "lang-python")]
        {
            use super::fast::lexer::{Lexer, Tok};
            let mut cleaned = String::new();
            let mut start = 0;
            for token in Lexer::new_py(raw.as_bytes()) {
                if token.bad {
                    return tidy_brackets(&facts::normalize_space(raw));
                }
                if token.kind == Tok::LineComment {
                    cleaned.push_str(&raw[start..token.start as usize]);
                    start = token.end as usize;
                }
            }
            if start != 0 {
                cleaned.push_str(&raw[start..]);
                return tidy_brackets(&facts::normalize_space(&cleaned));
            }
        }
    }
    tidy_brackets(&facts::normalize_space(raw))
}

/// JavaScript, TypeScript or a component file whose scripts are one of them.
fn is_javascript_path(path: &str) -> bool {
    path.rsplit('.').next().is_some_and(|extension| {
        [
            "js", "jsx", "mjs", "cjs", "ts", "tsx", "mts", "cts", "ets", "vue", "svelte", "astro",
            "html", "htm",
        ]
        .iter()
        .any(|candidate| extension.eq_ignore_ascii_case(candidate))
    })
}

/// Where the header of a definition ends at a body.
fn header_end(node: Node, source: &[u8], kind: SymKind) -> Option<usize> {
    if kind == SymKind::Option {
        return node
            .child_by_field_name("value")
            .and_then(|value| value.child_by_field_name("body"))
            .map(|body| body.start_byte());
    }
    body_start(node, source)
}

/// Header of a JavaScript or TypeScript definition, up to the body of the function it names.
#[cfg(any(feature = "lang-typescript", feature = "lang-javascript"))]
fn script_signature(node: Node, source: &[u8], kind: SymKind) -> Option<String> {
    let text = |from: usize, to: usize| std::str::from_utf8(&source[from..to]).ok();
    let body = header_end(node, source, kind);
    let value = value_body(node).unwrap_or(node.end_byte());
    let header = text(node.start_byte(), body.unwrap_or(value))?;
    let rest = match body {
        Some(_) => None,
        None => Some(text(value, node.end_byte())?),
    };
    Some(super::lang::typescript::header(header, rest, kind))
}

/// Where the body of the function starts that a JavaScript or TypeScript name is bound to.
#[cfg(any(feature = "lang-typescript", feature = "lang-javascript"))]
fn value_body(node: Node) -> Option<usize> {
    let field = match node.kind() {
        "variable_declarator" | "public_field_definition" | "field_definition" => "value",
        "assignment_expression" => "right",
        _ => return None,
    };
    node.child_by_field_name(field)
        .filter(|value| {
            matches!(
                value.kind(),
                "arrow_function" | "function_expression" | "class"
            )
        })
        .and_then(|value| value.child_by_field_name("body"))
        .map(|body| body.start_byte())
}

/// The parser's body boundary, or the opening brace of a Go structural type.
fn body_start(node: Node, source: &[u8]) -> Option<usize> {
    let mut walker = node.walk();
    // Pascal has its variables and nested routines between the head and the body.
    if node.kind() == "defProc"
        && let Some(header) = node.child_by_field_name("header")
    {
        return Some(header.end_byte());
    }
    // Rust enum variants: the `body` field is the tuple shape `(T0, T1)`, part of the
    // constructor shape rather than a cut boundary; struct variants still cut at `{`.
    if node.kind() != "enum_variant"
        && let Some(body) = node.child_by_field_name("body")
    {
        return Some(body.start_byte());
    }
    node.named_children(&mut walker)
        .find(|child| child.kind().ends_with("_body") && child.kind() != "type_body")
        .map(|body| body.start_byte())
        .or_else(|| {
            node.child_by_field_name("type")
                .filter(|child| matches!(child.kind(), "struct_type" | "interface_type"))
                .and_then(|child| first_brace(child, source))
        })
}

/// Complete header tokens, ignoring formatting and comments but preserving literal contents.
/// Unknown boundaries and malformed declarations stay unknown rather than compare as equal.
pub(in crate::extract) fn signature_identity(node: Node, source: &[u8]) -> Option<String> {
    signature_identity_with_exclusion(node, source, None)
}

/// A separately encoded property key is excluded without altering the remaining source tokens.
#[cfg(feature = "lang-typescript")]
pub(in crate::extract) fn signature_identity_without_node(
    node: Node,
    source: &[u8],
    excluded: Node,
) -> Option<String> {
    signature_identity_with_exclusion(node, source, Some(excluded.id()))
}

fn signature_identity_with_exclusion(
    node: Node,
    source: &[u8],
    excluded: Option<usize>,
) -> Option<String> {
    if node.has_error() || node.is_missing() {
        return None;
    }
    let mut walker = node.walk();
    let header = if matches!(node.kind(), "function_definition" | "macro_definition") {
        node.named_children(&mut walker)
            .find(|child| child.kind() == "signature")
            .map(|child| child.end_byte())
    } else {
        None
    };
    let end = header.or_else(|| body_start(node, source)).or_else(|| {
        (node.kind().ends_with("signature") || node.kind().ends_with("signature_item"))
            .then_some(node.end_byte())
    })?;
    let mut identity = node.kind().to_owned();
    let mut cursor = node.walk();
    loop {
        let current = cursor.node();
        let kind = current.kind();
        let literal = kind.contains("string")
            || kind.contains("char_literal")
            || kind.contains("rune_literal")
            || kind.contains("regex");
        let interpolated = if literal {
            let mut children = current.walk();
            current.named_children(&mut children).any(|child| {
                child.kind().contains("interpolation") || child.kind().contains("substitution")
            })
        } else {
            false
        };
        let atomic = current.child_count() == 0 || (literal && !interpolated);
        let within = current.start_byte() < end;
        let comment = kind.contains("comment");
        let skip = excluded.is_some_and(|id| id == current.id());
        if within && !comment && !skip && atomic && current.end_byte() <= end {
            let fragment =
                std::str::from_utf8(source.get(current.start_byte()..current.end_byte())?).ok()?;
            identity.push(':');
            identity.push_str(&fragment.len().to_string());
            identity.push(':');
            identity.push_str(fragment);
        }
        if within && !comment && !skip && !atomic && cursor.goto_first_child() {
            continue;
        }
        while !cursor.goto_next_sibling() {
            if !cursor.goto_parent() {
                return Some(identity);
            }
        }
    }
}

/// A signature over `max` characters keeps its parameter list whole: each parameter shrinks to
/// its label and name (`for _`, `columns = …`), so the parameter count and the defaults survive
/// clipping. Shorter signatures stay as written.
pub(in crate::extract) fn compact_parameters(signature: &str, name: &str, max: usize) -> String {
    compact_signature(signature, name, max, name_of_parameter)
}

/// Ruby: `key:` has to be given, `key: …` can be; `*rows`, `**`, `&` and `...` stay as they are.
pub(in crate::extract) fn compact_ruby_parameters(
    signature: &str,
    name: &str,
    max: usize,
) -> String {
    compact_signature(signature, name, max, |parameter| {
        if parameter.starts_with(['*', '&', '(']) || parameter == "..." {
            return parameter.to_owned();
        }
        match parameter.split_once(':') {
            Some((key, value)) if key.chars().all(|ch| ch.is_alphanumeric() || ch == '_') => {
                let given = if value.trim().is_empty() { "" } else { " …" };
                format!("{key}:{given}")
            }
            _ => name_of_parameter(parameter),
        }
    })
}

/// Elixir and Erlang: `row` of `%{id: id} = row`, `opts \\ …` of a parameter with a default and `_`
/// of a pattern without a name. Only `elixir` has defaults.
pub(in crate::extract) fn compact_patterns(
    signature: &str,
    name: &str,
    max: usize,
    elixir: bool,
) -> String {
    if signature.chars().count() <= max {
        return signature.to_owned();
    }
    // Behind the bracket of the declared name, a whole word: `'pay-all'(` of Erlang is quoted.
    let open = crate::domain::places::places(signature, name).find_map(|(start, _)| {
        let whole = !signature[..start].ends_with(|ch: char| ch.is_alphanumeric() || ch == '_');
        let rest = &signature[start + name.len()..];
        let list = rest.strip_prefix('\'').unwrap_or(rest).strip_prefix('(')?;
        whole.then(|| signature.len() - list.len())
    });
    let Some((open, (parameters, close))) =
        open.and_then(|open| Some((open, pattern_names(&signature[open..], elixir)?)))
    else {
        return signature.to_owned();
    };
    format!(
        "{}{}{}",
        &signature[..open],
        parameters.join(", "),
        &signature[open + close..]
    )
}

/// The short forms of the parameters in front of the `)` that ends `list`, and its place. Brackets,
/// quotes and characters (`?(`, `?\\` of Elixir, `$,` of Erlang) hold no separator.
fn pattern_names(list: &str, elixir: bool) -> Option<(Vec<String>, usize)> {
    let bytes = list.as_bytes();
    let is_word = |byte: u8| byte.is_ascii_alphanumeric() || byte == b'_' || byte >= 0x80;
    let is_name = |text: &&str| !text.is_empty() && text.bytes().all(is_word);
    let mark = if elixir { b'?' } else { b'$' };
    let mut found = Vec::new();
    let (mut depth, mut start, mut at) = (0_usize, 0_usize, 0_usize);
    let (mut equals, mut default): (Option<usize>, Option<usize>) = (None, None);
    while let Some(&byte) = bytes.get(at) {
        let doubled = bytes.get(at + 1) == Some(&byte);
        match byte {
            b'"' | b'\'' => {
                at += 1;
                while bytes.get(at).is_some_and(|&inside| inside != byte) {
                    at += if bytes[at] == b'\\' { 2 } else { 1 };
                }
            }
            // `valid?` is a name.
            _ if byte == mark && at.checked_sub(1).is_none_or(|last| !is_word(bytes[last])) => {
                at += if bytes.get(at + 1) == Some(&b'\\') {
                    2
                } else {
                    1
                };
            }
            b'<' if doubled => {
                depth += 1;
                at += 1;
            }
            b'>' if doubled && depth > 0 => {
                depth -= 1;
                at += 1;
            }
            b'(' | b'[' | b'{' => depth += 1,
            b',' | b')' if depth == 0 => {
                let pattern = &list[start..default.unwrap_or(at)];
                let sides = match equals {
                    Some(equals) => [&list[start..equals], &pattern[equals + 1 - start..]],
                    None => [pattern, ""],
                };
                let named = sides.map(str::trim).into_iter().find(is_name);
                let value = if default.is_some() { " \\\\ …" } else { "" };
                if !pattern.trim().is_empty() {
                    found.push(format!("{}{value}", named.unwrap_or("_")));
                }
                if byte == b')' {
                    return Some((found, at));
                }
                (start, equals, default) = (at + 1, None, None);
            }
            b')' | b']' | b'}' => depth = depth.saturating_sub(1),
            b'\\' if elixir && doubled && depth == 0 => {
                default.get_or_insert(at);
                at += 1;
            }
            b'=' if depth == 0 && default.is_none() => {
                equals.get_or_insert(at);
            }
            _ => {}
        }
        at += 1;
    }
    None
}

/// Python stars belong to the call contract, even without an annotation.
/// On very long lists reserve space for separators and variadic names that
/// would otherwise disappear past the clip, marking omitted runs explicitly.
pub(in crate::extract) fn compact_python_parameters(
    signature: &str,
    name: &str,
    max: usize,
) -> String {
    let compact = compact_signature(signature, name, max, |parameter| {
        if parameter.starts_with('*') || parameter == "/" {
            return parameter
                .split(':')
                .next()
                .unwrap_or(parameter)
                .trim_end()
                .to_owned();
        }
        name_of_parameter(parameter)
    });
    if compact.len() <= max || !compact.contains(['*', '/']) {
        return compact;
    }
    let Some((head, rest)) = compact.split_once('(') else {
        return compact;
    };
    let Some((params, suffix)) = rest.split_once(')') else {
        return compact;
    };
    let length = head.chars().count() + params.chars().count() + 2;
    if length <= max || !params.contains(['*', '/']) || params.contains(['(', ':']) {
        return compact;
    }
    let dense = params.replace(" = …", "=…").replace(", ", ",");
    let mut length = head.chars().count() + dense.chars().count() + 2;
    if length <= max {
        return format!("{head}({dense}){suffix}");
    }
    let mut parts: Vec<_> = dense.split(',').collect();
    for i in (0..parts.len()).rev() {
        if length <= max {
            break;
        }
        if parts[i].starts_with('*') || parts[i] == "/" {
            continue;
        }
        length -= parts[i].chars().count();
        if parts.get(i + 1) == Some(&"…") {
            parts.remove(i);
            length -= 1;
        } else {
            parts[i] = "…";
            length += 1;
        }
    }
    format!("{head}({})", parts.join(","))
}

/// The same for languages that tell overloads apart by types: each parameter shrinks to its type.
#[cfg(any(feature = "lang-java", feature = "lang-csharp"))]
pub(in crate::extract) fn compact_types(signature: &str, name: &str, max: usize) -> String {
    let typed = compact_signature(signature, name, max, type_of_parameter);
    if typed.chars().count() <= max {
        return typed;
    }
    compact_signature(signature, name, max, |parameter| {
        let typed = type_of_parameter(parameter);
        match (typed.find('<'), typed.rfind('>')) {
            (Some(open), Some(close)) if open < close => {
                format!("{}{}", &typed[..open], &typed[close + 1..])
            }
            _ => typed,
        }
    })
}

fn compact_signature(
    signature: &str,
    name: &str,
    max: usize,
    shrink: fn(&str) -> String,
) -> String {
    // Annotations go first: `@SuppressWarnings({"unchecked"})` tells less than a parameter type.
    let plain = (signature.len() > max && signature.starts_with(['@', '[']))
        .then(|| without_annotations(signature));
    let signature = plain.unwrap_or(signature);
    if signature.chars().count() <= max {
        return signature.to_owned();
    }
    // The declared name, not a type that contains it: a whole word followed by `(` or `<`.
    let bytes = signature.as_bytes();
    let Some(name_end) = crate::domain::places::places(signature, name)
        .map(|(start, _)| (start, start + name.len()))
        .find(|&(start, end)| {
            (start == 0 || !(bytes[start - 1].is_ascii_alphanumeric() || bytes[start - 1] == b'_'))
                && matches!(bytes.get(end), Some(b'(' | b'<'))
        })
        .map(|(_, end)| end)
    else {
        return signature.to_owned();
    };
    let rest = &signature[name_end..];
    // Generic parameters (`<T: P>`) stay; the list starts at the first `(` after them.
    let Some(open) = rest.find('(').map(|offset| name_end + offset) else {
        return signature.to_owned();
    };
    shrink_list(signature, open, shrink)
}

/// `label name` of `label name: Type = value` and `name` of `Type name = value`.
fn name_of_parameter(parameter: &str) -> String {
    let head = match top_level_byte(parameter, b':') {
        // `label name: Type` (Swift, Kotlin, TypeScript, Python, Rust).
        Some(colon) => parameter[..colon].trim(),
        // `Type name` (Java, C#, C, C++): the last word.
        None => {
            let before_default = top_level_byte(parameter, b'=')
                .map_or(parameter, |equals| parameter[..equals].trim());
            // `int (*compare)(const void *, const void *)`
            let pointed = ["(*", "(^"]
                .iter()
                .find_map(|mark| before_default.split_once(mark))
                .and_then(|(_, name)| name.trim_start_matches(['*', ' ']).split_once(')'))
                .filter(|(name, behind)| !name.is_empty() && behind.starts_with('('));
            if let Some((name, _)) = pointed {
                return with_default(parameter, name);
            }
            // `const Path, Name: string` of Pascal: the first of a group has no type of its own.
            let grouped = ["const ", "var ", "out "]
                .iter()
                .find_map(|word| before_default.strip_prefix(word))
                .is_some_and(|name| !name.contains([' ', '*', '&']));
            if grouped {
                return with_default(parameter, before_default);
            }
            before_default
                .rsplit(|ch: char| ch.is_whitespace() || ch == '*' || ch == '&')
                .next()
                .unwrap_or(before_default)
        }
    };
    with_default(parameter, head)
}

/// `Type` of `@Named("a") final Type name` and `[Caller] Type name = value`.
#[cfg(any(feature = "lang-java", feature = "lang-csharp"))]
fn type_of_parameter(parameter: &str) -> String {
    let written = without_annotations(parameter);
    let written = top_level_byte(written, b'=').map_or(written, |equals| written[..equals].trim());
    let written = written.strip_prefix("final ").unwrap_or(written);
    let mut depth = 0_i32;
    let name = written.char_indices().rev().find(|&(_, ch)| {
        match ch {
            '>' | ']' | ')' => depth += 1,
            '<' | '[' | '(' => depth -= 1,
            _ => {}
        }
        depth == 0 && ch.is_whitespace()
    });
    with_default(
        parameter,
        name.map_or(written, |(at, _)| written[..at].trim_end()),
    )
}

fn with_default(parameter: &str, head: &str) -> String {
    if top_level_byte(parameter, b'=').is_some() {
        format!("{head} = …")
    } else {
        head.to_owned()
    }
}

/// The signature behind the annotations or decorators in front of it.
fn without_annotations(signature: &str) -> &str {
    let mut rest = signature;
    // `[Obsolete("x")] public void Run()` in C#.
    while rest.starts_with('[') {
        let mut depth = 0_usize;
        let Some(end) = rest.find(|ch| {
            match ch {
                '[' => depth += 1,
                ']' => depth -= 1,
                _ => {}
            }
            depth == 0
        }) else {
            return rest;
        };
        // This one decides which overload a call runs.
        if rest[..end].contains("OverloadResolutionPriority(") {
            return rest;
        }
        rest = rest[end + 1..].trim_start();
    }
    while let Some(annotation) = rest.strip_prefix('@') {
        let name = annotation
            .find(|ch: char| !(ch.is_alphanumeric() || matches!(ch, '_' | '.' | ':')))
            .unwrap_or(annotation.len());
        let mut behind = &annotation[name..];
        // `@interface Row` declares an annotation.
        if &annotation[..name] == "interface" {
            break;
        }
        if behind.starts_with('(') {
            let (mut depth, mut quoted) = (0_usize, false);
            let Some(end) = behind.find(|ch| {
                match ch {
                    '"' => quoted = !quoted,
                    '(' if !quoted => depth += 1,
                    ')' if !quoted => depth -= 1,
                    _ => {}
                }
                depth == 0
            }) else {
                return rest;
            };
            behind = &behind[end + 1..];
        }
        rest = behind.trim_start();
    }
    if rest.is_empty() { signature } else { rest }
}

/// `signature` with the parameters behind the bracket at `open` shrunk to labels and names.
#[cfg(any(feature = "lang-typescript", feature = "lang-javascript"))]
pub(in crate::extract) fn compact_list(signature: &str, open: usize) -> String {
    shrink_list(signature, open, name_of_parameter)
}

fn shrink_list(signature: &str, open: usize, shrink: fn(&str) -> String) -> String {
    let mut depth = 0i32;
    let mut close = None;
    let mut cuts = vec![open + 1];
    let mut quote: Option<char> = None;
    for (offset, ch) in signature[open + 1..].char_indices() {
        let index = open + 1 + offset;
        // Default values may be strings with brackets or commas (`separator: String = ", "`).
        if let Some(open_quote) = quote {
            if ch == open_quote && !signature[..index].ends_with('\\') {
                quote = None;
            }
            continue;
        }
        if ch == '"' || ch == '\'' && !is_lifetime(signature, index) {
            quote = Some(ch);
            continue;
        }
        match ch {
            '(' | '[' | '{' | '<' => depth += 1,
            ')' if depth == 0 => {
                close = Some(index);
                break;
            }
            ')' | ']' | '}' => depth -= 1,
            '>' if !signature[..index].ends_with('-') && !signature[..index].ends_with('=') => {
                depth -= 1
            }
            // `const Path: string; Size: Integer` of Pascal.
            ',' | ';' if depth == 0 => cuts.push(index + 1),
            _ => {}
        }
    }
    let Some(close) = close else {
        return signature.to_owned();
    };
    cuts.push(close + 1);
    let mut short = signature[..=open].to_owned();
    let mut separator = "";
    for pair in cuts.windows(2) {
        let end = pair[1] - 1;
        let parameter = signature[pair[0]..end].trim();
        if !parameter.is_empty() {
            short.push_str(separator);
            short.push_str(&shrink(parameter));
            separator = if signature[end..].starts_with(';') {
                "; "
            } else {
                ", "
            };
        }
    }
    short + &signature[close..]
}

/// Whether the `'` at `at` begins a lifetime of Rust: `&'a Row`, `Input<'_>`, `dyn Row + 'static`.
fn is_lifetime(signature: &str, at: usize) -> bool {
    let word = signature[at + 1..]
        .bytes()
        .take_while(|&byte| byte.is_ascii_alphanumeric() || byte == b'_')
        .count();
    let before = signature[..at].trim_end();
    word > 0
        && !signature[at + 1 + word..].starts_with('\'')
        && before.ends_with(['&', '<', '+', ','])
        && signature.contains("fn ")
}

/// Byte offset of `wanted` outside brackets and string quotes.
fn top_level_byte(text: &str, wanted: u8) -> Option<usize> {
    let mut depth = 0i32;
    let mut quote: Option<u8> = None;
    for (index, byte) in text.bytes().enumerate() {
        if let Some(open_quote) = quote {
            if byte == open_quote {
                quote = None;
            }
            continue;
        }
        if byte == b'"' || byte == b'\'' {
            quote = Some(byte);
            continue;
        }
        match byte {
            b'(' | b'[' | b'{' | b'<' => depth += 1,
            // `(String) -> String`, `row => row.id`
            b'>' if index > 0 && matches!(text.as_bytes()[index - 1], b'-' | b'=') => {}
            b')' | b']' | b'}' | b'>' => depth -= 1,
            _ if byte == wanted && depth == 0 => return Some(index),
            _ => {}
        }
    }
    None
}

/// Removes the spaces and trailing commas that line breaks leave inside brackets.
pub(in crate::extract) fn tidy_brackets(text: &str) -> String {
    tidy_spacing(text, false)
}

/// In Rust the comma in `(T,)` is part of the type. Only the closing
/// parenthesis of the function's parameter list can lose that comma.
pub(in crate::extract) fn tidy_rust_brackets(text: &str) -> String {
    let mut out = tidy_spacing(text, true);
    if out.contains(",)")
        && let Some(start) = out.find("fn ")
    {
        let mut depth = 0_usize;
        for (at, byte) in out.bytes().enumerate().skip(start) {
            match byte {
                b'(' | b'<' => depth += 1,
                b'>' if !out[..at].ends_with('-') => depth = depth.saturating_sub(1),
                b')' if depth == 1 => {
                    if out[..at].ends_with(',') {
                        out.remove(at - 1);
                    }
                    break;
                }
                b')' => depth = depth.saturating_sub(1),
                _ => {}
            }
        }
    }
    out
}

fn tidy_spacing(text: &str, keep_commas: bool) -> String {
    let mut out = text.to_owned();
    for (from, to) in [
        ("( ", "("),
        (" )", ")"),
        (",)", ")"),
        ("[ ", "["),
        (" ]", "]"),
        (",]", "]"),
        (" ,", ","),
    ] {
        if keep_commas && from == ",)" {
            continue;
        }
        while out.contains(from) {
            out = out.replace(from, to);
        }
    }
    out
}

fn first_brace(node: Node, source: &[u8]) -> Option<usize> {
    source[node.start_byte()..node.end_byte()]
        .iter()
        .position(|&byte| byte == b'{')
        .map(|offset| node.start_byte() + offset)
}

/// The node whose preceding siblings carry doc comments and decorations: a wrapper that starts
/// on the same line (Go `type_declaration` around `type_spec`) is used instead.
pub(super) fn anchor(node: Node) -> Node {
    let mut anchor = node;
    while let Some(parent) = anchor.parent() {
        let wrapper = parent.start_position().row == node.start_position().row
            && parent.named_child_count() == 1
            && parent.parent().is_some();
        if !wrapper {
            break;
        }
        anchor = parent;
    }
    anchor
}

fn decorations(node: Node, source: &[u8]) -> String {
    let mut parts = Vec::new();
    let mut current = anchor(node).prev_named_sibling();
    while let Some(sibling) = current {
        let kind = sibling.kind();
        if kind.contains("attribute") || kind.contains("decorator") || kind.contains("annotation") {
            parts.push(sibling.utf8_text(source).unwrap_or_default());
        } else if !kind.contains("comment") {
            break;
        }
        current = sibling.prev_named_sibling();
    }
    parts.reverse();
    parts.join(" ")
}

/// Leading comments of the file before its first other node: module or package documentation.
fn file_doc(root: Node, source: &[u8]) -> String {
    if let Some(docstring) = docstring(root, source) {
        return facts::clip_space(&docstring, 400);
    }
    let mut lines: Vec<String> = Vec::new();
    for index in 0..root.named_child_count() {
        let Some(child) = root.named_child(index as u32) else {
            break;
        };
        if !child.kind().contains("comment") {
            break;
        }
        let text = child.utf8_text(source).unwrap_or_default();
        if text.starts_with("#!") {
            continue;
        }
        lines.push(strip_comment(
            text.trim_start_matches("//!").trim_start_matches("/*!"),
        ));
    }
    facts::clip_space(&lines.join(" "), 400)
}

/// First sentence of the comment block directly above the definition.
/// The line of the last visible byte of a node; a `#define` takes line breaks behind it in.
fn last_line(node: Node, source: &[u8]) -> u32 {
    let text = &source[node.byte_range()];
    let behind = &text[text.trim_ascii_end().len()..];
    let breaks = memchr::memchr_iter(b'\n', behind).count();
    (node.end_position().row - breaks) as u32 + 1
}

/// Whether the node stands in a C, C++ or Objective-C file.
fn is_c_family(node: Node) -> bool {
    let mut root = node;
    while let Some(parent) = root.parent() {
        root = parent;
    }
    root.kind() == "translation_unit"
}

/// A comment behind code on its line belongs to that code, not to what the next lines declare:
/// `const FIRST = 1; // of all`. Comments that are documentation by their form document what
/// follows. `end` is the last line of the comment, `next` the first of what stands below it.
pub(super) fn trails_code(source: &[u8], start: usize, end: u32, next: u32) -> bool {
    let text = &source[start..];
    let documents = text.starts_with(b"///") && !text.starts_with(b"////")
        || text.starts_with(b"/**") && !text.starts_with(b"/**/");
    if end >= next || documents {
        return false;
    }
    let line = memchr::memrchr(b'\n', &source[..start]).map_or(0, |at| at + 1);
    let mut before = source[line..start].trim_ascii();
    while let Some(comment) = before.strip_suffix(b"*/") {
        let Some(open) = memchr::memmem::rfind(comment, b"/*") else {
            return false;
        };
        before = comment[..open].trim_ascii_end();
    }
    !before.is_empty()
}

/// The comments above a definition. For `template <class T> struct row;` and for the type in
/// `struct row { .. } first;` they may stand above the whole.
fn doc_comment(node: Node, source: &[u8], python: bool) -> String {
    let mut node = node;
    loop {
        let doc = own_comment(node, source, python);
        let around = node.parent().filter(|parent| match parent.kind() {
            "template_declaration" => true,
            "declaration" | "type_definition" | "field_declaration" | "function_definition" => {
                parent.child_by_field_name("type") == Some(node)
            }
            _ => false,
        });
        match around {
            Some(parent) if doc.is_empty() => node = parent,
            _ => return doc,
        }
    }
}

fn own_comment(node: Node, source: &[u8], python: bool) -> String {
    let anchor = anchor(node);
    let mut expected_row = anchor.start_position().row;
    let mut lines: Vec<String> = Vec::new();
    // A comment in front of the first statement of a block stands outside the statement list.
    let mut current = anchor.prev_named_sibling().or_else(|| {
        let list = anchor.parent()?;
        let lists = [
            "statement_list",
            "statements",
            "body_statement",
            "block_body",
            "then",
        ];
        (lists.contains(&list.kind()) || python && list.kind() == "block")
            .then(|| list.prev_named_sibling())?
    });
    while let Some(sibling) = current {
        let kind = sibling.kind();
        let end_row = sibling.end_position().row;
        let decoration = kind.contains("attribute")
            || kind.contains("decorator")
            // `-spec load(integer()) -> row().` of Erlang
            || kind == "spec";
        if !(kind.contains("comment") || decoration) || end_row + 1 < expected_row {
            break;
        }
        if kind.contains("comment") {
            let start = sibling.start_position();
            // A comment behind code on its line belongs to that code.
            if !source[sibling.start_byte() - start.column..sibling.start_byte()]
                .iter()
                .all(u8::is_ascii_whitespace)
                && (python || is_c_family(sibling))
            {
                break;
            }
            let text = sibling.utf8_text(source).unwrap_or_default();
            if text.starts_with("//!") || text.starts_with("/*!") {
                break;
            }
            let trails = trails_code(
                source,
                sibling.start_byte(),
                end_row as u32,
                expected_row as u32,
            );
            if !trails && (sibling.start_byte() != 0 || !text.starts_with("#!")) {
                lines.push(strip_comment(text));
            }
        }
        expected_row = sibling.start_position().row;
        current = sibling.prev_named_sibling();
    }
    lines.reverse();
    if lines.is_empty()
        && let Some(docstring) = node
            .child_by_field_name("body")
            .and_then(|body| docstring(body, source))
    {
        return facts::first_sentence(&docstring);
    }
    facts::first_sentence(&lines.join(" "))
}

/// A string literal as the first statement of a body or module (Python docstrings).
fn docstring(body: Node, source: &[u8]) -> Option<String> {
    let first = body.named_child(0)?;
    if first.kind() != "expression_statement" {
        return None;
    }
    let string = first.named_child(0)?;
    if string.kind() != "string" {
        return None;
    }
    let text = string.utf8_text(source).ok()?;
    Some(text.trim_matches(|ch| ch == '"' || ch == '\'').to_owned())
}

pub(super) fn strip_comment(text: &str) -> String {
    text.lines()
        .map(|line| {
            line.trim()
                .trim_start_matches("///")
                .trim_start_matches("//")
                .trim_start_matches("/**")
                .trim_start_matches("/*")
                .trim_end_matches("*/")
                .trim_start_matches('*')
                .trim_start_matches('#')
                .trim_start_matches("--")
                .trim()
        })
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg(feature = "lang-python")]
    fn comments_do_not_replace_python_parameter_names() {
        let raw = "def f(x='#,', /, # note: ignored\n *, # note\n keep: bool = True, **extra):";
        assert_eq!(
            normalized_header(raw, true),
            "def f(x='#,', /, *, keep: bool = True, **extra):"
        );
        assert!(normalized_header(raw, false).contains("# note"));
    }

    #[test]
    fn python_parameters_keep_their_call_convention() {
        for (name, source, want) in [
            (
                "submit",
                "def submit(item: tuple[str, str], /, *args, name: str = 'test', **options) -> None:",
                "def submit(item, /, *args, name = …, **options) -> None:",
            ),
            (
                "run",
                "async def run(*, source: tuple[str, str], encoding: str = 'utf8', **kwargs):",
                "async def run(*, source, encoding = …, **kwargs):",
            ),
            (
                "save",
                "def save(first, second, third, fourth, fifth, sixth, seventh, eighth, **attrs):",
                "def save(first,second,third,fourth,fifth,sixth,…,**attrs)",
            ),
        ] {
            assert_eq!(compact_python_parameters(source, name, 60), want);
        }
    }

    #[test]
    fn long_signatures_keep_their_parameter_list() {
        let swift = "public func requireHelp<T: ParsableArguments>(_ visibility: ArgumentVisibility, for _: T.Type, columns: Int? = 80, equals expected: String, sourceLocation: SourceLocation = #_sourceLocation) throws";
        assert_eq!(
            compact_parameters(swift, "requireHelp", 160),
            "public func requireHelp<T: ParsableArguments>(_ visibility, for _, columns = …, equals expected, sourceLocation = …) throws"
        );
        let java = "public static <T> List<T> merge(final Map<String, List<T>> left, final Map<String, List<T>> right, Comparator<? super T> comparator, int limit = 10)";
        assert_eq!(
            compact_types(java, "merge", 120),
            "public static <T> List<T> merge(Map<String, List<T>>, Map<String, List<T>>, Comparator<? super T>, int = …)"
        );
        assert_eq!(
            compact_types(java, "merge", 80),
            "public static <T> List<T> merge(Map, Map, Comparator, int = …)"
        );
        assert_eq!(
            compact_types(
                "static void Of(this Row row, [Caller] string? name = null)",
                "Of",
                20
            ),
            "static void Of(this Row, string? = …)"
        );
        // String defaults with commas or brackets stay one parameter.
        let defaults = "public func render<T>(_ value: T, separator: String = \", \", open: String = \"(\", terminator: String = \"\\n\") -> String where T: CustomStringConvertible, T: Sendable";
        assert_eq!(
            compact_parameters(defaults, "render", 100),
            "public func render<T>(_ value, separator = …, open = …, terminator = …) -> String where T: CustomStringConvertible, T: Sendable"
        );
        let pascal = "class function TCore.Add(const Kind: TKind; const Path, Name: string; Size: Integer = 5): TCore";
        assert_eq!(
            compact_parameters(pascal, "Add", 60),
            "class function TCore.Add(const Kind; const Path, Name; Size = …): TCore"
        );
        let lifetimes = "pub(crate) fn on_key<'s>(event: &'s Event, input: &mut Input<'_>, source: Source<'_>, errors: &mut dyn Sink) -> Key";
        assert_eq!(
            compact_parameters(lifetimes, "on_key", 60),
            "pub(crate) fn on_key<'s>(event, input, source, errors) -> Key"
        );
        // Short signatures stay as written.
        assert_eq!(compact_parameters("fn f(a: u8)", "f", 160), "fn f(a: u8)");
        assert_eq!(
            compact_ruby_parameters(
                "def load(row, size = {a: 1}, *rest, key:, kind: nil, **, &block)",
                "load",
                40
            ),
            "def load(row, size = …, *rest, key:, kind: …, **, &block)"
        );
        let callback =
            "void sort(void *rows, int (*compare)(const void *, const void *), char names[8])";
        assert_eq!(
            compact_parameters(callback, "sort", 40),
            "void sort(rows, compare, names[8])"
        );
        let annotated = "@SuppressWarnings({\"a (\", \"b\"}) @Nullable public <T> T of(Reader in, Type type) throws IOException";
        assert_eq!(
            compact_types(annotated, "of", 50),
            "public <T> T of(Reader, Type) throws IOException"
        );
        assert_eq!(without_annotations("@interface Row"), "@interface Row");
        assert_eq!(
            without_annotations("[A(\"x\")] [B] void Run()"),
            "void Run()"
        );
    }

    #[test]
    fn type_names_drop_decoration() {
        let cases = [
            ("*Store", "Store"),
            ("&mut Vec<T>", "Vec"),
            ("[]byte", "byte"),
            ("pkg.Client", "pkg.Client"),
            ("&'a dyn Reader + Send", "Reader"),
            ("(*Row, error)", "Row"),
            ("Option<String>", "Option"),
            ("crate::store::Index", "crate::store::Index"),
            ("[4]int", "int"),
            ("impl Iterator<Item = u8>", "Iterator"),
            ("Arc<Mutex<Store>>", "Store"),
            ("Box<dyn Reader + Send>", "Reader"),
            ("map[string]*atsCorpus", "atsCorpus"),
            ("chan Event", "Event"),
            ("[] [8]*const struct Row", "Row"),
            ("static volatile unsigned int", "int"),
            ("&'static mut Box<dyn Reader>", "Reader"),
            ("...??class Mutable", "Mutable"),
            ("[unfinished", ""),
            ("unionize", "unionize"),
            ("*enum Choice", "Choice"),
            ("union Payload", "Payload"),
        ];
        for (input, want) in cases {
            assert_eq!(type_name(input), want, "{input}");
        }
    }

    #[test]
    fn declared_types_prove_one_value_or_none() {
        for (path, input, want) in [
            ("a.ts", "Left", Some("Left")),
            ("a.ts", "Left | null", Some("Left")),
            ("a.ts", "undefined | Right", Some("Right")),
            ("a.ts", "Left | Right", None),
            ("a.ts", "Left & Right", None),
            ("a.ts", "A extends B ? C : D", None),
            ("a.ts", "Left[] | null", Some("elements:Left")),
            ("a.ts", "(Left | null)", Some("Left")),
            ("a.py", "None | Right", Some("Right")),
            ("a.py", "null | Right", None),
            ("a.php", "null|Right", Some("Right")),
            ("a.php", "Left|Right", None),
            ("a.scala", "Left | Right", None),
            ("a.go", "*Store", Some("Store")),
        ] {
            assert_eq!(
                declared_type(path, input).as_deref(),
                want,
                "{path} {input}"
            );
        }
    }

    #[test]
    fn brackets_lose_line_break_spacing() {
        assert_eq!(
            tidy_brackets("fn f( a: u8, b: u8, ) -> u8"),
            "fn f(a: u8, b: u8) -> u8"
        );
        assert_eq!(
            tidy_rust_brackets("pub(crate) fn f<T: Fn()>( a: (T, ), ) -> (T,)"),
            "pub(crate) fn f<T: Fn()>(a: (T,)) -> (T,)"
        );
    }

    #[test]
    fn result_types_unwrap_result_and_option() {
        assert_eq!(result_type("a.go", "Result<Self, Error>"), "Self");
        assert_eq!(
            result_type("a.go", "io::Result<Option<Box<Store>>>"),
            "Store"
        );
        assert_eq!(result_type("a.go", "(*Store, error)"), "Store");
        for (written, expected) in [
            ("Store | Promise<Store>", "Store"),
            ("Promise<Store | undefined> | Store", ""),
            ("Promise<Store> | null", "Store"),
            ("Store | Other", ""),
        ] {
            assert_eq!(result_type("a.ts", written), expected, "{written}");
        }
    }

    #[test]
    fn comments_lose_their_markers() {
        assert_eq!(strip_comment("/// Opens the store."), "Opens the store.");
        assert_eq!(strip_comment("/**\n * Multi\n * line\n */"), " Multi line ");
        assert_eq!(unquote("\"os\""), "os");
        assert_eq!(unquote("`raw`"), "raw");
    }

    #[test]
    fn rust_path_strings_decode_supported_literals() {
        assert_eq!(
            rust_string_literal("\"custom\\u{5f}widget.rs\""),
            Some("custom_widget.rs".to_owned())
        );
        assert_eq!(
            rust_string_literal("\"quoted\\'widget.rs\""),
            Some("quoted'widget.rs".to_owned())
        );
        assert_eq!(
            rust_string_literal("r##\"custom/widget.rs\"##"),
            Some("custom/widget.rs".to_owned())
        );
        assert_eq!(
            rust_string_literal("\"line\\\n    /file.rs\""),
            Some("line/file.rs".to_owned())
        );
        assert_eq!(rust_string_literal("r\"unterminated\"#"), None);
        assert_eq!(rust_string_literal("\"\\xFF.rs\""), None);
    }

    #[test]
    #[cfg(any(
        feature = "lang-bash",
        feature = "lang-python",
        feature = "lang-ruby",
        feature = "lang-scala",
        feature = "lang-elixir",
        feature = "lang-julia",
        feature = "lang-r",
        feature = "lang-commonlisp"
    ))]
    fn leading_shebang_comments_do_not_displace_real_documentation()
    -> Result<(), Box<dyn std::error::Error>> {
        let cases = [
            #[cfg(feature = "lang-bash")]
            (
                "bash",
                "probe.sh",
                &b"#!/usr/bin/env bash\n# Retain this comment.\ncleanup() { :; }\n"[..],
            ),
            #[cfg(feature = "lang-python")]
            (
                "python",
                "probe.py",
                &b"#!/usr/bin/env python3\n# Retain this comment.\ndef cleanup():\n    pass\n"[..],
            ),
            #[cfg(feature = "lang-ruby")]
            (
                "ruby",
                "probe.rb",
                &b"#!/usr/bin/env ruby\n# Retain this comment.\ndef cleanup\nend\n"[..],
            ),
            #[cfg(feature = "lang-scala")]
            (
                "scala",
                "probe.scala",
                &b"#!/usr/bin/env scala\n// Retain this comment.\ndef cleanup = ()\n"[..],
            ),
            #[cfg(feature = "lang-elixir")]
            (
                "elixir",
                "probe.ex",
                &b"#!/usr/bin/env elixir\n# Retain this comment.\ndefmodule Main do\n  def cleanup, do: :ok\nend\n"[..],
            ),
            #[cfg(feature = "lang-julia")]
            (
                "julia",
                "probe.jl",
                &b"#!/usr/bin/env julia\n# Retain this comment.\nfunction cleanup()\n    nothing\nend\n"[..],
            ),
            #[cfg(feature = "lang-r")]
            (
                "r",
                "probe.R",
                &b"#!/usr/bin/env Rscript\n# Retain this comment.\ncleanup <- function() {}\n"[..],
            ),
            #[cfg(feature = "lang-commonlisp")]
            (
                "lisp",
                "probe.lisp",
                &b"#!/usr/bin/env sbcl --script\n;; Retain this comment.\n(defun cleanup () nil)\n"[..],
            ),
        ];

        for (language_id, path, source) in cases {
            let file_type = crate::domain::filetype::FileType::from_id(language_id)
                .ok_or_else(|| std::io::Error::other(format!("unknown file type {language_id}")))?;
            let (_, language, _) = crate::extract::lang::lookup(file_type, path)
                .ok_or_else(|| std::io::Error::other(format!("missing grammar for {path}")))?;
            let mut parser = Parser::new();
            parser.set_language(&language)?;
            let tree = parser.parse(source, None).ok_or_else(|| {
                std::io::Error::other(format!("{language_id} parser returned no tree"))
            })?;
            let root = tree.root_node();
            let shebang = root.named_child(0).ok_or_else(|| {
                std::io::Error::other(format!("{language_id} omitted its shebang node"))
            })?;
            assert!(shebang.kind().contains("comment"), "{language_id}");
            assert!(
                shebang
                    .utf8_text(source)
                    .is_ok_and(|text| text.starts_with("#!")),
                "{language_id}: {}",
                shebang.kind()
            );
            let first_non_comment = (0..root.named_child_count())
                .filter_map(|index| {
                    u32::try_from(index)
                        .ok()
                        .and_then(|index| root.named_child(index))
                })
                .find(|child| !child.kind().contains("comment"))
                .ok_or_else(|| {
                    std::io::Error::other(format!("{language_id} omitted its declaration"))
                })?;
            let doc = doc_comment(first_non_comment, source, false);
            assert!(!doc.contains("/usr/bin/env"), "{language_id}: {doc:?}");
            assert!(
                doc.contains("Retain this comment."),
                "{language_id}: {doc:?}"
            );
        }
        Ok(())
    }
}
