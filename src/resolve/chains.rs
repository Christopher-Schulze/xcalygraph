//! Receivers that are expressions: `Builder::new().depth(1).build()`, `c.req.header()`. The type
//! flows through declared return and field types; every such edge is inferred.

use super::Ids;
use super::rust_values::{RustValue, Site};
use super::*;

/// One step of a receiver expression.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Step<'a> {
    pub name: &'a str,
    pub call: bool,
    pub tries: usize,
    /// Arguments of a Rust call whose callback gives the result its type or, as `::<T>`, the type
    /// the call names for it; the text of an index; empty for any other.
    pub callback: &'a str,
    /// The type arguments and arguments of a call as written: `<Row>(1)`, `(rows)`.
    pub arguments: &'a str,
    /// The call stands behind `new`.
    pub made: bool,
}

impl<'a> Step<'a> {
    /// `.name` without a call.
    #[cfg(feature = "lang-typescript")]
    pub fn field(name: &'a str) -> Self {
        Self {
            name,
            ..Self::default()
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum ChainFailure {
    Unknown,
    External,
}

/// Value reached by the steps so far. Rust values keep their written type with its arguments.
#[derive(Clone)]
pub(super) enum ChainState {
    Types(Ids),
    Rust(RustValue),
}

/// Byte, try operators and callback of the call a linked receiver ends with, and the fields
/// behind it.
fn linked_qualifier(qualifier: &str) -> Option<(u32, usize, &str, &str)> {
    let payload = qualifier
        .strip_prefix(facts::CHAIN_QUALIFIER_PREFIX)?
        .strip_prefix('@')?;
    let (link, fields) = payload.split_once(',').unwrap_or((payload, ""));
    let (byte, tries) = link.split_once(':')?;
    let (tries, callback) = tries
        .strip_suffix(')')
        .and_then(|call| call.split_once('('))
        .unwrap_or((tries, ""));
    Some((byte.parse().ok()?, tries.parse().ok()?, callback, fields))
}

/// Steps of a tagged chain qualifier payload: head-first `name`, `name()` and trailing `?`
/// markers joined by `,`; `None` for a malformed payload.
pub(super) fn tagged_steps(payload: &str) -> Option<smallvec::SmallVec<[Step<'_>; 4]>> {
    let mut steps = smallvec::SmallVec::new();
    for part in payload.split(',') {
        let name = part.trim_end_matches('?');
        let tries = part.len() - name.len();
        let (name, call, callback) = name
            .strip_suffix(')')
            .and_then(|call| call.split_once('('))
            .map_or((name, false, ""), |(name, callback)| (name, true, callback));
        if name.is_empty() {
            return None;
        }
        steps.push(Step {
            name,
            call,
            tries,
            callback,
            arguments: "",
            made: false,
        });
    }
    (!steps.is_empty()).then_some(steps)
}

type Steps<'a> = smallvec::SmallVec<[Step<'a>; 4]>;

/// Whether `..` stands in an index outside nested brackets.
fn is_range(index: &[u8]) -> bool {
    let mut depth = 0usize;
    index.iter().enumerate().any(|(at, byte)| {
        match byte {
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => depth = depth.saturating_sub(1),
            _ => {}
        }
        depth == 0 && index[at..].starts_with(b"..")
    })
}

/// Splits a receiver expression at its top-level member accesses; `None` for anything else, such
/// as an index or an operator. Rust try operators are retained; TypeScript's non-null assertion
/// and optional access do not change the recorded type.
pub(super) fn receiver_steps(qualifier: &str) -> Option<Steps<'_>> {
    split_steps(qualifier, false)
}

/// `receiver_steps` of an expression where `rows[0].cells` steps into an element and
/// `rows[1..]` stays what `rows` is.
pub(super) fn indexed_steps(qualifier: &str) -> Option<Steps<'_>> {
    split_steps(qualifier, true)
}

