//! Immediate consumers of a single Go result on the current side of a diff.
//! Match by the indexed byte. A caller can use the same callee in opposite ways.

use super::{EdgeKind, EdgeRecord, FileType, Index, Node, Writer};
use crate::domain::{go_text, graph::Edge};
use tree_sitter::Tree;

pub(super) struct Calls<'a> {
    tree: Tree,
    source: &'a str,
    offset: usize,
}

impl<'a> Calls<'a> {
    pub(super) fn read(index: &Index, writer: &'a mut Writer, caller: u32) -> Option<Self> {
        if writer.is_full() || index.file_of(caller).file_type() != Some(FileType::Go) {
            return None;
        }
        let Node::Symbol(owner) = index.node(caller) else {
            return None;
        };
        let path = index.path_of(caller);
        let text = writer.source(path)?;
        let (offset, source) =
            super::super::show::function_lines(text, owner.line, owner.end_line)?;
        if source.len() > 32768 || text[..offset].contains('\u{fffd}') {
            return None;
        }
        let tree = super::super::local::parse(path, source, FileType::Go)?;
        if tree.root_node().has_error() {
            return None;
        }
        Some(Self {
            tree,
            source,
            offset,
        })
    }

    pub(super) fn usage(&self, index: &Index, used: u32, edge: &EdgeRecord) -> Option<String> {
        if edge.kind() != EdgeKind::Calls {
            return None;
        }
        let Node::Symbol(symbol) = index.node(used) else {
            return None;
        };
        let name = index.string(symbol.name);
        let signature = index.string(symbol.signature);
        // Error handling already has its own vocabulary. A tuple needs slot evidence.
        if matches!(go_text::result(signature, name, 0)?.as_str(), "" | "error")
            || !go_text::result(signature, name, 1)?.is_empty()
        {
            return None;
        }
        let mut first = None;
        let mut different = None;
        let mut count = 0usize;
        let mut complete = true;
        index
            .derived
            .visit_occurrences(edge.node, used, edge, |site| {
                if complete
                    && site.confidence as u8 == edge.confidence
                    && let Some(role) = self.role(site, name)
                {
                    count += 1;
                    let (_, previous) = *first.get_or_insert((site.line, role));
                    if role != previous {
                        different = Some((site.line, role));
                    }
                } else {
                    complete = false;
                }
            });
        let (line, role) = first?;
        if !complete {
            return None;
        }
        match different {
            None => Some(role.to_owned()),
            Some((other, second)) if count == 2 && line != other => {
                Some(format!("{role}:{line}, {second}:{other}"))
            }
            _ => None,
        }
    }

    fn role(&self, site: Edge, name: &str) -> Option<&'static str> {
        let start = (site.byte as usize).checked_sub(self.offset)?;
        let end = start.checked_add(name.len())?;
        if self.source.get(start..end)? != name {
            return None;
        }
        let id = self
            .tree
            .root_node()
            .named_descendant_for_byte_range(start, end)?;
        if id.byte_range() != (start..end) {
            return None;
        }
        let mut target = id;
        if id.kind() == "field_identifier" {
            target = id.parent()?;
            if target.kind() != "selector_expression" || target.child_by_field_name("field")? != id
            {
                return None;
            }
        }
        let mut expr = target.parent()?;
        if expr.kind() != "call_expression" || expr.child_by_field_name("function")? != target {
            return None;
        }
        let mut parent = expr.parent()?;
        while matches!(
            parent.kind(),
            "binary_expression" | "unary_expression" | "parenthesized_expression"
        ) {
            expr = parent;
            parent = expr.parent()?;
        }
        if parent.kind() == "if_statement" && parent.child_by_field_name("condition")? == expr {
            return Some("checks result");
        }
        if expr.kind() != "call_expression" {
            return None;
        }
        if parent.kind() == "expression_statement" {
            return Some("discards result");
        }
        if parent.kind() != "expression_list" || parent.named_child_count() != 1 {
            return None;
        }
        let statement = parent.parent()?;
        match statement.kind() {
            "return_statement" => Some("returns call"),
            "assignment_statement" | "short_var_declaration"
                if statement.child_by_field_name("right")? == parent =>
            {
                if let Some(operator) = statement.child_by_field_name("operator")
                    && &self.source[operator.byte_range()] != "="
                {
                    return None;
                }
                let left = statement.child_by_field_name("left")?;
                if left.named_child_count() != 1 || left.named_child(0)?.kind() != "identifier" {
                    return None;
                }
                Some(if &self.source[left.byte_range()] == "_" {
                    "discards result"
                } else {
                    "assigns result"
                })
            }
            _ => None,
        }
    }
}
