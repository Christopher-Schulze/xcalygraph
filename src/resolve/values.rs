//! Values that a function gives back or a constant holds, recorded as expressions over the names
//! of their module (`facts::VALUE_PREFIX`). They are read where they are used, in any file.

use super::chains::{ChainFailure, Step};
use super::*;

/// What a recorded expression gives.
enum Value<'v> {
    /// An instance of these types.
    Types(Ids),
    /// `{store:new Store();}` written in this file.
    Object(u32, &'v str),
}

type Valued<'v> = Result<Value<'v>, ChainFailure>;

/// Position of the bracket that closes the one the text starts with.
fn closing(text: &str) -> Option<usize> {
    let mut depth = 0_usize;
    text.bytes().position(|byte| {
        match byte {
            b'{' => depth += 1,
            b'}' => depth -= 1,
            _ => {}
        }
        depth == 0
    })
}

/// The value of `key` in `{key:value;}`.
fn member<'v>(object: &'v str, key: &str) -> Option<&'v str> {
    let mut rest = object.strip_prefix('{')?;
    loop {
        let (name, behind) = rest.split_once(':')?;
        let mut depth = 0_usize;
        let end = behind.bytes().position(|byte| {
            match byte {
                b'{' => depth += 1,
                b'}' => depth = depth.saturating_sub(1),
                _ => {}
            }
            depth == 0 && byte == b';'
        })?;
        if name == key {
            return Some(&behind[..end]);
        }
        rest = &behind[end + 1..];
    }
}

/// The steps behind the head of an expression.
fn steps(text: &str) -> impl Iterator<Item = Step<'_>> {
    text.split('.').filter(|step| !step.is_empty()).map(|step| {
        let name = step.trim_end_matches("()");
        Step {
            name,
            call: name.len() < step.len(),
            tries: 0,
            callback: "",
            arguments: "",
            made: false,
        }
    })
}