/// `owner!.disk?.cache!` as `owner.disk.cache`; `None` for everything but such a chain of names.
pub(super) fn without_presence_marks(qualifier: &str) -> Option<String> {
    let plain = |byte: u8| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'$' | b'.');
    let mark = |byte: u8| matches!(byte, b'!' | b'?');
    let bytes = qualifier.as_bytes();
    let marked = bytes.iter().any(|&byte| mark(byte))
        && bytes.iter().enumerate().all(|(at, &byte)| {
            // A mark follows a name and ends it.
            plain(byte)
                || mark(byte)
                    && at > 0
                    && bytes
                        .get(at + 1)
                        .is_none_or(|&next| next == b'.' || mark(next))
        });
    marked.then(|| qualifier.replace(['!', '?'], ""))
}

/// The steps of `[0][1..]!` at `position`, which moves behind them.
fn index_steps<'t>(text: &'t str, position: &mut usize, steps: &mut Steps<'t>) -> Option<()> {
    let bytes = text.as_bytes();
    while bytes.get(*position) == Some(&b'[') {
        let close = closing(bytes, *position, b'[', b']')?;
        let index = text[*position + 1..close].trim();
        *position = close + 1;
        let mut tries = 0;
        while matches!(bytes.get(*position), Some(b'?' | b'!')) {
            tries += usize::from(bytes[*position] == b'?');
            *position += 1;
        }
        if !is_range(index.as_bytes()) {
            steps.push(Step {
                name: crate::domain::facts::STEP_INDEX,
                call: false,
                tries,
                callback: index,
                arguments: "",
                made: false,
            });
        } else if let Some(previous) = steps.last_mut() {
            previous.tries += tries;
        }
    }
    Some(())
}

fn split_steps(qualifier: &str, indexes: bool) -> Option<Steps<'_>> {
    if let Some(payload) = qualifier.strip_prefix(crate::domain::facts::CHAIN_QUALIFIER_PREFIX) {
        return (!payload.starts_with('@'))
            .then(|| tagged_steps(payload))
            .flatten();
    }
    let text = qualifier.trim();
    let text = text
        .strip_prefix("new ")
        .or_else(|| text.strip_prefix("const "))
        .map_or(text, str::trim_start);
    let bytes = text.as_bytes();
    let mut steps: Steps<'_> = smallvec::SmallVec::new();
    let mut position = 0;
    // `(await client.send()).json()`: a parenthesized receiver is the chain inside it.
    if bytes.first() == Some(&b'(') {
        let close = closing(bytes, 0, b'(', b')')?;
        let inner = text[1..close].trim();
        let place = inner.trim_start_matches(['*', '&']);
        let place = place.strip_prefix("mut ").unwrap_or(place);
        steps = split_steps(place.strip_prefix("await ").unwrap_or(place), indexes)?;
        position = close + 1;
        position += usize::from(matches!(bytes.get(position), Some(b'?' | b'!')));
        // `(await all())[0].run()`
        if indexes {
            index_steps(text, &mut position, &mut steps)?;
        }
        match bytes.get(position) {
            None => return Some(steps),
            Some(b'.') if position + 1 < bytes.len() => position += 1,
            _ => return None,
        }
    }
    while position < bytes.len() {
        let start = position;
        while position < bytes.len() {
            match bytes[position] {
                byte if byte.is_ascii_alphanumeric()
                    || matches!(byte, b'_' | b'#' | b'$')
                    || byte == b'@' && position == start
                    || byte >= 0x80 =>
                {
                    position += 1;
                }
                b':' if bytes.get(position + 1) == Some(&b':')
                    && bytes.get(position + 2) != Some(&b'<') =>
                {
                    position += 2;
                }
                _ => break,
            }
        }
        if position == start {
            return None;
        }
        let name = &text[start..position];
        let mut turbofish = "";
        let mut callback = "";
        if bytes[position..].starts_with(b"::<") {
            let close = closing(bytes, position + 2, b'<', b'>')?;
            turbofish = &text[position..=close];
            position = close + 1;
        }
        let behind = position;
        // `new Hono<Env>()`: type arguments of a call.
        if bytes.get(position) == Some(&b'<')
            && let Some(close) = closing(bytes, position, b'<', b'>')
            && bytes.get(close + 1) == Some(&b'(')
        {
            position = close + 1;
        }
        let call = bytes.get(position) == Some(&b'(');
        if call {
            let close = closing(bytes, position, b'(', b')')?;
            let arguments = &text[position + 1..close];
            if crate::domain::rust_text::named_result(name, turbofish, arguments).is_some() {
                callback = turbofish;
            } else if crate::domain::rust_text::takes_callback(name)
                || indexes && matches!(name, "flatMap" | "then")
            {
                callback = arguments;
            }
            position = close + 1;
        }
        let arguments = if call { &text[behind..position] } else { "" };
        let mut tries = 0;
        while matches!(bytes.get(position), Some(b'?' | b'!')) {
            if bytes.get(position + 1) == Some(&b'.') {
                tries += usize::from(bytes[position] == b'?');
                position += 1;
                break;
            }
            tries += usize::from(bytes[position] == b'?');
            position += 1;
        }
        if name != "await" {
            steps.push(Step {
                name,
                call,
                tries,
                callback,
                arguments,
                made: false,
            });
        } else if let Some(previous) = steps.last_mut() {
            previous.tries += tries;
        }
        if indexes {
            index_steps(text, &mut position, &mut steps)?;
        }
        while bytes.get(position).is_some_and(u8::is_ascii_whitespace) {
            position += 1;
        }
        if position == bytes.len() {
            break;
        }
        if matches!(bytes[position], b'?' | b'!') {
            position += 1;
        }
        if bytes.get(position) == Some(&b'.') {
            position += 1;
        } else if bytes.get(position) == Some(&b'-') && bytes.get(position + 1) == Some(&b'>') {
            position += 2;
        } else {
            return None;
        }
        while bytes.get(position).is_some_and(u8::is_ascii_whitespace) {
            position += 1;
        }
        if position == bytes.len() {
            return None;
        }
    }
    (!steps.is_empty()).then_some(steps)
}

