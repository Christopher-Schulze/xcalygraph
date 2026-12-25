//! Objects that a framework hands to the method bound to their class: `dispatch(new BanUser(..))`
//! runs `BanUser::handle`, `event(new ReplyWasCreated(..))` every listener with
//! `handle(ReplyWasCreated $event)`, `mediator.Send(new GetOrders(..))` the
//! `IRequestHandler<GetOrders, ..>`. The class joins both ends, never its name; which handler
//! really runs is decided by the framework, so the relation is inferred.

use super::{Imports, Index, NONE, Resolved};
use crate::domain::facts::{Ref, SymKind};
use crate::domain::filetype::FileType;
use crate::domain::graph::{Confidence, Edge, EdgeKind};
use crate::domain::hash::FastMap as HashMap;

/// A call that hands an object to the framework.
pub(super) struct Message {
    pub source: u32,
    pub line: u32,
    pub byte: u32,
    pub test: bool,
    pub class: u32,
}

/// Interfaces of C# whose `Handle` gets the class in their brackets.
const HANDLERS: [&str; 4] = [
    "IRequestHandler<",
    "INotificationHandler<",
    "IStreamRequestHandler<",
    "ICommandHandler<",
];

impl Index<'_> {
    /// Adds the relation from each sender to the methods that get its object.
    pub(super) fn join_messages(&self, resolved: &mut [Resolved]) {
        if resolved.iter().all(|it| it.messages.is_empty()) {
            return;
        }
        let consumers = self.consumers(resolved);
        for resolved in resolved {
            for message in std::mem::take(&mut resolved.messages) {
                for &method in consumers.get(&message.class).into_iter().flatten() {
                    resolved.edges.push(Edge {
                        source: message.source,
                        target: method,
                        kind: if message.test {
                            EdgeKind::Tests
                        } else {
                            EdgeKind::Calls
                        },
                        confidence: Confidence::Inferred,
                        line: message.line,
                        byte: message.byte,
                        owner: 0,
                    });
                }
            }
        }
    }

    /// The class of the object that a call sends (`facts::MESSAGE`).
    pub(super) fn message_class(
        &self,
        file: u32,
        imports: &Imports,
        reference: &Ref,
    ) -> Option<u32> {
        let written = reference.name.as_str();
        let (name, method) = match written.split_once("::") {
            Some((class, method)) => (class, Some(method)),
            None => (written, None),
        };
        let variable = name.strip_prefix('$');
        let types = match variable {
            Some(variable) => {
                let known = [variable, name].into_iter().find_map(|name| {
                    let (scope, line, byte) = (reference.scope, reference.line, reference.byte);
                    self.binding(file, scope, name, line, byte)
                })?;
                self.binding_type(file, imports, reference.scope, known)?.0
            }
            None => {
                self.resolve_type(file, Some(imports), reference.scope, name)?
                    .0
            }
        };
        let class = types.first().copied()?;
        let Some(method) = method else {
            return Some(class);
        };
        // `BanUser::fromRequest($request)` has to give back its class.
        let makes = self.members(class, method).into_iter().any(|id| {
            let signature = self.symbols[id as usize].signature.as_str();
            let given = signature
                .rsplit_once("):")
                .map_or("", |(_, given)| given.trim());
            matches!(given, "self" | "static")
                || given == self.symbols[class as usize].name.as_str()
        });
        makes.then_some(class)
    }

    /// Per class of a message the methods that a framework runs with it.
    fn consumers(&self, resolved: &[Resolved]) -> HashMap<u32, Vec<u32>> {
        let mut found: HashMap<u32, Vec<u32>> = HashMap::default();
        for (id, method) in (0_u32..).zip(&self.symbols) {
            let handles = method.kind == SymKind::Method
                && method.parent != NONE
                && matches!(method.name.as_str(), "handle" | "Handle" | "__invoke");
            if !handles {
                continue;
            }
            let class = &self.symbols[method.parent as usize];
            // The types that the head of the method names.
            let taken = || {
                let edges = resolved[method.file as usize].edges.iter();
                edges
                    .filter(|edge| edge.source == id && edge.line == method.line)
                    .map(|edge| edge.target)
                    .find(|&target| {
                        self.symbols
                            .get(target as usize)
                            .is_some_and(|symbol| symbol.kind.is_type())
                    })
            };
            let message = match self.file_type(method.file) {
                Some(FileType::Php) => {
                    let path = &self.input.files[method.file as usize].path;
                    // Laravel finds the listeners of this folder by the type they take.
                    if path.split('/').any(|folder| folder == "Listeners") {
                        taken()
                    } else {
                        (method.name.as_str() == "handle").then_some(method.parent)
                    }
                }
                Some(FileType::CSharp) => HANDLERS
                    .iter()
                    .any(|handler| class.signature.contains(handler))
                    .then(taken)
                    .flatten(),
                _ => None,
            };
            if let Some(message) = message {
                found.entry(message).or_default().push(id);
            }
        }
        found
    }
}
