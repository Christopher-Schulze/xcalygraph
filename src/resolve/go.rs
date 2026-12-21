//! Go imports and structural interface implementations.

use super::Ids;
use super::*;

/// Read a simple result in the declaration's package. A grouped name, an anonymous
/// type or a generic expression must not be interpreted as a concrete declaration.
fn result_name<'a>(signature: &'a str, name: &str, slot: usize) -> Option<&'a str> {
    let mut rest = signature.strip_prefix("func ")?.trim_start();
    if rest.starts_with('(') {
        let end = chains::closing(rest.as_bytes(), 0, b'(', b')')?;
        rest = rest[end + 1..].trim_start();
    }
    rest = rest.strip_prefix(name)?.trim_start();
    if !rest.starts_with('(') {
        return None;
    }
    let end = chains::closing(rest.as_bytes(), 0, b'(', b')')?;
    let result = rest[end + 1..].trim();
    let result = if let Some(list) = result.strip_prefix('(') {
        let list = list.strip_suffix(')')?;
        if list.contains(['(', ')', '[', ']', '{', '}', '/']) {
            return None;
        }
        let mut selected = None;
        let mut named = None;
        for (index, item) in list.trim_end_matches(',').split(',').enumerate() {
            let item = item.trim();
            let parts = item.split_once(char::is_whitespace);
            if named
                .replace(parts.is_some())
                .is_some_and(|was| was != parts.is_some())
            {
                return None;
            }
            if index == slot {
                selected = Some(parts.map_or(item, |(_, ty)| ty.trim()));
            }
        }
        selected?
    } else {
        (slot == 0).then_some(result)?
    };
    let mut result = result.trim();
    loop {
        let before = result;
        result = result.strip_prefix('*').unwrap_or(result);
        result = result.strip_prefix("[]").unwrap_or(result);
        if result == before {
            break;
        }
    }
    result.split('.').all(is_identifier).then_some(result)
}

impl<'a> Index<'a> {
    pub(super) fn go_result_type(&self, callee: u32, slot: usize) -> Option<(Ids, Confidence)> {
        let symbol = self.symbols.get(callee as usize)?;
        let name = result_name(&symbol.signature, &symbol.name, slot)?;
        let scope = Some(callee - self.base[symbol.file as usize]);
        let (types, confidence) = self.resolve_type(symbol.file, None, scope, name)?;
        let confidence = match types.as_slice() {
            [id] if self.symbols[*id as usize].kind == SymKind::Struct => confidence,
            _ => Confidence::Inferred,
        };
        Some((types, confidence))
    }

    /// The package variable's own declaration is visible across files. The other
    /// file's body and local bindings are not part of the resolution surface.
    pub(super) fn go_package_value(&self, file: u32, name: &str) -> Option<Ids> {
        let variables = self.module_symbol(
            self.module_of(file),
            name,
            Some(|kind| kind == SymKind::Var),
        );
        let &[variable] = variables.as_slice() else {
            return None;
        };
        let symbol = &self.symbols[variable as usize];
        let value = symbol
            .signature
            .strip_prefix("var ")?
            .strip_prefix(name)?
            .trim_start()
            .strip_prefix('=')?
            .trim_start();
        let scope = Some(variable - self.base[symbol.file as usize]);
        if let Some(name) = value.strip_prefix('&')
            && name.split('.').all(is_identifier)
        {
            return self
                .resolve_type(symbol.file, None, scope, name)
                .map(|(ids, _)| ids);
        }
        if let Some((call, _)) = value.split_once('(')
            && call.split('.').all(is_identifier)
            && value.ends_with(')')
        {
            let imports = self.file_imports.get(symbol.file as usize)?;
            let reference = receiver_call(call, scope, symbol.line, facts::NO_BYTE);
            let _guard = DepthGuard::enter()?;
            let Outcome::Targets(targets, Confidence::Exact) =
                self.resolve_ref(symbol.file, imports, &reference)
            else {
                return None;
            };
            let &[(callee, Confidence::Exact)] = targets.as_slice() else {
                return None;
            };
            return self.go_result_type(callee, 0).map(|(ids, _)| ids);
        }
        // A package-level composite literal (`var Settings = []Info{}` or a map literal)
        // names the type its elements or values have.
        let head = value.split('{').next()?.trim();
        let name = crate::extract::engine::type_name(head);
        if name.is_empty() {
            return None;
        }
        self.resolve_type(symbol.file, None, scope, &name)
            .map(|(ids, _)| ids)
    }