/// Receiver text without its index segments: `stmts[i]` stays `stmts`, `a.b[j].c` stays
/// `a.b.c`. Only correct where the language's declared container types already collapse to
/// their element type (Go `[]T`, `map[K]V`, `[N]T`); callers gate on that. Brackets inside
/// string literals do not count.
pub(super) fn without_index_segments(text: &str) -> std::borrow::Cow<'_, str> {
    if !text.contains('[') {
        return std::borrow::Cow::Borrowed(text);
    }
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut position = 0;
    let mut start = 0;
    while position < bytes.len() {
        match bytes[position] {
            b'"' | b'\'' | b'`' => {
                let mark = bytes[position];
                position += 1;
                while position < bytes.len() {
                    if bytes[position] == b'\\' {
                        position += 1;
                    } else if bytes[position] == mark {
                        break;
                    }
                    position += 1;
                }
            }
            b'[' => {
                let Some(close) = closing(bytes, position, b'[', b']') else {
                    return std::borrow::Cow::Borrowed(text);
                };
                out.push_str(&text[start..position]);
                position = close;
                start = close + 1;
            }
            _ => {}
        }
        position += 1;
    }
    if start == 0 {
        return std::borrow::Cow::Borrowed(text);
    }
    out.push_str(&text[start..]);
    std::borrow::Cow::Owned(out)
}

/// Position of the bracket closing the one at `open`; brackets inside string literals do not count.
pub(super) fn closing(bytes: &[u8], open: usize, left: u8, right: u8) -> Option<usize> {
    let mut depth = 0usize;
    let mut quote = None;
    let mut position = open;
    while let Some(&byte) = bytes.get(position) {
        if let Some(mark) = quote {
            if byte == b'\\' {
                position += 1;
            } else if byte == mark {
                quote = None;
            }
        } else if matches!(byte, b'"' | b'\'' | b'`') {
            // A Rust lifetime is no string; an unclosed quote fails the whole expression.
            if byte != b'\'' || left == b'(' {
                quote = Some(byte);
            }
        } else if byte == left {
            depth += 1;
        } else if byte == right {
            depth -= 1;
            if depth == 0 {
                return Some(position);
            }
        }
        position += 1;
    }
    None
}

