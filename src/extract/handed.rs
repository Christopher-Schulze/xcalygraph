//! The lines of [`SourceIdentityKind::HandedArguments`]: what the functions of a file take without
//! a type, and what its calls hand over. They hold no place of the source, so an edit that changes
//! neither leaves the other files as they are.

use crate::domain::facts::{Facts, SourceIdentity, SourceIdentityKind};
use std::collections::BTreeSet;
use std::fmt::Write;

#[derive(Default)]
pub(super) struct Handed {
    lines: BTreeSet<String>,
}

impl Handed {
    /// The function `scope` takes `name` as its argument `key`: `0`, `name:`.
    pub(super) fn takes(&mut self, scope: u32, key: &str, name: &str) {
        self.lines.insert(format!("<\t{scope}\t{key}\t{name}"));
    }

    /// A call in `scope` hands `arguments` to `name` of `receiver`.
    pub(super) fn gives(
        &mut self,
        scope: Option<u32>,
        receiver: &str,
        name: &str,
        arguments: &[(String, String)],
    ) {
        if arguments.is_empty() {
            return;
        }
        let scope = scope.map_or_else(|| "-".to_owned(), |scope| scope.to_string());
        let mut line = format!(">\t{scope}\t{receiver}\t{name}");
        for (key, value) in arguments {
            let _ = write!(line, "\t{key}={value}");
        }
        self.lines.insert(line);
    }

    /// The identity that holds the lines.
    pub(super) fn identity(self) -> Option<SourceIdentity> {
        let lines: Vec<String> = self.lines.into_iter().collect();
        (!lines.is_empty()).then(|| SourceIdentity {
            kind: SourceIdentityKind::HandedArguments,
            index: 0,
            identity: lines.join("\n"),
        })
    }

    pub(super) fn finish(self, facts: &mut Facts) {
        let Some(identity) = self.identity() else {
            return;
        };
        let mut identities = facts
            .source_identities
            .take()
            .unwrap_or_default()
            .into_vec();
        identities.push(identity);
        identities.sort_by_key(crate::extract::order::identity_key);
        facts.source_identities = Some(identities.into_boxed_slice());
    }
}
