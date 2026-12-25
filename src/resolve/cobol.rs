//! Names of COBOL, JCL and CICS (`src/extract/cobol.rs`, `src/extract/jcl.rs`). A program sees its
//! own data and paragraphs and those of its copybooks, whose names a `REPLACING` changes; a
//! copybook sees what the programs around its `COPY` see. Programs are called by name, nested ones
//! first, and jobs, transactions and maps name programs, files and screens.

use super::*;

/// Copybooks inside of copybooks that are followed.
const DEEPEST_COPY: usize = 8;
/// Programs around a copybook whose view of a name is compared.
const MOST_INCLUDERS: usize = 64;
const PROGRAMS: [&str; 5] = ["cbl", "cob", "cobol", "pco", "sqb"];

/// Declarations that a name means, and whether their copybooks are certain.
type Seen = (Ids, bool);

#[derive(Default)]
pub(super) struct Cobol<'a> {
    /// The program that declares a symbol, the node of its file for one of a copybook.
    holders: HashMap<u32, u32>,
    /// Declarations of a program or a copybook by their name in capitals.
    names: HashMap<(u32, String), Ids>,
    /// Programs and entries that a CALL reaches from everywhere.
    programs: HashMap<String, Ids>,
    /// Nested programs by the one around them.
    nested: HashMap<u32, Ids>,
    /// Copybooks of a program or a copybook.
    copies: HashMap<u32, Vec<Copy<'a>>>,
    /// Holders with the number of their COPY that brings a copybook in.
    includers: HashMap<u32, Vec<(u32, usize)>>,
    /// Files of a program by the name that JCL gives their dataset: `ASSIGN TO UT-S-NAME`.
    assigned: HashMap<(u32, String), Ids>,
    /// Files by their name without extension, in capitals.
    members: HashMap<String, Ids>,
}

#[derive(PartialEq)]
struct Copy<'a> {
    line: u32,
    /// The item whose entries follow in the copybook.
    scope: Option<u32>,
    targets: Ids,
    /// One file is meant for sure.
    certain: bool,
    rules: Vec<Rule<'a>>,
}

/// `REPLACING ==old== BY ==new==`: a part of names, their start, their end or whole words.
#[derive(PartialEq)]
struct Rule<'a> {
    mode: u8,
    old: &'a str,
    new: &'a str,
}

impl<'a> Rule<'a> {
    fn read(text: &'a str) -> Option<Self> {
        let mode = *text.as_bytes().first()?;
        let marked = matches!(mode, b'=' | b'<' | b'>');
        let (old, new) = text[usize::from(marked)..].split_once('=')?;
        Some(Self {
            mode: if marked { mode } else { 0 },
            old,
            new,
        })
    }

    /// A name of the copybook as the program sees it.
    fn forward(&self, name: &str) -> Option<String> {
        self.changed(name, self.old, self.new)
    }

    /// The name in the copybook that the program sees as `name`.
    fn backward(&self, name: &str) -> Option<String> {
        self.changed(name, self.new, self.old)
    }

    fn changed(&self, name: &str, old: &str, new: &str) -> Option<String> {
        match self.mode {
            b'=' => (name == old).then(|| new.to_owned()),
            b'<' => name.strip_prefix(old).map(|rest| format!("{new}{rest}")),
            b'>' => name.strip_suffix(old).map(|rest| format!("{rest}{new}")),
            _ if old.is_empty() => Some(format!("{new}{name}")),
            _ => name.contains(old).then(|| name.replacen(old, new, 1)),
        }
    }
}

/// A name with the groups that it states and what it must be.
#[derive(Clone, Copy)]
struct Wanted<'n> {
    name: &'n str,
    qualifiers: &'n [&'n str],
    sort: Sort,
}

/// What a name must be.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Sort {
    Data,
    Label,
}

impl Sort {
    fn fits(self, kind: SymKind) -> bool {
        match self {
            Self::Data => matches!(kind, SymKind::Var | SymKind::Const),
            Self::Label => kind == SymKind::Fn,
        }
    }
}