impl Index<'_> {
    /// `mount(): this` of a TypeScript or JavaScript file gives back its receiver.
    pub(super) fn returns_receiver(&self, file: u32, result: &str) -> bool {
        result == "this"
            && matches!(
                self.file_type(file),
                Some(FileType::TypeScript | FileType::JavaScript)
            )
            || result == "static" && self.file_type(file) == Some(FileType::Php)
    }

    /// The same for a method of a type: `self` in a trait of PHP is the class that uses it.
    pub(super) fn method_returns_receiver(&self, method: u32, result: &str) -> bool {
        let symbol = &self.symbols[method as usize];
        self.returns_receiver(symbol.file, result)
            || result == "self"
                && match self.file_type(symbol.file) {
                    Some(FileType::Php) => {
                        symbol.parent != NONE
                            && self.symbols[symbol.parent as usize].kind == SymKind::Trait
                    }
                    // `def self.define; new; end` makes one of the class it is called on.
                    file_type => file_type == Some(FileType::Ruby),
                }
    }

    /// Resolve the normalized result while keeping full Rust return syntax in cached facts.
    pub(super) fn resolve_result_type(
        &self,
        file: u32,
        scope: Option<u32>,
        result: &str,
    ) -> Option<(Ids, Confidence)> {
        #[cfg(feature = "lang-cpp")]
        if let Some(scope) = scope
            && let Some(method) = self
                .symbols
                .get((scope + self.base[file as usize]) as usize)
            && let Some(path) = self.cpp_written(file, method.line, result)
        {
            return self.resolve_type(file, None, Some(scope), path);
        }
        if let Some(value) = result.strip_prefix(facts::VALUE_PREFIX) {
            // One call of several: which of their classes comes back is open.
            let one = |types: &Ids| types.len() == 1 || !value.starts_with(facts::HANDED_PREFIX);
            self.value_types(file, scope, value)
                .filter(one)
                .map(|types| (types, Confidence::Inferred))
        } else if self.file_type(file) == Some(FileType::Rust) {
            let (result, _) = self.rust_result(file, scope, result);
            let result = crate::extract::engine::type_name(result);
            self.resolve_type(file, None, scope, &result)
        } else if self.file_type(file) == Some(FileType::Ruby) {
            self.ruby_result(file, scope, result)
        } else if result == "parent" && self.file_type(file) == Some(FileType::Php) {
            self.php_parent(file, scope)
                .map(|types| (types, Confidence::Inferred))
        } else if self.file_type(file) == Some(FileType::Python)
            && !result.split('.').all(is_identifier)
        {
            // Unsupported unions and generic context results stay unknown.
            None
        } else {
            self.resolve_type(file, None, scope, result)
        }
    }

    /// The last expression of a Ruby method, read at the end of the method.
    pub(super) fn ruby_result(
        &self,
        file: u32,
        scope: Option<u32>,
        result: &str,
    ) -> Option<(Ids, Confidence)> {
        let imports = self.file_imports.get(file as usize)?;
        let method = self.facts(file)?.symbols.get(scope? as usize)?;
        if result == "self" {
            return self
                .owner_type(file, scope)
                .map(|types| (types, Confidence::Inferred));
        }
        // What a comment states counts where nothing follows from the code.
        if let Some((code, stated)) = result.split_once(facts::HANDED_MARK) {
            return self
                .ruby_result(file, scope, code)
                .or_else(|| self.ruby_result(file, scope, stated))
                .map(|(types, _)| (types, Confidence::Inferred));
        }
        if self.returns_any_argument(file, scope?, result) {
            return None;
        }
        let binding = Binding {
            scope,
            name: String::new().into(),
            type_name: result.into(),
            line: method.end_line,
            visibility: None,
            value_byte: facts::NO_BYTE,
            declared: false,
        };
        self.binding_type(file, imports, scope, &binding)
    }

    /// The declared result type of a member named `name` of one of `types`, in its own file.
    pub(super) fn member_result(&self, types: &[u32], name: &str) -> Option<Ids> {
        types.iter().find_map(|&type_symbol| {
            let member = self
                .members(type_symbol, name)
                .first()
                .or(self.extensions_of(&[type_symbol], name).first())
                .copied()?;
            let result = *self.returns.get(&member)?;
            let file = self.symbols[member as usize].file;
            if self.method_returns_receiver(member, result) {
                return Some(smallvec::smallvec![type_symbol]);
            }
            let scope = Some(member - self.base[file as usize]);
            self.resolve_result_type(file, scope, result)
                .map(|(types, _)| types)
        })
    }

    /// Type of a receiver expression containing a call, step by step.
    pub(super) fn chain_type(
        &self,
        file: u32,
        imports: &Imports,
        reference: &Ref,
        steps: &[Step],
    ) -> Result<Ids, ChainFailure> {
        self.chain_types(self.chain_state(file, imports, reference, steps))
    }

    pub(super) fn chain_types(
        &self,
        state: Result<ChainState, ChainFailure>,
    ) -> Result<Ids, ChainFailure> {
        match state? {
            ChainState::Types(types) => Ok(types),
            ChainState::Rust(value) => self.rust_project_types(Ok(value)),
        }
    }

    pub(super) fn chain_state(
        &self,
        file: u32,
        imports: &Imports,
        reference: &Ref,
        steps: &[Step],
    ) -> Result<ChainState, ChainFailure> {
        if self.file_type(file) == Some(FileType::Rust) {
            return self
                .rust_chain(file, imports, reference, steps)
                .map(ChainState::Rust);
        }
        // `new api.Option().env()`: the namespace and its member name one callee.
        if let [space, member, rest @ ..] = steps
            && !space.call
            && self.is_namespace(file, imports, reference, space.name)
        {
            let name = format!("{}.{}", space.name, member.name);
            let mut joined: smallvec::SmallVec<[Step<'_>; 4]> = smallvec::smallvec![Step {
                name: &name,
                ..*member
            }];
            joined.extend_from_slice(rest);
            return self.chain_state(file, imports, reference, &joined);
        }
        if let Some(found) = self.called_object(file, imports, reference, steps) {
            return found.map(ChainState::Types);
        }
        let (first, rest) = steps.split_first().ok_or(ChainFailure::Unknown)?;
        let types = if first.call {
            let binding = Binding {
                scope: reference.scope,
                name: String::new().into(),
                type_name: format!("{}()", first.name).into(),
                line: reference.line,
                visibility: None,
                value_byte: reference.byte,
                declared: false,
            };
            match self.binding_type(file, imports, reference.scope, &binding) {
                Some((types, _)) => types,
                None if self.call_result_is_external(
                    file,
                    imports,
                    reference.scope,
                    reference.line,
                    reference.byte,
                    first.name,
                ) =>
                {
                    return Err(ChainFailure::External);
                }
                None => return Err(ChainFailure::Unknown),
            }
        } else {
            let chain: smallvec::SmallVec<[&str; 2]> = first.name.split('.').collect();
            match self.receiver_type(file, imports, reference, &chain) {
                Receiver::Known(types, _) => types,
                Receiver::External => return Err(ChainFailure::External),
                _ => return Err(ChainFailure::Unknown),
            }
        };
        rest.iter()
            .try_fold(types, |types, step| self.advance_chain(&types, *step))
            .map(ChainState::Types)
    }

    /// A class of Ruby; one without a name is known by its first method.
    fn is_ruby_class(&self, class: u32) -> bool {
        let class = &self.symbols[class as usize];
        (class.kind.is_type() || class.parent == NONE && class.kind.is_callable())
            && self.file_type(class.file) == Some(FileType::Ruby)
    }

    /// Whether `new` of this class makes one of its objects: `project.new(Target)` with
    /// `def new(type)` in the class of `project` does not.
    pub(super) fn makes_objects(&self, class: u32) -> bool {
        self.is_ruby_class(class)
            && self.members(class, "new").iter().all(|&method| {
                let method = &self.symbols[method as usize];
                // `extend Frozen` with `def new(..) super.freeze end` in the module still does.
                super::ruby::is_class_method(&method.signature)
                    || method.parent != NONE
                        && self.symbols[method.parent as usize].kind != SymKind::Class
            })
    }

    pub(super) fn advance_chain(&self, types: &Ids, step: Step<'_>) -> Result<Ids, ChainFailure> {
        // Ruby `self.class`: a class and its objects are one type here. `with` copies an object of
        // `Data.define`.
        if matches!(step.name, "class" | "with")
            && types.iter().all(|&each| self.is_ruby_class(each))
            && types
                .iter()
                .all(|&each| self.members(each, step.name).is_empty())
        {
            return Ok(types.clone());
        }
        // `Clock.instance` of `include Singleton`.
        if step.name == "instance"
            && types
                .iter()
                .all(|&each| self.is_ruby_class(each) && self.members(each, step.name).is_empty())
        {
            return Ok(types.clone());
        }
        // `Kind::from('a')` and `Kind::A` of PHP are values of the enum.
        if self.is_php_enum(types)
            && (step.call && matches!(step.name, "from" | "tryFrom")
                || !step.call
                    && types
                        .iter()
                        .any(|&kind| !self.members(kind, step.name).is_empty()))
        {
            return Ok(types.clone());
        }
        (!step.call)
            .then(|| {
                types.iter().find_map(|&part| {
                    let (part, field_type) =
                        self.declaring_types(part).into_iter().find_map(|owner| {
                            Some((owner, *self.field_types.get(&(owner, step.name))?))
                        })?;
                    let owner = self.symbols[part as usize].file;
                    let scope = super::jvm::nests_types(self.file_type(owner))
                        .then(|| part - self.base[owner as usize]);
                    self.resolve_type(owner, None, scope, field_type)
                        .map(|(types, _)| types)
                })
            })
            .flatten()
            .or_else(|| self.member_result(types, step.name))
            .or_else(|| {
                // Ruby `Row.new` is a row.
                (step.name == "new" && types.iter().all(|&part| self.makes_objects(part)))
                    .then(|| types.clone())
            })
            .or_else(|| {
                step.call
                    .then(|| self.called_field(types, step.name))
                    .flatten()
            })
            .or_else(|| self.types_inside(types, step.name))
            .or_else(|| {
                step.call
                    .then(|| self.php_documented(types, step.name))
                    .flatten()
            })
            .ok_or(ChainFailure::Unknown)
    }

    /// `Row.Builder`, also where it is called: the types `name` that stand inside of some types.
    pub(super) fn types_inside(&self, types: &[u32], name: &str) -> Option<Ids> {
        let nested: Ids = self
            .by_name
            .get(name)?
            .iter()
            .copied()
            .filter(|&inner| {
                let inner = &self.symbols[inner as usize];
                inner.kind.is_type() && types.contains(&inner.parent)
            })
            .collect();
        (!nested.is_empty()).then_some(nested)
    }

    /// Result of `app.get(..)` where `get: Route<this>` is a field and `interface Route<T>`
    /// declares `(..): T`: what its call signatures agree on, the argument for a type parameter.
    pub(super) fn called_field(&self, types: &[u32], name: &str) -> Option<Ids> {
        types.iter().find_map(|&part| {
            let (owner, declared) = self
                .declaring_types(part)
                .into_iter()
                .find_map(|owner| Some((owner, *self.field_types.get(&(owner, name))?)))?;
            let file = self.symbols[owner as usize].file;
            if self.file_type(file) != Some(FileType::TypeScript) {
                return None;
            }
            if let Some(function) = self.typeof_field(part, name) {
                let result = *self.returns.get(&function)?;
                let file = self.symbols[function as usize].file;
                return self
                    .resolve_result_type(file, None, result)
                    .map(|(types, _)| types);
            }
            let (called, _) = self.resolve_type(file, None, None, declared)?;
            let &[interface] = called.as_slice() else {
                return None;
            };
            let result = *self.returns.get(&interface)?;
            let record = &self.symbols[interface as usize];
            if record.kind != SymKind::Iface {
                return None;
            }
            if self.returns_receiver(record.file, result) {
                return Some(called);
            }
            let parameters = crate::domain::typescript_text::type_parameters(&record.signature)?;
            let Some(position) = parameters.iter().position(|&name| name == result) else {
                return self
                    .resolve_result_type(record.file, None, result)
                    .map(|(types, _)| types);
            };
            let (_, arguments) = declared.strip_suffix('>')?.split_once('<')?;
            match arguments.split(',').nth(position)?.trim() {
                "this" => Some(smallvec::smallvec![part]),
                argument => self
                    .resolve_type(file, None, None, argument)
                    .map(|(types, _)| types),
            }
        })
    }

    /// Linked Rust receivers are evaluated once in lexical byte order. The anchor uses the
    /// existing step resolver, and each following method or field is applied only once.
    pub(super) fn linked_rust_chains(
        &self,
        file: u32,
        imports: &Imports,
        refs: &[Ref],
    ) -> HashMap<u32, Result<ChainState, ChainFailure>> {
        let mut states = HashMap::default();
        let mut links: Vec<_> = refs
            .iter()
            .filter_map(|reference| {
                Some((
                    reference,
                    linked_qualifier(reference.qualifier.as_deref()?)?,
                ))
            })
            .collect();
        if links.is_empty() {
            return states;
        }
        let anchors: HashMap<_, _> = refs
            .iter()
            .filter(|reference| reference.kind == RefKind::Call)
            .map(|reference| (reference.byte, reference))
            .collect();
        links.sort_unstable_by_key(|(reference, _)| reference.byte);
        for (reference, (previous, tries, callback, fields)) in links {
            let state = (|| {
                let parent = anchors
                    .get(&previous)
                    .filter(|parent| previous < reference.byte && parent.scope == reference.scope)
                    .ok_or(ChainFailure::Unknown)?;
                let receiver = match states.get(&previous).cloned() {
                    Some(state) => state?,
                    None => {
                        let steps = parent
                            .qualifier
                            .as_deref()
                            .and_then(receiver_steps)
                            .ok_or(ChainFailure::Unknown)?;
                        self.chain_state(file, imports, parent, &steps)?
                    }
                };
                let ChainState::Rust(receiver) = receiver else {
                    return Err(ChainFailure::Unknown);
                };
                let value = self.rust_step(
                    receiver,
                    Step {
                        name: parent.name.as_str(),
                        call: true,
                        tries,
                        callback,
                        arguments: "",
                        made: false,
                    },
                    Site::of(file, reference),
                )?;
                if fields.is_empty() {
                    return Ok(ChainState::Rust(value));
                }
                let steps = tagged_steps(fields).ok_or(ChainFailure::Unknown)?;
                self.rust_steps(value, &steps, Site::of(file, reference))
                    .map(ChainState::Rust)
            })();
            states.insert(reference.byte, state);
        }
        states
    }

    /// The method of `impl Builder<Ready>` for a value written as `Builder<Ready>`.
    pub(super) fn applied_outcome(&self, state: &ChainState, name: &str) -> Option<Outcome> {
        let ChainState::Rust(value) = state else {
            return None;
        };
        let method = self.rust_applied_target(value, name)?;
        Some(pick(&[method], Confidence::Inferred))
    }

    pub(super) fn linked_chain_outcome(
        &self,
        state: &Result<ChainState, ChainFailure>,
        name: &str,
    ) -> Option<Outcome> {
        if let Some(outcome) = state
            .as_ref()
            .ok()
            .and_then(|state| self.applied_outcome(state, name))
        {
            return Some(outcome);
        }
        match self.chain_types(state.clone()) {
            Ok(types) => self.chain_targets(&types, name),
            Err(ChainFailure::External) => Some(Outcome::External),
            Err(ChainFailure::Unknown) => None,
        }
    }

    pub(super) fn chain_targets(&self, types: &[u32], name: &str) -> Option<Outcome> {
        #[cfg(feature = "lang-typescript")]
        let arms = match self.alias_arms(types) {
            Some(arms) => Some(self.receiving_arms(&arms, name)?.0),
            None => None,
        };
        #[cfg(feature = "lang-typescript")]
        let types = arms.as_deref().unwrap_or(types);
        let nearest = self.ruby_nearest(types, name);
        let types = nearest.as_deref().unwrap_or(types);
        let mut targets: Targets = types
            .iter()
            .flat_map(|&owner| self.members(owner, name))
            .map(|member| {
                (
                    self.definition_of(member).unwrap_or(member),
                    Confidence::Inferred,
                )
            })
            .collect();
        if targets.is_empty() {
            let extensions = self.extensions_of(types, name);
            targets.extend(
                extensions
                    .iter()
                    .map(|&method| (method, Confidence::Inferred)),
            );
        }
        targets.sort_unstable();
        targets.dedup_by_key(|(member, _)| *member);
        (!targets.is_empty()).then_some(Outcome::Targets(targets, Confidence::Inferred))
    }
}

