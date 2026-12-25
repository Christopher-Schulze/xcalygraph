//! XAML of WPF, WinUI, MAUI and Avalonia. What the markup says about types is written out as C#
//! of the page class on the same lines and read by the C# reader: tags and properties of the
//! project, paths of `x:Bind` and `Binding` over a variable of the type that the page states for
//! them, static members. Handlers, resources, names of elements and files, which the framework
//! looks up, become references of their own form (`facts::XAML_NAME`), resolved in
//! `src/resolve/xaml.rs`.

use super::engine::Parsed;
use super::markup::markup_end;
use crate::domain::corpus::FileRecord;
use crate::domain::facts::{
    self, Coverage, Facts, FieldName, Fields, NO_ARITY, NO_BYTE, Ref, RefKind, SourceIdentity,
    SourceIdentityKind, SymKind, Symbol, TYPEOF_PREFIX, XAML_NAME,
};
use crate::domain::filetype::FileType;
use crate::domain::hash::FastMap;
use std::ops::Range;

/// Nested elements that are followed; deeper ones are skipped.
const DEPTH: usize = 200;
/// Brackets inside of each other in the value of an attribute; deeper ones are no real page.
const NESTED: usize = 24;
/// How the names of events end: what happened, what happens, or the input that caused it.
const EVENTS: [&str; 19] = [
    "ed",
    "ing",
    "en",
    "own",
    "Click",
    "Down",
    "Up",
    "up",
    "Focus",
    "Enter",
    "Leave",
    "Move",
    "Over",
    "Drop",
    "Wheel",
    "Exit",
    "Tick",
    "Scroll",
    "Completed",
];
/// Attributes whose value is a text, never a handler.
const TEXTS: [&str; 10] = [
    "Name",
    "Text",
    "Title",
    "Content",
    "Header",
    "Tag",
    "ToolTip",
    "Placeholder",
    "Uid",
    "Class",
];
const TEMPLATES: [&str; 6] = [
    "DataTemplate",
    "ControlTemplate",
    "ItemsPanelTemplate",
    "HierarchicalDataTemplate",
    "FrameworkTemplate",
    "TreeDataTemplate",
];
/// Endings of files that an attribute can name.
const FILES: [&str; 14] = [
    ".xaml", ".axaml", ".png", ".jpg", ".jpeg", ".gif", ".ico", ".svg", ".bmp", ".webp", ".ttf",
    ".otf", ".json", ".html",
];

struct Attribute<'t> {
    name: &'t str,
    value: &'t str,
    line: u32,
}

struct Element<'t> {
    name: &'t str,
    attributes: Vec<Attribute<'t>>,
    parent: Option<usize>,
    children: Vec<usize>,
    line: u32,
    end: u32,
    /// Of a prefix that the framework ignores, or inside of such an element.
    skipped: bool,
}

impl<'t> Element<'t> {
    fn get(&self, name: &str) -> Option<&Attribute<'t>> {
        self.attributes.iter().find(|it| it.name == name)
    }

    /// The name without its prefix.
    fn local(&self) -> &'t str {
        self.name.rsplit(':').next().unwrap_or(self.name)
    }

    /// `<ResourceDictionary>`, `<Page.Resources>`, `<XamlControlsResources>`, `<Style.Resources>`
    fn is_dictionary(&self) -> bool {
        let name = self.local();
        matches!(name, "ResourceDictionary" | "Styles")
            || name.ends_with("Resources")
            || name.ends_with(".Styles")
            || name.ends_with("Dictionaries")
    }

    fn is_template(&self) -> bool {
        TEMPLATES.contains(&self.name)
    }
}

/// The elements of a document in their order; `None` if it holds none.
fn elements(text: &str) -> Vec<Element<'_>> {
    let bytes = text.as_bytes();
    let mut found: Vec<Element<'_>> = Vec::new();
    let mut open: Vec<usize> = Vec::new();
    // Open elements by name: an end without a start closes nothing.
    let mut opened: FastMap<&str, usize> = FastMap::default();
    let (mut at, mut line, mut counted) = (0, 1_u32, 0);
    let skip = |from: usize, end: &str| {
        memchr::memmem::find(&bytes[from..], end.as_bytes())
            .map_or(bytes.len(), |found| from + found + end.len())
    };
    while let Some(next) = memchr::memchr(b'<', &bytes[at..]) {
        let start = at + next;
        line += memchr::memchr_iter(b'\n', &bytes[counted..start]).count() as u32;
        counted = start;
        let rest = &text[start..];
        if rest.starts_with("<!--") {
            at = skip(start, "-->");
            continue;
        }
        if rest.starts_with("<![CDATA[") {
            at = skip(start, "]]>");
            continue;
        }
        if rest.starts_with("<?") || rest.starts_with("<!") {
            at = skip(start, ">");
            continue;
        }
        let (end, terminated) = markup_end(bytes, start);
        if !terminated {
            break;
        }
        at = end;
        let inner = &text[start + 1..end - 1];
        let last = line + memchr::memchr_iter(b'\n', inner.as_bytes()).count() as u32;
        if let Some(closed) = inner.strip_prefix('/') {
            let name = closed.trim();
            if opened.get(name).is_some_and(|&count| count > 0) {
                while let Some(element) = open.pop() {
                    let closed: &mut Element<'_> = &mut found[element];
                    closed.end = last;
                    if let Some(count) = opened.get_mut(closed.name) {
                        *count -= 1;
                    }
                    if closed.name == name {
                        break;
                    }
                }
            }
            continue;
        }
        let empty = inner.ends_with('/');
        let inner = inner.strip_suffix('/').unwrap_or(inner);
        let cut = inner
            .find(|ch: char| ch.is_whitespace())
            .unwrap_or(inner.len());
        let name = &inner[..cut];
        let is_name = name.starts_with(|ch: char| ch.is_alphabetic() || ch == '_');
        if !is_name {
            continue;
        }
        let parent = open.last().copied();
        found.push(Element {
            name,
            attributes: attributes(&inner[cut..], line + newlines(&inner[..cut])),
            parent,
            children: Vec::new(),
            line,
            end: last,
            skipped: false,
        });
        let own = found.len() - 1;
        if !empty {
            *opened.entry(name).or_default() += 1;
        }
        if let Some(parent) = parent {
            found[parent].children.push(own);
        }
        if !empty {
            open.push(own);
        }
    }
    let last = line + newlines(&text[counted..]);
    for element in open {
        found[element].end = last;
    }
    found
}

fn newlines(text: &str) -> u32 {
    memchr::memchr_iter(b'\n', text.as_bytes()).count() as u32
}

fn attributes(text: &str, first: u32) -> Vec<Attribute<'_>> {
    let mut found = Vec::new();
    let (mut at, mut line, mut counted) = (0, first, 0);
    while let Some(sign) = text[at..].find('=') {
        let sign = at + sign;
        let name = text[at..sign].trim();
        let rest = text[sign + 1..].trim_start();
        let start = text.len() - rest.len();
        let Some(quote) = rest.chars().next().filter(|ch| matches!(ch, '"' | '\'')) else {
            at = sign + 1;
            continue;
        };
        let Some(end) = rest[1..].find(quote) else {
            break;
        };
        line += newlines(&text[counted..start]);
        counted = start;
        found.push(Attribute {
            name: name.rsplit(char::is_whitespace).next().unwrap_or(name),
            value: Some(&rest[1..1 + end])
                .filter(|value| nesting(value) <= NESTED)
                .unwrap_or(""),
            line,
        });
        at = start + end + 2;
    }
    found
}