    /// Indexing a named slice selects its element, even if the slice has its own method.
    pub(super) fn go_slice_element(&self, types: &[u32]) -> Option<Receiver> {
        let &[id] = types else { return None };
        let symbol = &self.symbols[id as usize];
        if symbol.kind != SymKind::Alias {
            return None;
        }
        let element = symbol
            .signature
            .strip_prefix("type ")?
            .strip_prefix(symbol.name.as_str())?
            .trim_start()
            .trim_start_matches('=')
            .trim_start()
            .strip_prefix("[]")?;
        let element = element.strip_prefix('*').unwrap_or(element);
        let scope = Some(id - self.base[symbol.file as usize]);
        Some(
            if element.split('.').all(is_identifier)
                && let Some((types, confidence)) =
                    self.resolve_type(symbol.file, None, scope, element)
            {
                Receiver::Known(types, confidence)
            } else {
                Receiver::External
            },
        )
    }
    /// Members promoted from embedded types at the shallowest embedding depth where
    /// the name is decided. A field at that depth shadows deeper methods; methods of
    /// several embedded types at the same depth are ambiguous and resolve to nothing.
    /// The caller has already found no direct member and no field on the type itself.
    pub(super) fn go_promoted_ids(&self, type_symbol: u32, name: &str) -> Ids {
        let mut visited: HashSet<u32> = HashSet::default();
        visited.insert(type_symbol);
        let mut level: Ids = self
            .supertypes
            .get(&type_symbol)
            .into_iter()
            .flatten()
            .copied()
            .filter(|&owner| visited.insert(owner))
            .collect();
        while !level.is_empty() {
            let mut field = false;
            let mut owners = 0u32;
            let mut found = Ids::new();
            for &owner in &level {
                if self.field_names.contains(&(owner, name)) {
                    field = true;
                }
                let methods = self.members_direct(owner, name);
                if !methods.is_empty() {
                    owners += 1;
                    found.extend(methods);
                }
            }
            if field || owners > 1 {
                return Ids::new();
            }
            if owners == 1 {
                return found;
            }
            let mut next = Ids::new();
            for &owner in &level {
                if let Some(supertypes) = self.supertypes.get(&owner) {
                    for &supertype in supertypes {
                        if visited.insert(supertype) {
                            next.push(supertype);
                        }
                    }
                }
            }
            level = next;
        }
        Ids::new()
    }

    /// Whether a Go type provides an interface method directly or by promotion.
    /// A direct method shadows promoted ones, and a declared field shadows both.
    fn go_provides(
        &self,
        type_symbol: u32,
        direct: &HashMap<&str, usize>,
        name: &str,
        params: usize,
    ) -> bool {
        if let Some(&count) = direct.get(name) {
            return count == params;
        }
        if self.field_names.contains(&(type_symbol, name)) {
            return false;
        }
        let promoted = self.go_promoted_ids(type_symbol, name);
        promoted
            .into_iter()
            .any(|method| param_count_method(&self.symbols[method as usize].signature) == params)
    }

