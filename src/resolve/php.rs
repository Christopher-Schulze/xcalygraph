//! PHP names that the code writes out in full (`src/extract/php_values.rs`, `qualified`):
//! `\App\Row` means one class, whatever the file declares or imports.

use super::*;

/// Whether a binding narrows what a name was: a check or a documented type. It holds behind its
/// place, any other binding from its place on.
pub(super) fn is_check(binding: &Binding) -> bool {
    let range = binding.visibility.as_ref();
    range.is_some_and(|range| range.start > binding.value_byte)
        && !is_followed_item(&binding.type_name)
        // `$row = $row->next()` holds behind its value as well.
        && !binding.type_name.contains(['(', '.'])
}

/// Whether a name holds an item of a local list or of what a function gives: `$rows[0]`. Where
/// nothing says what the list holds, the name hides what it was.
pub(super) fn is_followed_item(written: &str) -> bool {
    written
        .strip_prefix(facts::TYPEOF_PREFIX)
        .and_then(|path| path.strip_suffix(facts::STEP_ITEM))
        .is_some_and(|path| !path.trim_end_matches('.').contains('.'))
}

/// The first index of `range` that `holds` is false for; it is true for all in front of it.
fn partition(range: std::ops::Range<usize>, holds: impl Fn(usize) -> bool) -> usize {
    let (mut low, mut high) = (range.start, range.end);
    while low < high {
        let middle = low + (high - low) / 2;
        if holds(middle) {
            low = middle + 1;
        } else {
            high = middle;
        }
    }
    low
}

/// More classes and traits that use one trait say nothing about its `$this`.
const SEVERAL: usize = 16;

impl<'a> Index<'a> {
    /// The member of a class of PHP: its own, else that of its traits, of the class above and of
    /// what it implements. A body comes before a declaration wherever both stand. In a trait also
    /// the member of the classes that use it.
    pub(super) fn php_members(&self, class: u32, name: &str, own: Ids) -> Ids {
        let found = self.php_above(class, name, own);
        if !self.php_open(&found) {
            return found;
        }
        // Traits that use this trait stand for the classes that use them.
        let mut users = self.php_users(class);
        let mut next = 0;
        let mut used = Ids::new();
        while let Some(&user) = users.get(next)
            && users.len() <= SEVERAL
        {
            next += 1;
            let mut members = self.php_above(user, name, self.members_direct(user, name));
            members.retain(|member| !self.php_stated(*member) && !used.contains(member));
            if members.is_empty() {
                for further in self.php_users(user) {
                    if !users.contains(&further) {
                        users.push(further);
                    }
                }
            }
            used.extend(members);
        }
        if used.is_empty() || used.len() > MAX_DISPATCH {
            return found;
        }
        used
    }

    /// A method without a body: of an interface or `abstract`.
    fn php_stated(&self, member: u32) -> bool {
        let member = &self.symbols[member as usize];
        let head = member.signature.split('(').next().unwrap_or_default();
        member.kind.is_callable()
            && (member.parent != NONE
                && self.symbols[member.parent as usize].kind == SymKind::Iface
                || head.split_whitespace().any(|word| word == "abstract"))
    }

    fn php_open(&self, found: &Ids) -> bool {
        found.iter().all(|&member| self.php_stated(member))
    }

    /// The member of a class or of what it uses, extends and implements.
    fn php_above(&self, class: u32, name: &str, own: Ids) -> Ids {
        if !self.php_open(&own) {
            return own;
        }
        let mut found = own;
        // Traits first, then the class above, interfaces last; depth before breadth.
        let mut visited: HashSet<u32> = HashSet::default();
        let mut waiting = vec![class];
        while let Some(next) = waiting.pop() {
            if !visited.insert(next) {
                continue;
            }
            if next != class {
                let here = self.members_direct(next, name);
                if !self.php_open(&here) {
                    return here;
                }
                if found.is_empty() {
                    found = here;
                }
            }
            let from = waiting.len();
            waiting.extend(self.supertypes.get(&next).into_iter().flatten().copied());
            waiting[from..].sort_by_key(|&above| match self.symbols[above as usize].kind {
                SymKind::Trait => 2_u8,
                SymKind::Iface => 0,
                _ => 1,
            });
        }
        found
    }

