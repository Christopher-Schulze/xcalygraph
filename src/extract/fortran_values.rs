//! Declarations of a Fortran file that decide which procedure a call runs: the bindings and
//! components of types, generic interfaces, the arguments of procedures and the types of what a
//! call passes. The resolver picks the procedure (`crate::resolve::fortran`).

use crate::domain::facts::{Facts, NO_BYTE, RefKind, SourceIdentity, SourceIdentityKind};
use crate::domain::hash::FastMap;

/// Longer continuations hold data, no call that has to be told apart.
const ARGUMENT_BYTES: usize = 4000;

/// Arguments that stand in an included file.
const MORE: &str = " ...";

/// A type as `base:name or kind:rank`: `real:wp:1`, `class:list:0`; `?` for what is not known.
type Form = String;

/// One program unit, type or interface that is still open.
enum Open {
    Module,
    Procedure(Procedure),
    /// A type with its name; bindings follow behind `contains`.
    Type(String),
    /// An interface with its name; empty for an abstract one or one without a name.
    Interface(String),
    Abstract,
}

#[derive(Default)]
struct Procedure {
    name: String,
    line: u32,
    arguments: Vec<String>,
    /// Names with their form; an optional argument ends in `?`.
    variables: FastMap<String, Form>,
    /// Inside an interface block: declared here, written elsewhere.
    declared: bool,
    /// The interface is the one of a procedure outside of modules, not of an argument, a function
    /// of C or an abstract one.
    external: bool,
}

/// Adds two file-level identities. `FortranDeclarations`, one line per declaration, seen by other
/// files: `M module`, `U module only-or-all local=name,..`, `T type parent`,
/// `B type name procedure nopass`, `G type name binding,..`, `F type component form`,
/// `I name procedure,..`, `V variable form`, `P line name mark argument=form,..`.
/// `CallArguments`: `byte receiver argument,..` per call; the receiver is a type with the
/// components behind it (`class:list:0%head`), `!` marks an element of a variable.
pub(super) fn add(path: &str, source: &str, facts: &mut Facts) {
    let fixed = path
        .rsplit('.')
        .next()
        .is_some_and(|extension| matches!(extension, "f" | "F" | "for" | "ftn"));
    let mut reader = Reader {
        lines: Vec::new(),
        open: Vec::new(),
        module: FastMap::default(),
        scopes: Vec::new(),
    };
    for (line, text) in statements(source, fixed) {
        reader.statement(line, &text);
    }
    while !reader.open.is_empty() {
        reader.close(u32::MAX);
    }
    let calls = reader.calls(source, facts);
    let mut identities = facts
        .source_identities
        .take()
        .unwrap_or_default()
        .into_vec();
    for (kind, lines) in [
        (SourceIdentityKind::FortranDeclarations, reader.lines),
        (SourceIdentityKind::CallArguments, calls),
    ] {
        if !lines.is_empty() {
            identities.push(SourceIdentity {
                kind,
                index: 0,
                identity: lines.join("\n"),
            });
        }
    }
    identities.sort_by_key(|identity| (identity.kind, identity.index));
    if !identities.is_empty() {
        facts.source_identities = Some(identities.into_boxed_slice());
    }
}

/// The statements with their first line, in lower case, without comments and continuation marks.
/// Text in quotes becomes `''`.
fn statements(source: &str, fixed: bool) -> Vec<(u32, String)> {
    let mut found: Vec<(u32, String)> = Vec::new();
    let mut continued = false;
    for (at, line) in source.lines().enumerate() {
        let number = at as u32 + 1;
        // `#include "arguments.inc"` inside a list of arguments: some are not in this file.
        if continued
            && line.starts_with("#include")
            && let Some((_, last)) = found.last_mut()
        {
            last.push_str(MORE);
            last.push(',');
            continue;
        }
        if line.starts_with('#') || fixed && line.starts_with(['c', 'C', '*', '!', 'd', 'D']) {
            continue;
        }
        let bytes = line.as_bytes();
        let behind_mark = fixed
            && bytes.len() > 5
            && !matches!(bytes[5], b' ' | b'0')
            && bytes[..5].iter().all(|byte| *byte == b' ');
        let text = clean(if behind_mark {
            line.get(6..).unwrap_or_default()
        } else {
            line
        });
        let mut text = text.trim();
        if text.is_empty() {
            continue;
        }
        let joins = continued || behind_mark;
        text = text.strip_prefix('&').filter(|_| joins).unwrap_or(text);
        continued = !fixed && text.ends_with('&');
        text = text.strip_suffix('&').unwrap_or(text).trim();
        if joins && let Some((_, last)) = found.last_mut() {
            last.push(' ');
            last.push_str(text);
        } else {
            found.extend(
                text.split(';')
                    .map(str::trim)
                    .filter(|part| !part.is_empty())
                    .map(|part| (number, part.to_owned())),
            );
        }
    }
    found
}