    pub(super) fn go_imports(&self, file: u32, facts: &Facts, imports: &mut Imports) {
        for import in &facts.imports {
            let target = self.modules.get(&import.spec);
            let local = import.alias.unwrap_or_else(|| match target {
                Some(module) => self.go_package_name(module).into(),
                None => import
                    .spec
                    .rsplit('/')
                    .next()
                    .unwrap_or(&import.spec)
                    .into(),
            });
            if local == "_" {
                continue;
            }
            match target {
                Some(module) => {
                    if local == "." {
                        imports.globs.push(module);
                    } else {
                        imports
                            .names
                            .insert(local.to_string(), Target::Module(module));
                    }
                    imports.modules.push(module);
                }
                None => {
                    let external = self.go_external(&import.spec);
                    imports
                        .names
                        .insert(local.to_string(), Target::External(external.clone()));
                    if let Some(external) = external.strip_prefix("ext:") {
                        imports.externals.push(external.to_owned());
                    }
                }
            }
        }
        let _ = file;
    }

    pub(super) fn go_structural_implementations(&self) -> Vec<(u32, u32, Confidence, u32)> {
        let mut interfaces: Vec<(u32, Vec<(&str, usize)>)> = Vec::new();
        let mut concrete: Ids = Ids::new();
        for (id, symbol) in self.symbols.iter().enumerate() {
            if self.file_type(symbol.file) != Some(FileType::Go) {
                continue;
            }
            match symbol.kind {
                SymKind::Iface => {
                    let methods: Vec<(&str, usize)> = self
                        .symbols
                        .iter()
                        .filter(|child| child.parent == id as u32 && child.kind == SymKind::Method)
                        .map(|child| (child.name.as_str(), param_count(&child.signature)))
                        .collect();
                    if !methods.is_empty() {
                        interfaces.push((id as u32, methods));
                    }
                }
                SymKind::Struct | SymKind::Alias => concrete.push(id as u32),
                _ => {}
            }
        }
        // Method names with parameter counts per (scope, owner), computed once.
        let mut by_owner: HashMap<(u32, &str), HashMap<&str, usize>> = HashMap::default();
        for (&(scope, owner, name), methods) in &self.methods {
            for &method in methods {
                let params = param_count_method(&self.symbols[method as usize].signature);
                by_owner
                    .entry((scope, owner))
                    .or_default()
                    .insert(name, params);
            }
        }
        let empty = HashMap::default();
        let method_sets: Vec<&HashMap<&str, usize>> = concrete
            .iter()
            .map(|&type_symbol| {
                let symbol = &self.symbols[type_symbol as usize];
                let scope = self.scope_ids[self.module_of(symbol.file) as usize];
                by_owner
                    .get(&(scope, symbol.name.as_str()))
                    .unwrap_or(&empty)
            })
            .collect();
        let mut module_imports: HashSet<(u32, u32)> = HashSet::default();
        for (file, imports) in self.file_imports.iter().enumerate() {
            let source = self.modules.file_module[file];
            for &target in &imports.modules {
                module_imports.insert((source, target));
            }
        }
        let mut pairs = Vec::new();
        for (position, &type_symbol) in concrete.iter().enumerate() {
            let set = method_sets[position];
            let type_module = self.module_of(self.symbols[type_symbol as usize].file);
            for (interface, methods) in &interfaces {
                let interface_symbol = &self.symbols[*interface as usize];
                let interface_module = self.module_of(interface_symbol.file);
                // A test type implements only test interfaces; an unexported interface of another
                // package can only receive types its package imports.
                if self.is_test(type_symbol) && !self.is_test(*interface) {
                    continue;
                }
                if !interface_symbol.exported
                    && interface_module != type_module
                    && !module_imports.contains(&(interface_module, type_module))
                {
                    continue;
                }
                if methods
                    .iter()
                    .all(|(name, params)| self.go_provides(type_symbol, set, name, *params))
                {
                    let line = self.symbols[type_symbol as usize].line;
                    pairs.push((type_symbol, *interface, Confidence::Inferred, line));
                }
            }
        }
        pairs
    }

