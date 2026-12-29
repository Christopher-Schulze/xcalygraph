//! TypeScript declaration pairing, augmentation and interface-group linking over the resolver's
//! symbol tables.

use super::*;

impl<'a> Index<'a> {
    #[cfg(feature = "lang-typescript")]
    pub(super) fn pair_typescript_declarations(&self) -> HashMap<u32, u32> {
        let mut pairs = HashMap::default();
        for (file, record) in self.input.files.iter().enumerate() {
            if record.file_type != Some(FileType::TypeScript) || !record.path.ends_with(".d.ts") {
                continue;
            }
            let Some(facts) = self.facts(file as u32) else {
                continue;
            };
            let module = self.module_of(file as u32);
            for (local, symbol) in facts.symbols.iter().enumerate() {
                if symbol.kind() != SymKind::Fn
                    || symbol.parent.is_some()
                    || !symbol.owner.is_empty()
                    || !symbol.exported
                    || symbol.flags & FLAG_DECLARATION == 0
                {
                    continue;
                }
                let Ok(local) = u32::try_from(local) else {
                    continue;
                };
                let Some(id) = self.base[file].checked_add(local) else {
                    continue;
                };
                let Some(identity) = self.source_identity_of_symbol(id) else {
                    continue;
                };
                if !identity.starts_with(crate::domain::facts::TYPESCRIPT_CALLABLE_IDENTITY_PREFIX)
                {
                    continue;
                }
                let candidates = self.module_symbol(module, &symbol.name, None);
                let declarations: Ids = candidates
                    .iter()
                    .copied()
                    .filter(|&candidate| {
                        let other = &self.symbols[candidate as usize];
                        other.kind == SymKind::Fn
                            && other.parent == NONE
                            && other.exported
                            && other.flags & FLAG_DECLARATION != 0
                            && self.is_typescript_declaration_file(other.file)
                            && self.source_identity_of_symbol(candidate) == Some(identity)
                    })
                    .collect();
                if !matches!(declarations.as_slice(), [only] if *only == id) {
                    continue;
                }
                let definitions: Ids = candidates
                    .into_iter()
                    .filter(|&candidate| {
                        let other = &self.symbols[candidate as usize];
                        let path = &self.input.files[other.file as usize].path;
                        other.kind == SymKind::Fn
                            && other.parent == NONE
                            && other.exported
                            && other.flags & FLAG_DECLARATION == 0
                            && (path.ends_with(".ts") || path.ends_with(".tsx"))
                            && self.source_identity_of_symbol(candidate) == Some(identity)
                    })
                    .collect();
                if let [definition] = definitions.as_slice() {
                    pairs.insert(id, *definition);
                }
            }
        }
        pairs
    }

    /// Link only complete, uniquely targeted relative module augmentations.
    #[cfg(feature = "lang-typescript")]
    pub(super) fn link_typescript_augmentations(&mut self) -> Option<bool> {
        let mut groups: HashMap<u32, Vec<u32>> = HashMap::default();
        for (file, record) in self.input.files.iter().enumerate() {
            match record.file_type {
                Some(FileType::Vue | FileType::Svelte | FileType::Astro) => return None,
                Some(FileType::TypeScript) => {}
                _ => continue,
            }
            let facts = self.facts(file as u32)?;
            match facts.source_identity(SourceIdentityKind::TypeScriptScope, 0)? {
                "clear" => continue,
                "augmentations" => {}
                _ => return None,
            }
            for identity in facts
                .source_identities
                .as_deref()?
                .iter()
                .filter(|identity| identity.kind == SourceIdentityKind::TypeScriptAugmentation)
            {
                let augmentation = facts.symbols.get(identity.index as usize)?;
                let directory = modules::parent_dir(&record.path);
                let mut depth = directory.split('/').filter(|part| !part.is_empty()).count();
                for part in identity.identity.split('/') {
                    match part {
                        "" | "." => {}
                        ".." => depth = depth.checked_sub(1)?,
                        _ => depth += 1,
                    }
                }
                let module = self.js_module(file as u32, &identity.identity)?;
                let mut candidates = Vec::new();
                for &other in self.modules.files_of(module) {
                    let other_surface = self.surface(other)?;
                    for (local, symbol) in other_surface.symbols.iter().enumerate() {
                        if symbol.parent.is_none()
                            && crate::extract::lang::typescript::declaration_name_may_match(
                                &symbol.name,
                                &augmentation.name,
                            )
                        {
                            candidates.push(self.base[other as usize] + u32::try_from(local).ok()?);
                        }
                    }
                }
                let [target] = candidates.as_slice() else {
                    return None;
                };
                let original = self.symbols.get(*target as usize)?;
                if original.file == file as u32
                    || original.kind != SymKind::Iface
                    || original.parent != NONE
                    || !original.exported
                    || self.file_type(original.file) != Some(FileType::TypeScript)
                    || original.flags & facts::FLAG_TYPESCRIPT_AUGMENTATION != 0
                    || self.interface_canonical.contains_key(target)
                {
                    return None;
                }
                let expected = format!(
                    "interface_declaration:9:interface:{}:{}",
                    augmentation.name.len(),
                    augmentation.name
                );
                if facts.source_identity(SourceIdentityKind::InterfaceHeader, identity.index)
                    != Some(expected.as_str())
                {
                    return None;
                }
                groups
                    .entry(*target)
                    .or_default()
                    .push(self.base[file] + identity.index);
            }
        }
        for (&target, parts) in &groups {
            let original = &self.symbols[target as usize];
            let local = target.checked_sub(self.base[original.file as usize])?;
            let original_surface = self.surface(original.file)?;
            let expected = format!(
                "interface_declaration:9:interface:{}:{}",
                original.name.len(),
                original.name
            );
            if original_surface.source_identity(SourceIdentityKind::InterfaceHeader, local)
                != Some(expected.as_str())
            {
                return None;
            }
            let original_members =
                original_surface.source_identity(SourceIdentityKind::InterfaceMembers, local)?;
            let mut members = Vec::new();
            for &part in parts {
                let symbol = &self.symbols[part as usize];
                let local = part.checked_sub(self.base[symbol.file as usize])?;
                members.push(
                    self.surface(symbol.file)?
                        .source_identity(SourceIdentityKind::InterfaceMembers, local)?,
                );
            }
            if !crate::extract::lang::typescript::imported_base_members_are_disjoint(
                original_members,
                &members,
            ) {
                return None;
            }
            for (index, member) in members.iter().enumerate() {
                if !crate::extract::lang::typescript::imported_base_members_are_disjoint(
                    member,
                    &members[index + 1..],
                ) {
                    return None;
                }
            }
        }
        for (&target, parts) in &groups {
            self.interface_canonical.insert(target, target);
            for &part in parts {
                self.interface_canonical.insert(part, target);
            }
        }
        Some(!groups.is_empty())
    }

