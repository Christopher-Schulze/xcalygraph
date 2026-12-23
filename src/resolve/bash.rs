//! Bash `source` imports and functions called through a command wrapper.

use super::{Ids, Imports, Index, Outcome, Targets, exact, modules, scope_chain};
use crate::domain::facts::{self, BashSite, Facts, NO_ARITY, Ref, SourceIdentityKind, SymKind};
use crate::domain::filetype::FileType;
use crate::domain::graph::{Confidence, Edge, EdgeKind};

/// Bound recursion independently from the breadth of a suite's helper set.
const MAX_SOURCE_DEPTH: usize = 64;
const MAX_SOURCE_SEGMENTS: usize = 256;

/// One-based source line and byte offset within the file.
type Position = (u32, u32);

/// One interval of the definitions contributed by a sourced script. Nested
/// imports split the interval so declarations on either side keep their order.
#[derive(Clone)]
struct Segment {
    file: u32,
    order: usize,
    start: Position,
    end: Position,
    site: BashSite,
    line: u32,
    certain: bool,
}

#[derive(Default, Clone)]
pub(super) struct Sources {
    pub(super) edges: Vec<Edge>,
    segments: Vec<Segment>,
    /// A function running after a source in its caller inherits that shell.
    delegated: Vec<(u32, u32, u32)>,
    /// Potential entries into deferred function bodies, including wrappers.
    commands: Vec<Position>,
    clipped: bool,
}

fn site(facts: &Facts, kind: SourceIdentityKind, index: usize) -> BashSite {
    facts
        .source_identity(kind, index as u32)
        .and_then(BashSite::decode)
        .unwrap_or_default()
}