    /// `//go:embed` edges of one file: each pattern of an embedding variable resolves
    /// against the indexed tree, following `resolveEmbed` of cmd/go (see `path_match`).
    /// Files outside the index cannot be pointed to; matches across a nested `go.mod`
    /// are not excluded because Go itself rejects such packages. One edge per
    /// (variable, file), exact: the indexed file set is fully known.
    pub(super) fn go_embed_edges(&self, file: u32) -> Vec<Edge> {
        let Some(facts) = &self.input.facts[file as usize] else {
            return Vec::new();
        };
        if facts.go_embeds.is_empty() {
            return Vec::new();
        }
        let path = &self.input.files[file as usize].path;
        let base_dir = path.rsplit_once('/').map_or("", |(dir, _)| dir);
        let symbol_base = self.base[file as usize];
        let file_node_base = self.symbols.len() as u32;
        let mut edges = Vec::new();
        // Embeds of one variable, deduplicated across its directives and patterns.
        let mut current_symbol = u32::MAX;
        let mut seen: HashSet<u32> = HashSet::default();
        for embed in &facts.go_embeds {
            if embed.symbol != current_symbol {
                current_symbol = embed.symbol;
                seen.clear();
            }
            let (all, glob) = embed
                .pattern
                .strip_prefix(b"all:")
                .map_or((false, &embed.pattern[..]), |rest| (true, rest));
            let Some(glob) = valid_embed_pattern(glob) else {
                continue;
            };
            let glob_elements = glob.bytes().filter(|&byte| byte == b'/').count() + 1;
            for (target, record) in self.input.files.iter().enumerate() {
                let target = target as u32;
                let Some(rel) = relative_embed_path(base_dir, &record.path) else {
                    continue;
                };
                let rel_elements = rel.bytes().filter(|&byte| byte == b'/').count() + 1;
                if rel_elements < glob_elements {
                    continue;
                }
                let candidate = if rel_elements == glob_elements {
                    rel
                } else {
                    // The match point of a directory pattern is the prefix of exactly as
                    // many elements as the pattern carries; anything below it walks the tree.
                    let mut slash_seen = 0;
                    let end = rel
                        .bytes()
                        .position(|byte| {
                            slash_seen += usize::from(byte == b'/');
                            slash_seen == glob_elements
                        })
                        .unwrap_or(rel.len());
                    &rel[..end]
                };
                if path_match(glob, candidate) != Some(true) {
                    continue;
                }
                if rel_elements > glob_elements {
                    // Inside an embedded tree version control directories always stay
                    // out, and elements starting with `.` or `_` stay out unless the
                    // pattern carries the `all:` prefix. The match itself is never
                    // excluded this way: a glob-matched `_partial` embeds its tree.
                    let rest = &rel[candidate.len() + 1..];
                    let excluded = rest.split('/').any(|element| {
                        is_bad_embed_name(element) || (!all && element.starts_with(['.', '_']))
                    });
                    if excluded {
                        continue;
                    }
                }
                if seen.insert(target) {
                    edges.push(Edge {
                        source: symbol_base + embed.symbol,
                        target: file_node_base + target,
                        kind: EdgeKind::Embeds,
                        confidence: Confidence::Exact,
                        line: embed.line,
                        byte: crate::domain::facts::NO_BYTE,
                        owner: 0,
                    });
                }
            }
        }
        edges
    }

    // ---------------------------------------------------------------- graph
}

/// The path of a file relative to the embedding file's package directory.
fn relative_embed_path<'p>(base_dir: &str, path: &'p str) -> Option<&'p str> {
    if base_dir.is_empty() {
        return (!path.starts_with('/')).then_some(path);
    }
    path.strip_prefix(base_dir)
        .and_then(|rest| rest.strip_prefix('/'))
        .filter(|rest| !rest.is_empty())
}

/// Version control directories never enter a module (`isBadEmbedName` of cmd/go);
/// the Windows-reserved and control-character names of `module.CheckFilePath` cannot
/// sit in a compiling checkout, so they are not repeated here.
fn is_bad_embed_name(name: &str) -> bool {
    matches!(name, "" | ".bzr" | ".hg" | ".git" | ".svn")
}