/// A line in lower case without its comment; the inside of quotes is left out.
fn clean(line: &str) -> String {
    let mut text = String::with_capacity(line.len());
    let mut quote = None;
    for ch in line.chars() {
        match quote {
            Some(open) if ch == open => {
                quote = None;
                text.push('\'');
            }
            Some(_) => {}
            None if ch == '!' => break,
            None if matches!(ch, '\'' | '"') => {
                quote = Some(ch);
                text.push('\'');
            }
            None => text.push(ch.to_ascii_lowercase()),
        }
    }
    if quote.is_some() && line.trim_end().ends_with('&') {
        text.push_str("'&");
    }
    text
}

struct Reader {
    lines: Vec<String>,
    open: Vec<Open>,
    /// Variables of the module or program.
    module: FastMap<String, Form>,
    /// Finished procedures: first and last line with their variables.
    scopes: Vec<(u32, u32, FastMap<String, Form>)>,
}

impl Reader {
    fn statement(&mut self, line: u32, text: &str) {
        let words: Vec<&str> = words(text).take(4).collect();
        let first = words.first().copied().unwrap_or_default();
        let second = words.get(1).copied().unwrap_or_default();
        if first.starts_with("end") && self.ends(first, second, text) {
            self.close(line);
            return;
        }
        match first {
            "module" if !matches!(second, "procedure" | "function" | "subroutine") => {
                self.lines.push(format!("M\t{second}"));
                self.open.push(Open::Module);
                return;
            }
            "submodule" => {
                // `submodule (parent:other) name`
                self.lines.push(format!("U\t{second}\tall\t"));
                self.lines.push(format!("S\t{second}"));
                self.open.push(Open::Module);
                return;
            }
            "program" => {
                self.open.push(Open::Module);
                return;
            }
            "use" => {
                self.uses(text);
                return;
            }
            "interface" => {
                let name = text["interface".len()..].trim().replace(' ', "");
                self.open.push(Open::Interface(name));
                return;
            }
            "abstract" if second == "interface" => {
                self.open.push(Open::Abstract);
                return;
            }
            "type" if is_type_head(text) => {
                self.type_head(text);
                return;
            }
            _ => {}
        }
        if self.specific(first, second, text) {
            return;
        }
        if let Some(procedure) = procedure(line, text) {
            let mut procedure = procedure;
            procedure.declared = matches!(self.open.last(), Some(Open::Abstract));
            if let Some(Open::Interface(name)) = self.open.last() {
                procedure.declared = true;
                procedure.external = !text.starts_with("module ")
                    && !text.contains("bind")
                    && !self.open.iter().any(|open| {
                        matches!(open, Open::Procedure(around) if around.arguments.contains(&procedure.name))
                    });
                if !name.is_empty() {
                    self.lines.push(format!("I\t{name}\t{}", procedure.name));
                }
            }
            self.open.push(Open::Procedure(procedure));
            return;
        }
        if let Some(declared) = declaration(text) {
            self.declare(declared);
        }
    }

    /// Whether `end ..` closes a unit and no block of statements.
    fn ends(&self, first: &str, second: &str, text: &str) -> bool {
        let what = if first == "end" { second } else { &first[3..] };
        if text.contains('=') {
            return false;
        }
        match what {
            "" => first == "end",
            "module" | "submodule" | "program" | "subroutine" | "function" | "procedure"
            | "interface" | "type" => true,
            _ => false,
        }
    }