    /// Add same-file groups only after all TypeScript scope and imported base evidence is known.
    #[cfg(feature = "lang-typescript")]
    pub(super) fn link_typescript_imported_groups(&mut self) -> bool {
        if self
            .input
            .files
            .iter()
            .enumerate()
            .any(|(file, record)| match record.file_type {
                Some(FileType::Vue | FileType::Svelte | FileType::Astro) => true,
                Some(FileType::TypeScript) => self
                    .surface(file as u32)
                    .and_then(|surface| {
                        surface.source_identity(SourceIdentityKind::TypeScriptScope, 0)
                    })
                    .is_none_or(|scope| !matches!(scope, "clear" | "augmentations")),
                _ => false,
            })
        {
            return false;
        }
        let mut module_files: HashMap<u32, Vec<u32>> = HashMap::default();
        for (file, record) in self.input.files.iter().enumerate() {
            if record.file_type == Some(FileType::TypeScript) {
                let file = file as u32;
                module_files
                    .entry(self.module_of(file))
                    .or_default()
                    .push(file);
            }
        }
        let mut groups = Vec::new();
        for (file, surface) in self.input.surfaces.iter().enumerate() {
            if self.file_type(file as u32) != Some(FileType::TypeScript) {
                continue;
            }
            let Some(surface) = surface else { continue };
            if surface
                .symbols
                .iter()
                .any(|symbol| symbol.parent.is_none() && symbol.name.contains('\\'))
            {
                continue;
            }
            let mut names: HashMap<&str, Vec<u32>> = HashMap::default();
            for (local, symbol) in surface
                .symbols
                .iter()
                .enumerate()
                .filter(|(_, symbol)| symbol.parent.is_none())
            {
                if let Ok(local) = u32::try_from(local) {
                    names.entry(&symbol.name).or_default().push(local);
                }
            }
            for parts in names.values().filter(|parts| parts.len() > 1) {
                if let Some(group) =
                    self.prove_typescript_imported_group(file as u32, surface, parts, &module_files)
                {
                    groups.push(group);
                }
            }
        }
        for group in &groups {
            let canonical = group[0];
            for &part in group {
                self.interface_canonical.insert(part, canonical);
            }
        }
        !groups.is_empty()
    }