/// `validEmbedPattern` of cmd/go: valid UTF-8, not `.`, no empty, `.` or `..` elements
/// (`fs.ValidPath`), and the glob syntax itself must parse.
fn valid_embed_pattern(pattern: &[u8]) -> Option<&str> {
    let pattern = std::str::from_utf8(pattern).ok()?;
    if pattern == "." || pattern.is_empty() {
        return None;
    }
    if pattern
        .split('/')
        .any(|element| matches!(element, "" | "." | ".."))
    {
        return None;
    }
    // `path.Match(glob, "")` errors on malformed syntax even with nothing to match.
    path_match(pattern, "").is_some().then_some(pattern)
}

/// `path.Match` of Go (`src/path/match.go`), ported faithfully: `*`, `?` and `[...]`
/// never match across `/`, a class negates with `^` (unlike globset's `!`, which is
/// why globset is not used here), `-` and `]` never start a class range, literals
/// compare byte-wise. Returns `None` for a malformed pattern (`ErrBadPattern`).
fn path_match(pattern: &str, name: &str) -> Option<bool> {
    let mut pattern = pattern;
    let mut name = name.as_bytes();
    'outer: while !pattern.is_empty() {
        let (star, chunk, rest) = scan_chunk(pattern);
        pattern = rest;
        if star && chunk.is_empty() {
            // A trailing star matches the rest unless it holds a slash.
            return Some(!name.contains(&b'/'));
        }
        if let Some(matched) = match_chunk(chunk.as_bytes(), name)?
            && (matched.is_empty() || !pattern.is_empty())
        {
            name = matched;
            continue;
        }
        if star {
            // Retry the chunk after each skipped rune, never across a slash. Go skips
            // byte-wise, but a match off a rune boundary can never succeed, so rune
            // skips are equivalent.
            let mut skip = 0;
            while skip < name.len() && name[skip] != b'/' {
                skip += rune_len(&name[skip..]);
                if skip > name.len() {
                    break;
                }
                if let Some(matched) = match_chunk(chunk.as_bytes(), &name[skip..])? {
                    if pattern.is_empty() && !matched.is_empty() {
                        continue;
                    }
                    name = matched;
                    continue 'outer;
                }
            }
        }
        // No match: the rest of the pattern must still parse (`ErrBadPattern` wins).
        let mut check = pattern;
        while !check.is_empty() {
            let (_, chunk, rest) = scan_chunk(check);
            check = rest;
            match_chunk(chunk.as_bytes(), b"")?;
        }
        return Some(false);
    }
    Some(name.is_empty())
}

/// `scanChunk` of Go: the next star-free segment, whether stars preceded it, and
/// the remaining pattern. Stars inside a class do not split.
fn scan_chunk(pattern: &str) -> (bool, &str, &str) {
    let mut rest = pattern;
    let mut star = false;
    while let Some(tail) = rest.strip_prefix('*') {
        rest = tail;
        star = true;
    }
    let bytes = rest.as_bytes();
    let mut inrange = false;
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'\\' => {
                if index + 1 < bytes.len() {
                    index += 1;
                }
            }
            b'[' => inrange = true,
            b']' => inrange = false,
            b'*' if !inrange => return (star, &rest[..index], &rest[index..]),
            _ => {}
        }
        index += 1;
    }
    (star, rest, "")
}