    /// What `@method Query where()` in the comment of a class says that a call gives.
    pub(super) fn php_documented(&self, types: &Ids, name: &str) -> Option<Ids> {
        let key = format!("@{name}()");
        types.iter().find_map(|&class| {
            if self.file_type(self.symbols[class as usize].file) != Some(FileType::Php) {
                return None;
            }
            let above = self.declaring_types(class);
            let (holder, stated) = above
                .iter()
                .find_map(|&above| Some((above, self.php_stated_item(above, &key)?)))?;
            if stated == "$this" {
                return Some(smallvec::smallvec![class]);
            }
            self.php_item_type(holder, stated).map(|(types, _)| types)
        })
    }

    /// `parent` as the result of a method: the class above the one around it.
    pub(super) fn php_parent(&self, file: u32, scope: Option<u32>) -> Option<Ids> {
        let around = self.owner_type(file, scope)?;
        let above = around
            .iter()
            .flat_map(|class| self.supertypes.get(class).into_iter().flatten().copied());
        let above: Ids = above
            .filter(|&above| self.symbols[above as usize].kind == SymKind::Class)
            .collect();
        (!above.is_empty()).then_some(above)
    }

    /// The classes and traits that name a trait of PHP in their body.
    fn php_users(&self, class: u32) -> Ids {
        let symbol = &self.symbols[class as usize];
        if symbol.kind != SymKind::Trait || self.file_type(symbol.file) != Some(FileType::Php) {
            return Ids::new();
        }
        let below = self.implementations.get(&class).into_iter().flatten();
        let direct = below.copied().filter(|below| {
            let above = self.supertypes.get(below);
            above.is_some_and(|above| above.contains(&class))
        });
        direct.take(MAX_DISPATCH + 1).collect()
    }

    /// The only class that uses a trait: its fields are those of `$this` in the trait.
    pub(super) fn php_trait_user(&self, class: u32) -> Option<u32> {
        match self.php_users(class).as_slice() {
            &[user] => Some(user),
            _ => None,
        }
    }

    /// The declarations of `\App\Row`; of several applications in one tree those nearest to the
    /// file.
    pub(super) fn php_absolute(&self, file: u32, name: &str) -> Ids {
        let Some(path) = name.strip_prefix('\\') else {
            return Ids::new();
        };
        let (space, last) = path.rsplit_once('\\').unwrap_or(("", path));
        let Some(module) = self.modules.get(&format!("php:{space}")) else {
            return Ids::new();
        };
        let mut found = self.module_symbol(module, last, None);
        found.retain(|symbol| self.symbols[*symbol as usize].parent == NONE);
        self.retain_nearest(file, &mut found);
        found
    }

    /// Keeps the declarations whose path shares the most folders with the file, all of them if
    /// several do.
    pub(super) fn retain_nearest(&self, file: u32, found: &mut Ids) {
        if found.len() < 2 {
            return;
        }
        let path = self.input.files[file as usize].path.as_str();
        let shared = |symbol: u32| {
            let other = &self.input.files[self.symbols[symbol as usize].file as usize].path;
            path.split('/')
                .zip(other.split('/'))
                .take_while(|(one, other)| one == other)
                .count()
        };
        let most = found.iter().map(|&symbol| shared(symbol)).max();
        found.retain(|symbol| Some(shared(*symbol)) == most);
    }

    /// What a reference means whose namespace is written out: `Row` of `new \App\Row()`.
    pub(super) fn php_qualified(&self, file: u32, reference: &Ref) -> Option<Outcome> {
        // `new static`: the class around it or one below.
        if reference.qualifier.as_deref() == Some(facts::CONSTRUCTED)
            && self.file_type(file) == Some(FileType::Php)
        {
            let types = self.owner_type(file, reference.scope)?;
            return Some(pick(&types, Confidence::Inferred));
        }
        let space = reference
            .qualifier
            .as_deref()
            .filter(|space| space.starts_with('\\') && space.ends_with('\\'))?;
        if self.file_type(file) != Some(FileType::Php) {
            return None;
        }
        let mut found = self.php_absolute(file, &format!("{space}{}", reference.name));
        found.retain(|symbol| {
            let kind = self.symbols[*symbol as usize].kind;
            match reference.kind {
                RefKind::Type | RefKind::Inherit | RefKind::Implement => kind.is_type(),
                RefKind::Call => kind.is_type() || kind.is_callable(),
                _ => true,
            }
        });
        Some(match found.as_slice() {
            [] => Outcome::External,
            &[only] => exact(only),
            _ => Outcome::Ambiguous,
        })
    }