/// Namespace and assembly of `clr-namespace:Shop.Views;assembly=Shop`.
fn space_of(value: &str) -> Option<(&str, Option<&str>)> {
    let stated = value
        .strip_prefix("using:")
        .or_else(|| value.strip_prefix("clr-namespace:"))?;
    let (space, rest) = stated.split_once(';').unwrap_or((stated, ""));
    Some((
        space.trim(),
        rest.trim().strip_prefix("assembly=").map(str::trim),
    ))
}

/// Takes out what the framework ignores: elements and attributes with a prefix of
/// `mc:Ignorable`. Of those of the designer the data context stays, as `d:DataContext`.
fn leave_out(elements: &mut [Element<'_>]) {
    let stated = |ending: &'static str| {
        let attributes = elements.iter().flat_map(|it| &it.attributes);
        attributes.filter(move |it| it.name.ends_with(ending))
    };
    let ignored: Vec<&str> = stated(":Ignorable")
        .flat_map(|it| it.value.split_whitespace())
        .collect();
    let designer: Vec<&str> = elements
        .iter()
        .flat_map(|it| &it.attributes)
        .filter(|it| it.value.contains("expression/blend"))
        .filter_map(|it| it.name.strip_prefix("xmlns:"))
        .collect();
    if ignored.is_empty() && designer.is_empty() {
        return;
    }
    let out = |name: &str| {
        name.split_once(':')
            .is_some_and(|(prefix, _)| ignored.contains(&prefix) || designer.contains(&prefix))
    };
    for at in 0..elements.len() {
        let inside = elements[at]
            .parent
            .is_some_and(|parent| elements[parent].skipped);
        elements[at].skipped = inside || out(elements[at].name);
        for attribute in &mut elements[at].attributes {
            let design = attribute
                .name
                .split_once(':')
                .is_some_and(|(prefix, name)| name == "DataContext" && designer.contains(&prefix));
            if design {
                attribute.name = "d:DataContext";
            }
        }
        elements[at]
            .attributes
            .retain(|it| it.name == "d:DataContext" || !out(it.name));
    }
}

/// How deep the brackets of a value stand inside of each other.
fn nesting(value: &str) -> usize {
    let (mut depth, mut most) = (0_usize, 0);
    for byte in value.bytes() {
        match byte {
            b'{' | b'(' | b'[' => {
                depth += 1;
                most = most.max(depth);
            }
            b'}' | b')' | b']' => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    most
}

/// `{Name first, Key=Value}`.
struct Extension<'t> {
    name: &'t str,
    first: Option<&'t str>,
    named: Vec<(&'t str, &'t str)>,
}

impl<'t> Extension<'t> {
    fn read(text: &'t str) -> Option<Self> {
        let text = text.trim();
        let body = text.strip_prefix('{')?.strip_suffix('}')?.trim();
        // `{}` in front makes the rest a text.
        if text.starts_with("{}") {
            return None;
        }
        let cut = body
            .find(|ch: char| ch.is_whitespace())
            .unwrap_or(body.len());
        let mut made = Self {
            name: &body[..cut],
            first: None,
            named: Vec::new(),
        };
        for part in split(&body[cut..], ',') {
            let part = part.trim();
            let key = part.find('=').map(|at| part[..at].trim()).filter(|key| {
                !key.is_empty()
                    && key
                        .chars()
                        .all(|ch| ch.is_alphanumeric() || matches!(ch, '_' | ':' | '.'))
            });
            match key {
                Some(key) => {
                    let at = part.find('=').unwrap_or(0);
                    made.named.push((key, part[at + 1..].trim()));
                }
                None if !part.is_empty() && made.first.is_none() => made.first = Some(part),
                None => {}
            }
        }
        Some(made)
    }

    fn get(&self, key: &str) -> Option<&'t str> {
        self.named
            .iter()
            .find(|(name, _)| *name == key)
            .map(|(_, value)| *value)
    }

    fn path(&self) -> &'t str {
        self.get("Path")
            .or(self.first)
            .unwrap_or("")
            .trim_matches('\'')
    }
}

/// The paths among the arguments of `Format('{0}', Row.Total)`.
fn arguments(call: &str) -> Vec<&str> {
    let list = call.split_once('(').map_or("", |(_, list)| list);
    let list = list.strip_suffix(')').unwrap_or(list);
    let mut found = Vec::new();
    for given in split(list, ',').into_iter().map(str::trim) {
        if given.contains('(') {
            found.extend(arguments(given));
        } else if given.starts_with(|ch: char| ch.is_alphabetic() || ch == '_')
            && !given.contains(':')
        {
            found.push(given);
        }
    }
    found
}

/// The parts between a sign outside of brackets and quotes.
fn split(text: &str, by: char) -> Vec<&str> {
    let mut parts = Vec::new();
    let (mut start, mut depth, mut quote) = (0, 0_usize, None);
    for (at, ch) in text.char_indices() {
        match (quote, ch) {
            (Some(open), ch) if open == ch => quote = None,
            (Some(_), _) => {}
            (None, '\'' | '"') => quote = Some(ch),
            (None, '{' | '(' | '[') => depth += 1,
            (None, '}' | ')' | ']') => depth = depth.saturating_sub(1),
            (None, ch) if ch == by && depth == 0 => {
                parts.push(&text[start..at]);
                start = at + ch.len_utf8();
            }
            _ => {}
        }
    }
    parts.push(&text[start..]);
    parts
}

/// What `Binding` starts from in a part of the page: a C# expression. Its name says whether the
/// type is certain (`context_1`) or follows from what the code sets (`guess_1`).
#[derive(Clone, Default)]
struct Context {
    expression: Option<String>,
    /// The type that a style or the template of a control is for.
    target: Option<String>,
    /// The framework checks bindings when it compiles the page.
    compiled: bool,
}

impl Context {
    fn cleared(&self) -> Self {
        Self {
            expression: None,
            target: None,
            compiled: self.compiled,
        }
    }
}

/// Where a resource is looked up: the entries of a dictionary, or a file that it merges.
#[derive(Clone, Copy)]
enum Held<'t> {
    Entries(usize),
    File(&'t str),
}

struct Reader<'t> {
    elements: Vec<Element<'t>>,
    elements_by_name: FastMap<&'t str, Vec<usize>>,
    /// Entries of each dictionary by their key.
    keys: FastMap<(usize, String), usize>,
    /// The dictionaries of an element in the order of the search.
    held: FastMap<usize, Vec<Held<'t>>>,
    /// The context of each element that was read.
    contexts: Vec<Option<Context>>,
    code: String,
    code_line: u32,
    variables: usize,
    facts: Facts,
    /// Fields of the page class: named elements outside of templates.
    names: Vec<(String, String)>,
    stated: Vec<String>,
    /// Bindings are checked by the compiler where a `x:DataType` stands.
    avalonia: bool,
    page: bool,
    depth: usize,
    /// Lines of types that stand above their attribute, and the line of the attribute.
    moved: Vec<(u32, u32)>,
}

/// The name of the class while it is read; the real one can hold signs of its own.
const PAGE: &str = "Page_";

/// What a file is: its class with namespace and line, the kind of its root.
struct Page {
    space: String,
    name: String,
    line: u32,
    kind: String,
    page: bool,
    /// Lines of types in the C# and in the file.
    moved: Vec<(u32, u32)>,
}