/// `matchChunk` of Go: the chunk against the start of `name`; `Ok(Some(rest))` on a
/// match, `Ok(None)` on a clean mismatch, `Err` on a malformed chunk.
fn match_chunk<'n>(mut chunk: &[u8], mut name: &'n [u8]) -> Option<Option<&'n [u8]>> {
    let mut failed = false;
    while !chunk.is_empty() {
        failed = failed || name.is_empty();
        match chunk[0] {
            b'[' => {
                let mut rune = 0u32;
                if !failed {
                    rune = decode_rune(name);
                    name = &name[rune_len(name)..];
                }
                chunk = &chunk[1..];
                let mut negated = false;
                if chunk.first() == Some(&b'^') {
                    negated = true;
                    chunk = &chunk[1..];
                }
                let mut matched = false;
                let mut ranges = 0;
                loop {
                    if chunk.first() == Some(&b']') && ranges > 0 {
                        chunk = &chunk[1..];
                        break;
                    }
                    let (lo, rest) = get_esc(chunk)?;
                    chunk = rest;
                    let mut hi = lo;
                    if chunk.first() == Some(&b'-') {
                        let (upper, rest) = get_esc(&chunk[1..])?;
                        hi = upper;
                        chunk = rest;
                    }
                    matched = matched || (lo <= rune && rune <= hi);
                    ranges += 1;
                }
                failed = failed || matched == negated;
            }
            b'?' => {
                if !failed {
                    failed = name[0] == b'/';
                    name = &name[rune_len(name)..];
                }
                chunk = &chunk[1..];
            }
            b'\\' => {
                chunk = &chunk[1..];
                if chunk.is_empty() {
                    return None;
                }
                if !failed {
                    failed = chunk[0] != name[0];
                    name = &name[1..];
                }
                chunk = &chunk[1..];
            }
            _ => {
                if !failed {
                    failed = chunk[0] != name[0];
                    name = &name[1..];
                }
                chunk = &chunk[1..];
            }
        }
    }
    if failed {
        return Some(None);
    }
    Some(Some(name))
}

/// `getEsc` of Go: one possibly escaped rune of a class; `-` and `]` are malformed
/// here, so `[a-]` and `[-a]` never parse.
fn get_esc(chunk: &[u8]) -> Option<(u32, &[u8])> {
    if chunk.is_empty() || chunk[0] == b'-' || chunk[0] == b']' {
        return None;
    }
    let mut chunk = chunk;
    if chunk[0] == b'\\' {
        chunk = &chunk[1..];
        if chunk.is_empty() {
            return None;
        }
    }
    let rune = decode_rune(chunk);
    let rest = &chunk[rune_len(chunk)..];
    if rest.is_empty() {
        return None;
    }
    Some((rune, rest))
}

/// Length of the first rune of a valid UTF-8 slice; the inputs are valid UTF-8.
fn rune_len(bytes: &[u8]) -> usize {
    match bytes[0] {
        0x00..=0x7f => 1,
        0xc2..=0xdf => 2,
        0xe0..=0xef => 3,
        0xf0..=0xf4 => 4,
        // Valid UTF-8 never starts a rune here; mirroring DecodeRuneInString's width 1.
        _ => 1,
    }
}