impl Index<'_> {
    /// The type a recorded value has; `None` for an object literal and a value outside the root.
    pub(super) fn value_types(&self, file: u32, scope: Option<u32>, value: &str) -> Option<Ids> {
        match self.value(file, scope, value) {
            Ok(Value::Types(types)) => Some(types),
            _ => None,
        }
    }

    fn value<'v>(&'v self, file: u32, scope: Option<u32>, text: &'v str) -> Valued<'v> {
        let _guard = DepthGuard::enter().ok_or(ChainFailure::Unknown)?;
        let imports = self
            .file_imports
            .get(file as usize)
            .ok_or(ChainFailure::Unknown)?;
        if text.starts_with('{') {
            let end = closing(text).ok_or(ChainFailure::Unknown)? + 1;
            let object = Value::Object(file, &text[..end]);
            return self.value_steps(object, steps(&text[end..]));
        }
        if text.starts_with(facts::HANDED_PREFIX) {
            return self
                .handed_value(file, scope, text)
                .map(Value::Types)
                .ok_or(ChainFailure::Unknown);
        }
        if let Some(constructed) = text.strip_prefix("new ") {
            let end = constructed.find("()").ok_or(ChainFailure::Unknown)?;
            let class = &constructed[..end];
            let types = match self.resolve_type(file, Some(imports), None, class) {
                Some((types, _)) => types,
                None => {
                    let function = self
                        .js_constructor(file, imports.names.get(class), class)
                        .ok_or(ChainFailure::External)?;
                    smallvec::smallvec![function]
                }
            };
            return self.value_steps(Value::Types(types), steps(&constructed[end + 2..]));
        }
        if text == "this" || text.starts_with("this.") {
            let mut owner = scope.map(|scope| self.base[file as usize] + scope);
            while let Some(id) = owner.filter(|&id| !self.symbols[id as usize].kind.is_type()) {
                owner = Some(self.symbols[id as usize].parent).filter(|&parent| parent != NONE);
            }
            let owner = owner.ok_or(ChainFailure::Unknown)?;
            return self.value_steps(Value::Types(smallvec::smallvec![owner]), steps(&text[4..]));
        }
        let mut path = steps(text);
        let head = path.next().ok_or(ChainFailure::Unknown)?;
        let start = self.named_value(file, imports, head, &mut path)?;
        self.value_steps(start, path)
    }

    /// The value of a name of the module: its constant, the result of its function or a member of
    /// an imported namespace, which takes one more step.
    fn named_value<'v, 's>(
        &'v self,
        file: u32,
        imports: &Imports,
        head: Step<'s>,
        rest: &mut impl Iterator<Item = Step<'s>>,
    ) -> Valued<'v> {
        let (symbols, step) = match imports.names.get(head.name) {
            Some(Target::External(_)) => return Err(ChainFailure::External),
            Some(Target::Symbols(symbols)) => (symbols.clone(), head),
            Some(&Target::Module(module)) if !head.call => {
                let step = rest.next().ok_or(ChainFailure::Unknown)?;
                (self.js_exported(module, step.name), step)
            }
            Some(Target::Module(_)) => return Err(ChainFailure::Unknown),
            None => (self.own_symbols(file, head.name), head),
        };
        let &[symbol] = symbols.as_slice() else {
            return Err(ChainFailure::Unknown);
        };
        self.symbol_value(symbol, step.call)
    }

    fn own_symbols(&self, file: u32, name: &str) -> Ids {
        let mut own = self.module_symbol(self.module_of(file), name, None);
        own.retain(|id| self.symbols[*id as usize].file == file);
        own
    }

    /// The constant that `name` means in a file and the type or value it is recorded with.
    #[cfg(feature = "lang-typescript")]
    pub(super) fn constant_named(
        &self,
        file: u32,
        imports: &Imports,
        name: &str,
    ) -> Option<(u32, &str)> {
        let symbols = match imports.names.get(name) {
            Some(Target::Symbols(symbols)) => symbols.clone(),
            Some(_) => return None,
            None => self.own_symbols(file, name),
        };
        self.constant_among(&symbols)
    }

    /// The same among `symbols`; `interface Row` may stand beside `const Row`.
    #[cfg(feature = "lang-typescript")]
    pub(super) fn constant_among(&self, symbols: &[u32]) -> Option<(u32, &str)> {
        let mut constants = symbols.iter().filter(|&&symbol| {
            let kind = self.symbols[symbol as usize].kind;
            symbols.len() == 1 || !kind.is_type()
        });
        let &symbol = constants.next().filter(|_| constants.next().is_none())?;
        let constant = !self.symbols[symbol as usize].kind.is_callable();
        let written = self.returns.get(&symbol).copied().unwrap_or_default();
        constant.then_some((symbol, written))
    }

    /// What a constant holds, a called function gives back or a named class offers.
    fn symbol_value(&self, symbol: u32, call: bool) -> Valued<'_> {
        let declared = &self.symbols[symbol as usize];
        if declared.kind.is_type() {
            return if call {
                Err(ChainFailure::Unknown)
            } else {
                Ok(Value::Types(smallvec::smallvec![symbol]))
            };
        }
        if declared.kind.is_callable() != call {
            return Err(ChainFailure::Unknown);
        }
        self.result_value(symbol, None)
    }

    /// The result of a function called on `receiver`, or the value of a constant.
    fn result_value(&self, symbol: u32, receiver: Option<u32>) -> Valued<'_> {
        let result = *self.returns.get(&symbol).ok_or(ChainFailure::Unknown)?;
        let file = self.symbols[symbol as usize].file;
        let scope = Some(symbol - self.base[file as usize]);
        if let Some(value) = result.strip_prefix(facts::VALUE_PREFIX) {
            let found = self.value(file, scope, value)?;
            // One call of several: which of their classes comes back is open.
            return match &found {
                Value::Types(types)
                    if value.starts_with(facts::HANDED_PREFIX) && types.len() > 1 =>
                {
                    Err(ChainFailure::Unknown)
                }
                _ => Ok(found),
            };
        }
        if self.returns_receiver(file, result) {
            return receiver
                .map(|receiver| Value::Types(smallvec::smallvec![receiver]))
                .ok_or(ChainFailure::Unknown);
        }
        self.resolve_result_type(file, scope, result)
            .map(|(types, _)| Value::Types(types))
            .ok_or(ChainFailure::External)
    }

    fn value_steps<'v, 's>(
        &'v self,
        start: Value<'v>,
        steps: impl Iterator<Item = Step<'s>>,
    ) -> Valued<'v> {
        let mut value = start;
        for step in steps {
            value = match value {
                Value::Object(file, object) if !step.call => {
                    let text = member(object, step.name).ok_or(ChainFailure::Unknown)?;
                    self.value(file, None, text)?
                }
                Value::Object(..) => return Err(ChainFailure::Unknown),
                Value::Types(types) => self.member_value(&types, step)?,
            };
        }
        Ok(value)
    }

    fn member_value(&self, types: &Ids, step: Step<'_>) -> Valued<'_> {
        let method = types.iter().find_map(|&owner| {
            let member = *self.members(owner, step.name).first()?;
            self.returns
                .get(&member)?
                .starts_with(facts::VALUE_PREFIX)
                .then_some((member, owner))
        });
        match method {
            Some((member, owner)) => self.result_value(member, Some(owner)),
            None => self.advance_chain(types, step).map(Value::Types),
        }
    }

    /// The value of the name `head` of the file, which no local binding hides, as far as it is an
    /// object or instance that `steps` lead on from.
    pub(super) fn constant_types<'s>(
        &self,
        file: u32,
        imports: &Imports,
        head: &'s str,
        steps: &[&'s str],
    ) -> Option<(Ids, Confidence)> {
        let step = |name| Step {
            name,
            call: false,
            tries: 0,
            callback: "",
            arguments: "",
            made: false,
        };
        let mut rest = steps.iter().copied().map(step);
        let start = self
            .named_value(file, imports, step(head), &mut rest)
            .ok()?;
        let Value::Types(types) = self.value_steps(start, rest).ok()? else {
            return None;
        };
        // `const store = new Store()` is as certain as the class it names.
        let symbols = match imports.names.get(head) {
            Some(Target::Symbols(symbols)) => symbols.clone(),
            Some(_) => Ids::new(),
            None => self.own_symbols(file, head),
        };
        let constructed = steps.is_empty()
            && !symbols.is_empty()
            && symbols
                .iter()
                .filter_map(|symbol| self.returns.get(symbol)?.strip_prefix(facts::VALUE_PREFIX))
                .all(|value| value.starts_with("new ") && value.matches("()").count() == 1);
        let confidence = if constructed {
            Confidence::Exact
        } else {
            Confidence::Inferred
        };
        Some((types, confidence))
    }

    /// The function or class that a field `name: typeof open` of the type holds.
    pub(super) fn typeof_field(&self, owner: u32, name: &str) -> Option<u32> {
        let (part, declared) = self
            .declaring_types(owner)
            .into_iter()
            .find_map(|part| Some((part, *self.field_types.get(&(part, name))?)))?;
        let named = declared.strip_prefix(facts::TYPEOF_PREFIX)?;
        let file = self.symbols[part as usize].file;
        let symbols = match self.file_imports.get(file as usize)?.names.get(named) {
            Some(Target::Symbols(symbols)) => symbols.clone(),
            Some(_) => return None,
            None => self.own_symbols(file, named),
        };
        match symbols.as_slice() {
            &[symbol] => Some(symbol),
            _ => None,
        }
    }

    pub(super) fn is_ecmascript(&self, file: u32) -> bool {
        matches!(
            self.file_type(file),
            Some(
                FileType::JavaScript
                    | FileType::TypeScript
                    | FileType::Vue
                    | FileType::Svelte
                    | FileType::Astro
            )
        )
    }

    /// Whether `name` is an imported ECMAScript module that no local binding hides.
    pub(super) fn is_namespace(
        &self,
        file: u32,
        imports: &Imports,
        reference: &Ref,
        name: &str,
    ) -> bool {
        self.is_ecmascript(file)
            && matches!(imports.names.get(name), Some(Target::Module(_)))
            && self
                .binding(file, reference.scope, name, reference.line, reference.byte)
                .is_none()
    }

    /// `made.program` with `const made = makeProgram()`.
    pub(super) fn called_member(
        &self,
        file: u32,
        imports: &Imports,
        scope: Option<u32>,
        binding: &Binding,
        callee: &str,
        members: &[&str],
    ) -> Option<Result<Ids, ChainFailure>> {
        let call = receiver_call(callee, scope, binding.line, binding.value_byte);
        let step = |name, call| Step {
            name,
            call,
            tries: 0,
            callback: "",
            arguments: "",
            made: false,
        };
        let mut steps = vec![step(callee, true)];
        steps.extend(members.iter().map(|&name| step(name, false)));
        self.called_object(file, imports, &call, &steps)
    }

    /// `makeProgram().program`: the called function gives back an object literal.
    pub(super) fn called_object(
        &self,
        file: u32,
        imports: &Imports,
        reference: &Ref,
        steps: &[Step],
    ) -> Option<Result<Ids, ChainFailure>> {
        let (first, rest) = steps.split_first()?;
        if !first.call || rest.first()?.call || !self.is_ecmascript(file) {
            return None;
        }
        let call = receiver_call(first.name, reference.scope, reference.line, reference.byte);
        let Outcome::Targets(callees, _) = self.resolve_ref(file, imports, &call) else {
            return None;
        };
        let &[(callee, _)] = callees.as_slice() else {
            return None;
        };
        let object = match self.result_value(callee, None) {
            Ok(object @ Value::Object(..)) => object,
            _ => return None,
        };
        Some(match self.value_steps(object, rest.iter().copied()) {
            Ok(Value::Types(types)) => Ok(types),
            Ok(Value::Object(..)) => Err(ChainFailure::Unknown),
            Err(failure) => Err(failure),
        })
    }
}
