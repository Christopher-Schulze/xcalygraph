//! .NET module rules (`docs/documentation.md`, Languages): namespaces shared by C# and VB.NET; `using`
//! and `Imports` make whole namespaces visible, aliases name one type or namespace, `global
//! using` applies to every file; enclosing namespaces are visible; extension methods
//! (`static T M(this R r)`) serve member calls on their receiver.

use super::Ids;
use super::{HashMap, Imports, Index, NONE, Outcome, Target};
use crate::domain::facts::{self, Binding, Facts, Ref, SourceIdentityKind, SymKind};
use crate::domain::filetype::FileType;
use crate::domain::graph::Confidence;
#[cfg(feature = "lang-csharp")]
use crate::extract::call_arguments::csharp_type;

/// Namespace prefixes of the platform: never external dependencies.
const PLATFORM: [&str; 3] = ["System", "Microsoft", "Windows"];

/// Module key of a .NET namespace.
pub(super) fn namespace_key(namespace: &str) -> String {
    format!("net:{namespace}")
}

/// `Row` of `provider.GetService<Row>()`.
fn generic_result(receiver: &str) -> Option<&str> {
    let open = receiver.rfind(">(")?;
    let closed = super::chains::closing(receiver.as_bytes(), open + 1, b'(', b')')?;
    if closed + 1 != receiver.len() {
        return None;
    }
    let mut depth = 0_usize;
    let start = receiver[..=open]
        .char_indices()
        .rev()
        .find_map(|(at, ch)| {
            match ch {
                '>' => depth += 1,
                '<' => depth -= 1,
                _ => {}
            }
            (depth == 0).then_some(at)
        })?;
    let name = receiver[..start].rsplit('.').next()?;
    let class = &receiver[start + 1..open];
    (crate::domain::dotnet_text::gives_its_type(name) && super::split_list(class).len() == 1)
        .then(|| class.split('<').next())?
}

/// `Store` of `static void Save(this a.Store<T> store)`.
pub(super) fn extended_type(signature: &str) -> Option<&str> {
    let (_, rest) = signature.split_once("(this ")?;
    // `(this Store, int = …)` of a shortened signature has no names.
    rest.split([' ', '<', '?', ',', ')'])
        .next()?
        .rsplit('.')
        .next()
}

/// Types of .NET that nothing extends.
#[cfg(feature = "lang-csharp")]
const BASIC: [&str; 12] = [
    "DateTime",
    "DateTimeOffset",
    "Guid",
    "String",
    "TimeSpan",
    "Type",
    "Uri",
    "boolean",
    "decimal",
    "double",
    "int",
    "long",
];

/// Whether a type of .NET is a list of items by its name.
#[cfg(feature = "lang-csharp")]
fn is_listed(name: &str) -> bool {
    let lists = [
        "[]",
        "Array",
        "Collection",
        "Dictionary",
        "Enumerable",
        "Grouping",
        "List",
        "Lookup",
        "Queue",
        "Set",
        "Stack",
    ];
    lists.iter().any(|list| name.contains(list))
}

/// The type of the parameter of a lambda that a method takes as its argument `argument`.
fn lambda_type<'t>(
    signature: &'t str,
    name: &str,
    argument: usize,
    parameter: usize,
) -> Option<&'t str> {
    let open = crate::domain::places::places(signature, name)
        .map(|(at, _)| at + name.len())
        .find(|&at| signature[at..].starts_with(['(', '<']))?;
    let open = open + signature[open..].find('(')?;
    let close = super::chains::closing(signature.as_bytes(), open, b'(', b')')?;
    let parameters = super::split_list(&signature[open + 1..close]);
    // `this Store store` stands in front of the dot.
    let extension = parameters.first()?.starts_with("this ");
    let taken = parameters.get(argument + usize::from(extension))?;
    let taken = taken.strip_prefix("Expression<").unwrap_or(taken);
    let (function, rest) = taken.split_once('<')?;
    let types = super::split_list(
        &rest[..super::chains::closing(format!("<{rest}").as_bytes(), 0, b'<', b'>')?
            .checked_sub(1)?],
    );
    let count = match function {
        "Action" | "Predicate" => types.len(),
        // The last one is the result.
        "Func" => types.len().checked_sub(1)?,
        _ => return None,
    };
    (parameter < count).then(|| types[parameter].split('<').next())?
}

