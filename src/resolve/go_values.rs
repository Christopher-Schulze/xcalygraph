//! Types of Go receiver expressions. A value keeps every container layer until a use removes
//! exactly one: a loop or index takes an element, a call its result, a member access needs a
//! value without layers. Expressions and shapes are recorded by `domain::go_text`.

use super::chains::ChainFailure;
use super::*;
use crate::domain::go_text;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Layer {
    Element,
    Channel,
    Call,
}

/// Named types a declared type may stand for one after the other.
const LONGEST_TYPE_CHAIN: usize = 8;

type Layers = smallvec::SmallVec<[Layer; 4]>;

#[derive(Clone)]
struct GoValue {
    types: Ids,
    /// Innermost first.
    layers: Layers,
    proof: Confidence,
    /// The anonymous struct a value without named types has.
    anonymous: Option<Box<Anonymous>>,
    /// What the type parameters of the named type stand for.
    arguments: Arguments,
}

/// Types of the arguments in `Box[Row, int]`; one that the project does not declare is `None`.
type Arguments = Option<std::rc::Rc<[Option<GoValue>]>>;

/// An anonymous struct shape and where it is written.
#[derive(Clone)]
struct Anonymous {
    file: u32,
    scope: Option<u32>,
    base: String,
}

impl GoValue {
    fn named(types: Ids, proof: Confidence) -> Self {
        Self {
            types,
            layers: Layers::new(),
            proof,
            anonymous: None,
            arguments: None,
        }
    }
}

type Typed = Result<GoValue, ChainFailure>;

/// Where an expression is evaluated.
#[derive(Clone, Copy)]
struct Place<'i> {
    file: u32,
    imports: &'i Imports,
    scope: Option<u32>,
    line: u32,
    byte: u32,
}

/// Leading layer marks of a shape and the rest behind them.
fn layers_of(shape: &str) -> (Layers, &str) {
    let mut layers = Layers::new();
    let mut rest = shape;
    loop {
        let (mark, layer) = if rest.starts_with(go_text::ELEMENT) {
            (go_text::ELEMENT, Layer::Element)
        } else if rest.starts_with(go_text::CHANNEL) {
            (go_text::CHANNEL, Layer::Channel)
        } else if rest.starts_with(go_text::CALL) {
            (go_text::CALL, Layer::Call)
        } else {
            layers.reverse();
            return (layers, rest);
        };
        layers.push(layer);
        rest = &rest[mark.len()..];
    }
}

/// Splits the leading name off an expression.
fn split_name(text: &str) -> (&str, &str) {
    let end = text
        .find(|ch: char| !(ch.is_alphanumeric() || ch == '_'))
        .unwrap_or(text.len());
    text.split_at(end)
}