/// `ORDFILE` of `SELECT ORDER-FILE ASSIGN TO UT-S-ORDFILE`.
fn assigned_name(signature: &str) -> Option<String> {
    let upper = signature.to_ascii_uppercase();
    let (_, target) = upper.strip_prefix("SELECT ")?.split_once(" ASSIGN ")?;
    let words = ["TO", "IS", "EXTERNAL", "DYNAMIC"];
    let target = target.split(' ').find(|word| !words.contains(word))?;
    let target = target.trim_matches(['"', '\'']);
    target.rsplit('-').next().map(str::to_owned)
}

/// How the declaration of a resource of CICS starts.
fn cics_kind(form: &str) -> &'static str {
    match form {
        "transaction" => "TRANSACTION",
        "map" => "DFHMDI",
        "mapset" => "DFHMSD",
        _ => "FILE",
    }
}

fn stem(path: &str) -> (&str, &str) {
    let name = path.rsplit('/').next().unwrap_or(path);
    name.rsplit_once('.').unwrap_or((name, ""))
}

impl<'a> Index<'a> {
    fn cobol(&self) -> &Cobol<'a> {
        self.cobol.get_or_init(|| self.read_cobol())
    }

    fn read_cobol(&self) -> Cobol<'a> {
        let mut cobol = Cobol::default();
        let nodes = self.symbols.len() as u32;
        for (file, record) in (0_u32..).zip(self.input.files.iter()) {
            let (stem, extension) = stem(&record.path);
            // A member of a library can have no extension.
            let member = record.file_type == Some(FileType::Cobol)
                || extension.is_empty() && matches!(record.file_type, None | Some(FileType::Text));
            if member {
                let member = cobol.members.entry(stem.to_ascii_uppercase()).or_default();
                member.push(file);
            }
            if record.file_type != Some(FileType::Cobol) {
                continue;
            }
            let count = self.surface(file).map_or(0, |it| it.symbols.len()) as u32;
            let base = self.base[file as usize];
            for symbol in base..base + count {
                let named = &self.symbols[symbol as usize];
                let name = named.name.to_ascii_uppercase();
                // Groups and programs stand in front of what they hold.
                let around = cobol.holders.get(&named.parent).copied();
                let holder = around.unwrap_or(nodes + file);
                if named.kind == SymKind::Mod {
                    cobol.holders.insert(symbol, symbol);
                    if named.parent == NONE {
                        cobol.programs.entry(name).or_default().push(symbol);
                    } else {
                        cobol.nested.entry(named.parent).or_default().push(symbol);
                    }
                    continue;
                }
                cobol.holders.insert(symbol, holder);
                let entry =
                    named.kind == SymKind::Fn && self.cobol_signature(symbol).starts_with("ENTRY");
                if let Some(dataset) = assigned_name(self.cobol_signature(symbol)) {
                    let known = cobol.assigned.entry((holder, dataset)).or_default();
                    known.push(symbol);
                }
                if entry {
                    cobol.programs.entry(name).or_default().push(symbol);
                } else {
                    cobol.names.entry((holder, name)).or_default().push(symbol);
                }
            }
        }
        for file in 0..self.input.files.len() as u32 {
            let Some(lines) = self
                .surface(file)
                .and_then(|surface| surface.source_identity(SourceIdentityKind::CobolCopies, 0))
            else {
                continue;
            };
            for line in lines.lines() {
                let mut parts = line.splitn(5, '\t');
                let mut part = || parts.next().unwrap_or("");
                let (name, line, scope, program, rules) = (part(), part(), part(), part(), part());
                let base = self.base[file as usize];
                let global = |local: &str| local.parse::<u32>().ok().map(|local| base + local);
                let holder = global(program).unwrap_or(nodes + file);
                let (targets, certain) = self.cobol_member(&cobol, file, name);
                let copy = Copy {
                    line: line.parse().unwrap_or(0),
                    scope: global(scope),
                    targets,
                    certain,
                    rules: rules.split('|').filter_map(Rule::read).collect(),
                };
                let known = cobol.copies.entry(holder).or_default();
                // The same text once more declares nothing new.
                let again = known.iter().any(|other| {
                    other.targets == copy.targets
                        && other.rules == copy.rules
                        && other.scope == copy.scope
                });
                if again {
                    continue;
                }
                for &target in &copy.targets {
                    let around = cobol.includers.entry(target).or_default();
                    around.push((holder, known.len()));
                }
                known.push(copy);
            }
        }
        cobol
    }

    /// The signature, which names of several words keep in the facts alone.
    fn cobol_signature(&self, symbol: u32) -> &str {
        let file = self.symbols[symbol as usize].file;
        let local = symbol - self.base[file as usize];
        self.surface(file)
            .and_then(|surface| surface.symbols.get(local as usize))
            .map_or("", |symbol| symbol.signature.as_str())
    }

    /// The files that a COPY or an INCLUDE names, `LIB/NAME` with a library or a folder: copybooks
    /// before programs, the own folder first.
    fn cobol_member(&self, cobol: &Cobol<'a>, file: u32, name: &str) -> Seen {
        let (library, member) = name.rsplit_once('/').unwrap_or(("", name));
        let wanted = member.to_ascii_uppercase();
        let short = wanted
            .rsplit_once('.')
            .map_or(wanted.as_str(), |(stem, _)| stem);
        let found = cobol
            .members
            .get(&wanted)
            .or_else(|| cobol.members.get(short));
        let path = |file: u32| self.input.files[file as usize].path.as_str();
        let mut found: Ids = found
            .into_iter()
            .flatten()
            .copied()
            .filter(|&found| found != file)
            .collect();
        // A text of the same name is a copybook only if no source is.
        let source =
            |file: &u32| self.input.files[*file as usize].file_type == Some(FileType::Cobol);
        if found.iter().any(source) {
            found.retain(|file| source(file));
        }
        let copybook = |file: &u32| {
            let (_, extension) = stem(path(*file));
            !PROGRAMS
                .iter()
                .any(|known| extension.eq_ignore_ascii_case(known))
        };
        if found.iter().any(copybook) {
            found.retain(|file| copybook(file));
        }
        let own = folder(path(file));
        if !library.is_empty() {
            let beside = normalize_path(&format!("{own}{library}"));
            let last = library.rsplit('/').next().unwrap_or(library);
            let stated = |file: &u32| {
                let holder = folder(path(*file)).trim_end_matches('/');
                holder == beside
                    || holder
                        .rsplit('/')
                        .next()
                        .is_some_and(|name| name.eq_ignore_ascii_case(last))
            };
            let certain = found.iter().any(stated);
            if certain {
                found.retain(|file| stated(file));
            }
            let one = found.len() == 1;
            return (found, certain && one);
        }
        if found.iter().any(|&file| folder(path(file)) == own) {
            found.retain(|file| folder(path(*file)) == own);
        }
        let one = found.len() == 1;
        (found, one)
    }

    /// The program or the copybook that a reference stands in.
    fn cobol_holder(&self, cobol: &Cobol<'a>, file: u32, reference: &Ref) -> u32 {
        let scope = reference
            .scope
            .map(|scope| self.base[file as usize] + scope);
        scope
            .and_then(|scope| cobol.holders.get(&scope).copied())
            .unwrap_or(self.symbols.len() as u32 + file)
    }

    /// Whether the groups around an item bear the qualifiers, the inner ones first; `outer` are
    /// those around the COPY of its copybook.
    fn cobol_qualified(&self, symbol: u32, outer: &[String], qualifiers: &[&str]) -> bool {
        let mut wanted = qualifiers.iter();
        let mut next = wanted.next();
        let mut above = self.symbols[symbol as usize].parent;
        while let Some(name) = next
            && above != NONE
        {
            let group = &self.symbols[above as usize];
            if group.name.eq_ignore_ascii_case(name) {
                next = wanted.next();
            }
            above = group.parent;
        }
        for group in outer {
            if next.is_some_and(|name| group.eq_ignore_ascii_case(name)) {
                next = wanted.next();
            }
        }
        next.is_none()
    }

    /// The declarations of a name in a program or a copybook and in what it copies.
    fn cobol_visible(
        &self,
        cobol: &Cobol<'a>,
        holder: u32,
        wanted: Wanted<'_>,
        outer: &[String],
        depth: usize,
    ) -> Seen {
        let Wanted {
            name,
            qualifiers,
            sort,
        } = wanted;
        let own = cobol.names.get(&(holder, name.to_owned()));
        let mut found: Ids = own
            .into_iter()
            .flatten()
            .copied()
            .filter(|&symbol| {
                sort.fits(self.symbols[symbol as usize].kind)
                    && self.cobol_qualified(symbol, outer, qualifiers)
            })
            .take(MOST_INCLUDERS + 1)
            .collect();
        let mut certain = true;
        if depth == DEEPEST_COPY {
            return (found, certain);
        }
        for copy in cobol.copies.get(&holder).into_iter().flatten() {
            if found.len() > MOST_INCLUDERS {
                break;
            }
            // Names that the copybook can have for this one.
            let mut names = vec![name.to_owned()];
            names.extend(copy.rules.iter().filter_map(|rule| rule.backward(name)));
            let mut around: Vec<String> = Vec::new();
            let mut group = copy.scope;
            while let Some(symbol) = group.filter(|&symbol| symbol != NONE) {
                around.push(self.symbols[symbol as usize].name.to_ascii_uppercase());
                group = Some(self.symbols[symbol as usize].parent);
            }
            around.extend(outer.iter().cloned());
            for &target in &copy.targets {
                for name in &names {
                    // A word that a rule replaces is no name any more.
                    let gone = copy
                        .rules
                        .iter()
                        .any(|rule| rule.forward(name).is_some_and(|seen| seen != names[0]));
                    if gone {
                        continue;
                    }
                    let inner = Wanted { name, ..wanted };
                    let node = self.symbols.len() as u32 + target;
                    let (seen, sure) = self.cobol_visible(cobol, node, inner, &around, depth + 1);
                    if !seen.is_empty() {
                        certain &= sure && copy.certain;
                    }
                    for symbol in seen {
                        if !found.contains(&symbol) {
                            found.push(symbol);
                        }
                    }
                }
            }
        }
        (found, certain)
    }

    /// The declarations that a name in a program or a copybook means.
    fn cobol_find(&self, cobol: &Cobol<'a>, holder: u32, wanted: Wanted<'_>, depth: usize) -> Seen {
        let nodes = self.symbols.len() as u32;
        let mut seen = self.cobol_visible(cobol, holder, wanted, &[], 0);
        // Names of a program around it, as far as they are global.
        let mut program = holder;
        while seen.0.is_empty() && wanted.sort == Sort::Data && program < nodes {
            program = self.symbols[program as usize].parent;
            if program == NONE {
                break;
            }
            seen = self.cobol_visible(cobol, program, wanted, &[], 0);
            seen.0.retain(|&mut symbol| {
                std::iter::successors(Some(symbol), |&symbol| {
                    Some(self.symbols[symbol as usize].parent).filter(|&parent| parent != NONE)
                })
                .any(|symbol| {
                    let signature = self.cobol_signature(symbol);
                    signature
                        .split(' ')
                        .any(|word| word.eq_ignore_ascii_case("GLOBAL"))
                })
            });
        }
        if !seen.0.is_empty() || holder < nodes || depth == DEEPEST_COPY {
            return seen;
        }
        // A copybook: what the programs around it see.
        let (mut found, mut certain) = (Ids::new(), true);
        let includers = cobol.includers.get(&(holder - nodes)).into_iter().flatten();
        for &(includer, copy) in includers.take(MOST_INCLUDERS) {
            let copy = &cobol.copies[&includer][copy];
            let name = wanted.name;
            let forward = copy.rules.iter().find_map(|rule| rule.forward(name));
            let name = forward.as_deref().unwrap_or(name);
            let (seen, sure) =
                self.cobol_find(cobol, includer, Wanted { name, ..wanted }, depth + 1);
            certain &= sure && copy.certain;
            for symbol in seen {
                if !found.contains(&symbol) {
                    found.push(symbol);
                }
            }
        }
        (found, certain)
    }

    /// The paragraphs or sections of a name; of several the one in the section of the statement.
    fn cobol_labels(&self, cobol: &Cobol<'a>, file: u32, reference: &Ref, path: &str) -> Seen {
        let mut parts = path.split('.');
        let name = parts.next().unwrap_or("");
        let qualifiers: Vec<&str> = parts.collect();
        let wanted = Wanted {
            name,
            qualifiers: &qualifiers,
            sort: Sort::Label,
        };
        let holder = self.cobol_holder(cobol, file, reference);
        let (mut found, certain) = self.cobol_find(cobol, holder, wanted, 0);
        if found.len() > 1
            && qualifiers.is_empty()
            && let Some(scope) = reference.scope
        {
            let scope = self.base[file as usize] + scope;
            let parent = self.symbols[scope as usize].parent;
            let near = |symbol: &u32| {
                let own = self.symbols[*symbol as usize].parent;
                own == scope || own == parent
            };
            if found.iter().any(near) {
                found.retain(|symbol| near(symbol));
            }
        }
        (found, certain)
    }

    /// The programs that a CALL names: nested ones, common ones of the programs around, then all.
    fn cobol_called(&self, cobol: &Cobol<'a>, file: u32, holder: u32, name: &str) -> Ids {
        let name = name.to_ascii_uppercase();
        let nodes = self.symbols.len() as u32;
        let mut around = holder;
        while around < nodes {
            let nested = cobol.nested.get(&around).into_iter().flatten().copied();
            let found = nested.into_iter().find(|&program| {
                program != holder
                    && self.symbols[program as usize]
                        .name
                        .eq_ignore_ascii_case(&name)
                    && (around == holder || self.cobol_signature(program).ends_with(" COMMON"))
            });
            if let Some(found) = found {
                return smallvec::smallvec![found];
            }
            around = self.symbols[around as usize].parent;
        }
        let mut found = cobol.programs.get(&name).cloned().unwrap_or_default();
        self.retain_nearest(file, &mut found);
        found
    }

    /// What a name in the form `form` means.
    pub(super) fn cobol_name(&self, file: u32, form: &str, reference: &Ref) -> Outcome {
        let cobol = self.cobol();
        let name = reference.name.as_str();
        let (form, inferred) = form
            .strip_suffix('?')
            .map_or((form, false), |form| (form, true));
        let settled = |(found, certain): Seen| {
            if found.is_empty() {
                return Outcome::External;
            }
            // Every program around a copybook can mean another item.
            if found.len() > MOST_INCLUDERS {
                return Outcome::Ambiguous;
            }
            let confidence = if found.len() > 1 || inferred || !certain {
                Confidence::Inferred
            } else {
                Confidence::Exact
            };
            Outcome::Targets(
                found.into_iter().map(|found| (found, confidence)).collect(),
                confidence,
            )
        };
        let outcome = |found: Ids| settled((found, true));
        let (form, rest) = form.split_once(['.', '\t']).unwrap_or((form, ""));
        let line = reference.line;
        let holder = self.cobol_holder(cobol, file, reference);
        let qualifiers: Vec<&str> = rest.split('.').filter(|part| !part.is_empty()).collect();
        let resource = |kind: &str, name: &str| -> Ids {
            let name = name.to_ascii_uppercase();
            let mut found: Ids = self
                .by_cics
                .get_or_init(|| self.cics_resources())
                .get(&name)
                .into_iter()
                .flatten()
                .copied()
                .filter(|&symbol| self.cobol_signature(symbol).starts_with(kind))
                .collect();
            self.retain_nearest(file, &mut found);
            found
        };
        match form {
            "data" => settled(self.cobol_find(
                cobol,
                holder,
                Wanted {
                    name,
                    qualifiers: &qualifiers,
                    sort: Sort::Data,
                },
                0,
            )),
            // The item in front of this one.
            "redefines" => {
                let known = cobol.names.get(&(holder, name.to_owned()));
                let before = known.into_iter().flatten().copied().filter(|&symbol| {
                    let symbol = &self.symbols[symbol as usize];
                    Sort::Data.fits(symbol.kind) && symbol.line <= line
                });
                let last = before.max_by_key(|&symbol| self.symbols[symbol as usize].line);
                outcome(last.into_iter().collect())
            }
            "label" => {
                let path = if rest.is_empty() {
                    name.to_owned()
                } else {
                    format!("{name}.{rest}")
                };
                settled(self.cobol_labels(cobol, file, reference, &path))
            }
            "range" => {
                // `range.SECTION\tSTOP.SECTION`
                let (section, stop) = if rest.contains('\t') {
                    rest.split_once('\t').unwrap_or(("", rest))
                } else {
                    ("", rest)
                };
                let path = if section.is_empty() {
                    name.to_owned()
                } else {
                    format!("{name}.{section}")
                };
                let (first, one) = self.cobol_labels(cobol, file, reference, &path);
                let (last, other) = self.cobol_labels(cobol, file, reference, stop);
                let (&[from], &[to]) = (first.as_slice(), last.as_slice()) else {
                    return outcome(first.into_iter().chain(last).collect());
                };
                let certain = one && other;
                let targets = self.cobol_between(cobol, from, to, certain);
                let whole = targets
                    .iter()
                    .all(|&(_, confidence)| confidence == Confidence::Exact);
                let confidence = if whole {
                    Confidence::Exact
                } else {
                    Confidence::Inferred
                };
                Outcome::Targets(targets, confidence)
            }
            "call" | "run" => {
                let mut found = self.cobol_called(cobol, file, holder, name);
                if found.is_empty() {
                    // A function of C that the linker sees.
                    let foreign = |symbol: &u32| {
                        let symbol = &self.symbols[*symbol as usize];
                        symbol.kind == SymKind::Fn
                            && !symbol.signature.starts_with("static ")
                            && matches!(
                                self.file_type(symbol.file),
                                Some(FileType::C | FileType::Cpp)
                            )
                    };
                    let known = self.by_name.get(name).into_iter().flatten().copied();
                    found.extend(known.filter(foreign));
                }
                outcome(found)
            }
            // The value that a copybook gives the variable: a guess, as something can change it.
            _ if form.ends_with("variable") => {
                let kind = form.trim_end_matches("variable");
                let (values, _) = self.cobol_find(
                    cobol,
                    holder,
                    Wanted {
                        name,
                        qualifiers: &qualifiers,
                        sort: Sort::Data,
                    },
                    0,
                );
                let found: Vec<(u32, Confidence)> = values
                    .into_iter()
                    .filter_map(|variable| {
                        let signature = self.cobol_signature(variable);
                        let (_, value) = signature
                            .split_once("VALUE ")
                            .or_else(|| signature.split_once("value "))?;
                        let quote = value.chars().find(|ch| matches!(ch, '"' | '\''))?;
                        value.split(quote).nth(1).map(str::trim)
                    })
                    .flat_map(|named| match kind {
                        "call" => self.cobol_called(cobol, file, holder, named),
                        kind => resource(cics_kind(kind), named),
                    })
                    .map(|found| (found, Confidence::Inferred))
                    .collect();
                if found.is_empty() {
                    return Outcome::External;
                }
                Outcome::Targets(found.into_iter().collect(), Confidence::Inferred)
            }
            "copy" => {
                let nodes = self.symbols.len() as u32;
                let (files, certain) = self.cobol_member(cobol, file, name);
                settled((
                    files.into_iter().map(|file| nodes + file).collect(),
                    certain,
                ))
            }
            "transaction" | "map" | "mapset" | "cicsfile" => {
                outcome(resource(cics_kind(form), name))
            }
            "proc" => {
                // A procedure inside of a job is seen by that job alone.
                let mut found = resource("PROC", name);
                found.retain(|symbol| {
                    let symbol = &self.symbols[*symbol as usize];
                    symbol.parent == NONE || symbol.file == file
                });
                if !found.is_empty() {
                    return outcome(found);
                }
                outcome(self.cobol_job_member(cobol, file, name, true))
            }
            "member" => outcome(self.cobol_job_member(cobol, file, name, rest == "jcl")),
            // `//ORDFILE DD` of a step that runs one of the programs in `rest`.
            "dd" => {
                let mut found = Ids::new();
                for program in rest.split(',') {
                    let programs = self.cobol_called(cobol, file, holder, program);
                    let &[program] = programs.as_slice() else {
                        continue;
                    };
                    let selects = cobol.assigned.get(&(program, name.to_owned()));
                    found.extend(selects.into_iter().flatten().copied());
                }
                outcome(found)
            }
            _ => Outcome::Unresolved,
        }
    }

    /// The labels from one to another in the order of the program, copybooks between them included.
    fn cobol_between(&self, cobol: &Cobol<'a>, from: u32, to: u32, certain: bool) -> Targets {
        let sure = |certain: bool| {
            if certain {
                Confidence::Exact
            } else {
                Confidence::Inferred
            }
        };
        let (first, last) = (&self.symbols[from as usize], &self.symbols[to as usize]);
        if first.file != last.file || first.line > last.line {
            return [(from, sure(certain)), (to, sure(certain))]
                .into_iter()
                .collect();
        }
        let labels = |file: u32| {
            let base = self.base[file as usize];
            let count = self.surface(file).map_or(0, |it| it.symbols.len()) as u32;
            (base..base + count).filter(|&symbol| {
                self.symbols[symbol as usize].kind == SymKind::Fn
                    && !self.cobol_signature(symbol).starts_with("ENTRY")
            })
        };
        let mut found: Targets = labels(first.file)
            .filter(|&symbol| {
                let line = self.symbols[symbol as usize].line;
                first.line <= line && line <= last.line
            })
            .map(|symbol| (symbol, sure(certain)))
            .collect();
        let holder = cobol.holders.get(&from);
        for copy in holder
            .and_then(|holder| cobol.copies.get(holder))
            .into_iter()
            .flatten()
        {
            if copy.line > first.line && copy.line < last.line {
                for &target in &copy.targets {
                    let certain = certain && copy.certain;
                    found.extend(labels(target).map(|symbol| (symbol, sure(certain))));
                }
            }
        }
        found
    }

    /// A member of a source library that a job names: its program, else its file.
    fn cobol_job_member(&self, cobol: &Cobol<'a>, file: u32, name: &str, job: bool) -> Ids {
        let nodes = self.symbols.len() as u32;
        let mut found: Ids = (0_u32..)
            .zip(self.input.files.iter())
            .filter(|(_, record)| {
                let fits = if job {
                    record.file_type == Some(FileType::Jcl)
                } else {
                    record.file_type == Some(FileType::Cobol)
                };
                fits && stem(&record.path).0.eq_ignore_ascii_case(name)
            })
            .map(|(file, _)| {
                let base = self.base[file as usize];
                let program = cobol.holders.contains_key(&base)
                    && self.symbols[base as usize].kind == SymKind::Mod;
                if program { base } else { nodes + file }
            })
            .collect();
        if found.len() > 1 {
            // Labs side by side hold members of the same name.
            let path = |node: u32| {
                let file = node
                    .checked_sub(nodes)
                    .unwrap_or_else(|| self.symbols[node as usize].file);
                self.input.files[file as usize].path.as_str()
            };
            let own = self.input.files[file as usize].path.as_str();
            let shared = |node: u32| {
                own.split('/')
                    .zip(path(node).split('/'))
                    .take_while(|(one, other)| one == other)
                    .count()
            };
            let most = found.iter().map(|&node| shared(node)).max();
            found.retain(|node| Some(shared(*node)) == most);
        }
        found
    }

    /// Jobs, procedures, maps and definitions of CICS by their name in capitals.
    fn cics_resources(&self) -> HashMap<String, Ids> {
        let mut resources: HashMap<String, Ids> = HashMap::default();
        for (at, symbol) in (0_u32..).zip(self.symbols.iter()) {
            if matches!(
                self.file_type(symbol.file),
                Some(FileType::Jcl | FileType::Cics)
            ) {
                let name = symbol.name.to_ascii_uppercase();
                resources.entry(name).or_default().push(at);
            }
        }
        resources
    }
}