    fn close(&mut self, line: u32) {
        let Some(Open::Procedure(procedure)) = self.open.pop() else {
            return;
        };
        let arguments: Vec<String> = procedure
            .arguments
            .iter()
            .map(|name| {
                let form = procedure.variables.get(name).map_or("?", String::as_str);
                format!("{name}={form}")
            })
            .collect();
        let mark = match (procedure.declared, procedure.external) {
            (_, true) => "external",
            (true, false) => "declared",
            (false, false) => "",
        };
        self.lines.push(format!(
            "P\t{}\t{}\t{mark}\t{}",
            procedure.line,
            procedure.name,
            arguments.join(",")
        ));
        self.scopes
            .push((procedure.line, line, procedure.variables));
    }

    /// `use kinds, only: wp => rk, helper`
    fn uses(&mut self, text: &str) {
        let rest = text["use".len()..].trim_start();
        let rest = match (rest.strip_prefix(','), rest.split_once("::")) {
            (Some(_), Some((_, name))) => name.trim_start(),
            _ => rest.trim_start_matches(':').trim_start(),
        };
        let (module, list) = rest.split_once(',').unwrap_or((rest, ""));
        let list = list.trim();
        let (mark, list) = match list.strip_prefix("only") {
            Some(names) => ("only", names.trim_start().trim_start_matches(':')),
            None => ("all", list),
        };
        let names: Vec<String> = list
            .split(',')
            .map(|name| name.replace(' ', "").replace("=>", "="))
            .filter(|name| !name.is_empty())
            .collect();
        self.lines
            .push(format!("U\t{}\t{mark}\t{}", module.trim(), names.join(",")));
    }

    /// `type, extends(base) :: list`
    fn type_head(&mut self, text: &str) {
        let (head, name) = text.split_once("::").unwrap_or(("", &text["type".len()..]));
        let name = words(name).next().unwrap_or_default().to_owned();
        let parent = head
            .split_once("extends")
            .and_then(|(_, rest)| words(rest).next())
            .unwrap_or_default();
        self.lines.push(format!("T\t{name}\t{parent}"));
        self.open.push(Open::Type(name));
    }

    /// Bindings of a type and the procedures behind a generic interface.
    fn specific(&mut self, first: &str, second: &str, text: &str) -> bool {
        match self.open.last() {
            Some(Open::Type(owner)) if matches!(first, "procedure" | "generic") => {
                let (head, list) = match text.split_once("::") {
                    Some(parts) => parts,
                    None => ("", &text[first.len()..]),
                };
                if first == "generic" {
                    if let Some((name, targets)) = list.split_once("=>") {
                        self.lines.push(format!(
                            "G\t{owner}\t{}\t{}",
                            name.replace(' ', ""),
                            names(targets).join(",")
                        ));
                    }
                    return true;
                }
                // `procedure(callback), pointer :: run` is a component.
                if head.contains("pointer") {
                    return true;
                }
                let nopass = if head.contains("nopass") {
                    "nopass"
                } else {
                    ""
                };
                for part in split(list) {
                    let (name, target) = part.split_once("=>").unwrap_or((part, part));
                    let (name, target) = (names(name), names(target));
                    if let (Some(name), Some(target)) = (name.first(), target.first()) {
                        self.lines
                            .push(format!("B\t{owner}\t{name}\t{target}\t{nopass}"));
                    }
                }
                true
            }
            Some(Open::Type(_)) => matches!(first, "final" | "contains"),
            Some(Open::Interface(name))
                if first == "procedure" || first == "module" && second == "procedure" =>
            {
                let list = text
                    .split_once("::")
                    .map(|(_, list)| list)
                    .or_else(|| text.split_once("procedure").map(|(_, list)| list))
                    .unwrap_or_default();
                if !name.is_empty() {
                    self.lines
                        .push(format!("I\t{name}\t{}", names(list).join(",")));
                }
                true
            }
            _ => false,
        }
    }