impl Index<'_> {
    /// Receiver type of a recorded Go expression at a reference.
    pub(super) fn go_receiver(
        &self,
        file: u32,
        imports: &Imports,
        reference: &Ref,
        expression: &str,
    ) -> Receiver {
        let place = Place {
            file,
            imports,
            scope: reference.scope,
            line: reference.line,
            byte: reference.byte,
        };
        match self.go_expression(place, expression) {
            Ok(value) if value.layers.is_empty() => Receiver::Known(value.types, value.proof),
            // A container has no members of its own.
            Ok(_) | Err(ChainFailure::External) => Receiver::External,
            Err(ChainFailure::Unknown) => Receiver::Unknown,
        }
    }

    fn go_expression(&self, place: Place, expression: &str) -> Typed {
        let (layers, behind) = layers_of(expression);
        let (mut value, mut rest) = if layers.is_empty() {
            self.go_head(place, expression)?
        } else {
            // `[]pkg.T()`: a value of a written type.
            let (_, rest) = go_text::split_base(behind);
            let shape = &expression[..expression.len() - rest.len()];
            let rest = rest
                .strip_prefix(go_text::CALL)
                .ok_or(ChainFailure::Unknown)?;
            let imports = Some(place.imports);
            (
                self.go_typed(place.file, imports, place.scope, shape)?,
                rest,
            )
        };
        while !rest.is_empty() {
            if let Some(behind) = rest.strip_prefix(go_text::ELEMENT) {
                value = self.go_element(value)?;
                rest = behind;
            } else if let Some(behind) = rest.strip_prefix(go_text::CALL) {
                value = self.go_called(value)?;
                rest = behind;
            } else {
                let member = rest.strip_prefix('.').ok_or(ChainFailure::Unknown)?;
                let (name, behind) = split_name(member);
                // The key of `x.handlers[key](a)` looks like a type.
                rest = go_text::split_arguments(behind).1;
                if let Some(behind) = rest.strip_prefix(go_text::CALL)
                    && let Some(method) = self.go_method(&value, name)
                {
                    let arguments = self.go_method_arguments(&value, method, name);
                    value = self.go_result(method, 0, value.proof, &arguments)?;
                    rest = behind;
                } else {
                    value = self.go_field(&value, name)?;
                }
            }
        }
        Ok(value)
    }

    /// The value the leading name stands for, and the steps behind it.
    fn go_head<'e>(
        &self,
        place: Place,
        expression: &'e str,
    ) -> Result<(GoValue, &'e str), ChainFailure> {
        let Place { file, scope, .. } = place;
        let (head, rest) = split_name(expression);
        if head.is_empty() {
            return Err(ChainFailure::Unknown);
        }
        if let Some(binding) = self.binding(file, scope, head, place.line, place.byte) {
            let (_, rest) = go_text::split_arguments(rest);
            return Ok((self.go_binding(place, binding)?, rest));
        }
        let mut path = head;
        let mut behind = rest;
        let mut module = self.module_of(file);
        if let Some(member) = rest.strip_prefix('.') {
            match place.imports.names.get(head) {
                Some(Target::External(_)) => return Err(ChainFailure::External),
                Some(&Target::Module(imported)) => {
                    let (name, steps) = split_name(member);
                    path = &expression[..head.len() + 1 + name.len()];
                    behind = steps;
                    module = imported;
                }
                _ => {}
            }
        }
        let name = path.rsplit('.').next().unwrap_or(path);
        let (written, behind) = go_text::split_arguments(behind);
        let arguments = self.go_arguments(file, Some(place.imports), scope, &written, &None);
        if let Some(steps) = behind.strip_prefix(go_text::CALL)
            && let Some((callee, proof)) = self.go_function(place, path)?
        {
            return Ok((self.go_result(callee, 0, proof, &arguments)?, steps));
        }
        if let Some(value) = self.go_package_value(module, name) {
            return Ok((value?, behind));
        }
        let (types, proof) = self
            .resolve_type(file, Some(place.imports), scope, path)
            .ok_or(ChainFailure::Unknown)?;
        let value = GoValue {
            arguments,
            ..GoValue::named(types, proof)
        };
        Ok((value, behind))
    }

    /// The function or type a call path names; `None` when it may name a function value.
    fn go_function(
        &self,
        place: Place,
        path: &str,
    ) -> Result<Option<(u32, Confidence)>, ChainFailure> {
        let reference = receiver_call(path, place.scope, place.line, place.byte);
        match self.resolve_ref(place.file, place.imports, &reference) {
            Outcome::Targets(targets, confidence) => match targets.as_slice() {
                &[(callee, proof)] => Ok(Some((callee, proof.max(confidence)))),
                _ => Err(ChainFailure::Unknown),
            },
            _ => Ok(None),
        }
    }

    fn go_binding(&self, place: Place, binding: &Binding) -> Typed {
        let _guard = DepthGuard::enter().ok_or(ChainFailure::Unknown)?;
        let place = Place {
            line: binding.line,
            byte: binding.value_byte,
            ..place
        };
        let kind = binding.type_name.as_str();
        if let Some(expression) = kind.strip_prefix(facts::TYPEOF_PREFIX) {
            return self.go_expression(place, expression);
        }
        if let Some(expression) = kind.strip_prefix(facts::GO_RANGE_PREFIX) {
            return self.go_element(self.go_expression(place, expression)?);
        }
        if let Some(expression) = kind.strip_prefix(facts::GO_RANGE_FIRST_PREFIX) {
            let ranged = self.go_expression(place, expression)?;
            return self.go_peel(ranged, |layer| layer == Layer::Channel);
        }
        if let Some(result) = kind.strip_prefix(facts::GO_RESULT_PREFIX) {
            let (slot, call) = result.split_once(':').ok_or(ChainFailure::Unknown)?;
            let slot = slot.parse().map_err(|_| ChainFailure::Unknown)?;
            let callee = call
                .strip_suffix(go_text::CALL)
                .ok_or(ChainFailure::Unknown)?;
            return self.go_result_slot(place, callee, slot);
        }
        if kind.starts_with(facts::PATTERN_BINDING) {
            return Err(ChainFailure::Unknown);
        }
        self.go_typed(place.file, Some(place.imports), place.scope, kind)
    }

    /// Result `slot` of `callee(...)`.
    fn go_result_slot(&self, place: Place, callee: &str, slot: usize) -> Typed {
        let (callee, written) = go_text::called_path(callee);
        if let Some((receiver, name)) = callee.rsplit_once('.')
            && (!is_identifier(receiver)
                || !matches!(
                    place.imports.names.get(receiver),
                    Some(Target::Module(_) | Target::External(_))
                )
                || self
                    .binding(place.file, place.scope, receiver, place.line, place.byte)
                    .is_some())
        {
            let value = self.go_expression(place, receiver)?;
            let method = self.go_method(&value, name).ok_or(ChainFailure::Unknown)?;
            let arguments = self.go_method_arguments(&value, method, name);
            return self.go_result(method, slot, value.proof, &arguments);
        }
        // A local function value records only its first result.
        if is_identifier(callee)
            && self
                .binding(place.file, place.scope, callee, place.line, place.byte)
                .is_some()
        {
            return Err(ChainFailure::Unknown);
        }
        let (callee, proof) = self
            .go_function(place, callee)?
            .ok_or(ChainFailure::Unknown)?;
        let (written, _) = go_text::split_arguments(written);
        let imports = Some(place.imports);
        let arguments = self.go_arguments(place.file, imports, place.scope, &written, &None);
        self.go_result(callee, slot, proof, &arguments)
    }

    /// The types of written arguments, where `known` is what the parameters around them stand for.
    fn go_arguments(
        &self,
        file: u32,
        imports: Option<&Imports>,
        scope: Option<u32>,
        written: &[&str],
        known: &Arguments,
    ) -> Arguments {
        (!written.is_empty()).then(|| {
            written
                .iter()
                .map(|shape| self.go_bound(file, imports, scope, shape, known).ok())
                .collect()
        })
    }

    /// The arguments of `value` where it declares `method` itself; those of an embedded type are
    /// not known.
    fn go_method_arguments(&self, value: &GoValue, method: u32, name: &str) -> Arguments {
        let &[owner] = value.types.as_slice() else {
            return None;
        };
        value
            .arguments
            .clone()
            .filter(|_| self.members_direct(owner, name).contains(&method))
    }

    /// The value a call of `callee` returns in `slot`; a called type is a conversion.
    fn go_result(
        &self,
        callee: u32,
        slot: usize,
        proof: Confidence,
        arguments: &Arguments,
    ) -> Typed {
        let symbol = &self.symbols[callee as usize];
        if symbol.kind.is_type() {
            return Ok(GoValue {
                arguments: arguments.clone(),
                ..GoValue::named(smallvec::smallvec![callee], proof)
            });
        }
        let shape =
            go_text::result(&symbol.signature, &symbol.name, slot).ok_or(ChainFailure::Unknown)?;
        let scope = Some(callee - self.base[symbol.file as usize]);
        let mut value = self.go_bound(symbol.file, None, scope, &shape, arguments)?;
        // An interface or a named container leaves the dynamic value open.
        let concrete = |&id: &u32| self.symbols[id as usize].kind == SymKind::Struct;
        value.proof = value.proof.max(if value.types.iter().all(concrete) {
            proof
        } else {
            Confidence::Inferred
        });
        Ok(value)
    }

    /// The type a shape names where it is written. Aliases (`type A = B`) are the other type.
    fn go_typed(
        &self,
        file: u32,
        imports: Option<&Imports>,
        scope: Option<u32>,
        shape: &str,
    ) -> Typed {
        self.go_bound(file, imports, scope, shape, &None)
    }

    /// [`Self::go_typed`] where the type parameters of the declaration around it are `known`.
    fn go_bound(
        &self,
        file: u32,
        imports: Option<&Imports>,
        scope: Option<u32>,
        shape: &str,
        known: &Arguments,
    ) -> Typed {
        let (layers, base) = layers_of(shape);
        if base.is_empty() {
            return Err(ChainFailure::External);
        }
        if let Some(scope) = scope
            && let Some((at, constraint)) =
                self.go_type_parameter(self.base[file as usize] + scope, base)
        {
            let mut value = match known {
                Some(known) => known.get(at).cloned().flatten(),
                // `func All[T Shape](x T)`: what every shape can do.
                None => {
                    let (constraint, _) = go_text::called_path(&constraint);
                    self.resolve_type(file, imports, Some(scope), constraint)
                        .filter(|_| constraint != base && !constraint.is_empty())
                        .map(|(types, proof)| GoValue::named(types, proof))
                }
            }
            .ok_or(ChainFailure::External)?;
            value.layers.extend(layers);
            return Ok(value);
        }
        if base.starts_with(go_text::ANONYMOUS) {
            return Ok(GoValue {
                layers,
                anonymous: Some(Box::new(Anonymous {
                    file,
                    scope,
                    base: base.to_owned(),
                })),
                ..GoValue::named(Ids::new(), Confidence::Exact)
            });
        }
        let (base, written) = go_text::called_path(base);
        let (written, _) = go_text::split_arguments(written);
        let (types, proof) = self
            .resolve_type(file, imports, scope, base)
            .ok_or(ChainFailure::External)?;
        let mut value = GoValue {
            arguments: self.go_arguments(file, imports, scope, &written, known),
            ..GoValue::named(types, proof)
        };
        for _ in 0..LONGEST_TYPE_CHAIN {
            let Some((written, true)) = self.go_declared(&value) else {
                break;
            };
            value = self.go_declaration(&value, written)?;
            if !value.layers.is_empty() {
                break;
            }
        }
        value.layers.extend(layers);
        Ok(value)
    }

    /// The type parameter `name` of a declaration or of the interface around a method.
    fn go_type_parameter(&self, declaration: u32, name: &str) -> Option<(usize, String)> {
        let symbol = &self.symbols[declaration as usize];
        go_text::type_parameter(&symbol.signature, name).or_else(|| {
            let around = self.symbols.get(symbol.parent as usize)?;
            go_text::type_parameter(&around.signature, name)
        })
    }

    /// Written type behind a named type that is neither struct nor interface, with whether the
    /// name is only an alias.
    fn go_declared(&self, value: &GoValue) -> Option<(&str, bool)> {
        let &[id] = value.types.as_slice() else {
            return None;
        };
        let symbol = &self.symbols[id as usize];
        (symbol.kind == SymKind::Alias)
            .then(|| go_text::declared_type(&symbol.signature, &symbol.name))
            .flatten()
    }

    /// The type written behind the named type of `value`, read where it is declared.
    fn go_declaration(&self, value: &GoValue, written: &str) -> Typed {
        let id = value.types[0];
        let file = self.symbols[id as usize].file;
        let scope = Some(id - self.base[file as usize]);
        let (layers, base) = {
            let shape = go_text::shape(written);
            let (layers, base) = layers_of(&shape);
            (layers, base.to_owned())
        };
        if let Some((at, _)) = go_text::type_parameter(&self.symbols[id as usize].signature, &base)
        {
            let mut held = value
                .arguments
                .as_ref()
                .and_then(|known| known.get(at).cloned().flatten())
                .ok_or(ChainFailure::External)?;
            held.layers.extend(layers);
            held.proof = held.proof.max(value.proof);
            return Ok(held);
        }
        if base.starts_with(go_text::ANONYMOUS) {
            return Ok(GoValue {
                layers,
                anonymous: Some(Box::new(Anonymous { file, scope, base })),
                ..GoValue::named(Ids::new(), value.proof)
            });
        }
        let (base, written) = go_text::called_path(&base);
        let (written, _) = go_text::split_arguments(written);
        let (types, proof) = self
            .resolve_type(file, None, scope, base)
            .filter(|(types, _)| types.as_slice() != [id])
            .ok_or(ChainFailure::External)?;
        Ok(GoValue {
            layers,
            arguments: self.go_arguments(file, None, scope, &written, &value.arguments),
            ..GoValue::named(types, proof.max(value.proof))
        })
    }

    /// Removes the outermost layer when `takes` accepts it; a named type gives up its name.
    fn go_peel(&self, mut value: GoValue, takes: impl Fn(Layer) -> bool) -> Typed {
        for _ in 0..LONGEST_TYPE_CHAIN {
            if let Some(layer) = value.layers.pop() {
                return if takes(layer) {
                    Ok(value)
                } else {
                    Err(ChainFailure::External)
                };
            }
            let (written, _) = self.go_declared(&value).ok_or(ChainFailure::External)?;
            value = self.go_declaration(&value, written)?;
        }
        Err(ChainFailure::Unknown)
    }

    fn go_element(&self, value: GoValue) -> Typed {
        self.go_peel(value, |layer| layer != Layer::Call)
    }

    /// Result of calling a function value; `handlers[i](x)` is recorded without its index.
    fn go_called(&self, mut value: GoValue) -> Typed {
        if let [.., Layer::Call, Layer::Element] = value.layers.as_slice() {
            value.layers.pop();
        }
        self.go_peel(value, |layer| layer == Layer::Call)
    }

    /// The one method `name` of a value.
    fn go_method(&self, value: &GoValue, name: &str) -> Option<u32> {
        if !value.layers.is_empty() {
            return None;
        }
        let methods: Ids = value
            .types
            .iter()
            .flat_map(|&owner| self.members(owner, name))
            .collect();
        match methods.as_slice() {
            &[method] => Some(method),
            _ => None,
        }
    }

    /// Field `name`: declared, promoted from the shallowest embedded type, or the embedded value
    /// itself.
    fn go_field(&self, value: &GoValue, name: &str) -> Typed {
        if !value.layers.is_empty() {
            return Err(ChainFailure::External);
        }
        let mut value = value.clone();
        // `type Local Remote` has the fields of `Remote`.
        for _ in 0..LONGEST_TYPE_CHAIN {
            let Some((written, _)) = self.go_declared(&value) else {
                break;
            };
            value = self.go_declaration(&value, written)?;
            if !value.layers.is_empty() {
                return Err(ChainFailure::External);
            }
        }
        if let Some(anonymous) = &value.anonymous {
            let shape =
                go_text::anonymous_field(&anonymous.base, name).ok_or(ChainFailure::Unknown)?;
            let mut field = self.go_typed(anonymous.file, None, anonymous.scope, shape)?;
            field.proof = field.proof.max(value.proof);
            return Ok(field);
        }
        let mut level = value.types.clone();
        let mut visited: HashSet<u32> = level.iter().copied().collect();
        while !level.is_empty() {
            let mut next = Ids::new();
            for &owner in &level {
                let file = self.symbols[owner as usize].file;
                if let Some(shape) = self.field_types.get(&(owner, name)) {
                    let scope = Some(owner - self.base[file as usize]);
                    let known = value
                        .arguments
                        .clone()
                        .filter(|_| value.types.as_slice() == [owner]);
                    let mut field = self.go_bound(file, None, scope, shape, &known)?;
                    field.proof = field.proof.max(value.proof);
                    return Ok(field);
                }
                if self.field_names.contains(&(owner, name)) {
                    return Err(ChainFailure::External);
                }
                for &embedded in self.supertypes.get(&owner).into_iter().flatten() {
                    if self.symbols[embedded as usize].name.as_str() == name {
                        return Ok(GoValue {
                            types: smallvec::smallvec![embedded],
                            arguments: None,
                            ..value
                        });
                    }
                    if visited.insert(embedded) {
                        next.push(embedded);
                    }
                }
            }
            level = next;
        }
        Err(ChainFailure::Unknown)
    }

    /// Type of a package variable, read from its declaration: another file's locals are not part
    /// of the resolution surface. `None` when the package has no such variable.
    fn go_package_value(&self, module: u32, name: &str) -> Option<Typed> {
        let variables = self.module_symbol(module, name, Some(|kind| kind == SymKind::Var));
        let &[variable] = variables.as_slice() else {
            return (!variables.is_empty()).then_some(Err(ChainFailure::Unknown));
        };
        let symbol = &self.symbols[variable as usize];
        let file = symbol.file;
        if let Some(shape) = self.returns.get(&variable) {
            return Some(self.go_typed(file, None, None, shape));
        }
        Some(match go_text::variable(&symbol.signature, &symbol.name) {
            None => Err(ChainFailure::Unknown),
            Some((Some(shape), _)) => self.go_typed(file, None, None, &shape),
            Some((None, value)) => self.go_initializer(file, symbol.line, value),
        })
    }

    /// Type of a package variable's initializer, whose signature ends before a literal body.
    fn go_initializer(&self, file: u32, line: u32, text: &str) -> Typed {
        let _guard = DepthGuard::enter().ok_or(ChainFailure::Unknown)?;
        let imports = self
            .file_imports
            .get(file as usize)
            .ok_or(ChainFailure::Unknown)?;
        let place = Place {
            file,
            imports,
            scope: None,
            line,
            byte: facts::NO_BYTE,
        };
        match go_text::cut_value(text).ok_or(ChainFailure::Unknown)? {
            go_text::Value::Shape(shape) => self.go_typed(file, None, None, &shape),
            go_text::Value::Expression(path) => {
                if path.split('.').all(is_identifier)
                    && let Ok(value) = self.go_typed(file, None, None, &path)
                {
                    return Ok(value);
                }
                self.go_expression(place, &path)
            }
        }
    }
}