impl Index<'_> {
    /// Walk each load in order. Only the active chain breaks a cycle. Loading
    /// the same file again later really does reinstall its definitions.
    pub(super) fn bash_imports(&self, file: u32, imports: &mut Imports) {
        let Some(facts) = self.facts(file) else {
            return;
        };
        let mut sources = Sources::default();
        if facts.symbols.iter().any(|s| s.kind() == SymKind::Fn) {
            sources.commands = super::lock(&self.input.refs[file as usize])
                .iter()
                .filter(|r| {
                    r.scope.is_none() && r.kind == facts::RefKind::Call && r.byte != facts::NO_BYTE
                })
                .map(|r| (r.line, r.byte))
                .collect();
            sources.commands.sort_unstable();
        }
        if facts.imports.is_empty() && sources.commands.is_empty() {
            return;
        }
        let mut stack: Ids = smallvec::smallvec![file];
        for (index, import) in facts.imports.iter().enumerate() {
            let Some((target, certain)) = self.sourced_file(file, &import.spec) else {
                continue;
            };
            if target == file {
                continue;
            }
            let position = facts
                .source_identity(SourceIdentityKind::BashImportSite, index as u32)
                .and_then(BashSite::decode);
            let at = position.unwrap_or_default();
            sources.edges.push(Edge {
                source: self.symbols.len() as u32 + file,
                target: self.symbols.len() as u32 + target,
                kind: EdgeKind::Imports,
                confidence: if certain {
                    Confidence::Exact
                } else {
                    Confidence::Inferred
                },
                line: import.line,
                byte: position.map_or(facts::NO_BYTE, |value| value.byte),
                owner: at.owner.map_or(0, |id| id + 1),
            });
            let segment = Segment {
                file: target,
                order: 0,
                start: (0, 0),
                end: (u32::MAX, u32::MAX),
                site: at,
                line: import.line,
                certain: certain && !at.conditional,
            };
            self.source_segments(segment, &mut stack, &mut sources);
        }
        // Keep load order for precedence, then group intervals so a lookup only
        // visits the files that actually define its name.
        for (order, item) in sources.segments.iter_mut().enumerate() {
            item.order = order + 1;
        }
        sources.segments.sort_unstable_by_key(|s| s.file);
        if sources.segments.iter().any(|s| s.site.owner.is_some()) {
            for call in super::lock(&self.input.refs[file as usize]).iter() {
                if let Some(owner) = call.scope
                    && call.qualifier.is_none()
                    && call.kind == facts::RefKind::Call
                    && call.byte != facts::NO_BYTE
                    && sources
                        .segments
                        .iter()
                        .any(|s| s.site.owner == Some(owner) && s.site.byte < call.byte)
                {
                    for (callee, symbol) in self.named_symbols(file, facts, &call.name) {
                        if symbol.name == call.name
                            && symbol.kind() == SymKind::Fn
                            && symbol.parent.is_none()
                        {
                            sources.delegated.push((owner, call.byte, callee as u32));
                        }
                    }
                }
            }
        }
        for item in &sources.segments {
            let module = self.module_of(item.file);
            if !imports.modules.contains(&module) {
                imports.modules.push(module);
            }
        }
        imports.bash = Some(Box::new(sources));
    }

    /// A function cannot run before its definition or after an unconditional
    /// replacement. Count possible indirect entry points in that interval.
    fn entry_window(
        &self,
        file: u32,
        facts: &Facts,
        scope: u32,
        sources: &Sources,
    ) -> Option<(Position, Position)> {
        let caller = &facts.symbols[scope as usize];
        if caller.parent.is_some() {
            return None;
        }
        let start = sources
            .commands
            .partition_point(|&(line, _)| line < caller.end_line);
        let first = *sources.commands.get(start)?;
        let replacement = self
            .named_symbols(file, facts, &caller.name)
            .find_map(|(i, s)| {
                if i <= scope as usize
                    || s.name != caller.name
                    || s.parent.is_some()
                    || s.kind() != SymKind::Fn
                {
                    return None;
                }
                let at = site(facts, SourceIdentityKind::BashDefinitionSite, i);
                (!at.conditional && at.end.is_none()).then_some((s.line, at.byte))
            });
        let Some(replacement) = replacement else {
            return Some((first, (u32::MAX, u32::MAX)));
        };
        let end = sources
            .commands
            .partition_point(|&position| position < replacement);
        Some((first, *sources.commands.get(start..end)?.last()?))
    }

    fn source_segments(&self, mut segment: Segment, stack: &mut Ids, sources: &mut Sources) {
        if sources.clipped
            || stack.len() >= MAX_SOURCE_DEPTH
            || sources.segments.len() + stack.len() >= MAX_SOURCE_SEGMENTS
        {
            sources.clipped = true;
            return;
        }
        if stack.contains(&segment.file) {
            return;
        }
        let Some(facts) = self.facts(segment.file) else {
            return;
        };
        stack.push(segment.file);
        let mut events = smallvec::SmallVec::<[_; 4]>::new();
        for (index, import) in facts.imports.iter().enumerate() {
            let at = site(facts, SourceIdentityKind::BashImportSite, index);
            if at.end.is_some() {
                continue;
            }
            let boundary = match (at.owner, at.activation) {
                (None, _) => (import.line, at.byte),
                (_, Some(position)) => position,
                (Some(owner), _)
                    if facts.symbols[owner as usize].name == "setup"
                        && self.input.files[stack[0] as usize].path.ends_with(".bats") =>
                {
                    (u32::MAX, 0)
                }
                _ => continue,
            };
            events.push((boundary, at, import));
        }
        events.sort_by_key(|&(boundary, _, _)| boundary);
        for (boundary, at, import) in events {
            let Some((target, certain)) = self.sourced_file(segment.file, &import.spec) else {
                continue;
            };
            if stack.contains(&target) {
                continue;
            }
            sources.segments.push(Segment {
                end: boundary,
                ..segment.clone()
            });
            segment.start = boundary;
            self.source_segments(
                Segment {
                    file: target,
                    start: (0, 0),
                    certain: segment.certain && certain && !at.conditional,
                    ..segment.clone()
                },
                stack,
                sources,
            );
            if sources.clipped {
                break;
            }
        }
        stack.pop();
        sources.segments.push(segment);
    }

    /// `$LIMIT`: the variable of the script, else the one a sourced script sets.
    pub(super) fn bash_variable(&self, file: u32, imports: &Imports, name: &str) -> Outcome {
        let variable = |file: u32| {
            let found = self
                .named_symbols(file, self.facts(file)?, name)
                .find(|(_, symbol)| {
                    matches!(symbol.kind(), SymKind::Const | SymKind::Var) && *symbol.name == *name
                });
            found.map(|(local, _)| self.base[file as usize] + local as u32)
        };
        if let Some(own) = variable(file) {
            return exact(own);
        }
        let segments = imports.bash.iter().flat_map(|sources| &sources.segments);
        let mut found: Vec<(u32, bool)> = segments
            .filter_map(|segment| Some((variable(segment.file)?, segment.certain)))
            .collect();
        found.sort_unstable();
        found.dedup_by_key(|&mut (id, _)| id);
        match found.as_slice() {
            [] => Outcome::External,
            &[(id, true)] => exact(id),
            _ => Outcome::Targets(
                found
                    .iter()
                    .map(|&(id, _)| (id, Confidence::Inferred))
                    .collect(),
                Confidence::Inferred,
            ),
        }
    }

    /// Keep a definite binding plus all later conditional alternatives. The
    /// lookup uses indexed names, never a graph traversal per command.
    pub(super) fn bash_call(&self, file: u32, imports: &Imports, reference: &Ref) -> Outcome {
        let Some(facts) = self.facts(file) else {
            return Outcome::Unresolved;
        };
        let name = reference.name.as_str();
        let Some(ids) = self.by_name.get(name) else {
            return Outcome::Unresolved;
        };
        let mut candidates = smallvec::SmallVec::<[_; 4]>::new();
        for (local, symbol) in self.named_symbols(file, facts, name) {
            if symbol.name != name || symbol.kind() != SymKind::Fn {
                continue;
            }
            let at = site(facts, SourceIdentityKind::BashDefinitionSite, local);
            if symbol
                .parent
                .is_some_and(|parent| !scope_chain(facts, reference.scope).any(|s| s == parent))
                || at.end.is_some_and(|end| reference.byte >= end)
                || (reference.byte != facts::NO_BYTE
                    && symbol.parent == reference.scope
                    && (symbol.line, at.byte) > (reference.line, reference.byte))
            {
                continue;
            }
            candidates.push((
                (symbol.line, at.byte, 0, 0, 0),
                self.base[file as usize] + local as u32,
                !at.conditional && !imports.bash.as_ref().is_some_and(|s| s.clipped),
            ));
        }
        if let Some(sources) = imports.bash.as_deref() {
            for &id in ids {
                let symbol = &self.symbols[id as usize];
                let target = symbol.file;
                if target == file || symbol.kind != SymKind::Fn {
                    continue;
                }
                let index = sources.segments.partition_point(|s| s.file < target);
                let local = (id - self.base[target as usize]) as usize;
                for segment in sources.segments[index..]
                    .iter()
                    .take_while(|s| s.file == target)
                {
                    let at = segment.site;
                    if at
                        .end
                        .is_some_and(|end| reference.byte >= end || reference.byte < at.byte)
                    {
                        continue;
                    }
                    let mut certain = segment.certain && !sources.clipped;
                    let mut position = (segment.line, at.byte);
                    if let Some(owner) = at.owner
                        && !scope_chain(facts, reference.scope).any(|s| s == owner)
                    {
                        if let Some(activation) = at.activation {
                            if reference.scope.is_none() && reference.byte < activation.1 {
                                continue;
                            }
                            position = activation;
                        } else if sources.delegated.iter().any(|&(caller, byte, callee)| {
                            caller == owner && byte > at.byte && reference.scope == Some(callee)
                        }) {
                            certain = false;
                        } else {
                            let setup = facts.symbols[owner as usize].name.as_str();
                            let bats = crate::domain::role::is_test_path(
                                FileType::Bash,
                                &self.input.files[file as usize].path,
                            );
                            if reference.scope.is_none()
                                || !(bats && setup == "setup"
                                    || matches!(setup, "set_up" | "set_up_before_script"))
                            {
                                continue;
                            }
                            position = (0, 0);
                            certain &= bats && setup == "setup";
                        }
                    } else if reference.byte != facts::NO_BYTE
                        && at.owner == reference.scope
                        && position > (reference.line, reference.byte)
                    {
                        continue;
                    }
                    let Some(other) = self.facts(target) else {
                        continue;
                    };
                    let symbol = &other.symbols[local];
                    if symbol.parent.is_some() {
                        continue;
                    }
                    let declaration = site(other, SourceIdentityKind::BashDefinitionSite, local);
                    let point = (symbol.line, declaration.byte);
                    if declaration.end.is_some() || point < segment.start || point >= segment.end {
                        continue;
                    }
                    candidates.push((
                        (position.0, position.1, segment.order, point.0, point.1),
                        id,
                        certain && !declaration.conditional,
                    ));
                }
            }
        }
        if candidates.len() > 1
            && let Some(scope) = reference.scope
        {
            let (first, last) = imports
                .bash
                .as_deref()
                .and_then(|sources| self.entry_window(file, facts, scope, sources))
                .unwrap_or(((reference.line, reference.byte), (u32::MAX, u32::MAX)));
            candidates.retain(|&mut ((line, byte, ..), _, _)| (line, byte) <= last);
            if candidates
                .iter()
                .any(|&((line, byte, ..), _, _)| (line, byte) <= first)
            {
                for ((line, byte, ..), _, certain) in &mut candidates {
                    if (*line, *byte) > first {
                        *certain = false;
                    }
                }
            }
        }
        candidates.sort_unstable_by_key(|&(key, _, _)| std::cmp::Reverse(key));
        let mut targets = Targets::new();
        for (_, target, certain) in candidates {
            if certain && targets.is_empty() {
                return exact(target);
            }
            if !targets.iter().any(|&(id, _)| id == target) {
                targets.push((target, Confidence::Inferred));
            }
            if certain {
                break;
            }
        }
        if targets.is_empty() {
            Outcome::Unresolved
        } else {
            Outcome::Targets(targets, Confidence::Inferred)
        }
    }

    /// File a `source` path names, and whether the path proves it.
    fn sourced_file(&self, file: u32, spec: &str) -> Option<(u32, bool)> {
        let shell = |&target: &u32| self.file_type(target) == Some(FileType::Bash);
        if let Some(tail) = spec.strip_prefix(facts::COMPUTED_SOURCE) {
            return self
                .include_by_suffix(false, tail)
                .filter(shell)
                .map(|target| (target, false));
        }
        let path = &self.input.files[file as usize].path;
        let spec = if let Some(tail) = spec.strip_prefix("$BATS_TEST_DIRNAME/") {
            if !path.ends_with(".bats") {
                return self
                    .include_by_suffix(false, tail)
                    .filter(shell)
                    .map(|id| (id, false));
            }
            tail
        } else {
            spec
        };
        if spec.starts_with(['/', '~']) {
            return None;
        }
        let lookup = |dir: &str| {
            let mut relative = std::path::PathBuf::from(dir);
            for part in spec.split('/') {
                match part {
                    "" | "." => {}
                    ".." if !relative.pop() => return None,
                    ".." => {}
                    name => relative.push(name),
                }
            }
            self.path_index
                .get(relative.to_str()?)
                .copied()
                .filter(shell)
        };
        let dir = modules::parent_dir(path);
        if let Some(id) = lookup(dir) {
            return Some((id, true));
        }
        if dir.is_empty() {
            return None;
        }
        lookup("").map(|id| (id, false))
    }

    /// A function named as an argument of `command` is called when that command runs its
    /// argument: Bats `run`, or a function of the sources that executes it.
    pub(super) fn bash_argument(
        &self,
        file: u32,
        imports: &Imports,
        reference: &Ref,
        command: &str,
    ) -> Outcome {
        let mut lookup = reference.clone();
        lookup.qualifier = None;
        lookup.arity = NO_ARITY;
        // A space separates the wrapper name from a verified dispatch role.
        // A user definition always wins, with its original argument positions.
        let (wrapper, role) = command.split_once(' ').unwrap_or((command, ""));
        lookup.name = wrapper.into();
        let runs = match self.resolve_plain(file, imports, &lookup, false, false) {
            Outcome::Targets(targets, _)
                if usize::from(reference.arity) < facts::BASH_WRAPPED_POSITIONS =>
            {
                let flag = facts::bash_wrapper_flag(usize::from(reference.arity));
                targets.iter().any(|&(target, _)| {
                    let flags = self.symbols[target as usize].flags;
                    if flags & flag != 0 {
                        return true;
                    }
                    if reference.arity != 0
                        || flags & facts::FLAG_BASH_RUN_FORWARD == 0
                        || !crate::domain::role::is_test_path(
                            FileType::Bash,
                            &self.input.files[file as usize].path,
                        )
                    {
                        return false;
                    }
                    lookup.name = "run".into();
                    matches!(
                        self.resolve_plain(file, imports, &lookup, false, false),
                        Outcome::Unresolved
                    )
                })
            }
            Outcome::Unresolved if (wrapper, role) == ("eval", "program") => true,
            Outcome::Unresolved
                if !role.is_empty()
                    && crate::domain::role::is_test_path(
                        FileType::Bash,
                        &self.input.files[file as usize].path,
                    ) =>
            {
                match (wrapper, role) {
                    ("run", "command") | ("bats_pipe", "stage") => true,
                    ("run", "bats_pipe") => {
                        lookup.name = "bats_pipe".into();
                        matches!(
                            self.resolve_plain(file, imports, &lookup, false, false),
                            Outcome::Unresolved
                        )
                    }
                    _ => false,
                }
            }
            _ => false,
        };
        if !runs {
            return Outcome::External;
        }
        lookup.name = reference.name;
        match self.resolve_plain(file, imports, &lookup, false, false) {
            Outcome::Targets(targets, _) => Outcome::Targets(
                targets
                    .into_iter()
                    .map(|(target, _)| (target, Confidence::Inferred))
                    .collect(),
                Confidence::Inferred,
            ),
            _ => Outcome::External,
        }
    }
}