    fn declare(&mut self, declared: Vec<(String, Form)>) {
        match self.open.last_mut() {
            Some(Open::Type(owner)) => {
                for (name, form) in declared {
                    self.lines.push(format!(
                        "F\t{owner}\t{name}\t{}",
                        form.trim_end_matches('?')
                    ));
                }
            }
            Some(Open::Procedure(procedure)) => procedure.variables.extend(declared),
            Some(Open::Module) | None => {
                for (name, form) in declared {
                    self.lines.push(format!("V\t{name}\t{form}"));
                    self.module.insert(name, form);
                }
            }
            Some(Open::Interface(_) | Open::Abstract) => {}
        }
    }

    /// What each call of the file passes and what it is called on.
    fn calls(&self, source: &str, facts: &Facts) -> Vec<String> {
        let mut lines = Vec::new();
        for reference in &facts.refs {
            if reference.kind != RefKind::Call || reference.byte == NO_BYTE {
                continue;
            }
            let scope = self
                .scopes
                .iter()
                .filter(|(from, to, _)| (*from..=*to).contains(&reference.line))
                .collect::<Vec<_>>();
            let scope = Scope {
                nested: scope,
                module: &self.module,
            };
            let behind = reference.byte as usize + reference.name.len();
            let inside = source.get(behind..).and_then(inside);
            let forms: Vec<String> = inside
                .map(|inside| {
                    split(&inside)
                        .into_iter()
                        .map(|argument| scope.argument(argument.trim()))
                        .collect()
                })
                .unwrap_or_default();
            let receiver = match reference.qualifier.as_deref() {
                Some(path) => scope.path(&path.to_ascii_lowercase()),
                // `values(3)` is an element, no call.
                None if scope
                    .variable(&reference.name.to_ascii_lowercase())
                    .is_some() =>
                {
                    "!".to_owned()
                }
                None => String::new(),
            };
            lines.push(format!(
                "{}\t{receiver}\t{}",
                reference.byte,
                forms.join(",")
            ));
        }
        lines
    }
}

/// The variables that a line sees, the innermost procedure last.
struct Scope<'a> {
    nested: Vec<&'a (u32, u32, FastMap<String, Form>)>,
    module: &'a FastMap<String, Form>,
}

impl Scope<'_> {
    fn variable(&self, name: &str) -> Option<&str> {
        self.nested
            .iter()
            .max_by_key(|(from, _, variables)| (variables.contains_key(name), *from))
            .and_then(|(_, _, variables)| variables.get(name))
            .or_else(|| self.module.get(name))
            .map(|form| form.trim_end_matches('?'))
    }

    /// `class:list:0%head` of `me%head`; the name itself when nothing here declares it.
    fn path(&self, path: &str) -> String {
        // Which element of `rows(i)%name` changes nothing about its type.
        let path = strip_groups(path);
        let mut parts = path.split('%');
        let first = parts.next().unwrap_or_default();
        let mut text = match self.variable(first) {
            Some(form) => form.to_owned(),
            None => format!("@{first}"),
        };
        for part in parts {
            text.push('%');
            text.push_str(part);
        }
        text
    }

    /// `name=form` for a named argument, else the form.
    fn argument(&self, text: &str) -> String {
        if let Some((name, value)) = text.split_once('=')
            && !value.starts_with('=')
            && is_name(name.trim())
        {
            return format!("{}={}", name.trim(), self.form(value.trim()));
        }
        self.form(text)
    }

    fn form(&self, text: &str) -> Form {
        let unknown = || "?".to_owned();
        if matches!(text, ".true." | ".false.") {
            return "logical::0".to_owned();
        }
        if let Some(list) = text
            .strip_prefix('[')
            .and_then(|list| list.strip_suffix(']'))
            .or_else(|| {
                text.strip_prefix("(/")
                    .and_then(|list| list.strip_suffix("/)"))
            })
        {
            let first = split(list).first().map(|first| self.form(first.trim()));
            return match first.as_deref().and_then(|form| form.strip_suffix(":0")) {
                Some(form) => format!("{form}:1"),
                None => unknown(),
            };
        }
        // `ck_'text'`
        if let Some(kind) = text.strip_suffix("''")
            && (kind.is_empty() || kind.strip_suffix('_').is_some_and(is_name))
        {
            return format!("character:{}:0", kind.trim_end_matches('_'));
        }
        if let Some(form) = number(text.strip_prefix('-').unwrap_or(text)) {
            return form;
        }
        if !text.starts_with(|ch: char| ch.is_ascii_alphabetic()) {
            return unknown();
        }
        let end = text
            .find(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '_'))
            .unwrap_or(text.len());
        let (name, rest) = text.split_at(end);
        let rest = rest.trim();
        if rest.starts_with('%') {
            let outside = strip_groups(text);
            if !outside.split('%').all(is_name) {
                return unknown();
            }
            // `list%rows(3)` is an element, `list%rows(2:3)` a part of the rows.
            return match last_group(text) {
                Some(index) => format!("{}({})", self.path(text), ranges(index)),
                None => self.path(text),
            };
        }
        if let Some(form) = self.intrinsic(name, rest) {
            return form;
        }
        match self.variable(name) {
            Some(form) if rest.is_empty() => form.to_owned(),
            Some(form) if rest.starts_with('(') && group(rest) == Some(rest.len()) => {
                element(form, rest)
            }
            _ => unknown(),
        }
    }
}