impl Index<'_> {
    /// Whether an extension method of C# has a name.
    #[cfg(any(
        feature = "lang-java",
        feature = "lang-csharp",
        feature = "lang-kotlin",
        feature = "lang-scala",
        feature = "lang-groovy"
    ))]
    pub(super) fn extends_a_class(&self, name: &crate::domain::name::Name) -> bool {
        let names = self.csharp_extensions.get_or_init(|| {
            let methods = self.symbols.iter().filter(|symbol| {
                symbol.kind == SymKind::Method && symbol.signature.contains("(this ")
            });
            methods.map(|symbol| symbol.name).collect()
        });
        names.contains(name)
    }

    pub(super) fn type_parameter_count(&self, class: u32) -> usize {
        super::known::declared(
            &super::TYPE_PARAMETER_COUNTS,
            self.generation,
            class,
            || {
                let class = &self.symbols[class as usize];
                super::type_parameter_count(&class.signature, &class.name)
            },
        )
    }

    /// The class that `new Store()` or `new Store<Row>()` makes where a namespace has both: the one
    /// with as many type parameters as the call has type arguments.
    #[cfg(any(
        feature = "lang-java",
        feature = "lang-csharp",
        feature = "lang-kotlin",
        feature = "lang-scala",
        feature = "lang-groovy"
    ))]
    pub(super) fn made_class(
        &self,
        (file, imports): (u32, &Imports),
        name: &crate::domain::name::Name,
        forms: Option<&str>,
        targets: &[(u32, Confidence)],
    ) -> Option<u32> {
        let &(target, _) = targets.first()?;
        let known = self.symbols.get(target as usize)?;
        if !known.kind.is_type() || known.name != *name {
            return None;
        }
        let given = forms
            .and_then(super::overloads::stated_types)
            .and_then(|(types, _)| types.split(' ').next()?.parse::<usize>().ok())
            .unwrap_or(0);
        let twins = self
            .types
            .get(&(self.module_of(known.file), name.as_str()))?;
        if !self.of_several_counts(twins) {
            // `new Registry<int>()` beside a `Registry` of this namespace
            let other = given > 0 && self.type_parameter_count(target) != given;
            return other
                .then(|| self.counted_class(file, imports, name.as_str(), given))
                .flatten();
        }
        let mut fitting = twins
            .iter()
            .copied()
            .filter(|&class| self.type_parameter_count(class) == given)
            .map(|class| {
                self.dotnet_parts
                    .get(&class)
                    .map_or(class, |parts| parts[0])
            });
        let first = fitting.next()?;
        fitting.all(|class| class == first).then_some(first)
    }

    /// Without C# no call states type arguments that a method could refuse.
    #[cfg(all(
        not(feature = "lang-csharp"),
        any(
            feature = "lang-java",
            feature = "lang-kotlin",
            feature = "lang-scala",
            feature = "lang-groovy"
        )
    ))]
    pub(super) fn takes_types(&self, _place: (u32, &Ref), _forms: &str, _method: u32) -> bool {
        true
    }

    /// The class that `Policy<int>` in front of a call names beside a `Policy`.
    #[cfg(feature = "lang-csharp")]
    pub(super) fn generic_class(&self, file: u32, imports: &Imports, written: &str) -> Option<u32> {
        let (name, types) = crate::domain::type_text::parts(written);
        let name = name.rsplit('.').next().unwrap_or(name);
        self.counted_class(file, imports, name, types.len())
    }

    /// The only class of a name that a file sees with a number of type parameters.
    #[cfg(any(
        feature = "lang-java",
        feature = "lang-csharp",
        feature = "lang-kotlin",
        feature = "lang-scala",
        feature = "lang-groovy"
    ))]
    fn counted_class(&self, file: u32, imports: &Imports, name: &str, count: usize) -> Option<u32> {
        let named = self.types_by_name.get(name)?;
        let own = self.module_of(file);
        let mut fitting: Ids = named
            .iter()
            .copied()
            .filter(|&class| {
                let module = self.module_of(self.symbols[class as usize].file);
                self.type_parameter_count(class) == count
                    && (module == own
                        || imports.globs.contains(&module)
                        || imports.modules.contains(&module))
            })
            .collect();
        self.join_parts(&mut fitting);
        (fitting.len() == 1).then(|| fitting[0])
    }

    /// Leaves the first of the declarations that make up a `partial` class.
    pub(super) fn join_parts(&self, types: &mut Ids) {
        if types.len() < 2 || self.dotnet_parts.is_empty() {
            return;
        }
        let mut joined = Ids::new();
        for class in types.iter() {
            let first = self
                .dotnet_parts
                .get(class)
                .map_or(*class, |parts| parts[0]);
            if !joined.contains(&first) {
                joined.push(first);
            }
        }
        *types = joined;
    }

    /// Whether `Handler<A>` and `Handler<A, B>` both remain for a name.
    pub(super) fn of_several_counts(&self, types: &[u32]) -> bool {
        let mut counts = types.iter().map(|&class| self.type_parameter_count(class));
        let first = counts.next();
        counts.any(|count| Some(count) != first)
    }

    /// The only class of C# without type parameters that a file can mean by a name, where `found`
    /// is none or has some: `Token` beside `Token<T>` of another namespace.
    pub(super) fn plain_class(
        &self,
        file: u32,
        imports: &Imports,
        found: u32,
        name: &str,
    ) -> Option<u32> {
        let generic = |class: u32| self.type_parameter_count(class) > 0;
        if found != NONE && !generic(found) || !self.types_by_name.contains_key(name) {
            return None;
        }
        let spaces = std::iter::once(self.module_of(file)).chain(imports.globs.iter().copied());
        let mut plain = Ids::new();
        for &class in spaces
            .filter_map(|space| self.types.get(&(space, name)))
            .flatten()
        {
            if !generic(class) && !plain.contains(&class) {
                plain.push(class);
            }
        }
        match plain.as_slice() {
            &[class] => Some(class),
            _ => None,
        }
    }

    /// The classes that several `partial` declarations of a namespace make up, by each of them.
    /// The C# behind a page of XAML stands for the page.
    pub(super) fn dotnet_partials(&self) -> HashMap<u32, std::sync::Arc<[u32]>> {
        let mut found: HashMap<u32, std::sync::Arc<[u32]>> = HashMap::default();
        let around = |symbol: u32| {
            std::iter::successors(Some(symbol), |&symbol| {
                Some(self.symbols[symbol as usize].parent).filter(|&parent| parent != NONE)
            })
            .map(|symbol| self.symbols[symbol as usize].name.as_str())
        };
        // The namespace of a type in a file with several.
        let space = |part: u32| {
            let outer = std::iter::successors(Some(part), |&symbol| {
                Some(self.symbols[symbol as usize].parent).filter(|&parent| parent != NONE)
            });
            let file = self.symbols[part as usize].file;
            let top = outer.last().unwrap_or(part) - self.base[file as usize];
            self.surface(file).and_then(|surface| {
                surface.source_identity(SourceIdentityKind::OtherNamespace, top)
            })
        };
        for parts in self.types.values().filter(|parts| parts.len() > 1) {
            // Older Avalonia joins the class of a page without the word.
            let pages: Vec<&str> = parts
                .iter()
                .map(|&part| self.symbols[part as usize].file)
                .filter(|&file| self.is_xaml(file))
                .map(|file| self.input.files[file as usize].path.as_str())
                .collect();
            let behind = |file: u32| {
                let path = self.input.files[file as usize].path.as_str();
                let page = path
                    .strip_suffix(".cs")
                    .or_else(|| path.strip_suffix(".vb"));
                page.is_some_and(|page| pages.contains(&page))
            };
            let mut open: Ids = parts
                .iter()
                .copied()
                .filter(|&part| {
                    let symbol = &self.symbols[part as usize];
                    let file_type = self.file_type(symbol.file);
                    let mut words = symbol.signature.split([' ', '\n']);
                    super::jvm::is_dotnet(file_type)
                        && (self.is_xaml(symbol.file)
                            || behind(symbol.file)
                            || self.is_razor(symbol.file)
                            || words.any(|word| word.eq_ignore_ascii_case("partial")))
                })
                .collect();
            open.sort_by_key(|&part| (self.is_xaml(self.symbols[part as usize].file), part));
            while open.len() > 1 {
                let first = open[0];
                let own = &self.symbols[first as usize];
                let (names, outer, count) = (
                    around(first).collect::<Vec<_>>(),
                    space(first),
                    self.type_parameter_count(first),
                );
                let same = |part: &u32| {
                    let symbol = &self.symbols[*part as usize];
                    symbol.kind == own.kind
                        && self.type_parameter_count(*part) == count
                        && self.dotnet_projects.same(own.file, symbol.file)
                        && around(*part).eq(names.iter().copied())
                        && space(*part) == outer
                };
                let (group, rest): (Vec<u32>, Vec<u32>) = open.iter().partition(|part| same(part));
                open = Ids::from_vec(rest);
                if group.len() > 1 {
                    let group: std::sync::Arc<[u32]> = group.into();
                    for &part in group.iter() {
                        found.insert(part, group.clone());
                    }
                }
            }
        }
        found
    }

    pub(super) fn dotnet_imports(&self, file: u32, facts: &Facts, imports: &mut Imports) {
        // Enclosing namespaces: `A.B.C` sees `A.B` and `A`.
        let razor = self.modules.razor_namespaces.get(&file);
        let own = razor
            .or(facts.package.as_ref())
            .cloned()
            .unwrap_or_default();
        if razor.is_some() {
            // A view is no type of its namespace, but it sees the types there.
            imports.globs.extend(self.modules.get(&namespace_key(&own)));
            for shared in self.razor_shared(file) {
                for import in self.surface(shared).into_iter().flat_map(|it| it.imports) {
                    imports.line = 1;
                    for name in &import.names {
                        self.dotnet_import(
                            file,
                            &import.spec,
                            name,
                            import.alias.as_deref(),
                            imports,
                        );
                    }
                }
            }
        }
        let mut prefix = own.as_str();
        while let Some((parent, _)) = prefix.rsplit_once('.') {
            if let Some(module) = self.modules.get(&namespace_key(parent)) {
                imports.globs.push(module);
            }
            prefix = parent;
        }
        // The global namespace is visible everywhere.
        if let Some(module) = self
            .modules
            .get(&namespace_key(""))
            .filter(|_| !own.is_empty())
        {
            imports.globs.push(module);
        }
        let global = self.global_usings.iter().filter(|(source, _)| {
            self.dotnet_projects
                .shares_usings(self.input, *source, file)
        });
        let usings = facts
            .imports
            .iter()
            .map(|import| (import.line, import))
            // The line of a global using stands in another file.
            .chain(global.map(|(_, import)| (1, *import)));
        for (line, import) in usings {
            imports.line = line;
            for name in &import.names {
                self.dotnet_import(file, &import.spec, name, import.alias.as_deref(), imports);
            }
        }
    }

    fn dotnet_import(
        &self,
        file: u32,
        spec: &str,
        name: &str,
        alias: Option<&str>,
        imports: &mut Imports,
    ) {
        if let Some(class) = spec.strip_prefix("static:") {
            // `using static A.B.C`: the class's members through the enclosing-class rule only.
            if let Some((namespace, _)) = class.rsplit_once('.')
                && let Some(module) = self.modules.get(&namespace_key(namespace))
            {
                imports.modules.push(module);
            }
            return;
        }
        if name == "*" {
            // `using Internal;` inside `namespace Shop.Pipeline` is `Shop.Internal`.
            match self.namespace(file, spec) {
                Some(module) => {
                    imports.globs.push(module);
                    imports.modules.push(module);
                }
                None => self.dotnet_external(spec, imports),
            }
            return;
        }
        let local = alias.unwrap_or(name).to_owned();
        let full = if spec.is_empty() {
            name.to_owned()
        } else {
            format!("{spec}.{name}")
        };
        if let Some(module) = self.modules.get(&namespace_key(&full)) {
            imports.modules.push(module);
            imports.names.insert(local, Target::Module(module));
            return;
        }
        match self.modules.get(&namespace_key(spec)) {
            Some(module) => {
                imports.modules.push(module);
                let found = self.module_symbol(module, name, None);
                for &symbol in &found {
                    let target_file = self.symbols[symbol as usize].file;
                    if target_file != file {
                        imports.file(target_file);
                    }
                }
                if !found.is_empty() {
                    imports.names.insert(local, Target::Symbols(found));
                }
            }
            None if let Some(class) = self.nested_class(&full) => {
                imports
                    .names
                    .insert(local, Target::Symbols(smallvec::smallvec![class]));
            }
            None => {
                imports.names.insert(local, Target::External(String::new()));
                self.dotnet_external(spec, imports);
            }
        }
    }

    /// The class that `Shop.Rows.Row` names inside another one.
    fn nested_class(&self, path: &str) -> Option<u32> {
        let (_, name) = path.rsplit_once('.')?;
        let mut classes = self.types_by_name.get(name)?.iter().copied();
        classes.find(|&class| {
            let mut rest = path;
            let mut at = class;
            loop {
                let symbol = &self.symbols[at as usize];
                let Some(outer) = rest.strip_suffix(symbol.name.as_str()) else {
                    return false;
                };
                let Some(outer) = outer.strip_suffix('.') else {
                    return false;
                };
                rest = outer;
                if symbol.parent == NONE {
                    let module = self.modules.get(&namespace_key(rest));
                    return module == Some(self.module_of(symbol.file));
                }
                at = symbol.parent;
            }
        })
    }

    /// The classes of `using static Shop.Rows` and `import static shop.Rows.*`, whose members need
    /// no qualifier.
    pub(super) fn static_usings(&self, file: u32) -> Vec<u32> {
        let Some(facts) = self.facts(file) else {
            return Vec::new();
        };
        let csharp = self.file_type(file) == Some(FileType::CSharp);
        let everywhere = self.global_usings.iter().filter(|(source, _)| {
            csharp
                && *source != file
                && self
                    .dotnet_projects
                    .shares_usings(self.input, *source, file)
        });
        facts
            .imports
            .iter()
            .chain(everywhere.map(|(_, import)| *import))
            .filter_map(|import| match self.file_type(file) {
                // `Imports Shop.Rows` names a namespace or a class.
                Some(FileType::VbNet) => Some(import.spec.as_str()),
                _ => import.spec.strip_prefix("static:"),
            })
            .filter_map(|class| self.resolve_type(file, None, None, class))
            .flat_map(|(types, _)| types)
            .collect()
    }

    /// The namespace `written` as a file sees it: `Web.Store` in `Shop.Tests` is `Shop.Web.Store`.
    pub(super) fn namespace(&self, file: u32, written: &str) -> Option<u32> {
        // Every qualified name of C# asks: `row.Count` for a namespace `row`.
        if !super::jvm::is_dotnet(self.file_type(file)) || !super::RESOLVING.get() {
            return self.find_namespace(file, written);
        }
        super::known::text_remembered(&super::NAMESPACES, (file, 0), written, || {
            self.find_namespace(file, written)
        })
    }

    fn find_namespace(&self, file: u32, written: &str) -> Option<u32> {
        let file_type = self.file_type(file);
        let get = |name: &str| {
            self.modules
                .get(&super::jvm::namespace_key(file_type, name))
        };
        if let Some(module) = get(written) {
            return Some(module);
        }
        if !super::jvm::is_dotnet(file_type) {
            return None;
        }
        let razor = self.modules.razor_namespaces.get(&file);
        let own = razor
            .map(String::as_str)
            .or_else(|| self.facts(file)?.package.as_deref())?;
        let mut outer = own;
        loop {
            if let Some(module) = get(&format!("{outer}.{written}")) {
                return Some(module);
            }
            outer = outer.rsplit_once('.')?.0;
        }
    }

    /// The parameter `x` of `services.AddStore(x => x.Open())`: the callee declares
    /// `Action<StoreOptions>`. Overloads that take a function there have to agree.
    pub(super) fn csharp_lambda_parameter(
        &self,
        file: u32,
        imports: &Imports,
        scope: Option<u32>,
        binding: &Binding,
    ) -> Option<(Ids, Confidence)> {
        let payload = binding
            .type_name
            .strip_prefix(facts::CHAIN_QUALIFIER_PREFIX)?;
        let (callee, places) =
            payload.rsplit_once(&format!(",{}", facts::STEP_CLOSURE_PARAMETER))?;
        let (argument, parameter) = places.split_once('x')?;
        let (argument, parameter): (usize, usize) =
            (argument.parse().ok()?, parameter.parse().ok()?);
        let call = super::receiver_call(
            &callee.replace(',', "."),
            scope,
            binding.line,
            binding.value_byte,
        );
        let Outcome::Targets(targets, _) = self.resolve_ref(file, imports, &call) else {
            return None;
        };
        let mut found: Option<Ids> = None;
        for (target, _) in targets {
            let symbol = &self.symbols[target as usize];
            let Some(taken) = lambda_type(self.header(target), &symbol.name, argument, parameter)
            else {
                continue;
            };
            let own = target - self.base[symbol.file as usize];
            let (types, _) = self.resolve_type(symbol.file, None, Some(own), taken)?;
            if found.as_ref().is_some_and(|known| *known != types) {
                return None;
            }
            found = Some(types);
        }
        Some((found?, Confidence::Inferred))
    }

    /// Whether a class declares a method of that name: a receiver of unknown type may have it.
    #[cfg(feature = "lang-csharp")]
    /// Whether an extension serves a receiver of another type than the one it names: a type above
    /// it, a type parameter or, for a list of .NET, what all lists are.
    fn can_extend_type(&self, file: u32, extension: u32, receiver: &str) -> bool {
        let symbol = &self.symbols[extension as usize];
        let Some(extended) = extended_type(&symbol.signature) else {
            return true;
        };
        let variables = super::overloads::csharp_variables(&symbol.signature, &symbol.name);
        if variables.contains(&extended) || csharp_type(extended) == "Object" {
            return true;
        }
        let own = self.resolve_type(file, None, None, receiver);
        if let Some((types, _)) = own {
            // What the project does not show above a class stands in its head.
            return types.iter().any(|&class| {
                self.declaring_types(class).into_iter().any(|above| {
                    let symbol = &self.symbols[above as usize];
                    *symbol.name == *extended
                        || crate::domain::places::places(&symbol.signature, extended)
                            .next()
                            .is_some()
                })
            });
        }
        !self.types_by_name.contains_key(extended)
            && !BASIC.contains(&csharp_type(extended))
            && (!is_listed(extended) || is_listed(receiver))
    }

    #[cfg(any(
        feature = "lang-java",
        feature = "lang-csharp",
        feature = "lang-kotlin",
        feature = "lang-scala",
        feature = "lang-groovy",
        feature = "lang-dart"
    ))]
    pub(super) fn instance_method_named(&self, name: &str) -> bool {
        self.by_name.get(name).into_iter().flatten().any(|&method| {
            let symbol = &self.symbols[method as usize];
            symbol.kind == SymKind::Method
                && !symbol.signature.contains("(this ")
                && !symbol.signature.contains("static ")
                && self.file_type(symbol.file) == Some(FileType::CSharp)
        })
    }

    /// `Row`, a class inside of a `Module`; or `Watcher.Row` where `Watcher` is the root namespace that only the project file of VB.NET
    /// states: the one visible type of that name.
    pub(super) fn module_type(&self, file: u32, name: &str) -> Option<(Ids, Confidence)> {
        if self.file_type(file) != Some(FileType::VbNet) {
            return None;
        }
        let (space, last) = name.rsplit_once('.').unwrap_or(("", name));
        if space.starts_with(|ch: char| ch.is_ascii_lowercase()) {
            return None;
        }
        let mut found: Ids = self
            .types_by_name
            .get(last)?
            .iter()
            .copied()
            .filter(|&symbol| {
                let symbol = &self.symbols[symbol as usize];
                let visual_basic = self.file_type(symbol.file) == Some(FileType::VbNet);
                if space.is_empty() {
                    return visual_basic && self.vb_modules.contains(&symbol.parent);
                }
                // `Core.Row` in the root namespace `Shop` is `Shop.Core.Row`.
                let module = &self.modules.modules[self.module_of(symbol.file) as usize];
                symbol.parent == super::NONE
                    && (visual_basic
                        || module
                            .key
                            .strip_suffix(space)
                            .is_some_and(|outer| outer.ends_with('.')))
            })
            .collect();
        (self.retain_seen(file, &mut found) && found.len() == 1).then_some((
            found,
            if space.is_empty() {
                Confidence::Exact
            } else {
                Confidence::Inferred
            },
        ))
    }

    /// A method of a `Module`, whose members need no qualifier, or of a class that an `Imports`
    /// line names.
    pub(super) fn module_method(&self, file: u32, name: &str) -> Option<Outcome> {
        let imported = self.static_usings(file);
        let mut found: Ids = self
            .by_name
            .get(name)
            .into_iter()
            .flatten()
            .copied()
            .filter(|&method| {
                let symbol = &self.symbols[method as usize];
                symbol.kind == SymKind::Method
                    && symbol.parent != super::NONE
                    && (imported.contains(&symbol.parent)
                        || self.vb_modules.contains(&symbol.parent))
            })
            .collect();
        if !self.retain_seen(file, &mut found) || found.is_empty() {
            return None;
        }
        let confidence = if found.len() == 1 {
            Confidence::Exact
        } else {
            Confidence::Inferred
        };
        let targets = found.iter().map(|&method| (method, confidence)).collect();
        Some(Outcome::Targets(targets, confidence))
    }

    /// The extension methods `name` whose `this` parameter takes one of the types.
    pub(super) fn extensions_of(&self, types: &[u32], name: &str) -> Ids {
        if types.iter().any(|&symbol| {
            self.file_type(self.symbols[symbol as usize].file) != Some(FileType::CSharp)
        }) {
            return Ids::new();
        }
        let mut above: Vec<u32> = types.to_vec();
        let mut at = 0;
        while at < above.len() {
            for &parent in self.supertypes.get(&above[at]).into_iter().flatten() {
                if !above.contains(&parent) {
                    above.push(parent);
                }
            }
            at += 1;
        }
        self.by_name
            .get(name)
            .into_iter()
            .flatten()
            .copied()
            .filter(|&method| {
                let symbol = &self.symbols[method as usize];
                symbol.kind == SymKind::Method
                    && extended_type(&symbol.signature).is_some_and(|extended| {
                        above
                            .iter()
                            .any(|&class| self.symbols[class as usize].name.as_str() == extended)
                    })
            })
            .collect()
    }

    /// The type of `row` in `foreach (var row in Model.Rows)`, where another file declares `Rows`.
    pub(super) fn dotnet_element(
        &self,
        file: u32,
        imports: &Imports,
        scope: Option<u32>,
        binding: &Binding,
        path: &str,
    ) -> Option<(Ids, Confidence)> {
        let (holder, name) = path.rsplit_once('.').unwrap_or(("this", path));
        let reference = Ref {
            kind: crate::domain::facts::RefKind::Value,
            name: name.into(),
            qualifier: Some(holder.into()),
            scope,
            line: binding.line,
            arity: facts::NO_ARITY,
            byte: binding.value_byte,
        };
        let chain: Vec<&str> = holder.split('.').collect();
        let super::Receiver::Known(types, _) =
            self.receiver_type(file, imports, &reference, &chain)
        else {
            return None;
        };
        let (owner, written) = types
            .iter()
            .flat_map(|&class| self.declaring_types(class))
            .find_map(|owner| Some((owner, *self.field_types.get(&(owner, name))?)))?;
        let written = written.strip_prefix(facts::FULL_TYPE_PREFIX)?;
        let element = crate::domain::dotnet_text::element(written)?;
        let (types, _) =
            self.resolve_type(self.symbols[owner as usize].file, None, None, element)?;
        Some((types, Confidence::Inferred))
    }

    /// The class of `Settings` in `Settings.MaxItems` where no variable or property has the name.
    pub(super) fn static_owner(
        &self,
        file: u32,
        imports: &Imports,
        reference: &Ref,
    ) -> Option<Ids> {
        let qualifier = reference
            .qualifier
            .as_deref()
            .filter(|qualifier| super::is_identifier(qualifier))?;
        let variable = self
            .binding(
                file,
                reference.scope,
                qualifier,
                reference.line,
                reference.byte,
            )
            .is_some()
            || self
                .enclosing_field_type(file, reference.scope, qualifier)
                .is_some();
        if variable {
            return None;
        }
        let (mut types, confidence) =
            self.resolve_type(file, Some(imports), reference.scope, qualifier)?;
        let seen = self.retain_seen(file, &mut types);
        (seen && confidence == Confidence::Exact).then_some(types)
    }

    /// The class that a receiver states itself: `((Row)x)`, `(x as Row)`,
    /// `provider.GetService<Row>()` and the full name of a class.
    pub(super) fn stated_receiver(
        &self,
        file: u32,
        imports: &Imports,
        reference: &Ref,
        receiver: &str,
    ) -> Option<(Ids, Confidence)> {
        let file_type = self.file_type(file);
        let resolve = |name: &str| self.resolve_type(file, Some(imports), reference.scope, name);
        // `(value as Row).sell()`; `dart_values` writes `rows[0]` as `(rows[] as Row)`.
        if file_type == Some(FileType::Dart) {
            let (value, class) = receiver
                .trim_end_matches(['!', '?'])
                .strip_prefix('(')?
                .strip_suffix(')')?
                .rsplit_once(" as ")?;
            let class = class.split(['<', '?']).next()?.trim();
            if value.contains([',', '?', '=', '&', '|'])
                || !class.split('.').all(super::is_identifier)
            {
                return None;
            }
            let (types, confidence) = resolve(class)?;
            return Some(match value.ends_with("[]") {
                true => (types, Confidence::Inferred),
                false => (types, confidence),
            });
        }
        if file_type != Some(FileType::Java) && !super::jvm::is_dotnet(file_type) {
            return None;
        }
        if let Some(class) = super::cast_type(receiver) {
            return resolve(class);
        }
        if file_type == Some(FileType::Java) {
            // `((Row) value).cells().size()`: the steps go on from the stated class.
            let (head, rest) = super::cast_head(receiver)?;
            let (types, _) = resolve(super::cast_type(head)?)?;
            let steps = super::chains::receiver_steps(rest.strip_prefix('.')?)?;
            let types = steps
                .iter()
                .try_fold(types, |types, step| self.advance_chain(&types, *step))
                .ok()?;
            return Some((types, Confidence::Inferred));
        }
        if let Some((_, class)) = receiver
            .strip_prefix('(')
            .and_then(|rest| rest.strip_suffix(')'))
            .and_then(|inner| inner.rsplit_once(" as "))
        {
            return resolve(class.split('<').next()?.trim());
        }
        // `new Row(1).Load()`
        if let Some(made) = receiver.strip_prefix("new ") {
            let class = made.split(['(', '<']).next()?.trim();
            let open = made.find('(')?;
            let alone = super::chains::closing(made.as_bytes(), open, b'(', b')')
                .is_some_and(|close| close + 1 == made.len());
            if alone {
                return resolve(class);
            }
        }
        if let Some(class) = generic_result(receiver) {
            return resolve(class).map(|(types, _)| (types, Confidence::Inferred));
        }
        // `provider.GetService<IStore>().Load(1)`: the steps go on from the stated class.
        let ends = receiver
            .match_indices(">(")
            .filter_map(|(at, _)| super::chains::closing(receiver.as_bytes(), at + 1, b'(', b')'))
            .chain(
                receiver
                    .starts_with('(')
                    .then(|| super::chains::closing(receiver.as_bytes(), 0, b'(', b')'))
                    .flatten(),
            );
        for end in ends {
            let (head, rest) = receiver.split_at(end + 1);
            let rest = rest.trim_start_matches(['?', '!', ' ']);
            if let Some(rest) = rest.strip_prefix('.')
                && let Some(class) = super::cast_type(head).or_else(|| generic_result(head))
                && let Some(steps) = super::chains::receiver_steps(rest)
            {
                let (types, _) = resolve(class)?;
                let types = steps
                    .iter()
                    .try_fold(types, |types, step| self.advance_chain(&types, *step))
                    .ok()?;
                return Some((types, Confidence::Inferred));
            }
        }
        // `Settings.Save()` with a variable `Settings` of a `Module`.
        if file_type == Some(FileType::VbNet)
            && super::is_identifier(receiver)
            && self
                .binding(
                    file,
                    reference.scope,
                    receiver,
                    reference.line,
                    reference.byte,
                )
                .is_none()
            && self
                .enclosing_field_type(file, reference.scope, receiver)
                .is_none()
        {
            let mut holders = self.vb_modules.iter().filter_map(|&module| {
                let field_type = self.field_types.get(&(module, receiver))?;
                let holder = self.symbols[module as usize].file;
                self.dotnet_projects
                    .sees(file, holder)
                    .then_some((holder, *field_type))
            });
            if let Some((holder, field_type)) = holders.next()
                && holders.next().is_none()
            {
                return self.resolve_type(holder, None, None, field_type);
            }
        }
        // `Logger.Write(x)` with a property `Logger` beside a class of that name.
        if super::is_identifier(receiver)
            && self
                .binding(
                    file,
                    reference.scope,
                    receiver,
                    reference.line,
                    reference.byte,
                )
                .is_none()
            && let Some(Some((types, confidence))) =
                self.enclosing_field_type(file, reference.scope, receiver)
            && types
                .iter()
                .any(|&class| !self.members(class, &reference.name).is_empty())
        {
            return Some((types, confidence));
        }
        let path: Vec<&str> = receiver.split('.').collect();
        let upper = |part: &&str| part.starts_with(|ch: char| ch.is_ascii_uppercase());
        let class = path.len() > 1
            && path.iter().all(|part| super::is_identifier(part))
            && path.first().is_some_and(upper)
            && path.last().is_some_and(upper)
            && self
                .binding(
                    file,
                    reference.scope,
                    path[0],
                    reference.line,
                    reference.byte,
                )
                .is_none();
        class.then(|| resolve(receiver)).flatten()
    }

    /// A namespace outside the root: platform namespaces are dropped, others are external
    /// dependencies labeled by their first two segments.
    fn dotnet_external(&self, spec: &str, imports: &mut Imports) {
        let first = spec.split('.').next().unwrap_or_default();
        if PLATFORM.contains(&first) || spec.is_empty() {
            return;
        }
        imports
            .externals
            .push(spec.split('.').take(2).collect::<Vec<_>>().join("."));
    }

    /// C# extension methods `name` with a `this` parameter in a namespace visible from the file,
    /// narrowed by the receiver's declared type when known.
    #[cfg(not(feature = "lang-csharp"))]
    pub(super) fn csharp_extension(
        &self,
        _file: u32,
        _imports: &Imports,
        _name: &str,
        _receiver: Option<&str>,
    ) -> Option<Outcome> {
        None
    }

    #[cfg(feature = "lang-csharp")]
    pub(super) fn csharp_extension(
        &self,
        file: u32,
        imports: &Imports,
        name: &str,
        receiver: Option<&str>,
    ) -> Option<Outcome> {
        let own = self.module_of(file);
        let mut candidates = self.extensions_named(file, imports, name);
        let mut proven = false;
        if let Some(receiver) = receiver {
            let receiver = receiver
                .split('<')
                .next()
                .unwrap_or(receiver)
                .trim_end_matches('?');
            let matching: Ids = candidates
                .iter()
                .copied()
                .filter(|&candidate| {
                    let signature = &self.symbols[candidate as usize].signature;
                    extended_type(signature) == Some(receiver)
                })
                .collect();
            proven = !matching.is_empty();
            if proven {
                candidates = matching;
            } else {
                candidates.retain(|candidate| self.can_extend_type(file, *candidate, receiver));
            }
        } else if self.by_name.get(name).into_iter().flatten().any(|&method| {
            let symbol = &self.symbols[method as usize];
            let module = self.module_of(symbol.file);
            symbol.kind == SymKind::Method
                && !symbol.signature.contains("(this ")
                && !symbol.signature.contains("static ")
                && self.file_type(symbol.file) == Some(FileType::CSharp)
                && (module == own
                    || imports.globs.contains(&module)
                    || imports.modules.contains(&module))
        }) {
            // `row.Go()` of an unknown row is no `Go(this string text)` where rows have a `Go`.
            let common = |&candidate: &u32| {
                let signature = &self.symbols[candidate as usize].signature;
                extended_type(signature).is_some_and(|extended| {
                    !self.types_by_name.contains_key(extended)
                        && !super::overloads::csharp_variables(signature, name).contains(&extended)
                        && (BASIC.contains(&csharp_type(extended)) || is_listed(extended))
                })
            };
            candidates.retain(|candidate| !common(candidate));
        }
        candidates.sort_unstable();
        candidates.dedup();
        let own = !proven && self.instance_method_named(name);
        let confidence = if candidates.len() == 1 && !own {
            Confidence::Exact
        } else {
            Confidence::Inferred
        };
        (!candidates.is_empty()).then(|| {
            Outcome::Targets(
                candidates.iter().map(|&c| (c, confidence)).collect(),
                confidence,
            )
        })
    }
}