    /// The class of the items of `$this.collector.rows()`, whose method or property says in its
    /// comment what the list holds.
    pub(super) fn php_item(
        &self,
        file: u32,
        imports: &Imports,
        scope: Option<u32>,
        binding: &Binding,
        path: &str,
    ) -> Option<(Ids, Confidence)> {
        let Some((owner, last)) = path.rsplit_once('.') else {
            return self.php_held_item(file, imports, scope, binding, path);
        };
        let owners = if owner == "$this" {
            self.owner_type(file, scope)?
        } else {
            let type_name = if owner.ends_with("()") || is_identifier(owner) {
                owner.into()
            } else {
                format!("{}{owner}", facts::TYPEOF_PREFIX).into()
            };
            let owner = Binding {
                type_name,
                ..binding.clone()
            };
            self.binding_type(file, imports, scope, &owner)?.0
        };
        // The nearest class that says it, a class before the interfaces above it.
        let found = owners.iter().find_map(|&owner| {
            let above = self.declaring_types(owner);
            let mut above = std::iter::once(owner).chain(above);
            above.find_map(|class| Some((class, self.php_stated_item(class, last)?)))
        });
        if found.is_none() && last == "cases()" {
            return Some((owners, Confidence::Inferred))
                .filter(|(owners, _)| self.is_php_enum(owners));
        }
        let (class, element) = found?;
        self.php_item_type(class, element)
    }

    fn php_item_type(&self, holder: u32, element: &str) -> Option<(Ids, Confidence)> {
        let home = self.symbols[holder as usize].file;
        let (types, _) =
            self.resolve_type(home, self.file_imports.get(home as usize), None, element)?;
        Some((types, Confidence::Inferred))
    }

    /// What `$rows` or `rows()` holds: the variable by what it was given, the function by its
    /// documentation.
    fn php_held_item(
        &self,
        file: u32,
        imports: &Imports,
        scope: Option<u32>,
        binding: &Binding,
        path: &str,
    ) -> Option<(Ids, Confidence)> {
        let _guard = super::DepthGuard::enter()?;
        if let Some(name) = path.strip_suffix("()") {
            let call = super::receiver_call(name, scope, binding.line, binding.value_byte);
            let Outcome::Targets(targets, _) = self.resolve_ref(file, imports, &call) else {
                return None;
            };
            let &(function, _) = targets.first()?;
            return self.php_item_type(function, self.php_stated_item(function, "()")?);
        }
        let given = self.binding(file, scope, path, binding.line, binding.value_byte)?;
        let given_path = given
            .type_name
            .strip_prefix(facts::TYPEOF_PREFIX)
            .unwrap_or(&given.type_name);
        let follows = given_path != path
            && (given_path.ends_with("()") || given.type_name.starts_with(facts::TYPEOF_PREFIX));
        let given_path = given_path
            .strip_suffix(facts::STEP_ITEM)
            .map_or(given_path, |_| "");
        (follows && !given_path.is_empty())
            .then(|| self.php_item(file, imports, given.scope, given, given_path))?
    }

    pub(super) fn is_php_enum(&self, types: &[u32]) -> bool {
        !types.is_empty()
            && types.iter().all(|&class| {
                let class = &self.symbols[class as usize];
                class.kind == SymKind::Enum && self.file_type(class.file) == Some(FileType::Php)
            })
    }

    /// `Kind::A->go()`, `Kind::from('a')->go()`: a case of an enum is one of its values.
    pub(super) fn php_enum_member(
        &self,
        file: u32,
        imports: &Imports,
        reference: &Ref,
    ) -> Option<Outcome> {
        let (class, case) = reference.qualifier.as_deref()?.split_once("::")?;
        let (types, _) = self.resolve_type(file, Some(imports), reference.scope, class)?;
        if !self.is_php_enum(&types) {
            return None;
        }
        let &class = types.first()?;
        let named = case.split('(').next()?;
        let value = match case.len() == named.len() {
            true => !self.members(class, named).is_empty(),
            false => case.ends_with(')') && matches!(named, "from" | "tryFrom"),
        };
        let mut members = self.members(class, &reference.name);
        members.retain(|&mut member| self.symbols[member as usize].kind.is_callable());
        let &[member] = members.as_slice() else {
            return None;
        };
        value.then(|| {
            Outcome::Targets(
                smallvec::smallvec![(member, Confidence::Exact)],
                Confidence::Exact,
            )
        })
    }