/// The C# class of a file, the names that its markup looks up, and what the file is.
fn class_of(path: &str, text: &str) -> (String, Facts, Page) {
    let file = path.rsplit('/').next().unwrap_or(path);
    let stem = file.split('.').next().unwrap_or(file);
    let mut elements = elements(text);
    leave_out(&mut elements);
    let root = elements.first();
    let class = root.and_then(|root| root.get("x:Class"));
    let default = root
        .and_then(|root| root.get("xmlns"))
        .map_or("", |it| it.value);
    let (space, name) = class.map_or(("", stem), |class| {
        class.value.rsplit_once('.').unwrap_or(("", class.value))
    });
    let mut own = Page {
        space: space.to_owned(),
        name: name.to_owned(),
        line: class.map_or(1, |class| class.line),
        kind: root.map_or("XAML", |root| root.local()).to_owned(),
        page: class.is_some(),
        moved: Vec::new(),
    };
    let avalonia = default.contains("avaloniaui");
    let compiled = default.contains("/maui") || avalonia;
    let mut reader = Reader {
        contexts: vec![None; elements.len()],
        elements,
        elements_by_name: FastMap::default(),
        keys: FastMap::default(),
        held: FastMap::default(),
        code: String::with_capacity(text.len()),
        code_line: 1,
        variables: 0,
        facts: Facts::default(),
        names: Vec::new(),
        stated: Vec::new(),
        avalonia,
        page: own.page,
        depth: 0,
        moved: Vec::new(),
    };
    reader
        .code
        .push_str(&format!("partial class {PAGE} {{ ~{PAGE}() {{"));
    reader.note();
    if !reader.elements.is_empty() {
        if own.page {
            reader.name(RefKind::Path, "behind", file, own.line);
        }
        let context = Context {
            expression: own.page.then(|| "page_context".to_owned()),
            target: None,
            compiled,
        };
        reader.visit(0, &context, None);
    }
    reader.code.push_str("}}");
    if own.kind == "Application" {
        reader.stated.push("application".to_owned());
    }
    // What a file merges as a whole, in its order.
    for held in reader.held.get(&0).into_iter().flatten().rev() {
        if let Held::File(file) = held {
            reader.stated.push(format!("merged\t{file}"));
        }
    }
    for it in reader.elements.iter().flat_map(|it| &it.attributes) {
        let space = it
            .name
            .strip_prefix("xmlns:")
            .and_then(|_| space_of(it.value));
        if let Some((space, Some(assembly))) = space {
            reader.stated.push(format!("assembly\t{space}\t{assembly}"));
        }
    }
    own.moved = std::mem::take(&mut reader.moved);
    let Reader {
        code,
        mut facts,
        names,
        mut stated,
        ..
    } = reader;
    if !names.is_empty() {
        let (names, types): (Vec<String>, Vec<String>) = names.into_iter().unzip();
        facts.fields.push(Fields {
            owner: 0,
            names: names.into_iter().map(FieldName::Text).collect(),
            types,
        });
    }
    if !stated.is_empty() {
        stated.dedup();
        facts.source_identities = Some(Box::new([SourceIdentity {
            kind: SourceIdentityKind::XamlParts,
            index: 0,
            identity: stated.join("\n"),
        }]));
    }
    (code, facts, own)
}

pub(super) fn extract(record: &FileRecord, content: &[u8], identities: bool) -> Parsed {
    let text = String::from_utf8_lossy(content);
    let (code, named, page) = class_of(&record.path, &text);
    let source = FileRecord {
        file_type: Some(FileType::CSharp),
        ..record.clone()
    };
    let mut parsed = super::extract_inner(&source, code.as_bytes(), identities);
    let facts = &mut parsed.facts;
    if facts
        .symbols
        .first()
        .is_none_or(|class| *class.name != *PAGE)
    {
        *facts = Facts {
            symbols: vec![Symbol::default()],
            coverage: facts.coverage.max(Coverage::Failed),
            ..Facts::default()
        };
        parsed.identities = vec![None];
        parsed.spans.clear();
    }
    let own = &mut facts.symbols[0];
    own.kind = Some(SymKind::Class);
    own.name = page.name.as_str().into();
    own.line = page.line;
    own.end_line = super::count_lines(content).max(page.line);
    own.signature = if page.page {
        format!("partial class {} : {}", page.name, page.kind)
    } else {
        format!("{} {}", page.kind, page.name)
    }
    .into();
    own.exported = true;
    let first = facts.symbols.len() as u32;
    facts
        .symbols
        .extend(named.symbols.into_iter().map(|symbol| Symbol {
            parent: symbol.parent.map(|parent| parent + first).or(Some(0)),
            ..symbol
        }));
    if identities {
        let signatures = facts
            .symbols
            .iter()
            .map(|it| Some(it.signature.to_string()));
        parsed.identities = signatures.collect();
    }
    for reference in &mut facts.refs {
        let moved = page.moved.iter().find(|(line, _)| *line == reference.line);
        if let Some((_, line)) = moved.filter(|_| reference.kind == RefKind::Type) {
            reference.line = *line;
        }
    }
    // `rows_3`, the list of a page, has the type of what it stands for.
    let lists: Vec<(String, String)> = facts
        .bindings
        .iter()
        .filter(|it| it.name.starts_with("rows_") || it.name.starts_with("guess_rows_"))
        .map(|it| {
            (
                format!("{TYPEOF_PREFIX}{}.", it.name),
                format!("{}.", it.type_name),
            )
        })
        .collect();
    for binding in &mut facts.bindings {
        let list = lists.iter().find_map(|(name, value)| {
            let step = binding.type_name.strip_prefix(name.as_str())?;
            Some(format!("{value}{step}"))
        });
        if let Some(written) = list {
            binding.type_name = written.into();
        }
    }
    facts.refs.extend(named.refs);
    facts.fields.extend(named.fields);
    facts.package = page.page.then_some(page.space);
    facts.source_identities = named.source_identities;
    parsed
}

impl<'t> Reader<'t> {
    /// Writes C# at a line of the file.
    fn write(&mut self, line: u32, piece: &str) {
        while self.code_line < line {
            self.code.push('\n');
            self.code_line += 1;
        }
        self.code.push_str(piece);
    }

    fn name(&mut self, kind: RefKind, form: &str, name: &str, line: u32) {
        self.facts.refs.push(Ref {
            kind,
            name: name.into(),
            qualifier: Some(format!("{XAML_NAME}{form}").into()),
            scope: Some(0),
            line,
            arity: NO_ARITY,
            byte: NO_BYTE,
        });
    }