impl Scope<'_> {
    /// The result of an intrinsic function: `int(n, ik)`, `trim(name)`, `size(values)`.
    fn intrinsic(&self, name: &str, rest: &str) -> Option<Form> {
        if group(rest) != Some(rest.len()) || self.variable(name).is_some() {
            return None;
        }
        let arguments = split(&rest[1..rest.len() - 1]);
        let first = self.form(arguments.first()?.trim());
        let rank = first
            .rsplit(':')
            .next()
            .filter(|_| first != "?")
            .unwrap_or("?");
        let kind = |at: usize| {
            arguments.get(at).map_or("", |kind| {
                kind.trim_start()
                    .strip_prefix("kind")
                    .and_then(|kind| kind.trim_start().strip_prefix('='))
                    .unwrap_or(kind)
                    .trim()
            })
        };
        Some(match name {
            "int" | "nint" | "floor" | "ceiling" => format!("integer:{}:{rank}", kind(1)),
            "real" => format!("real:{}:{rank}", kind(1)),
            "dble" => format!("double::{rank}"),
            "len" | "len_trim" | "index" => "integer::0".to_owned(),
            "size" if arguments.len() == 1 => "integer::0".to_owned(),
            "present" | "associated" | "allocated" => "logical::0".to_owned(),
            "trim" | "adjustl" | "adjustr" if first.starts_with("character") => first,
            _ => return None,
        })
    }
}

/// The form of `values(3)` or `values(:, 2)`.
fn element(form: &str, index: &str) -> Form {
    let Some((base, rank)) = form.rsplit_once(':') else {
        return form.to_owned();
    };
    if matches!(rank, "0" | "?") {
        // `name(1:3)` of a text is a text.
        return form.to_owned();
    }
    format!("{base}:{}", ranges(index))
}

/// How many dimensions the index `(:, 2, 1:3)` keeps.
fn ranges(index: &str) -> usize {
    let inside = group(index).map_or(index, |end| &index[1..end - 1]);
    split(inside)
        .iter()
        .filter(|part| strip_groups(part).contains(':'))
        .count()
}

/// `1`, `1_ik`, `1.5`, `1.5_wp`, `1d0`
fn number(text: &str) -> Option<Form> {
    if !text.starts_with(|ch: char| ch.is_ascii_digit() || ch == '.') {
        return None;
    }
    let (digits, kind) = text.split_once('_').unwrap_or((text, ""));
    let body = digits.trim_start_matches(|ch: char| ch.is_ascii_digit());
    if body.is_empty() {
        return Some(format!("integer:{kind}:0"));
    }
    let exponent = body.trim_start_matches(|ch: char| ch.is_ascii_digit() || ch == '.');
    let power = exponent.trim_start_matches(['e', 'd', '+', '-']);
    if !power.chars().all(|ch| ch.is_ascii_digit()) || (exponent.is_empty() && !body.contains('.'))
    {
        return None;
    }
    Some(if exponent.starts_with('d') {
        "double::0".to_owned()
    } else {
        format!("real:{kind}:0")
    })
}

