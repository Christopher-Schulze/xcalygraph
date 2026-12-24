//! Who runs a constructor. A call `Row(1)`, `new Row(1)` or `Row.new(1)` is a relation to the class;
//! asked for the constructor, the answer is whoever creates the object.

use super::{Index, Node};
use crate::domain::facts::SymKind;
use crate::domain::filetype::FileType;
use crate::domain::graph::EdgeKind;

/// The constructor of a class and the classes whose creation runs it.
pub(super) struct Creation {
    /// The class and every subclass without a constructor of its own.
    pub classes: Vec<u32>,
    /// Constructors of subclasses, where a language always runs one of the class above.
    pub chained: Vec<u32>,
    /// The class has no other constructor, so whoever creates it runs this one.
    pub only: bool,
}

/// What a relation to a class has to be to create an object.
pub(super) const CREATING: [EdgeKind; 2] = [EdgeKind::Calls, EdgeKind::Tests];

/// The creation that runs the constructor `node`; nothing for any other symbol.
pub(super) fn of(index: &Index, node: u32) -> Option<Creation> {
    let class = constructed(index, node)?;
    let constructors = |class: u32| -> Vec<u32> {
        index
            .derived
            .interface_parts(class)
            .flat_map(|part| index.derived.members(part))
            .filter(|&member| constructed(index, member).is_some())
            .collect()
    };
    let chains = matches!(
        index.file_of(node).file_type(),
        Some(
            FileType::JavaScript
                | FileType::TypeScript
                | FileType::Java
                | FileType::CSharp
                | FileType::VbNet
                | FileType::Cpp
                | FileType::Dart
        )
    );
    let mut creation = Creation {
        classes: index.derived.interface_parts(class).collect(),
        chained: Vec::new(),
        only: constructors(class).len() == 1,
    };
    let mut next = 0;
    while let Some(&class) = creation.classes.get(next) {
        next += 1;
        for edge in index.derived.incoming(class) {
            if !matches!(edge.kind(), EdgeKind::Inherits | EdgeKind::Implements)
                || creation.classes.contains(&edge.node)
            {
                continue;
            }
            let own = constructors(edge.node);
            if own.is_empty() {
                creation
                    .classes
                    .extend(index.derived.interface_parts(edge.node));
            } else if chains {
                creation.chained.extend(own);
            }
        }
    }
    Some(creation)
}

/// The class that the constructor `node` belongs to.
fn constructed(index: &Index, node: u32) -> Option<u32> {
    let Node::Symbol(symbol) = index.node(node) else {
        return None;
    };
    if !matches!(symbol.kind(), SymKind::Method | SymKind::Fn) || symbol.parent == u32::MAX {
        return None;
    }
    let Node::Symbol(class) = index.node(symbol.parent) else {
        return None;
    };
    let name = index.string(symbol.name);
    let constructs = match index.file_of(node).file_type()? {
        FileType::Python => matches!(name, "__init__" | "__new__"),
        FileType::Php => name == "__construct",
        FileType::Ruby => name == "initialize",
        FileType::Swift => name == "init",
        FileType::JavaScript
        | FileType::TypeScript
        | FileType::Vue
        | FileType::Svelte
        | FileType::Astro
        | FileType::Kotlin => name == "constructor",
        // `Public Sub New` of VB.NET carries the name of its class as well.
        FileType::Java
        | FileType::CSharp
        | FileType::VbNet
        | FileType::Cpp
        | FileType::Dart
        | FileType::Groovy => name == index.string(class.name),
        _ => false,
    };
    (constructs && class.kind().is_type()).then_some(symbol.parent)
}