/// Callee and try operations retained in a call-result binding, without argument contents.
pub(super) fn call_binding(type_name: &str) -> Option<(&str, usize)> {
    if type_name.starts_with(facts::CHAIN_QUALIFIER_PREFIX) {
        return None;
    }
    let call = type_name.trim_end_matches('?');
    let tries = type_name.len() - call.len();
    let callee = call.strip_suffix("()")?;
    let callee = callee
        .split_once(facts::ARGUMENTS_MARK)
        .map_or(callee, |(callee, _)| callee);
    Some((callee, tries))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(qualifier: &str) -> Option<Vec<(&str, bool)>> {
        Some(
            receiver_steps(qualifier)?
                .iter()
                .map(|step| (step.name, step.call))
                .collect(),
        )
    }

    #[test]
    fn receiver_expressions_split_at_member_accesses() {
        let cases = [
            ("c", Some(vec![("c", false)])),
            ("c.req", Some(vec![("c", false), ("req", false)])),
            (
                "Builder::new().depth(1)",
                Some(vec![("Builder::new", true), ("depth", true)]),
            ),
            (
                "a.b(f(x), \")\").c",
                Some(vec![("a", false), ("b", true), ("c", false)]),
            ),
            (
                "open()?.read().await",
                Some(vec![("open", true), ("read", true)]),
            ),
            (
                "a!.b?.c()",
                Some(vec![("a", false), ("b", false), ("c", true)]),
            ),
            ("new Store()", Some(vec![("Store", true)])),
            (
                "x\n    .y::<T>()\n    .z",
                Some(vec![("x", false), ("y", true), ("z", false)]),
            ),
        ];
        for (qualifier, expected) in cases {
            assert_eq!(names(qualifier), expected, "{qualifier}");
        }
        assert_eq!(
            names("new Hono<Env>().route"),
            Some(vec![("Hono", true), ("route", false)])
        );
        for (qualifier, expected) in [
            ("(a).b", vec![("a", false), ("b", false)]),
            (
                "(await c.send()).body",
                vec![("c", false), ("send", true), ("body", false)],
            ),
            ("(await c.send())", vec![("c", false), ("send", true)]),
        ] {
            assert_eq!(names(qualifier), Some(expected), "{qualifier}");
        }
        for rejected in [
            "a + b",
            "(a + b).c",
            "(a as B).c",
            "f(",
            "",
            "foo().",
            "foo() .  ",
            "a.",
        ] {
            assert_eq!(names(rejected), None, "{rejected}");
        }
        // Indexing is not type-neutral outside Go (`Vec<T>` does not collapse to `T`), so
        // indexed chains keep bailing here; Go member receivers are normalized upstream.
        for rejected in [
            "a[0].b",
            "stmts[i].Pos",
            "a.b[0].c",
            "m[key][0].Get()",
            "arr[i",
        ] {
            assert_eq!(names(rejected), None, "{rejected}");
        }
    }

    #[test]
    fn tagged_chain_payload_splits_at_commas() {
        let tagged = format!(
            "{}Builder::new(),step0(),middle?,finish",
            crate::domain::facts::CHAIN_QUALIFIER_PREFIX
        );
        let steps = receiver_steps(&tagged).unwrap_or_default();
        assert!(!steps.is_empty(), "tagged steps parse");
        let names: Vec<(&str, bool, usize)> = steps
            .iter()
            .map(|step| (step.name, step.call, step.tries))
            .collect();
        assert_eq!(
            names,
            vec![
                ("Builder::new", true, 0),
                ("step0", true, 0),
                ("middle", false, 1),
                ("finish", false, 0),
            ]
        );
        let bad = format!("{}a,,b", crate::domain::facts::CHAIN_QUALIFIER_PREFIX);
        assert_eq!(receiver_steps(&bad), None);
    }
}