/// The arguments behind the name of a call, cleaned over continued lines.
fn inside(rest: &str) -> Option<String> {
    let start = rest.trim_start_matches([' ', '\t']);
    if !start.starts_with('(') {
        return None;
    }
    let mut end = start.len().min(ARGUMENT_BYTES);
    while !start.is_char_boundary(end) {
        end -= 1;
    }
    let mut text = String::new();
    for line in start[..end].lines() {
        let line = clean(line);
        let line = line.trim();
        text.push_str(line.strip_prefix('&').unwrap_or(line).trim_end_matches('&'));
        if let Some(end) = group(&text) {
            return Some(text[1..end - 1].to_owned());
        }
    }
    None
}

/// `integer(ik), intent(in), optional :: a, b(:)`
fn declaration(text: &str) -> Option<Vec<(String, Form)>> {
    let (base, rest) = type_specifier(text)?;
    let (attributes, list) = match rest.split_once("::") {
        Some((attributes, list)) => (attributes, list),
        None if rest.trim_start().starts_with(',') => return None,
        None => ("", rest),
    };
    let rank = attributes
        .split_once("dimension")
        .and_then(|(_, rest)| {
            let rest = rest.trim_start();
            group(rest).map(|end| split(&rest[1..end - 1]).len())
        })
        .unwrap_or(0);
    let optional = if attributes.contains("optional") {
        "?"
    } else {
        ""
    };
    let mut found = Vec::new();
    for part in split(list) {
        let part = part.trim();
        let end = part.find(|ch: char| !is_word(ch)).unwrap_or(part.len());
        let (name, rest) = part.split_at(end);
        if !is_name(name) {
            continue;
        }
        let rest = rest.trim_start();
        let own = group(rest).filter(|_| rest.starts_with('('));
        let rank = own.map_or(rank, |end| split(&rest[1..end - 1]).len());
        found.push((name.to_owned(), format!("{base}:{rank}{optional}")));
    }
    Some(found)
}

/// `real(wp)` as `real:wp` and what stands behind it.
fn type_specifier(text: &str) -> Option<(String, &str)> {
    for (word, base) in [
        ("integer", "integer"),
        ("real", "real"),
        ("double precision", "double"),
        ("complex", "complex"),
        ("character", "character"),
        ("logical", "logical"),
        ("type", "type"),
        ("class", "class"),
    ] {
        let Some(rest) = text.strip_prefix(word) else {
            continue;
        };
        if rest.starts_with(is_word) {
            continue;
        }
        let mut rest = rest.trim_start();
        let mut kind = String::new();
        if rest.starts_with('(') {
            let end = group(rest)?;
            let inside = &rest[1..end - 1];
            kind = match base {
                "type" | "class" => inside.trim().to_owned(),
                "character" => split(inside)
                    .iter()
                    .find_map(|part| part.trim().strip_prefix("kind"))
                    .map(|kind| kind.trim_start().trim_start_matches('=').trim().to_owned())
                    .unwrap_or_default(),
                _ => {
                    let inside = inside.trim();
                    let named = inside.strip_prefix("kind").map(str::trim_start);
                    named
                        .and_then(|kind| kind.strip_prefix('='))
                        .unwrap_or(inside)
                        .trim()
                        .to_owned()
                }
            };
            rest = &rest[end..];
        } else if matches!(base, "type" | "class") {
            return None;
        } else if let Some(size) = rest.strip_prefix('*') {
            let size = size.trim_start();
            let end = if size.starts_with('(') {
                group(size)?
            } else {
                size.find(|ch: char| !ch.is_ascii_digit())
                    .unwrap_or(size.len())
            };
            if base != "character" {
                kind = size[..end].to_owned();
            }
            rest = &size[end..];
        }
        let kind = kind.replace([',', ':', ' ', '\t'], "");
        return Some((format!("{base}:{kind}"), rest));
    }
    None
}