    #[cfg(feature = "lang-typescript")]
    pub(super) fn prove_typescript_imported_group(
        &self,
        file: u32,
        surface: &super::surface::Surface<'_>,
        parts: &[u32],
        module_files: &HashMap<u32, Vec<u32>>,
    ) -> Option<Ids> {
        let first = surface.symbols.get(parts[0] as usize)?;
        if first.kind != Some(SymKind::Iface)
            || self
                .interface_canonical
                .contains_key(&(self.base[file as usize] + parts[0]))
        {
            return None;
        }
        if self.typescript_module_has_other_declaration(file, &first.name, module_files) {
            return None;
        }
        let mut child_members = Vec::new();
        let mut base_name = None;
        let references = super::lock(&self.input.refs[file as usize]);
        for &part in parts {
            let symbol = surface.symbols.get(part as usize)?;
            if symbol.kind != Some(SymKind::Iface) || symbol.exported != first.exported {
                return None;
            }
            let mut inherits = references.iter().filter(|reference| {
                reference.scope == Some(part) && reference.kind == RefKind::Inherit
            });
            let reference = inherits.next()?;
            if inherits.next().is_some() || reference.qualifier.is_some() || reference.arity != 0 {
                return None;
            }
            if base_name.is_some_and(|name| name != reference.name) {
                return None;
            }
            base_name = Some(reference.name.as_str());
            let expected = format!(
                "interface_declaration:9:interface:{}:{}:7:extends:{}:{}",
                first.name.len(),
                first.name,
                reference.name.len(),
                reference.name
            );
            if surface.source_identity(SourceIdentityKind::InterfaceHeader, part)
                != Some(expected.as_str())
            {
                return None;
            }
            child_members
                .push(surface.source_identity(SourceIdentityKind::InterfaceMembers, part)?);
        }
        let base_name = base_name?;
        if surface
            .symbols
            .iter()
            .any(|symbol| symbol.parent.is_none() && *symbol.name == *base_name)
        {
            return None;
        }
        let Target::Symbols(targets) =
            self.file_imports.get(file as usize)?.names.get(base_name)?
        else {
            return None;
        };
        let [target] = targets.as_slice() else {
            return None;
        };
        let symbol = self.symbols.get(*target as usize)?;
        if symbol.file == file
            || symbol.kind != SymKind::Iface
            || symbol.parent != NONE
            || !symbol.exported
            || self.file_type(symbol.file) != Some(FileType::TypeScript)
        {
            return None;
        }
        if self.typescript_module_has_other_declaration(symbol.file, &symbol.name, module_files) {
            return None;
        }
        let base_surface = self.surface(symbol.file)?;
        if base_surface
            .symbols
            .iter()
            .any(|symbol| symbol.parent.is_none() && symbol.name.contains('\\'))
            || base_surface
                .symbols
                .iter()
                .filter(|candidate| candidate.parent.is_none() && *candidate.name == *symbol.name)
                .count()
                != 1
        {
            return None;
        }
        let local = target.checked_sub(self.base[symbol.file as usize])?;
        let expected = format!(
            "interface_declaration:9:interface:{}:{}",
            symbol.name.len(),
            symbol.name
        );
        if base_surface.source_identity(SourceIdentityKind::InterfaceHeader, local)
            != Some(expected.as_str())
        {
            return None;
        }
        let base_members =
            base_surface.source_identity(SourceIdentityKind::InterfaceMembers, local)?;
        if !crate::extract::lang::typescript::imported_base_members_are_disjoint(
            base_members,
            &child_members,
        ) {
            return None;
        }
        for (&part, &canonical) in &self.interface_canonical {
            if canonical != *target || part == *target {
                continue;
            }
            let symbol = self.symbols.get(part as usize)?;
            let local = part.checked_sub(self.base[symbol.file as usize])?;
            let members = self
                .surface(symbol.file)?
                .source_identity(SourceIdentityKind::InterfaceMembers, local)?;
            if !crate::extract::lang::typescript::imported_base_members_are_disjoint(
                members,
                &child_members,
            ) {
                return None;
            }
        }
        Some(
            parts
                .iter()
                .map(|&part| self.base[file as usize] + part)
                .collect(),
        )
    }

    #[cfg(feature = "lang-typescript")]
    pub(super) fn typescript_module_has_other_declaration(
        &self,
        file: u32,
        name: &str,
        module_files: &HashMap<u32, Vec<u32>>,
    ) -> bool {
        let module = self.module_of(file);
        module_files
            .get(&module)
            .into_iter()
            .flatten()
            .any(|&other| {
                other != file
                    && self.surface(other).is_some_and(|surface| {
                        surface.symbols.iter().any(|symbol| {
                            symbol.parent.is_none()
                                && crate::extract::lang::typescript::declaration_name_may_match(
                                    &symbol.name,
                                    name,
                                )
                        })
                    })
            })
    }