    /// The items of a member of a class or of a function (`()`) by their documentation.
    fn php_stated_item(&self, holder: u32, name: &str) -> Option<&str> {
        let items = self.php_items.get_or_init(|| {
            let mut items = super::HashMap::default();
            for (file, surface) in self.input.surfaces.iter().enumerate() {
                if self.file_type(file as u32) != Some(FileType::Php) {
                    continue;
                }
                let lines = surface.as_ref().and_then(|surface| {
                    surface.source_identity(facts::SourceIdentityKind::WrittenFields, 0)
                });
                for line in lines.unwrap_or_default().lines() {
                    let mut parts = line.split('\t');
                    if let (Some(class), Some(name), Some(element)) =
                        (parts.next(), parts.next(), parts.next())
                        && let Ok(class) = class.parse::<u32>()
                    {
                        items.insert((self.base[file] + class, name), element);
                    }
                }
            }
            items
        });
        items.get(&(holder, name)).copied()
    }

    /// What a name is behind a check (`$row instanceof Row`) or by its documentation: the narrower
    /// of that class and of what it was before, both if neither is above the other. The code wins
    /// over a documentation that does not fit.
    pub(super) fn php_checked(
        &self,
        file: u32,
        imports: &Imports,
        scope: Option<u32>,
        check: &Binding,
    ) -> Option<(Ids, Confidence)> {
        if let Some(class) = check.type_name.strip_prefix('|') {
            // `$row = $row ?? new Row()`
            let other = self.resolve_type(file, Some(imports), scope, class);
            let Some((mut types, known)) = self.php_before(file, imports, scope, check) else {
                return other.map(|(types, _)| (types, Confidence::Inferred));
            };
            let other = other.map(|(types, _)| types);
            if other.as_ref() == Some(&types) {
                return Some((types, known));
            }
            let mut more = other.unwrap_or_default();
            more.retain(|class| !types.contains(class));
            types.extend(more);
            return Some((types, Confidence::Inferred));
        }
        if let Some(excluded) = check.type_name.strip_prefix('!') {
            // Behind `if ($row instanceof Row) return;` it is what else it was.
            let (before, known) = self.php_before(file, imports, scope, check)?;
            let mut none = Ids::new();
            for class in excluded.split('|') {
                if let Some((types, _)) = self.resolve_type(file, Some(imports), scope, class) {
                    none.extend(types);
                }
            }
            let mut left = before.clone();
            left.retain(|class| {
                let above = self.declaring_types(*class);
                !above.iter().any(|class| none.contains(class))
            });
            return Some((if left.is_empty() { before } else { left }, known));
        }
        let mut named = Ids::new();
        for class in check.type_name.split('|') {
            if let Some((types, _)) = self.resolve_type(file, Some(imports), scope, class) {
                named.extend(types);
            }
        }
        let stated = if check.declared && !check.type_name.contains('|') {
            Confidence::Exact
        } else {
            Confidence::Inferred
        };
        let Some((before, known)) = self.php_before(file, imports, scope, check) else {
            return (!named.is_empty()).then_some((named, stated));
        };
        let under = |lower: &Ids, upper: &Ids| {
            lower.iter().all(|&class| {
                self.declaring_types(class)
                    .iter()
                    .any(|above| upper.contains(above))
            })
        };
        if named.is_empty() {
            return Some((before, known));
        }
        if under(&named, &before) {
            return Some((named, stated));
        }
        if !check.declared || under(&before, &named) {
            return Some((before, known));
        }
        // Nothing is an object of two classes; an interface can stand beside one.
        let class = |&id: &u32| self.symbols[id as usize].kind == SymKind::Class;
        if named.iter().all(class) && before.iter().all(class) {
            return Some((named, Confidence::Inferred));
        }
        named.extend(before);
        Some((named, Confidence::Inferred))
    }