    /// The namespace of a prefix: `Demo` of `xmlns:local="clr-namespace:Demo;assembly=X"`.
    fn space(&self, mut at: usize, prefix: &str) -> Option<&'t str> {
        loop {
            let element = &self.elements[at];
            let stated = element.attributes.iter().find(|it| {
                it.name.strip_prefix("xmlns:") == Some(prefix)
                    || prefix.is_empty() && it.name == "xmlns"
            });
            if let Some(stated) = stated {
                return space_of(stated.value).map(|(space, _)| space);
            }
            at = element.parent?;
        }
    }

    /// `Demo.Row` of `local:Row` at an element.
    fn written_type(&self, at: usize, text: &str) -> Option<String> {
        let text = match Extension::read(text) {
            Some(made) if made.name == "x:Type" => made.get("TypeName").or(made.first)?,
            Some(_) => return None,
            None => text,
        };
        let (prefix, name) = text.trim().split_once(':')?;
        let name = name.split('(').next()?;
        let plain = !name.is_empty() && name.chars().all(|ch| ch.is_alphanumeric() || ch == '_');
        let space = self.space(at, prefix)?;
        plain.then(|| {
            if space.is_empty() {
                name.to_owned()
            } else {
                format!("{space}.{name}")
            }
        })
    }

    /// `prefix:` in front of a type becomes its namespace, texts in single quotes C# ones.
    fn expression(&self, at: usize, text: &str) -> Option<String> {
        let mut made = String::with_capacity(text.len() + 16);
        let mut word = String::new();
        let mut quoted = false;
        for ch in text.trim().trim_start_matches('!').chars() {
            if quoted {
                // The words of a text mean nothing here.
                quoted = ch != '\'';
                if !quoted {
                    made.push('"');
                }
            } else if ch.is_alphanumeric() || ch == '_' {
                word.push(ch);
            } else if ch == ':' {
                made.push_str(self.space(at, &word)?);
                made.push('.');
                word.clear();
            } else {
                made.push_str(&word);
                word.clear();
                quoted = ch == '\'';
                made.push(if quoted { '"' } else { ch });
            }
        }
        made.push_str(&word);
        let balanced = made.matches('(').count() == made.matches(')').count()
            && made.matches('[').count() == made.matches(']').count();
        let plain = made.starts_with(|ch: char| ch.is_alphabetic() || matches!(ch, '_' | '('));
        (balanced && plain && !quoted && !made.contains(['{', '}', ';'])).then_some(made)
    }

    fn show(&mut self, line: u32, expression: &str) {
        self.write(line, &format!(" return {expression};"));
        // A method or a command at the end; C# states names behind variables for calls only.
        let context = ["context_", "guess_", "page_context."];
        if context.iter().any(|start| expression.starts_with(start))
            && let Some((held, last)) = expression.rsplit_once('.')
        {
            self.facts.refs.push(Ref {
                kind: RefKind::Value,
                name: last.into(),
                qualifier: Some(held.into()),
                scope: Some(0),
                line,
                arity: NO_ARITY,
                byte: NO_BYTE,
            });
        }
    }

    /// The template around an element.
    fn template(&self, at: usize) -> Option<usize> {
        let mut above = self.elements[at].parent;
        while let Some(at) = above {
            if self.elements[at].is_template() {
                return Some(at);
            }
            above = self.elements[at].parent;
        }
        None
    }

    /// The name of an element: `x:Name`, and `Name` of a control of the framework.
    fn named(&self, at: usize) -> Option<(&'t str, u32)> {
        let element = &self.elements[at];
        // A type of the project can have a property of that name.
        let own = self.written_type(at, element.name).is_some();
        let stated = element
            .get("x:Name")
            .or_else(|| element.get("Name").filter(|_| !own))?;
        let plain = stated
            .value
            .starts_with(|ch: char| ch.is_alphabetic() || ch == '_')
            && stated
                .value
                .chars()
                .all(|ch| ch.is_alphanumeric() || ch == '_');
        plain.then_some((stated.value, stated.line))
    }

    fn declare(
        &mut self,
        kind: SymKind,
        name: &str,
        lines: Range<u32>,
        signature: String,
        exported: bool,
    ) {
        self.facts.symbols.push(Symbol {
            kind: Some(kind),
            name: name.into(),
            line: lines.start,
            end_line: lines.end.max(lines.start),
            signature: facts::clip_space(&signature, 160).into(),
            exported,
            ..Symbol::default()
        });
    }

    /// The key of an entry of a dictionary and its line; a style without one has the type that it
    /// is for.
    fn keyed(&self, at: usize) -> Option<(String, u32)> {
        let element = &self.elements[at];
        if let Some(stated) = element.get("x:Key") {
            return Some((self.resource_key(at, stated.value)?, stated.line));
        }
        let held = element
            .parent
            .is_some_and(|at| self.elements[at].is_dictionary());
        let style = matches!(element.name, "Style" | "ControlTheme");
        let stated = element.get("TargetType").filter(|_| held && style)?;
        let name = Extension::read(stated.value).map_or(Some(stated.value), |made| {
            made.get("TypeName").or(made.first)
        })?;
        Some((self.type_key(at, name), stated.line))
    }

    /// `Fill`, or `{x:Type Shop.Row}` for the style of a type.
    fn resource_key(&self, at: usize, written: &str) -> Option<String> {
        let written = written.trim();
        if !written.starts_with('{') {
            return (!written.is_empty()).then(|| written.to_owned());
        }
        let made = Extension::read(written).filter(|made| made.name == "x:Type")?;
        Some(self.type_key(at, made.get("TypeName").or(made.first)?))
    }

    fn type_key(&self, at: usize, name: &str) -> String {
        let known = self.written_type(at, name);
        format!("{{x:Type {}}}", known.as_deref().unwrap_or(name.trim()))
    }

    /// The element of the page that is the resource of a key, looked up outwards through the
    /// ancestors, and the merged files that come before it.
    fn resource(&self, at: usize, key: &str) -> (Option<usize>, Vec<&'t str>) {
        let around: Vec<usize> = self.around(at).collect();
        let mut files = Vec::new();
        for &owner in &around {
            for held in self.held.get(&owner).into_iter().flatten() {
                match *held {
                    Held::File(file) => files.push(file),
                    Held::Entries(dictionary) => {
                        let known = self.keys.get(&(dictionary, key.to_owned()));
                        if let Some(&found) = known.filter(|found| !around.contains(found)) {
                            return (Some(found), files);
                        }
                    }
                }
            }
        }
        (None, files)
    }

    /// An element and those around it, the inner ones first.
    fn around(&self, at: usize) -> impl Iterator<Item = usize> + '_ {
        std::iter::successors(Some(at), |&at| self.elements[at].parent)
    }

    /// `<Style.Resources>` of a style among styles, which Avalonia shows to every control.
    fn styled(&self, at: usize) -> bool {
        let parent = self.elements[at].parent;
        self.avalonia
            && self.elements[at].name == "Style.Resources"
            && parent
                .and_then(|style| self.elements[style].parent)
                .is_some_and(|at| self.elements[at].is_dictionary())
    }

    /// Notes which elements have a name and which are resources.
    fn note(&mut self) {
        for at in 0..self.elements.len() {
            if self.elements[at].skipped {
                continue;
            }
            if let Some((name, _)) = self.named(at) {
                self.elements_by_name.entry(name).or_default().push(at);
            }
            if let Some((key, _)) = self.keyed(at)
                && let Some(parent) = self.elements[at].parent
                && self.elements[parent].is_dictionary()
            {
                self.keys.entry((parent, key)).or_insert(at);
            }
            let element = &self.elements[at];
            let top = element
                .parent
                .is_none_or(|parent| !self.elements[parent].is_dictionary());
            if element.is_dictionary() && top && !self.styled(at) {
                let mut held = Vec::new();
                self.collect(at, &mut held, 0);
                self.held
                    .entry(element.parent.unwrap_or(at))
                    .or_default()
                    .extend(held);
            }
        }
    }

    /// The dictionaries inside of one: its own entries, then merged ones, the last of them first.
    fn collect(&self, at: usize, held: &mut Vec<Held<'t>>, depth: usize) {
        let element = &self.elements[at];
        if depth > DEPTH || element.skipped {
            return;
        }
        if let Some(source) = element.get("Source") {
            held.push(Held::File(source.value));
            return;
        }
        held.push(Held::Entries(at));
        let mut inner: Vec<usize> = element
            .children
            .iter()
            .flat_map(|&child| {
                // The resources of a style stand one level deeper.
                let own = &self.elements[child];
                let nested = own.children.iter().copied();
                let styles = nested.filter(|&child| self.styled(child));
                let include = own.local().ends_with("Include") && own.get("Source").is_some();
                (own.is_dictionary() || include)
                    .then_some(child)
                    .into_iter()
                    .chain(styles)
            })
            .collect();
        if element.name.ends_with(".MergedDictionaries") {
            inner.reverse();
        }
        for child in inner {
            self.collect(child, held, depth + 1);
        }
    }

    fn visit(&mut self, at: usize, around: &Context, items: Option<&str>) {
        if self.depth > DEPTH || self.elements[at].skipped {
            return;
        }
        let line = self.elements[at].line;
        // `<Binding Path="Name" ElementName="Root"/>` is an extension, written as an element.
        if self.elements[at].name.ends_with("Binding") && self.elements[at].children.is_empty() {
            let element = &self.elements[at];
            let made = Extension {
                name: element.name,
                first: None,
                named: element
                    .attributes
                    .iter()
                    .map(|it| (it.name, it.value))
                    .collect(),
            };
            self.value(at, &made, line, around);
            return;
        }
        self.depth += 1;
        let mut context = around.clone();
        if let Some(stated) = self.elements[at].get("x:CompileBindings") {
            context.compiled = stated.value.eq_ignore_ascii_case("true");
        }
        let mut blocks = 0;
        let mut items = items.map(str::to_owned);
        let element_name = self.elements[at].name;
        let template = self.elements[at].is_template();
        let outer = context.clone();
        if template {
            // The rows of the list around it; the template of a control stays for its type.
            let target = context.target.take();
            context.expression = None;
            context.target = target.filter(|_| element_name == "ControlTemplate");
            if let Some(rows) = items.take() {
                context = self.row(line, &rows, &context);
                blocks += 1;
            }
        } else if matches!(element_name, "Style" | "ControlTheme")
            && self.elements[at]
                .parent
                .is_none_or(|at| self.elements[at].is_dictionary())
        {
            context = context.cleared();
        } else if element_name.contains('.')
            && [".Columns", ".ItemContainerStyle"]
                .iter()
                .any(|slot| element_name.ends_with(slot))
            && let Some(rows) = items.clone()
        {
            // Every column is bound to the rows, its templates, too.
            context = self.row(line, &rows, &context);
            blocks += 1;
        }
        let stated: Vec<(Option<String>, bool, u32)> = self.elements[at]
            .attributes
            .iter()
            .filter_map(|it| {
                let own = it.name == "x:DataType" || it.name == "DataType" && template;
                let design = it.name == "d:DataContext";
                let text = if design {
                    let made = Extension::read(it.value)
                        .filter(|made| made.name.ends_with(":DesignInstance"))?;
                    made.get("Type").or(made.first)?
                } else {
                    it.value
                };
                if !own && !design {
                    return None;
                }
                let written = self.written_type(at, text);
                // The designer proves nothing about a context that it does not know.
                (own || written.is_some()).then_some((written, it.name == "x:DataType", it.line))
            })
            .collect();
        let typed = !stated.is_empty();
        if let Some((written, exact, stated)) = stated.into_iter().next() {
            // Attributes in front of it are bound to it, too. A type of the platform has no
            // members that a project could name.
            context.expression = None;
            if let Some(written) = written {
                context = self.typed(&written, exact, line, &context);
                blocks += 1;
                if stated > line {
                    self.moved.push((line, stated));
                }
            }
        }
        // `<Window.DataContext><vm:Main/></Window.DataContext>`
        let set = self.elements[at].children.iter().copied().find(|&child| {
            let name = self.elements[child].name;
            (name.ends_with(".DataContext") || name.ends_with(".BindingContext"))
                // The designer alone uses it.
                && (name != "Design.DataContext" || !typed)
        });
        if let Some(held) = set.and_then(|set| self.elements[set].children.first().copied()) {
            let own = &self.elements[held];
            if let Some(written) = self.written_type(held, own.name) {
                context = self.typed(&written, false, line, &context);
                blocks += 1;
            } else {
                let path = own.get("Path").filter(|_| own.name == "Binding");
                let path = path.and_then(|it| self.expression(held, it.value));
                context.expression = path
                    .zip(outer.expression.clone())
                    .map(|(path, start)| format!("{start}.{path}"));
            }
        }
        // `<local:Manager.Rules>` sets a property of the element around it.
        if let Some((holder, property)) = element_name.split_once('.')
            && let Some(written) = self.written_type(at, holder)
        {
            self.variables += 1;
            let tag = format!("tag_{}", self.variables);
            self.write(
                line,
                &format!(" {{ {written} {tag} = default; return {tag}.{property}; }}"),
            );
        }
        if matches!(element_name, "Style" | "ControlTheme" | "ControlTemplate") {
            let stated = self.elements[at].get("TargetType").map(|it| it.value);
            // `<Style Selector="local|Rating:pressed">` of Avalonia
            let selected = self.elements[at].get("Selector").and_then(|it| {
                let end = |ch: char| !(ch.is_alphanumeric() || matches!(ch, '_' | '|'));
                it.value.split(end).find(|part| part.contains('|'))
            });
            let stated = stated
                .map(str::to_owned)
                .or_else(|| selected.map(|it| it.replacen('|', ":", 1)));
            // A nested style or template without a type is for the one around it.
            if stated.is_some()
                || element_name == "Style" && self.elements[at].get("Selector").is_none()
            {
                context.target = stated.and_then(|written| self.written_type(at, &written));
            }
        }
        let own_type = self.written_type(at, element_name);
        if let Some((name, named_line)) = self.named(at) {
            let inside = self.template(at).is_some();
            let written = own_type
                .clone()
                .unwrap_or_else(|| self.elements[at].local().to_owned());
            let signature = format!(
                "{written} {name}{}",
                if inside { " in a template" } else { "" }
            );
            self.declare(
                SymKind::Var,
                name,
                named_line..named_line,
                signature,
                !inside,
            );
            if !inside {
                self.names.push((name.to_owned(), written));
            }
        }
        if let Some((key, key_line)) = self.keyed(at) {
            let own = &self.elements[at];
            let target = own
                .get("TargetType")
                .map_or(String::new(), |it| format!(" TargetType=\"{}\"", it.value));
            let signature = format!("{} x:Key=\"{key}\"{target}", own.name);
            let end = own.end;
            // An entry at the top of a dictionary or of the application is seen from outside.
            let held = self.held.get(&0).into_iter().flatten();
            let shared = own.parent.is_some_and(|parent| {
                held.into_iter()
                    .any(|held| matches!(held, Held::Entries(at) if *at == parent))
            });
            self.declare(SymKind::Const, &key, key_line..end, signature, shared);
        }
        if let Some(written) = &own_type {
            self.show(line, &format!("new {written}()"));
        }
        let mut rows = None;
        // Attributes in front of a context are bound to it, too.
        let given = self.elements[at]
            .attributes
            .iter()
            .position(|it| matches!(it.name, "DataContext" | "BindingContext"))
            .map(|place| {
                let made = Extension::read(self.elements[at].attributes[place].value);
                let path = made
                    .filter(|made| {
                        made.name == "Binding" && made.named.iter().all(|it| it.0 == "Path")
                    })
                    .and_then(|made| self.expression(at, made.path()));
                let expression = path
                    .zip(outer.expression.clone())
                    .map(|(path, start)| format!("{start}.{path}"));
                (
                    place,
                    Context {
                        expression,
                        ..context.clone()
                    },
                )
            });
        let given = given.as_ref();
        for index in 0..self.elements[at].attributes.len() {
            let Attribute { name, value, line } = self.elements[at].attributes[index];
            if name.starts_with("xmlns") || name == "d:DataContext" || name.ends_with(":Ignorable")
            {
                continue;
            }
            // `<ScrollViewer DataContext="{Binding Item}">`: the element is bound to the item.
            if matches!(name, "DataContext" | "BindingContext") {
                let start = self.attribute(at, name, value, line, &outer, None);
                // What `x:DataType` states about it counts more.
                if !typed {
                    context.expression = start.map(|start| {
                        self.variables += 1;
                        let sure = !start.contains("guess_") && !start.contains("page_context");
                        let kind = if sure { "context" } else { "guess" };
                        let number = self.variables;
                        self.write(line, &format!(" var {kind}_{number} = {start};"));
                        if sure {
                            self.write(line, &format!(" var guess_{number} = context_{number};"));
                        }
                        format!("{kind}_{number}")
                    });
                }
                continue;
            }
            let before = given.filter(|(place, _)| index < *place && !typed);
            let context = before.map_or(&context, |(_, context)| context);
            if let Some(found) = self.attribute(at, name, value, line, context, own_type.as_deref())
                && matches!(name, "ItemsSource" | "Items" | "BindableLayout.ItemsSource")
            {
                // Once, so that a template names the list where the page does.
                self.variables += 1;
                let sure = !found.contains("guess_") && !found.contains("page_context");
                let list = if sure { "rows" } else { "guess_rows" };
                let variable = format!("{list}_{}", self.variables);
                self.write(line, &format!(" var {variable} = {found};"));
                rows = Some(variable);
            }
        }
        self.contexts[at] = Some(context.clone());
        for index in 0..self.elements[at].children.len() {
            let child = self.elements[at].children[index];
            let slot = self.elements[child].name;
            if slot.ends_with(".DataContext") || slot.ends_with(".BindingContext") {
                self.visit(child, &outer, None);
                continue;
            }
            // `<ListBox.ItemTemplate>`, `<DataGrid.Columns>`
            let listed = slot.contains('.')
                && (slot.ends_with("Template") && !slot.ends_with(".Template")
                    || slot.ends_with(".Columns")
                    || slot.ends_with(".ItemContainerStyle"));
            let given = if listed { rows.clone() } else { None };
            let given = given.or_else(|| {
                items
                    .clone()
                    .filter(|_| slot.contains('.') || self.elements[child].is_template())
            });
            self.visit(child, &context, given.as_deref());
        }
        let end = self.elements[at].end;
        for _ in 0..blocks {
            self.write(end, "}");
        }
        self.depth -= 1;
    }

    /// Reads a property of an object of a type.
    fn read_of(&mut self, written: &str, path: &str, line: u32) {
        self.variables += 1;
        let variable = format!("context_{}", self.variables);
        self.write(line, &format!(" {{ {written} {variable} = default;"));
        self.show(line, &format!("{variable}.{path}"));
        self.write(line, " }");
    }

    /// Opens a loop over the rows of a list.
    fn row(&mut self, line: u32, rows: &str, around: &Context) -> Context {
        self.variables += 1;
        let exact = around.compiled && !rows.contains("guess_") && !rows.contains("page_context");
        let kind = if exact { "context" } else { "guess" };
        let variable = format!("{kind}_{}", self.variables);
        self.write(line, &format!(" foreach (var {variable} in {rows}) {{"));
        if exact {
            let number = self.variables;
            self.write(line, &format!(" var guess_{number} = context_{number};"));
        }
        Context {
            expression: Some(variable),
            ..around.cleared()
        }
    }

    /// Opens a block with a variable of the type that a part of the page is bound to.
    fn typed(&mut self, written: &str, exact: bool, line: u32, around: &Context) -> Context {
        self.variables += 1;
        let number = self.variables;
        // `{Binding}` is checked by the compiler of some frameworks, `{x:Bind}` by all.
        self.write(
            line,
            &format!(
                " {{ {written} context_{number} = default; {written} guess_{number} = default;"
            ),
        );
        Context {
            expression: Some(format!(
                "{}_{number}",
                if exact { "context" } else { "guess" }
            )),
            ..around.cleared()
        }
    }

    /// Reads one attribute; returns the C# expression of its value where it has one.
    fn attribute(
        &mut self,
        at: usize,
        name: &'t str,
        value: &'t str,
        line: u32,
        context: &Context,
        own_type: Option<&str>,
    ) -> Option<String> {
        if name.starts_with("x:") {
            return None;
        }
        // `local:Marker.Kind="a"`, a property that another class attaches.
        if let Some((prefix, set)) = name.split_once(':') {
            if let Some((holder, property)) = set.split_once('.')
                && let Some(written) = self.written_type(at, &format!("{prefix}:{holder}"))
            {
                self.show(line, &format!("{written}.{property}Property"));
            }
        } else if let Some(written) = own_type
            && !name.contains('.')
        {
            self.variables += 1;
            let variable = self.variables;
            self.write(
                line,
                &format!(
                    " {{ {written} tag_{variable} = default; return tag_{variable}.{name}; }}"
                ),
            );
        }
        if let Some(made) = Extension::read(value) {
            return self.value(at, &made, line, context);
        }
        if value.starts_with("{}") {
            return None;
        }
        match name {
            "TargetType" | "DataType" | "AncestorType" | "TypeArguments" => {
                if let Some(written) = self.written_type(at, value) {
                    self.show(line, &format!("typeof({written})"));
                }
                return None;
            }
            "TargetName" | "Storyboard.TargetName" | "SourceName" | "ElementName" => {
                self.element(at, value, line);
                return None;
            }
            // `<Setter Target="Title.Margin" />` of a visual state
            "Target" if self.elements[at].name == "Setter" => {
                self.element(at, value.split('.').next().unwrap_or(value), line);
                return None;
            }
            "Property" => {
                if let Some((holder, property)) = value.rsplit_once('.')
                    && let Some(written) = self.written_type(at, holder)
                {
                    self.show(line, &format!("{written}.{property}Property"));
                } else if let Some(target) = &context.target
                    && !value.contains('.')
                {
                    self.read_of(target, value, line);
                }
                return None;
            }
            _ => {}
        }
        let lower = value
            .split('#')
            .next()
            .unwrap_or(value)
            .to_ascii_lowercase();
        if FILES.iter().any(|ending| lower.ends_with(ending)) {
            self.name(
                RefKind::Path,
                "file",
                value.split('#').next().unwrap_or(value),
                line,
            );
            return None;
        }
        let word = value.starts_with(|ch: char| ch.is_alphabetic() || ch == '_')
            && value.chars().all(|ch| ch.is_alphanumeric() || ch == '_');
        if !word || !self.page || TEXTS.contains(&name) {
            return None;
        }
        if name == "Handler" || EVENTS.iter().any(|ending| name.ends_with(ending)) {
            self.name(RefKind::Call, "handler", value, line);
        } else if let Some(written) = own_type {
            // The type of the element says whether it has such an event.
            let form = format!("handler\t{written}\t{name}");
            self.name(RefKind::Call, &form, value, line);
        }
        None
    }

    /// The nearest element of a name, from the own template outwards.
    fn element(&mut self, at: usize, name: &str, line: u32) -> Option<usize> {
        let mut scope = self.template(at);
        loop {
            let known = self.elements_by_name.get(name).into_iter().flatten();
            let found = known.copied().find(|&other| self.template(other) == scope);
            if let Some(found) = found {
                let own = self.named(found).map_or(0, |(_, line)| line);
                self.name(RefKind::Value, &format!("own\t{own}"), name, line);
                return Some(found);
            }
            scope = self.template(scope?);
        }
    }

    /// What a markup extension reads; returns its value as C#.
    fn value(
        &mut self,
        at: usize,
        made: &Extension<'t>,
        line: u32,
        context: &Context,
    ) -> Option<String> {
        for (key, nested) in &made.named {
            if matches!(
                *key,
                "Converter" | "ConverterParameter" | "FallbackValue" | "TargetNullValue" | "Source"
            ) && made.name != "RelativeSource"
                && let Some(inner) = Extension::read(nested)
                && inner.name != "RelativeSource"
                && (*key != "Source" || !made.name.ends_with("Binding"))
            {
                self.value(at, &inner, line, context);
            }
        }
        match made.name {
            "TemplateBinding" => {
                let path = self.expression(at, made.path())?;
                self.read_of(context.target.as_deref()?, &path, line);
                None
            }
            "x:Bind" => {
                let path = self.expression(at, made.path())?;
                // The page itself, or the item of the template.
                let inside = self.template(at).is_some();
                if !inside {
                    for given in std::iter::once(made.path()).chain(arguments(made.path())) {
                        self.element(at, given.split('.').next().unwrap_or(given), line);
                    }
                }
                let raw = made.path();
                let written = match (&context.expression, inside) {
                    (Some(row), true) => self.of_row(at, row, raw, line)?,
                    (None, true) => return None,
                    _ if self.page => path,
                    _ => return None,
                };
                self.show(line, &written);
                Some(written)
            }
            "Binding" | "CompiledBinding" | "ReflectionBinding" => {
                self.binding(at, made, line, context)
            }
            "StaticResource" | "DynamicResource" | "ThemeResource" => {
                let key = made
                    .get("ResourceKey")
                    .or_else(|| made.get("Key"))
                    .or(made.first)?;
                let key = self.resource_key(at, key)?;
                let (own, files) = self.resource(at, &key);
                let own = own.and_then(|own| self.keyed(own)).map(|(_, line)| line);
                let form = match own {
                    Some(own) if files.is_empty() => format!("own\t{own}"),
                    // The files that come before the entry of the page.
                    own => {
                        let files: String = files.iter().map(|file| format!("\t{file}")).collect();
                        format!("resource\t{}{files}", own.unwrap_or(0))
                    }
                };
                self.name(RefKind::Value, &form, &key, line);
                None
            }
            "x:Static" => {
                let member = made.get("Member").or(made.first)?;
                let written = self.expression(at, member)?;
                self.show(line, &written);
                Some(written)
            }
            "x:Type" | "DataTemplate" => {
                let written = self.written_type(at, made.get("TypeName").or(made.first)?)?;
                self.show(line, &format!("typeof({written})"));
                None
            }
            "x:Reference" => {
                self.element(at, made.get("Name").or(made.first)?, line);
                None
            }
            name => {
                for nested in made
                    .first
                    .iter()
                    .chain(made.named.iter().map(|(_, value)| value))
                {
                    if let Some(inner) = Extension::read(nested) {
                        self.value(at, &inner, line, context);
                    }
                }
                if let Some(written) = self.written_type(at, name) {
                    self.name(RefKind::Call, "extension", &written, line);
                }
                None
            }
        }
    }

    /// The C# of `{x:Bind Path}` in a template whose row is `row`.
    fn of_row(&mut self, at: usize, row: &str, raw: &'t str, line: u32) -> Option<String> {
        let path = self.expression(at, raw)?;
        let called = raw.split('(').next().unwrap_or(raw);
        // `m:Text.Empty`, a member of a type
        let fixed = called.contains(':');
        if raw.starts_with('(') {
            // `((m:Person)Item).Name`: the row stands behind the type of the cast.
            let cast = path.find(')')? + 1;
            let (cast, rest) = path.split_at(cast);
            let named = rest.starts_with(|ch: char| ch.is_alphabetic() || ch == '_');
            return named.then(|| format!("{cast}{row}.{rest}"));
        }
        if !raw.contains('(') {
            return Some(if fixed { path } else { format!("{row}.{path}") });
        }
        // `{x:Bind sys:String.Format('{0}', Total)}`: paths of the row as arguments
        for given in arguments(raw) {
            if let Some(given) = self.expression(at, given) {
                self.show(line, &format!("{row}.{given}"));
            }
        }
        let called = path.split('(').next().unwrap_or(&path);
        Some(if fixed {
            format!("{called}()")
        } else {
            format!("{row}.{called}()")
        })
    }

    fn binding(
        &mut self,
        at: usize,
        made: &Extension<'t>,
        line: u32,
        context: &Context,
    ) -> Option<String> {
        let mut path = made.path();
        let mut start = context.expression.clone();
        if let Some(stated) = made.get("x:DataType") {
            let written = self.written_type(at, stated)?;
            let path = self.expression(at, path)?;
            self.variables += 1;
            let variable = format!("context_{}", self.variables);
            self.write(line, &format!(" {{ {written} {variable} = default;"));
            self.show(line, &format!("{variable}.{path}"));
            self.write(line, " }");
            return None;
        }
        let hashed = path.trim_start_matches('!').strip_prefix('#');
        let named = made
            .get("ElementName")
            .or_else(|| hashed.map(|rest| rest.split('.').next().unwrap_or(rest)));
        if let Some(name) = named {
            let found = self.element(at, name, line)?;
            if let Some(rest) = hashed {
                path = rest.split_once('.').map_or("", |(_, rest)| rest);
            }
            let rest = path
                .strip_prefix("DataContext.")
                .or_else(|| path.strip_prefix("BindingContext."));
            if let Some(rest) = rest {
                path = rest;
                start = self.contexts[found].as_ref()?.expression.clone();
            } else {
                let own = self.template(found).is_none() && self.page;
                start = own.then(|| name.to_owned());
            }
        } else if let Some(source) = made.get("RelativeSource").or_else(|| made.get("Source")) {
            let relative = Extension::read(source)?;
            if relative.name == "StaticResource"
                && let Some(key) = relative.first
                && let Some(key) = self.resource_key(at, key)
                && let Some(held) = self.resource(at, &key).0
                && let Some(written) = self.written_type(held, self.elements[held].name)
            {
                self.value(at, &relative, line, context);
                let path = self.expression(at, path)?;
                self.variables += 1;
                let variable = format!("context_{}", self.variables);
                self.write(line, &format!(" {{ {written} {variable} = default;"));
                self.show(line, &format!("{variable}.{path}"));
                self.write(line, " }");
                return None;
            }
            if relative.name != "RelativeSource" {
                let value = self.value(at, &relative, line, context)?;
                if matches!(path.trim(), "" | ".") {
                    return Some(value);
                }
                let path = self.expression(at, path)?;
                let written = format!("{value}.{path}");
                self.show(line, &written);
                return Some(written);
            }
            if relative.first == Some("TemplatedParent")
                || relative.get("Mode") == Some("TemplatedParent")
            {
                let path = self.expression(at, path)?;
                self.read_of(context.target.as_deref()?, &path, line);
                return None;
            }
            let ancestor = relative.get("AncestorType")?;
            let written = self.written_type(at, ancestor);
            if let Some(written) = &written {
                self.show(line, &format!("typeof({written})"));
            }
            if path.starts_with("DataContext") || path.starts_with("BindingContext") {
                return None;
            }
            let written = written?;
            let path = self.expression(at, path)?;
            self.variables += 1;
            let variable = format!("context_{}", self.variables);
            self.write(
                line,
                &format!(" {{ {written} {variable} = default; return {variable}.{path}; }}"),
            );
            return None;
        }
        // `Path=(local:Marker.Kind)`, a property that another class attaches
        for attached in path.split('(').skip(1) {
            if let Some((holder, property)) = attached
                .split(')')
                .next()
                .and_then(|it| it.rsplit_once('.'))
                && let Some(written) = self.written_type(at, holder)
            {
                self.show(line, &format!("{written}.{property}Property"));
            }
        }
        let start = start?;
        // The framework looks the name up when the page runs.
        let start = match start.strip_prefix("context_") {
            Some(rest) if !context.compiled || made.name == "ReflectionBinding" => {
                format!("guess_{rest}")
            }
            _ => start,
        };
        if matches!(path.trim(), "" | ".") {
            return Some(start);
        }
        // `(local:Marker.Kind)` and indexes by text are no C#.
        let path = self
            .expression(at, path)
            .filter(|path| !path.starts_with('('))?;
        let written = format!("{start}.{path}");
        self.show(line, &written);
        Some(written)
    }
}