    #[cfg(feature = "lang-typescript")]
    pub(super) fn typescript_composite_field_type(
        &self,
        file: u32,
        imports: Option<&Imports>,
        scope: Option<u32>,
        type_name: &str,
    ) -> Option<(Vec<Ids>, Confidence)> {
        use facts::{
            TYPESCRIPT_INTERSECTION_FIELD_TYPE_PREFIX, TYPESCRIPT_UNION_FIELD_TYPE_PREFIX,
        };

        let (prefix, separator, union) =
            if type_name.starts_with(TYPESCRIPT_UNION_FIELD_TYPE_PREFIX) {
                (TYPESCRIPT_UNION_FIELD_TYPE_PREFIX, '|', true)
            } else if type_name.starts_with(TYPESCRIPT_INTERSECTION_FIELD_TYPE_PREFIX) {
                (TYPESCRIPT_INTERSECTION_FIELD_TYPE_PREFIX, '&', false)
            } else {
                return None;
            };
        let mut names: Vec<&str> = type_name.strip_prefix(prefix)?.split(separator).collect();
        let present = names.len();
        names.retain(|&name| name != facts::TYPESCRIPT_ABSENT_ARM);
        if present < 2 || names.iter().any(|name| name.is_empty()) {
            return None;
        }
        let mut types = Vec::with_capacity(names.len());
        for name in names {
            // `string | Row`: a member of the project belongs to the row, the code has told the
            // two apart.
            let Some((mut resolved, confidence)) = self.resolve_type(file, imports, scope, name)
            else {
                if union {
                    continue;
                }
                return None;
            };
            if confidence != Confidence::Exact || resolved.len() != 1 {
                return None;
            }
            types.push(resolved.pop()?);
        }
        if types.is_empty() {
            return None;
        }
        let certainty = if types.len() == present {
            Confidence::Exact
        } else {
            Confidence::Inferred
        };
        types.sort_unstable();
        types.dedup();
        let branches = if union {
            types
                .into_iter()
                .map(|type_symbol| smallvec::smallvec![type_symbol])
                .collect()
        } else {
            vec![Ids::from_vec(types)]
        };
        Some((branches, certainty))
    }

    /// The types behind the arms of a union alias, those of nested aliases included, and whether
    /// other arms are no types of the project. `None` for every other type.
    fn union_arms(&self, symbol: u32) -> Option<(Ids, bool)> {
        let names = |symbol: u32| {
            (self.symbols[symbol as usize].kind == SymKind::Alias)
                .then(|| {
                    self.source_identity_of_symbol(symbol)?
                        .strip_prefix(facts::TYPESCRIPT_UNION_ALIAS_PREFIX)
                })
                .flatten()
        };
        names(symbol)?;
        let mut seen: Ids = smallvec::smallvec![symbol];
        let mut arms = Ids::new();
        let mut others = false;
        let mut next = 0;
        while let Some(&current) = seen.get(next) {
            next += 1;
            let Some(written) = names(current) else {
                arms.push(current);
                continue;
            };
            let file = self.symbols[current as usize].file;
            let scope = Some(current - self.base[file as usize]);
            for name in written.split('|') {
                let Some((found, _)) = self.resolve_type(file, None, scope, name) else {
                    others = true;
                    continue;
                };
                for arm in found {
                    if !seen.contains(&arm) {
                        seen.push(arm);
                    }
                }
            }
        }
        (!arms.is_empty()).then_some((arms, others))
    }

    /// The arms of a union that a member `name` can belong to and whether some have none, so the
    /// code must have told them apart. More members than a dispatch lists give way to the one
    /// declaration that all of them carry out.
    pub(super) fn receiving_arms(&self, arms: &[Ids], name: &str) -> Option<(Ids, bool)> {
        let mut types = Ids::new();
        let mut narrowed = false;
        for arm in arms {
            if arm.iter().any(|&part| !self.members(part, name).is_empty()) {
                types.extend_from_slice(arm);
            } else {
                narrowed = true;
            }
        }
        types.sort_unstable();
        types.dedup();
        let mut members: Ids = types
            .iter()
            .flat_map(|&part| self.members(part, name))
            .collect();
        members.sort_unstable();
        members.dedup();
        if members.len() <= super::MAX_DISPATCH {
            return (!types.is_empty()).then_some((types, narrowed));
        }
        let (first, others) = types.split_first()?;
        let others: Vec<Ids> = others
            .iter()
            .map(|&part| self.declaring_types(part))
            .collect();
        self.declaring_types(*first)
            .into_iter()
            .find(|shared| {
                !self.members_direct(*shared, name).is_empty()
                    && others.iter().all(|declaring| declaring.contains(shared))
            })
            .map(|shared| (smallvec::smallvec![shared], true))
    }

    /// The arms of `type A = B | C` when the only type of a receiver is such an alias.
    pub(super) fn alias_arms(&self, types: &[u32]) -> Option<Vec<Ids>> {
        let &[alias] = types else { return None };
        let (arms, others) = self.union_arms(alias)?;
        // An arm without members: the code has to tell it apart.
        let rest = others.then(Ids::new);
        let arms = arms.into_iter().map(|arm| smallvec::smallvec![arm]);
        Some(arms.chain(rest).collect())
    }
}