    /// The function around `byte` that has a `name` of its own, apart from the one outside: found by
    /// its bytes, never by all functions with the name. `keep_apart` in `php_values` writes one
    /// binding per function: how many of them back the one around it stands, and the names.
    pub(super) fn php_hiding(
        &self,
        file: u32,
        facts: &'a Facts,
        scope: Option<u32>,
        name: &str,
        byte: u32,
    ) -> Option<&'a Binding> {
        let hides = |binding: &Binding| {
            let range = binding.visibility.as_ref();
            range.is_some_and(|range| range.contains(&byte))
                && binding.type_name.split(' ').skip(1).any(|own| own == name)
        };
        let order = &self.named[file as usize].bindings;
        if order.is_empty() {
            let functions = facts.bindings.iter();
            return functions
                .filter(|&binding| binding.name == facts::HIDING_BINDING && hides(binding))
                .max_by_key(|binding| binding.value_byte);
        }
        let functions = same_key(order, facts::HIDING_BINDING);
        let binding = |at: usize| &facts.bindings[functions[at].1 as usize];
        let scopes = scope_chain(facts, scope).map(Some);
        for wanted in scopes.chain(std::iter::once(None)) {
            let count = functions.len();
            let from = partition(0..count, |at| binding(at).scope < wanted);
            let to = partition(from..count, |at| binding(at).scope == wanted);
            let mut last = partition(from..to, |at| binding(at).value_byte <= byte);
            while last > from {
                let function = binding(last - 1);
                if hides(function) {
                    return Some(function);
                }
                let back = function.type_name.split(' ').next();
                last = match back.and_then(|back| back.parse::<usize>().ok()) {
                    Some(back) if back > 0 => last.saturating_sub(back),
                    _ => from,
                };
            }
        }
        None
    }

    /// What a name was in front of a check or without its documentation.
    fn php_before(
        &self,
        file: u32,
        imports: &Imports,
        scope: Option<u32>,
        check: &Binding,
    ) -> Option<(Ids, Confidence)> {
        if check.name.contains('.') {
            let reference = Ref {
                kind: RefKind::Value,
                name: check.name,
                qualifier: None,
                scope,
                line: check.line,
                byte: check.value_byte,
                arity: facts::NO_ARITY,
            };
            let steps = chains::receiver_steps(&check.name)?;
            let types = self.chain_type(file, imports, &reference, &steps).ok()?;
            return Some((types, Confidence::Inferred));
        }
        let before = self
            .binding(file, scope, &check.name, check.line, check.value_byte)
            .filter(|&before| !std::ptr::eq(before, check))?;
        self.bound_type(file, imports, scope, before).flatten()
    }

    /// A call that finds the same method by the type in the code as by the documented one is as
    /// certain as the code.
    pub(super) fn php_confidence(
        &self,
        file: u32,
        imports: &Imports,
        reference: &Ref,
        chain: &[&str],
        types: &Ids,
        confidence: Confidence,
    ) -> Confidence {
        // `$this->sold()` in a trait: the class that uses it can have a method of its own.
        let borrowed = types.iter().any(|&class| {
            let of = &self.symbols[class as usize];
            of.kind == SymKind::Trait
                && self.file_type(of.file) == Some(FileType::Php)
                && self
                    .members(class, &reference.name)
                    .iter()
                    .any(|&member| self.symbols[member as usize].parent != class)
        });
        if borrowed {
            return Confidence::Inferred;
        }
        // `$this->row = $given->load();` beside `$this->row = new Row();`
        if let &["$this", name] = chain
            && confidence == Confidence::Exact
            && self.file_type(file) == Some(FileType::Php)
            && self
                .owner_type(file, reference.scope)
                .is_some_and(|owners| {
                    let unsure = format!("{}{name}", facts::UNSURE_PROPERTY);
                    owners
                        .iter()
                        .any(|&owner| self.php_stated_item(owner, &unsure).is_some())
                })
        {
            return Confidence::Inferred;
        }
        let &[head] = chain else {
            return confidence;
        };
        if confidence == Confidence::Exact || self.file_type(file) != Some(FileType::Php) {
            return confidence;
        }
        let members = |types: &Ids| -> Ids {
            types
                .iter()
                .flat_map(|&class| self.members(class, &reference.name))
                .collect()
        };
        let proven = self
            .binding(file, reference.scope, head, reference.line, reference.byte)
            .filter(|stated| !stated.declared && is_check(stated))
            .and_then(|stated| self.php_before(file, imports, reference.scope, stated))
            .is_some_and(|(before, known)| {
                let found = members(&before);
                known == Confidence::Exact && !found.is_empty() && found == members(types)
            });
        if proven {
            Confidence::Exact
        } else {
            confidence
        }
    }
}
