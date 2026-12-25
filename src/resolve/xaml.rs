//! Names that a XAML framework looks up (`src/extract/xaml.rs`): handlers of the page class,
//! resources through dictionaries and the application, files of the project.

use super::*;

/// Dictionaries that one brings in, one after the other.
const MOST_DICTIONARIES: usize = 64;

#[derive(Default)]
pub(super) struct Xaml<'a> {
    /// `App.xaml` files.
    applications: Vec<u32>,
    /// The dictionaries that a file merges, in their order.
    merged: HashMap<u32, Vec<&'a str>>,
    /// The assembly that a file states for a namespace of its tags.
    assemblies: HashMap<u32, Vec<(&'a str, &'a str)>>,
    /// Entries at the top of a dictionary by their key.
    keys: HashMap<String, Ids>,
}

impl<'a> Index<'a> {
    fn xaml(&self) -> &Xaml<'a> {
        self.xaml.get_or_init(|| {
            let mut xaml = Xaml::default();
            for file in (0..self.input.files.len() as u32).filter(|&file| self.is_xaml(file)) {
                let Some(surface) = self.surface(file) else {
                    continue;
                };
                let base = self.base[file as usize];
                for (local, symbol) in (0_u32..).zip(&surface.symbols) {
                    if symbol.kind() == SymKind::Const && symbol.exported {
                        let key = symbol.name.to_string();
                        xaml.keys.entry(key).or_default().push(base + local);
                    }
                }
                let lines = surface.source_identity(SourceIdentityKind::XamlParts, 0);
                for line in lines.unwrap_or("").lines() {
                    match line.split_once('\t') {
                        Some(("merged", source)) => {
                            xaml.merged.entry(file).or_default().push(source);
                        }
                        Some(("assembly", rest)) => {
                            let known = xaml.assemblies.entry(file).or_default();
                            known.extend(rest.split_once('\t'));
                        }
                        None if line == "application" => xaml.applications.push(file),
                        _ => {}
                    }
                }
            }
            xaml
        })
    }

    pub(super) fn is_xaml(&self, file: u32) -> bool {
        self.input.files[file as usize].file_type == Some(FileType::Xaml)
    }

    /// The file behind a `Source`: `ms-appx:///`, `avares://`, `/Assembly;component/`, rooted or
    /// relative.
    fn xaml_file(&self, file: u32, value: &str) -> Option<u32> {
        let path = self.input.files[file as usize].path.as_str();
        let project = self.application(path);
        let value = value.trim().replace('\\', "/");
        let value = value
            .strip_prefix("pack://application:,,,")
            .unwrap_or(&value);
        let find = |path: String| self.path_index.get(normalize_path(&path).as_str()).copied();
        if let Some(rest) = value.strip_prefix("ms-appx:///") {
            return find(format!("{project}{rest}"));
        }
        let other = value
            .strip_prefix("avares://")
            .and_then(|rest| rest.split_once('/'))
            .or_else(|| value.trim_start_matches('/').split_once(";component/"));
        if let Some((assembly, rest)) = other {
            let home = self.assembly_folder(file, assembly)?;
            return find(format!("{home}{rest}"));
        }
        if value.contains("://") {
            return None;
        }
        if let Some(rest) = value.strip_prefix('/') {
            return find(format!("{project}{rest}"));
        }
        find(format!("{}{value}", folder(path)))
            .or_else(|| find(format!("{project}{value}")))
            .or_else(|| {
                // MAUI flattens the images of a project; an SVG is asked for as PNG.
                let stem = value.rsplit_once('.').map_or(value, |(stem, _)| stem);
                ["png", "svg", "jpg"]
                    .iter()
                    .find_map(|ending| find(format!("{project}Resources/Images/{stem}.{ending}")))
            })
    }

    /// The folder of the project that makes an assembly: the own one or one that it references.
    fn assembly_folder(&self, file: u32, assembly: &str) -> Option<String> {
        let own = self.application(&self.input.files[file as usize].path);
        let named = |folder: &&str| {
            let folder = folder.trim_end_matches('/');
            folder.rsplit('/').next() == Some(assembly)
                || ["csproj", "vbproj", "fsproj"].iter().any(|ending| {
                    let project = format!("{folder}/{assembly}.{ending}");
                    self.path_index
                        .contains_key(project.trim_start_matches('/'))
                })
        };
        std::iter::once(own)
            .chain(self.dotnet_projects.referenced_folders(file))
            .find(named)
            .map(|folder| match folder.trim_end_matches('/') {
                "" => String::new(),
                folder => format!("{folder}/"),
            })
    }

    /// Whether the assembly that a page states for the namespace of a type is that of its project.
    fn xaml_assembly(&self, file: u32, space: &str, target: u32) -> bool {
        let known = self.xaml().assemblies.get(&file).into_iter().flatten();
        let stated = known.into_iter().find(|(known, _)| *known == space);
        let Some(folder) = stated.and_then(|(_, assembly)| self.assembly_folder(file, assembly))
        else {
            return true;
        };
        self.symbols.get(target as usize).is_none_or(|symbol| {
            let path = self.input.files[symbol.file as usize].path.as_str();
            self.application(path).trim_end_matches('/') == folder.trim_end_matches('/')
        })
    }

    /// The entry of a key in a dictionary file, then in those that it merges, the last first.
    fn xaml_entry(&self, xaml: &Xaml<'a>, file: u32, key: &str, own: bool) -> Option<u32> {
        let mut open = vec![(file, own)];
        let mut seen: Ids = Ids::new();
        while let Some((file, own)) = open.pop() {
            if seen.contains(&file) || seen.len() >= MOST_DICTIONARIES {
                continue;
            }
            seen.push(file);
            let known = xaml.keys.get(key).into_iter().flatten().copied();
            let entry = known
                .filter(|&symbol| self.symbols[symbol as usize].file == file)
                .last();
            if own && entry.is_some() {
                return entry;
            }
            let merged = xaml.merged.get(&file).into_iter().flatten();
            open.extend(merged.filter_map(|source| Some((self.xaml_file(file, source)?, true))));
        }
        None
    }

    /// The resource of a key that the page itself does not hold: its merged dictionaries, the
    /// application, else the only entry in a dictionary of the project, which is a guess.
    fn xaml_resource(&self, file: u32, key: &str) -> Outcome {
        let xaml = self.xaml();
        if let Some(found) = self.xaml_entry(xaml, file, key, false) {
            return exact(found);
        }
        let project = |file: u32| self.application(self.input.files[file as usize].path.as_str());
        let own = project(file);
        let mut applications = xaml.applications.iter().copied();
        if let Some(found) = applications
            .by_ref()
            .filter(|&other| other != file && project(other) == own)
            .find_map(|other| self.xaml_entry(xaml, other, key, true))
        {
            return exact(found);
        }
        let known: Ids = xaml
            .keys
            .get(key)
            .into_iter()
            .flatten()
            .copied()
            .filter(|&symbol| {
                let other = self.symbols[symbol as usize].file;
                let page = self.symbols[self.base[other as usize] as usize]
                    .signature
                    .starts_with("partial");
                project(other) == own && !page && other != file
            })
            .collect();
        match known.as_slice() {
            &[only] => Outcome::Targets(
                smallvec::smallvec![(only, Confidence::Inferred)],
                Confidence::Inferred,
            ),
            _ => Outcome::External,
        }
    }

    /// The declaration of a name in a line of the page.
    fn xaml_own(&self, file: u32, name: &str, line: u32) -> Outcome {
        let known = self.by_name.get(name).into_iter().flatten().copied();
        let own = known.into_iter().find(|&symbol| {
            let symbol = &self.symbols[symbol as usize];
            symbol.file == file && symbol.line == line
        });
        own.map_or(Outcome::External, exact)
    }

    /// The method of the page with the sender and the arguments of the event.
    fn xaml_handler(&self, file: u32, name: &str) -> Outcome {
        let found: Ids = self
            .members(self.base[file as usize], name)
            .into_iter()
            .filter(|&member| {
                let member = &self.symbols[member as usize];
                let list = member
                    .signature
                    .split_once('(')
                    .map_or("", |(_, list)| list);
                member.kind == SymKind::Method && top_commas(list) == 1
            })
            .collect();
        match found.as_slice() {
            &[only] => exact(only),
            _ => Outcome::External,
        }
    }

    /// What a name in the form `form` means.
    pub(super) fn xaml_name(&self, file: u32, form: &str, reference: &Ref) -> Outcome {
        let name = reference.name.as_str();
        let node = |file: Option<u32>| {
            file.map_or(Outcome::External, |file| {
                exact(self.symbols.len() as u32 + file)
            })
        };
        if let Some(line) = form.strip_prefix("own\t") {
            return self.xaml_own(file, name, line.parse().unwrap_or(0));
        }
        if let Some(rest) = form.strip_prefix("resource\t") {
            // Files that the page merges in front of its own entry in line `own`.
            let (own, files) = rest.split_once('\t').unwrap_or((rest, ""));
            let mut files = files.split('\t').filter(|source| !source.is_empty());
            let merged = files.find_map(|source| {
                let other = self.xaml_file(file, source)?;
                self.xaml_entry(self.xaml(), other, name, true)
            });
            return match (merged, own.parse()) {
                (Some(found), _) => exact(found),
                (None, Ok(line)) if line > 0 => self.xaml_own(file, name, line),
                _ => self.xaml_resource(file, name),
            };
        }
        if let Some(rest) = form.strip_prefix("handler\t") {
            // An event that the type of the element declares.
            let (written, event) = rest.split_once('\t').unwrap_or((rest, ""));
            let declares =
                self.resolve_type(file, None, None, written)
                    .is_some_and(|(types, _)| {
                        let above = types.iter().flat_map(|&owner| self.declaring_types(owner));
                        above
                            .filter_map(|owner| self.field_types.get(&(owner, event)))
                            .any(|written| {
                                ["EventHandler", "Action", "Handler"]
                                    .iter()
                                    .any(|kind| written.contains(kind))
                            })
                    });
            return match declares {
                true => self.xaml_handler(file, name),
                false => Outcome::External,
            };
        }
        match form {
            "behind" => {
                let path = &self.input.files[file as usize].path;
                let behind = [format!("{path}.cs"), format!("{path}.vb")];
                node(
                    behind
                        .iter()
                        .find_map(|path| self.path_index.get(path.as_str()).copied()),
                )
            }
            "element" => self
                .xaml_element(file, reference)
                .unwrap_or(Outcome::External),
            "file" => node(self.xaml_file(file, name).filter(|&found| found != file)),

            "handler" => self.xaml_handler(file, name),
            "extension" => {
                let types = [format!("{name}Extension"), name.to_owned()]
                    .iter()
                    .find_map(|name| self.resolve_type(file, None, None, name));
                types.map_or(Outcome::External, |(types, confidence)| {
                    pick(&types, confidence)
                })
            }
            _ => Outcome::Unresolved,
        }
    }

    /// The element that the code behind a page names: `Heading.Text = ""`.
    fn xaml_element(&self, file: u32, reference: &Ref) -> Option<Outcome> {
        let path = self.input.files[file as usize].path.as_str();
        let markup = path
            .strip_suffix(".cs")
            .filter(|path| path.ends_with("aml"))?;
        let page = *self.path_index.get(markup)?;
        let head = reference.name.as_str();
        let known = self.by_name.get(head).into_iter().flatten().copied();
        let element = known.into_iter().find(|&symbol| {
            let symbol = &self.symbols[symbol as usize];
            symbol.file == page && symbol.kind == SymKind::Var && symbol.exported
        })?;
        // The class around the name is the one of the page.
        let facts = self.facts(file)?;
        let around = std::iter::successors(reference.scope, |&scope| {
            facts.symbols.get(scope as usize)?.parent
        });
        let class = around
            .filter(|&scope| facts.symbols[scope as usize].kind().is_type())
            .map(|scope| self.base[file as usize] + scope)
            .next()?;
        let parts = self.dotnet_parts.get(&class)?;
        let hidden = self
            .binding(file, reference.scope, head, reference.line, reference.byte)
            .is_some();
        (parts.contains(&self.base[page as usize]) && !hidden).then(|| exact(element))
    }

    /// The method behind a command that a source generator writes: `SaveCommand` for `Save`.
    fn xaml_command(&self, file: u32, imports: &Imports, reference: &Ref) -> Option<Outcome> {
        let stem = reference.name.strip_suffix("Command")?;
        [format!("{stem}Async"), stem.to_owned()]
            .iter()
            .find_map(|name| {
                let method = Ref {
                    name: name.as_str().into(),
                    ..reference.clone()
                };
                let outcome =
                    self.resolve_qualified(file, imports, &method, reference.qualifier.as_deref()?);
                let Outcome::Targets(targets, _) = &outcome else {
                    return None;
                };
                let generated =
                    targets.iter().all(|&(target, _)| {
                        let method = self.symbols.get(target as usize);
                        method.is_some_and(|method| {
                            let base = self.base[method.file as usize];
                            let groups = self
                                .facts(method.file)
                                .map_or(&[][..], |facts| &facts.fields);
                            groups.iter().any(|group| {
                                base + group.owner == method.parent
                                    && group.names.iter().zip(&group.types).any(
                                        |(known, written)| {
                                            written == "IRelayCommand"
                                                && known.text() == Some(reference.name.as_str())
                                        },
                                    )
                            })
                        })
                    });
                generated.then_some(outcome)
            })
    }

    /// A type that only the code around the page states makes a binding a guess.
    pub(super) fn xaml_certainty(
        &self,
        file: u32,
        imports: &Imports,
        reference: &Ref,
        outcome: Outcome,
    ) -> Outcome {
        let head = reference.qualifier.as_deref().unwrap_or("");
        let guess = head.contains("guess_") || head.contains("page_context");
        // `clr-namespace:Shop;assembly=Shop.Core`: a type of that project only.
        let mut space = head;
        let assembly = loop {
            let known = self.xaml().assemblies.get(&file).into_iter().flatten();
            if known.into_iter().any(|(known, _)| *known == space) {
                break Some(space);
            }
            match space.rsplit_once('.') {
                Some((outer, _)) => space = outer,
                None => break None,
            }
        };
        let outcome = match (outcome, assembly) {
            (Outcome::Targets(targets, confidence), Some(space)) => {
                let kept: Targets = targets
                    .into_iter()
                    .filter(|&(target, _)| self.xaml_assembly(file, space, target))
                    .collect();
                if kept.is_empty() {
                    Outcome::External
                } else {
                    Outcome::Targets(kept, confidence)
                }
            }
            (outcome, _) => outcome,
        };
        let outcome = match outcome {
            Outcome::Targets(..) => outcome,
            _ => self
                .xaml_command(file, imports, reference)
                .unwrap_or(outcome),
        };
        match outcome {
            Outcome::Targets(targets, _) if guess => Outcome::Targets(
                targets
                    .into_iter()
                    .map(|(target, _)| (target, Confidence::Inferred))
                    .collect(),
                Confidence::Inferred,
            ),
            outcome => outcome,
        }
    }
}

/// Commas of a parameter list outside of type arguments and nested brackets.
fn top_commas(list: &str) -> usize {
    let mut depth = 0_i32;
    let mut commas = 0;
    for ch in list.chars() {
        match ch {
            '<' | '(' | '[' => depth += 1,
            ')' if depth == 0 => break,
            '>' | ')' | ']' => depth -= 1,
            ',' if depth == 0 => commas += 1,
            _ => {}
        }
    }
    commas
}