/// The C# of a file on its own lines, for readers of the whole text.
pub fn code_of(path: &str, text: &str) -> String {
    class_of(path, text).0
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The written C# without blank lines, as `LINE CODE`.
    fn code(text: &str) -> Vec<String> {
        let code = class_of("Views/Page.xaml", text).0;
        (1..)
            .zip(code.lines())
            .filter(|(_, line)| !line.trim().is_empty())
            .map(|(at, line)| format!("{at} {}", line.trim()))
            .collect()
    }

    fn named(text: &str) -> Vec<String> {
        let facts = class_of("Views/Page.xaml", text).1;
        facts
            .refs
            .iter()
            .filter_map(|it| {
                let form = it.qualifier.as_deref()?.strip_prefix(XAML_NAME)?;
                Some(format!("{} {form} {}", it.line, it.name))
            })
            .collect()
    }

    #[test]
    fn a_page_is_a_class_on_its_own_lines() {
        let page = "<Page x:Class=\"Shop.Main\" xmlns:x=\"x\" xmlns:m=\"using:Shop.Models\">\n  <!-- <Button Click=\"Gone\" /> -->\n  <m:Card x:Name=\"Top\"\n    Title=\"{x:Bind Model.Name}\" Click=\"Save\" />\n  <List ItemsSource=\"{x:Bind Model.Rows}\">\n    <List.ItemTemplate><DataTemplate x:DataType=\"m:Row\">\n      <Text Text=\"{x:Bind Size}\" Tag=\"{x:Bind m:Text.Of('a, b', Size)}\" />\n    </DataTemplate></List.ItemTemplate>\n  </List>\n</Page>";
        assert_eq!(
            code(page),
            [
                "1 partial class Page_ { ~Page_() {",
                "3 return new Shop.Models.Card();",
                "4 { Shop.Models.Card tag_1 = default; return tag_1.Title; } return Model.Name; { Shop.Models.Card tag_2 = default; return tag_2.Click; }",
                "5 return Model.Rows; var rows_3 = Model.Rows;",
                "6 foreach (var guess_4 in rows_3) { { Shop.Models.Row context_5 = default; Shop.Models.Row guess_5 = default;",
                "7 return context_5.Size; return context_5.Size; return Shop.Models.Text.Of();",
                "8 }}}}",
            ]
        );
        assert_eq!(named(page), ["1 behind Page.xaml", "4 handler Save"]);
    }

    #[test]
    fn names_and_resources_belong_to_their_scope() {
        let page = "<Page x:Class=\"A.P\" xmlns:x=\"x\">\n <Page.Resources><Brush x:Key=\"Ink\"/><Style TargetType=\"Button\" />\n  <Style x:Key=\"Big\" BasedOn=\"{StaticResource {x:Type Button}}\"/></Page.Resources>\n <Text x:Name=\"Head\"/>\n <ListBox.ItemTemplate><DataTemplate><Text x:Name=\"Head\"/>\n  <Text Text=\"{Binding Text, ElementName=Head}\"/></DataTemplate></ListBox.ItemTemplate>\n <Text Text=\"{Binding Text, ElementName=Head}\" Ink=\"{StaticResource Ink}\" Far=\"{StaticResource Far}\"/>\n <Setter Target=\"Head.Margin\"/>\n</Page>";
        assert_eq!(
            named(page),
            [
                "1 behind Page.xaml",
                "3 own\t2 {x:Type Button}",
                "6 own\t5 Head",
                "7 own\t4 Head",
                "7 own\t2 Ink",
                "7 resource\t0 Far",
                "8 own\t4 Head",
            ]
        );
        let facts = class_of("Views/Page.xaml", page).1;
        let symbols: Vec<String> = facts
            .symbols
            .iter()
            .map(|it| format!("{} {} {}", it.line, it.name, it.exported))
            .collect();
        assert_eq!(
            symbols,
            [
                "2 Ink true",
                "2 {x:Type Button} true",
                "3 Big true",
                "4 Head true",
                "5 Head false"
            ]
        );
    }

    #[test]
    fn contexts_follow_what_the_page_states() {
        let page = "<Page x:Class=\"A.P\" xmlns=\"https://github.com/avaloniaui\" xmlns:x=\"x\" xmlns:m=\"using:M\"\n  Title=\"{Binding Name}\"\n  x:DataType=\"m:Main\">\n <Panel DataContext=\"{Binding Item}\">\n  <Text Text=\"{Binding Id}\"/></Panel>\n <Style Selector=\"m|Rating:pressed\"><Setter Property=\"Stars\"/>\n  <ControlTemplate><Text Text=\"{TemplateBinding Count}\"/></ControlTemplate></Style>\n <Text Text=\"{Binding !Open}\" Tip=\"{}{Binding Rows}\"/>\n</Page>";
        assert_eq!(
            code(page),
            [
                "1 partial class Page_ { ~Page_() { { M.Main context_1 = default; M.Main guess_1 = default;",
                "2 return context_1.Name;",
                "4 return context_1.Item; var context_2 = context_1.Item; var guess_2 = context_2;",
                "5 return context_2.Id;",
                "6 { M.Rating context_3 = default; return context_3.Stars; }",
                "7 { M.Rating context_4 = default; return context_4.Count; }",
                "8 return context_1.Open;",
                "9 }}}",
            ]
        );
    }

    #[test]
    fn cut_pages_end() {
        let page = "<Page x:Class=\"A.P\" xmlns:m=\"using:M\" x:DataType=\"m:R\"><Page.Resources><Style TargetType=\"{x:Type m:R}\"/></Page.Resources><m:R Text=\"{x:Bind m:F.G('a', Größe[0])}\" B=\"{Binding Source={StaticResource {x:Type m:R}}, Path=(m:R.S)}\"/><!-- a --><![CDATA[ b ]]></Page>";
        for end in (0..page.len()).filter(|&end| page.is_char_boundary(end)) {
            for text in [&page[..end], &page[end..]] {
                assert!(class_of("a.xaml", text).0.starts_with("partial class"));
            }
        }
        // Thousands of nested elements end, too.
        let deep = "<G>".repeat(20_000);
        assert!(class_of("a.xaml", &deep).0.len() < deep.len());
    }
}