/// `type :: list` and `type list`, no `type(list) :: x` and no `type = 3`.
fn is_type_head(text: &str) -> bool {
    let rest = text["type".len()..].trim_start();
    rest.starts_with(',') && rest.contains("::")
        || rest.starts_with("::")
        || is_name(rest) && !matches!(rest, "is")
}

/// `recursive function load(path, unit) result(ok)`
fn procedure(line: u32, text: &str) -> Option<Procedure> {
    let mut at = None;
    for word in ["subroutine", "function", "module procedure"] {
        for (start, _) in text.match_indices(word) {
            let behind = &text[start + word.len()..];
            let free = !text[..start].ends_with(is_word) && behind.starts_with([' ', '\t']);
            if free {
                at = at.or(Some((start, start + word.len(), word)));
            }
        }
    }
    let (start, end, word) = at?;
    let head = &text[..start];
    // Only prefixes and a result type stand in front.
    if head.contains(['=', '\'', '%']) || head.contains("::") {
        return None;
    }
    let rest = text[end..].trim_start();
    let name_end = rest.find(|ch: char| !is_word(ch)).unwrap_or(rest.len());
    let (name, rest) = rest.split_at(name_end);
    if !is_name(name) {
        return None;
    }
    let rest = rest.trim_start();
    let arguments = match group(rest).filter(|_| rest.starts_with('(')) {
        Some(end) => split(&rest[1..end - 1])
            .into_iter()
            .map(|name| name.trim().to_owned())
            .filter(|name| !name.is_empty())
            .collect(),
        None if rest.is_empty() || word != "function" => Vec::new(),
        None => return None,
    };
    let mut variables = FastMap::default();
    let result = head
        .split_whitespace()
        .find_map(|word| type_specifier(&head[head.find(word).unwrap_or(0)..]))
        .map(|(form, _)| format!("{form}:0"));
    if let Some(form) = result {
        variables.insert(name.to_owned(), form);
    }
    Some(Procedure {
        name: name.to_owned(),
        line,
        arguments,
        variables,
        declared: false,
        external: false,
    })
}

/// The names of `a, WRAP(b), operator(+)`; a macro around a name is left out.
fn names(list: &str) -> Vec<String> {
    split(list)
        .into_iter()
        .filter_map(|part| {
            let part = part.trim();
            if part.starts_with("operator") || part.starts_with("assignment") {
                return Some(part.replace([' ', ','], ""));
            }
            let part = match (part.find('('), part.rfind(')')) {
                (Some(open), Some(close)) if open < close => &part[open + 1..close],
                _ => part,
            };
            let name = part.trim();
            is_name(name).then(|| name.to_owned())
        })
        .collect()
}

/// The parts of a list between commas outside brackets.
fn split(list: &str) -> Vec<&str> {
    let (mut parts, mut depth, mut from) = (Vec::new(), 0usize, 0);
    for (at, ch) in list.char_indices() {
        match ch {
            '(' | '[' => depth += 1,
            ')' | ']' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                parts.push(&list[from..at]);
                from = at + 1;
            }
            _ => {}
        }
    }
    parts.push(&list[from..]);
    parts.retain(|part| !part.trim().is_empty());
    parts
}

/// The place behind the bracket that closes the first one.
fn group(text: &str) -> Option<usize> {
    let mut depth = 0usize;
    for (at, ch) in text.char_indices() {
        match ch {
            '(' | '[' => depth += 1,
            ')' | ']' => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    return Some(at + 1);
                }
            }
            _ if depth == 0 => return None,
            _ => {}
        }
    }
    None
}

/// The brackets that a text ends in.
fn last_group(text: &str) -> Option<&str> {
    let (mut depth, mut start) = (0usize, 0);
    for (at, ch) in text.char_indices() {
        match ch {
            '(' | '[' => {
                if depth == 0 {
                    start = at;
                }
                depth += 1;
            }
            ')' | ']' => depth = depth.checked_sub(1)?,
            _ => {}
        }
    }
    (depth == 0 && text.ends_with(')')).then(|| &text[start..])
}