/// The first rune of a valid UTF-8 slice as a scalar value.
fn decode_rune(bytes: &[u8]) -> u32 {
    let len = rune_len(bytes).min(bytes.len());
    let mask = match len {
        1 => 0x7f,
        2 => 0x1f,
        3 => 0x0f,
        _ => 0x07,
    };
    let mut rune = u32::from(bytes[0]) & mask;
    for &byte in &bytes[1..len] {
        rune = (rune << 6) | u32::from(byte & 0x3f);
    }
    rune
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `match_test.go` of Go: the class, escape, star and rune cases that pin
    /// `path.Match` semantics, including the malformed patterns.
    #[test]
    fn path_match_go_cases() {
        let cases: &[(&str, &str, Option<bool>)] = &[
            ("abc", "abc", Some(true)),
            ("*", "abc", Some(true)),
            ("*c", "abc", Some(true)),
            ("a*", "a", Some(true)),
            ("a*", "abc", Some(true)),
            ("a*", "ab/c", Some(false)),
            ("a*/b", "abc/b", Some(true)),
            ("a*/b", "a/c/b", Some(false)),
            ("a*b*c*d*e*/f", "axbxcxdxe/f", Some(true)),
            ("a*b*c*d*e*/f", "axbxcxdxexxx/f", Some(true)),
            ("a*b*c*d*e*/f", "axbxcxdxe/xxx/f", Some(false)),
            ("a*b*c*d*e*/f", "axbxcxdxexxx/fff", Some(false)),
            ("a*b?c*x", "abxbbxdbxebxczzx", Some(true)),
            ("a*b?c*x", "abxbbxdbxebxczzy", Some(false)),
            ("ab[c]", "abc", Some(true)),
            ("ab[b-d]", "abc", Some(true)),
            ("ab[e-g]", "abc", Some(false)),
            ("ab[^c]", "abc", Some(false)),
            ("ab[^b-d]", "abc", Some(false)),
            ("ab[^e-g]", "abc", Some(true)),
            ("a\\*b", "a*b", Some(true)),
            ("a\\*b", "ab", Some(false)),
            ("a?b", "a\u{263a}b", Some(true)),
            ("a[^a]b", "a\u{263a}b", Some(true)),
            ("a???b", "a\u{263a}b", Some(false)),
            ("a[^a][^a][^a]b", "a\u{263a}b", Some(false)),
            ("[a-\u{3b6}]*", "\u{3b1}", Some(true)),
            ("*[a-\u{3b6}]", "A", Some(false)),
            ("a?b", "a/b", Some(false)),
            ("a*b", "a/b", Some(false)),
            ("[\\]a]", "]", Some(true)),
            ("[\\-]", "-", Some(true)),
            ("[x\\-]", "x", Some(true)),
            ("[x\\-]", "-", Some(true)),
            ("[x\\-]", "z", Some(false)),
            ("[\\-x]", "x", Some(true)),
            ("[\\-x]", "-", Some(true)),
            ("[\\-x]", "a", Some(false)),
            ("[]a]", "]", None),
            ("[-]", "-", None),
            ("[x-]", "x", None),
            ("[x-]", "-", None),
            ("[x-]", "z", None),
            ("[-x]", "x", None),
            ("[-x]", "-", None),
            // Class ranges crossing the uppercase/lowercase bit boundary pin the
            // rune decode masks: a wrong first-byte mask inverts or shifts these.
            ("[?-z]", "A", Some(true)),
            ("[?-z]", "!", Some(false)),
            ("[Z-z]", "a", Some(true)),
            ("templates/*", "templates/x", Some(true)),
            ("templates/*", "templates/x/y", Some(false)),
        ];
        for &(pattern, name, want) in cases {
            assert_eq!(
                path_match(pattern, name),
                want,
                "path_match({pattern:?}, {name:?})"
            );
        }
    }

    #[test]
    fn valid_embed_pattern_cases() {
        assert_eq!(valid_embed_pattern(b"schema.sql"), Some("schema.sql"));
        assert_eq!(valid_embed_pattern(b"templates/*"), Some("templates/*"));
        assert_eq!(valid_embed_pattern(b"all:x"), Some("all:x"));
        assert_eq!(valid_embed_pattern(b"."), None);
        assert_eq!(valid_embed_pattern(b""), None);
        assert_eq!(valid_embed_pattern(b"a/../b"), None);
        assert_eq!(valid_embed_pattern(b"a//b"), None);
        assert_eq!(valid_embed_pattern(b"/a"), None);
        assert_eq!(valid_embed_pattern(b"a/"), None);
        assert_eq!(valid_embed_pattern(b"x[x-]"), None);
        assert_eq!(valid_embed_pattern(b"[a-]"), None);
        assert_eq!(valid_embed_pattern(b"x\\"), None);
        assert_eq!(
            valid_embed_pattern("ü\u{2328}/*".as_bytes()),
            Some("ü\u{2328}/*")
        );
        assert_eq!(valid_embed_pattern(&[0xff, 0xfe]), None);
    }

    #[test]
    fn relative_embed_path_cases() {
        assert_eq!(relative_embed_path("", "a/b.txt"), Some("a/b.txt"));
        assert_eq!(relative_embed_path("pkg", "pkg/a.txt"), Some("a.txt"));
        assert_eq!(
            relative_embed_path("pkg", "pkg/sub/a.txt"),
            Some("sub/a.txt")
        );
        assert_eq!(relative_embed_path("pkg", "other/a.txt"), None);
        assert_eq!(relative_embed_path("pkg", "pkg"), None);
        assert_eq!(relative_embed_path("pkg", "pkgx/a.txt"), None);
    }
}