/// The text outside every bracket.
fn strip_groups(text: &str) -> String {
    let mut depth = 0usize;
    text.chars()
        .filter(|ch| match ch {
            '(' | '[' => {
                depth += 1;
                false
            }
            ')' | ']' => {
                depth = depth.saturating_sub(1);
                false
            }
            ' ' => false,
            _ => depth == 0,
        })
        .collect()
}

fn words(text: &str) -> impl Iterator<Item = &str> {
    text.split(|ch: char| !is_word(ch))
        .filter(|word| !word.is_empty())
}

fn is_word(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || ch == '_'
}

fn is_name(text: &str) -> bool {
    text.starts_with(|ch: char| ch.is_ascii_alphabetic()) && text.chars().all(is_word)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SOURCE: &str = "module m\n  type, extends(base) :: list\n    real(wp), dimension(:) :: rows\n  contains\n    procedure, nopass :: add => WRAP(add_one)\n    generic, public :: put => add, &\n      ! why\n      more\n  end type\n  interface text\n    module procedure a, b\n  end interface\ncontains\n  recursive integer function run(l, x, s)\n    class(list), intent(inout) :: l\n    real(wp), optional :: x(:, :)\n    character(kind=ck, len=*) :: s\n    call l%rows(2)%put(1_ik, name='a,(b', x(1, :), -1.5e3) ; s = 'end'\n  end function\nend module\n";

    #[test]
    fn declarations_are_read() {
        let mut reader = Reader {
            lines: Vec::new(),
            open: Vec::new(),
            module: FastMap::default(),
            scopes: Vec::new(),
        };
        for (line, text) in statements(SOURCE, false) {
            reader.statement(line, &text);
        }
        assert_eq!(
            reader.lines,
            [
                "M\tm",
                "T\tlist\tbase",
                "F\tlist\trows\treal:wp:1",
                "B\tlist\tadd\tadd_one\tnopass",
                "G\tlist\tput\tadd,more",
                "I\ttext\ta,b",
                "P\t14\trun\t\tl=class:list:0,x=real:wp:2?,s=character:ck:0",
            ]
        );
        let nested: Vec<_> = reader.scopes.iter().collect();
        let scope = Scope {
            nested,
            module: &reader.module,
        };
        for (text, expected) in [
            ("1_ik", "integer:ik:0"),
            ("name=''", "name=character::0"),
            ("x(1, :)", "real:wp:1"),
            ("x", "real:wp:2"),
            ("-1.5e3", "real::0"),
            ("1d0", "double::0"),
            ("[1, 2]", "integer::1"),
            ("l%rows(l%n)", "class:list:0%rows(0)"),
            ("l%rows", "class:list:0%rows"),
            ("int(y, ik)", "integer:ik:?"),
            ("a + b", "?"),
            ("load(x)", "?"),
        ] {
            assert_eq!(scope.argument(text), expected, "{text}");
        }
    }

    #[test]
    fn cut_and_changed_sources_end() {
        let proof = crate::extract::proven::Proof::of_this_test();
        if proof.holds() {
            return;
        }
        for (at, _) in SOURCE.char_indices() {
            for changed in [
                SOURCE[..at].to_owned(),
                SOURCE[at..].to_owned(),
                format!("{}({}", &SOURCE[..at], &SOURCE[at..]),
                format!("{}'&\n{}", &SOURCE[..at], &SOURCE[at..]),
            ] {
                let mut reader = Reader {
                    lines: Vec::new(),
                    open: Vec::new(),
                    module: FastMap::default(),
                    scopes: Vec::new(),
                };
                for (line, text) in statements(&changed, false) {
                    reader.statement(line, &text);
                    let scope = Scope {
                        nested: Vec::new(),
                        module: &reader.module,
                    };
                    assert!(!scope.argument(&text).is_empty());
                }
            }
        }
        proof.keep();
    }
}
