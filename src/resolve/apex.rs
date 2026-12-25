//! What an Apex use names. `repo.next.load(id)` is followed from type to type through fields,
//! results, collections and base classes, and of several overloads the one whose parameters take the
//! arguments is called (`src/extract/apex.rs` reads the declarations). Names ignore case. A value
//! whose type is not known names nothing: most of those belong to the platform.

use super::modules::parent_dir;
use super::salesforce::Salesforce;
use super::*;

/// Nested expressions, types and base classes; longer chains are a cycle.
const DEPTH: usize = 40;
/// More overloads or overrides than an answer names.
const SEVERAL: usize = 4;

#[derive(Default)]
pub(super) struct Apex<'a> {
    classes: Vec<Class<'a>>,
    /// Classes outside of others per name; packages of one tree can repeat a name.
    top: HashMap<&'a str, Vec<usize>>,
    by_path: HashMap<(u32, &'a str), usize>,
    methods: Vec<Method<'a>>,
    /// Triggers per object.
    triggers: HashMap<&'a str, Vec<Trigger<'a>>>,
    /// Classes that extend or implement one directly.
    children: HashMap<usize, Vec<usize>>,
    /// Folder per Apex file.
    folders: HashMap<u32, &'a str>,
    salesforce: Salesforce,
}

struct Class<'a> {
    file: u32,
    symbol: Option<u32>,
    name: &'a str,
    outer: Option<usize>,
    kind: &'a str,
    written: Vec<&'a str>,
    /// The class behind `extends` as it is written, and in the tree.
    extends: &'a str,
    base: Option<usize>,
    /// What the tree declares of `written`.
    bases: Vec<usize>,
    methods: HashMap<&'a str, Vec<usize>>,
    values: HashMap<&'a str, Value<'a>>,
    nested: HashMap<&'a str, usize>,
}

#[derive(Clone, Copy)]
struct Value<'a> {
    symbol: Option<u32>,
    /// Empty for a value of an enumeration.
    written: &'a str,
}

struct Method<'a> {
    symbol: Option<u32>,
    class: usize,
    name: &'a str,
    parameters: Vec<&'a str>,
    result: &'a str,
    /// Whether a class below can put another one in its place.
    open: bool,
    invocable: bool,
}

struct Trigger<'a> {
    symbol: Option<u32>,
    events: &'a str,
}

/// What a call can mean.
#[derive(Default)]
struct Called<'t> {
    methods: Vec<usize>,
    /// Whether a class below the stated one can answer.
    below: bool,
    /// The type in front of the name, and the name.
    of: Option<Type>,
    name: &'t str,
}

/// Where a name stands: the file and the class.
type Place = (u32, Option<usize>);

#[derive(Clone, Debug, PartialEq)]
enum Type {
    Class(usize),
    /// A type of the platform or an object: `string`, `account`.
    Platform(String),
    /// `list`, `set`, `map` and their like with the types inside.
    Generic(String, Vec<Option<Type>>),
    /// Rows of a query: a list or one row.
    Query(String),
    Null,
    /// The type itself: `Shop` in `Shop.open()`.
    Name(Box<Type>),
    Super(usize),
}

const NUMBERS: [&str; 4] = ["integer", "long", "double", "decimal"];

fn number(name: &str) -> Option<usize> {
    NUMBERS.iter().position(|number| *number == name)
}

/// How a value fits a parameter.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Fit {
    /// 0 for the same type, more for a conversion.
    Costs(u32),
    No,
    /// A type is declared nowhere in the tree.
    Unknown,
}

fn platform(name: &str) -> Type {
    Type::Platform(name.to_owned())
}

/// The parts of `(op part ..)`.
fn parts(text: &str) -> Vec<&str> {
    split(text, b' ', b'(', b')')
}

fn split(text: &str, separator: u8, open: u8, close: u8) -> Vec<&str> {
    let (mut parts, mut depth, mut from) = (Vec::new(), 0usize, 0);
    for (at, byte) in text.bytes().enumerate() {
        if byte == open {
            depth += 1;
        } else if byte == close {
            depth = depth.saturating_sub(1);
        } else if byte == separator && depth == 0 {
            parts.push(&text[from..at]);
            from = at + 1;
        }
    }
    parts.push(&text[from..]);
    parts
}

fn list(text: &str) -> Vec<&str> {
    if text.is_empty() {
        Vec::new()
    } else {
        text.split(';').collect()
    }
}

impl<'a> Index<'a> {
    fn apex(&self) -> &Apex<'a> {
        self.apex.get_or_init(|| {
            let mut apex = Apex {
                salesforce: self.read_salesforce(),
                ..Apex::default()
            };
            for file in 0..self.input.files.len() as u32 {
                if self.file_type(file) == Some(FileType::Apex) {
                    let path = self.input.files[file as usize].path.as_str();
                    apex.folders.insert(file, parent_dir(path));
                }
                if self.file_type(file) == Some(FileType::Apex)
                    && let Some(declarations) = self.facts(file).and_then(|facts| {
                        facts.source_identity(SourceIdentityKind::ApexDeclarations, 0)
                    })
                {
                    self.read_apex(file, declarations, &mut apex);
                }
            }
            apex.finish();
            apex
        })
    }

    fn read_apex(&self, file: u32, declarations: &'a str, apex: &mut Apex<'a>) {
        for line in declarations.lines() {
            let mut fields = line.split('\t');
            let mark = fields.next().unwrap_or_default();
            let [path, second, third, fourth, fifth, sixth] =
                std::array::from_fn(|_| fields.next().unwrap_or_default());
            if mark == "G" {
                let trigger = Trigger {
                    symbol: self.apex_symbol(file, second, path),
                    events: fourth,
                };
                apex.triggers.entry(third).or_default().push(trigger);
                continue;
            }
            if mark == "C" {
                let (outer, name) = match path.rsplit_once('.') {
                    Some((outer, name)) => (apex.by_path.get(&(file, outer)).copied(), name),
                    None => (None, path),
                };
                let at = apex.classes.len();
                match outer {
                    Some(outer) => drop(apex.classes[outer].nested.insert(name, at)),
                    None => apex.top.entry(name).or_default().push(at),
                }
                apex.by_path.insert((file, path), at);
                apex.classes.push(Class {
                    file,
                    symbol: self.apex_symbol(file, second, name),
                    name,
                    outer,
                    kind: third,
                    written: list(fourth),
                    extends: fifth,
                    base: None,
                    bases: Vec::new(),
                    methods: HashMap::default(),
                    values: HashMap::default(),
                    nested: HashMap::default(),
                });
                continue;
            }
            // The methods of a script stand in no class.
            if path.is_empty() && !apex.by_path.contains_key(&(file, path)) {
                apex.by_path.insert((file, path), apex.classes.len());
                apex.classes.push(Class {
                    file,
                    symbol: None,
                    name: "",
                    outer: None,
                    kind: "script",
                    written: Vec::new(),
                    extends: "",
                    base: None,
                    bases: Vec::new(),
                    methods: HashMap::default(),
                    values: HashMap::default(),
                    nested: HashMap::default(),
                });
            }
            let Some(&class) = apex.by_path.get(&(file, path)) else {
                continue;
            };
            let symbol = self.apex_symbol(file, third, second);
            match mark {
                "M" => {
                    let at = apex.methods.len();
                    apex.methods.push(Method {
                        symbol,
                        class,
                        name: second,
                        parameters: list(fifth),
                        result: fourth,
                        invocable: sixth.ends_with("invocable"),
                        open: sixth.split(',').any(|word| {
                            matches!(word, "virtual" | "abstract" | "open" | "override")
                        }),
                    });
                    apex.classes[class]
                        .methods
                        .entry(second)
                        .or_default()
                        .push(at);
                }
                "V" | "E" => {
                    let value = Value {
                        symbol,
                        written: fourth,
                    };
                    apex.classes[class].values.insert(second, value);
                }
                _ => {}
            }
        }
    }

    fn apex_symbol(&self, file: u32, line: &str, name: &str) -> Option<u32> {
        let line: u32 = line.parse().ok()?;
        let symbols = &self.facts(file)?.symbols;
        let from = symbols.partition_point(|symbol| symbol.line < line);
        symbols[from..]
            .iter()
            .take_while(|symbol| symbol.line == line)
            .position(|symbol| symbol.name.eq_ignore_ascii_case(name))
            .map(|at| self.base[file as usize] + (from + at) as u32)
    }

    pub(super) fn apex_use(&self, file: u32, reference: &Ref, line: &str) -> Outcome {
        self.apex_target(file, reference, line)
            .unwrap_or(Outcome::External)
    }

    fn apex_target(&self, file: u32, reference: &Ref, line: &str) -> Option<Outcome> {
        let mut fields = line.split('\t');
        let class = fields.next().unwrap_or_default();
        let mode = fields.next().unwrap_or_default();
        let callee = fields.next().unwrap_or_default();
        let (apex, salesforce) = (self.apex(), self.salesforce());
        let place = (file, apex.by_path.get(&(file, class)).copied());
        match mode {
            "t" => {
                let name = callee.split('<').next().unwrap_or(callee);
                match apex.class_named(place, name) {
                    Some(class) => apex.classes[class].symbol.map(exact),
                    None => self.apex_object(name.strip_prefix("schema.").unwrap_or(name)),
                }
            }
            "o" => self.apex_object(&salesforce.object_named(callee)),
            // A field that a query or `new Shelf__c(State__c = 1)` names.
            "k" => {
                let (object, path) = callee.split_once('.')?;
                self.described(salesforce.field(&salesforce.object_named(object), path)?)
            }
            "w" => {
                // `Database.insert(rows)`, unless the project has a `Database` of its own.
                if fields.next() == Some("database")
                    && !matches!(
                        apex.value(place, "database", 0),
                        Some(Type::Name(inner)) if *inner == platform("database")
                    )
                {
                    return None;
                }
                self.apex_object(&object_of(&apex.value(place, callee, 0)?)?)
            }
            "d" => {
                let object = object_of(&apex.value(place, callee, 0)?)?;
                let event = reference.name.to_ascii_lowercase();
                apex.fired(&object, &event)
            }
            "v" => apex
                .named(place, callee, fields.next())
                .or_else(|| self.apex_field(apex, place, callee)),
            "n" => match apex.read_type(place, callee, 0)? {
                Type::Class(class) => {
                    let arguments = apex.arguments(place, fields);
                    apex.created(class, &arguments)
                }
                _ => match callee.strip_prefix("dataweavescriptresource.") {
                    Some(script) => self.described(salesforce.script(script)?),
                    None => self.apex_object(callee.strip_prefix("schema.").unwrap_or(callee)),
                },
            },
            _ => {
                let arguments = apex.arguments(place, fields);
                if callee == "super" {
                    return apex.created(apex.classes[place.1?].base?, &arguments);
                }
                let called = apex.methods_called(place, callee, 0);
                if called.methods.is_empty() {
                    return apex
                        .job(callee, &arguments)
                        .or_else(|| apex.changed(callee, &arguments));
                }
                apex.chosen(&called.methods, &arguments, called.below)
            }
        }
    }

    /// `shelf.State__c`, `Shelf__c.State__c`, `Shelf__c.SObjectType`
    fn apex_field(&self, apex: &Apex<'a>, place: Place, callee: &str) -> Option<Outcome> {
        let salesforce = self.salesforce();
        let Some(inside) = callee
            .strip_prefix("(. ")
            .and_then(|text| text.strip_suffix(')'))
        else {
            return self.apex_object(callee);
        };
        let parts = parts(inside);
        let (value, name) = (*parts.first()?, *parts.get(1)?);
        let object = match apex.value(place, value, 0)? {
            Type::Name(inner) => match *inner {
                Type::Platform(space)
                    if matches!(
                        space.as_str(),
                        "schema" | "schema.sobjecttype" | "sobjecttype"
                    ) =>
                {
                    return self.apex_object(name);
                }
                Type::Platform(object) => object,
                _ => return None,
            },
            Type::Platform(object) | Type::Query(object) => object,
            _ => return None,
        };
        let object = object.strip_prefix("schema.").unwrap_or(&object);
        self.described(salesforce.field(object, name)?)
    }

    pub(super) fn salesforce(&self) -> &Salesforce {
        &self.apex().salesforce
    }

    fn apex_object(&self, name: &str) -> Option<Outcome> {
        self.described(self.salesforce().object(&name.to_ascii_lowercase())?)
    }

    pub(super) fn apex_class_at(&self, file: u32, name: &str) -> Option<usize> {
        self.apex().class_named((file, None), name)
    }

    pub(super) fn apex_class(&self, file: u32, name: &str) -> Option<u32> {
        self.apex().classes[self.apex_class_at(file, name)?].symbol
    }

    /// The only method of a name in a class.
    pub(super) fn apex_method(&self, class: usize, name: &str) -> Option<u32> {
        let apex = self.apex();
        match apex.classes[class].methods.get(name)?.as_slice() {
            [only] => apex.methods[*only].symbol,
            _ => None,
        }
    }

    /// The method of a class that flows can run.
    pub(super) fn apex_invocable(&self, class: u32) -> Option<u32> {
        let apex = self.apex();
        apex.methods
            .iter()
            .find(|method| method.invocable && apex.classes[method.class].symbol == Some(class))?
            .symbol
    }
}

fn inferred(symbols: impl Iterator<Item = u32>) -> Outcome {
    Outcome::Targets(
        symbols
            .map(|symbol| (symbol, Confidence::Inferred))
            .collect(),
        Confidence::Inferred,
    )
}

/// The object whose rows a value holds.
fn object_of(value: &Type) -> Option<String> {
    match value {
        Type::Platform(name) | Type::Query(name) => Some(name.clone()),
        Type::Generic(_, inside) => object_of(inside.first()?.as_ref()?),
        _ => None,
    }
}

impl<'a> Apex<'a> {
    fn finish(&mut self) {
        // The second pass sees the bases of the classes around.
        for _ in 0..2 {
            for at in 0..self.classes.len() {
                let class = &self.classes[at];
                let place = (class.file, class.outer);
                let extends = class.extends.split('<').next().unwrap_or_default();
                let base = self
                    .class_named(place, extends)
                    .filter(|&base| base != at && !extends.is_empty());
                let mut found = Vec::new();
                for written in &class.written {
                    let name = written.split('<').next().unwrap_or(written);
                    if let Some(base) = self.class_named(place, name)
                        && base != at
                        && !found.contains(&base)
                    {
                        found.push(base);
                    }
                }
                self.classes[at].bases = found;
                self.classes[at].base = base;
            }
        }
        for at in 0..self.classes.len() {
            for base in self.classes[at].bases.clone() {
                self.children.entry(base).or_default().push(at);
            }
        }
    }

    /// The class, then those it extends, then all interfaces.
    fn chain(&self, class: usize) -> Vec<usize> {
        let mut chain = vec![class];
        while let Some(base) = chain.last().and_then(|&last| self.classes[last].base)
            && !chain.contains(&base)
        {
            chain.push(base);
        }
        let mut at = 0;
        while let Some(&next) = chain.get(at) {
            at += 1;
            for &base in &self.classes[next].bases {
                if !chain.contains(&base) {
                    chain.push(base);
                }
            }
        }
        chain
    }

    /// `Shop.Row`, `Row` inside of `Shop` or of a class below it.
    fn class_named(&self, place: Place, name: &str) -> Option<usize> {
        let mut path = name.split('.');
        let first = path.next()?;
        let mut around = place.1;
        let mut found = None;
        while let Some(class) = around {
            found = (self.classes[class].name == first).then_some(class);
            if found.is_none() {
                found = self
                    .chain(class)
                    .into_iter()
                    .find_map(|base| self.classes[base].nested.get(first).copied());
            }
            if found.is_some() {
                break;
            }
            around = self.classes[class].outer;
        }
        let mut found = match found {
            Some(found) => found,
            None => self.nearest(place.0, first)?,
        };
        for part in path {
            found = self
                .chain(found)
                .into_iter()
                .find_map(|base| self.classes[base].nested.get(part).copied())?;
        }
        Some(found)
    }

    fn nearest(&self, file: u32, name: &str) -> Option<usize> {
        match self.top.get(name)?.as_slice() {
            [only] => Some(*only),
            // Packages of one tree can repeat a name: the one of the same package is meant.
            several => {
                let near = |class: usize| {
                    let (own, other) = (&self.folders, self.classes[class].file);
                    let shared = own[&file].split('/').zip(own[&other].split('/'));
                    shared.take_while(|(one, two)| one == two).count()
                };
                let best = several.iter().map(|&class| near(class)).max()?;
                let mut fitting = several.iter().copied().filter(|&class| near(class) == best);
                let only = fitting.next()?;
                fitting.next().is_none().then_some(only)
            }
        }
    }

    fn read_type(&self, place: Place, text: &str, depth: usize) -> Option<Type> {
        if depth > DEPTH || matches!(text, "" | "?" | "void") {
            return None;
        }
        if let Some((name, inside)) = text.strip_suffix('>').and_then(|text| text.split_once('<')) {
            if name == "query" {
                return Some(Type::Query(inside.to_owned()));
            }
            if let Some(class) = self.class_named(place, name) {
                return Some(Type::Class(class));
            }
            let inside = split(inside, b',', b'<', b'>')
                .into_iter()
                .map(|text| self.read_type(place, text, depth + 1))
                .collect();
            return Some(Type::Generic(name.to_owned(), inside));
        }
        Some(match self.class_named(place, text) {
            Some(class) => Type::Class(class),
            // `System.Type`, `Schema.SObjectType` and `Schema.Shelf__c` are known without the space.
            None => platform(
                text.strip_prefix("system.")
                    .or_else(|| text.strip_prefix("schema."))
                    .unwrap_or(text),
            ),
        })
    }

    /// A field or value of a class or of its bases, with its class.
    fn value_in(&self, class: usize, name: &str) -> Option<(usize, Value<'a>)> {
        self.chain(class).into_iter().find_map(|class| {
            let value = self.classes[class].values.get(name)?;
            Some((class, *value))
        })
    }

    fn type_of(&self, (class, value): (usize, Value<'a>), depth: usize) -> Option<Type> {
        if value.written.is_empty() {
            return Some(Type::Class(class));
        }
        let place = (self.classes[class].file, Some(class));
        self.read_type(place, value.written, depth + 1)
    }

    /// The field that a bare name means: of the class, then of the ones around it.
    fn field(&self, place: Place, name: &str) -> Option<(usize, Value<'a>)> {
        let mut around = place.1;
        while let Some(class) = around {
            if let Some(found) = self.value_in(class, name) {
                return Some(found);
            }
            around = self.classes[class].outer;
        }
        None
    }

    /// The field, constant or type that is read.
    fn named(&self, place: Place, callee: &str, member: Option<&str>) -> Option<Outcome> {
        let Some(inside) = callee
            .strip_prefix("(. ")
            .and_then(|text| text.strip_suffix(')'))
        else {
            if let Some(field) = self.field(place, callee) {
                let class = member.and_then(|member| {
                    let Type::Class(of) = self.type_of(field, 0)? else {
                        return None;
                    };
                    let missing = self.value_in(of, member).is_none()
                        && self.methods_in(&self.chain(of), member).is_empty();
                    // A base outside of the tree can declare the member.
                    let closed = self.chain(of).iter().all(|&class| {
                        let class = &self.classes[class];
                        class.written.iter().all(|written| {
                            let name = written.split('<').next().unwrap_or(written);
                            is_interface(name)
                                || self.class_named((class.file, class.outer), name).is_some()
                        })
                    });
                    (missing && closed).then(|| self.class_named(place, callee))
                });
                return match class {
                    Some(class) => self.classes[class?].symbol.map(exact),
                    None => field.1.symbol.map(exact),
                };
            }
            return self
                .class_named(place, callee)
                .and_then(|class| self.classes[class].symbol)
                .map(exact);
        };
        let parts = parts(inside);
        let (object, name) = (parts.first()?, parts.get(1)?);
        let of = self.value(place, object, 0);
        self.member_named(of, name)
            .or_else(|| self.member_named(self.class_behind(place, object), name))
    }

    /// The class of a name that a variable hides: `Shop.open()` beside `Kid shop`.
    fn class_behind(&self, place: Place, text: &str) -> Option<Type> {
        let name = match text.strip_prefix('~') {
            Some(local) => local.split(':').next()?,
            None => text,
        };
        if name.is_empty() || name.contains(['(', ':', '=', '#', '?']) {
            return None;
        }
        let class = self.class_named(place, name)?;
        Some(Type::Name(Box::new(Type::Class(class))))
    }

    fn member_named(&self, of: Option<Type>, name: &str) -> Option<Outcome> {
        match of? {
            Type::Class(class) => self.value_in(class, name)?.1.symbol.map(exact),
            Type::Super(class) => {
                let base = self.classes[class].base?;
                self.value_in(base, name)?.1.symbol.map(exact)
            }
            Type::Name(inner) => {
                let Type::Class(class) = *inner else {
                    return None;
                };
                if let Some((_, value)) = self.value_in(class, name) {
                    return value.symbol.map(exact);
                }
                let nested = self.classes[class].nested.get(name)?;
                self.classes[*nested].symbol.map(exact)
            }
            _ => None,
        }
    }

    /// The type of an expression.
    fn value(&self, place: Place, text: &str, depth: usize) -> Option<Type> {
        if depth > DEPTH || text == "?" {
            return None;
        }
        if let Some(written) = text.strip_prefix(':') {
            return self.read_type(place, written, depth + 1);
        }
        if let Some(local) = text.strip_prefix('~') {
            let (_, written) = local.split_once(':')?;
            return self.read_type(place, written, depth + 1);
        }
        if let Some(written) = text.strip_prefix('=') {
            return Some(Type::Name(Box::new(self.read_type(
                place,
                written,
                depth + 1,
            )?)));
        }
        if text == "#null" {
            return Some(Type::Null);
        }
        let Some(inside) = text
            .strip_prefix('(')
            .and_then(|text| text.strip_suffix(')'))
        else {
            return self.name(place, text, depth + 1);
        };
        let parts = parts(inside);
        let part = |at: usize| {
            parts
                .get(at)
                .and_then(|part| self.value(place, part, depth + 1))
        };
        match *parts.first()? {
            "." => {
                let (object, name) = (parts.get(1)?, parts.get(2)?);
                part(1)
                    .and_then(|of| self.member(&of, name, depth))
                    .or_else(|| self.member(&self.class_behind(place, object)?, name, depth))
            }
            "[" => match part(1)? {
                Type::Generic(_, inside) => inside.into_iter().next()?,
                Type::Query(object) => Some(Type::Platform(object)),
                _ => None,
            },
            // The type whose values a `when` lists.
            "@" => part(1).map(|value| Type::Name(Box::new(value))),
            "?" => match (part(1)?, part(2)?) {
                (Type::Null, other) => Some(other),
                (one, Type::Null) => Some(one),
                (one, other) if one == other => Some(one),
                (Type::Platform(one), Type::Platform(two)) => {
                    let most = number(&one)?.max(number(&two)?);
                    Some(platform(NUMBERS[most]))
                }
                _ => None,
            },
            "+" => match (part(1)?, part(2)?) {
                (Type::Platform(one), Type::Platform(two)) => {
                    if one == "string" || two == "string" {
                        return Some(platform("string"));
                    }
                    match (number(&one), number(&two)) {
                        (Some(a), Some(b)) => Some(platform(NUMBERS[a.max(b)])),
                        _ => Some(Type::Platform(one)),
                    }
                }
                (_, Type::Platform(two)) if two == "string" => Some(platform("string")),
                (one, _) => Some(one),
            },
            "c" => self.result(place, &parts, depth),
            _ => None,
        }
    }

    fn name(&self, place: Place, name: &str, depth: usize) -> Option<Type> {
        match (name, place.1) {
            ("this", Some(class)) => return Some(Type::Class(class)),
            ("super", Some(class)) => return Some(Type::Super(class)),
            _ => {}
        }
        if let Some(field) = self.field(place, name) {
            return self.type_of(field, depth);
        }
        Some(Type::Name(Box::new(match self.class_named(place, name) {
            Some(class) => Type::Class(class),
            None => platform(name),
        })))
    }

    fn member(&self, object: &Type, name: &str, depth: usize) -> Option<Type> {
        match object {
            Type::Class(class) | Type::Super(class) => {
                self.type_of(self.value_in(*class, name)?, depth)
            }
            Type::Platform(row) | Type::Query(row) => {
                let salesforce = &self.salesforce;
                if let Some(value) = salesforce.value(row, name) {
                    return Some(platform(value));
                }
                if let Some(rows) = salesforce.rows(row, name) {
                    return Some(Type::Query(rows));
                }
                salesforce.parent(row, name).map(Type::Platform)
            }
            Type::Name(inner) => match &**inner {
                Type::Class(class) => match self.value_in(*class, name) {
                    Some(found) => self.type_of(found, depth),
                    None => self.classes[*class]
                        .nested
                        .get(name)
                        .map(|&nested| Type::Name(Box::new(Type::Class(nested)))),
                },
                // `Trigger.new` has the rows of an object that the header names.
                Type::Platform(base) if base == "trigger" => match name {
                    "new" | "old" => Some(Type::Generic(
                        "list".to_owned(),
                        vec![Some(platform("sobject"))],
                    )),
                    "newmap" | "oldmap" => Some(Type::Generic(
                        "map".to_owned(),
                        vec![Some(platform("id")), Some(platform("sobject"))],
                    )),
                    _ => Some(platform("boolean")),
                },
                Type::Platform(base) => Some(Type::Name(Box::new(Type::Platform(format!(
                    "{base}.{name}"
                ))))),
                _ => None,
            },
            _ => None,
        }
    }

    fn result(&self, place: Place, parts: &[&str], depth: usize) -> Option<Type> {
        let callee = *parts.get(1)?;
        let called = self.methods_called(place, callee, depth + 1);
        if !called.methods.is_empty() {
            let arguments: Vec<Option<Type>> = parts[2..]
                .iter()
                .map(|argument| self.argument(place, argument, depth + 1))
                .collect();
            let (best, _) = self.best(&called.methods, &arguments, false);
            let mut results = best.iter().map(|&at| {
                let method = &self.methods[at];
                let place = (self.classes[method.class].file, Some(method.class));
                self.read_type(place, method.result, depth + 1)
            });
            let first = results.next()?;
            return if results.all(|other| other == first) {
                first
            } else {
                None
            };
        }
        let name = called.name;
        match called.of? {
            Type::Generic(kind, inside) => collection(&kind, &inside, name),
            Type::Query(object) => collection("list", &[Some(Type::Platform(object))], name),
            // `ShelfState.values()`, `state.name()`
            Type::Name(inner) => match (*inner, name) {
                (Type::Class(class), "valueof") => Some(Type::Class(class)),
                (Type::Class(class), "values") => Some(Type::Generic(
                    "list".to_owned(),
                    vec![Some(Type::Class(class))],
                )),
                (Type::Platform(base), _) => static_result(&base, name),
                _ => None,
            },
            Type::Class(class) if self.classes[class].kind == "enum" => match name {
                "name" => Some(platform("string")),
                "ordinal" => Some(platform("integer")),
                _ => None,
            },
            Type::Platform(base) => platform_result(&base, name),
            _ => None,
        }
    }

    /// The methods of the name that a callee can mean; none for the platform.
    fn methods_called<'t>(&self, place: Place, callee: &'t str, depth: usize) -> Called<'t> {
        let mut called = Called::default();
        if depth > DEPTH {
            return called;
        }
        let Some(inside) = callee
            .strip_prefix("(. ")
            .and_then(|text| text.strip_suffix(')'))
        else {
            let Some(class) = place.1 else {
                return called;
            };
            if callee == "this" {
                called.methods = self.constructors(class);
                return called;
            }
            let mut around = Some(class);
            while let Some(class) = around {
                called.methods = self.methods_in(&self.chain(class), callee);
                if !called.methods.is_empty() {
                    called.below = true;
                    return called;
                }
                around = self.classes[class].outer;
            }
            return called;
        };
        let parts = parts(inside);
        let [object, name] = parts.as_slice() else {
            return called;
        };
        called.name = name;
        called.of = self.value(place, object, depth + 1);
        called.methods = self.methods_of(called.of.as_ref(), name);
        // A constructor in front states the class itself: nothing below it answers.
        called.below = matches!(called.of, Some(Type::Class(_))) && !object.starts_with(':');
        if called.methods.is_empty()
            && let behind @ Some(_) = self.class_behind(place, object)
        {
            called.methods = self.methods_of(behind.as_ref(), name);
            called.below = false;
        }
        called
    }

    fn methods_of(&self, of: Option<&Type>, name: &str) -> Vec<usize> {
        match of {
            Some(Type::Class(class)) => self.methods_in(&self.chain(*class), name),
            Some(Type::Super(class)) => match self.classes[*class].base {
                Some(base) => self.methods_in(&self.chain(base), name),
                None => Vec::new(),
            },
            Some(Type::Name(inner)) => match &**inner {
                Type::Class(class) => self.methods_in(&self.chain(*class), name),
                _ => Vec::new(),
            },
            _ => Vec::new(),
        }
    }

    fn constructors(&self, class: usize) -> Vec<usize> {
        // An interface `AfterDelete` can ask for a method `afterDelete`; only a constructor has
        // no result.
        let class = &self.classes[class];
        let named = class.methods.get(class.name).into_iter().flatten();
        named
            .copied()
            .filter(|&at| self.methods[at].result.is_empty())
            .collect()
    }

    /// Methods of a name along the bases; one hides those of the same parameters behind it.
    fn methods_in(&self, chain: &[usize], name: &str) -> Vec<usize> {
        let mut found: Vec<usize> = Vec::new();
        for &class in chain {
            let nearer = found.len();
            for &at in self.classes[class].methods.get(name).into_iter().flatten() {
                let hidden = found[..nearer]
                    .iter()
                    .any(|&other| self.same_parameters(other, at));
                if !hidden && !self.methods[at].result.is_empty() {
                    found.push(at);
                }
            }
        }
        found
    }

    fn same_parameters(&self, one: usize, two: usize) -> bool {
        let (one, two) = (&self.methods[one], &self.methods[two]);
        let read = |method: &Method<'a>, text: &str| {
            self.read_type(
                (self.classes[method.class].file, Some(method.class)),
                text,
                0,
            )
        };
        one.parameters.len() == two.parameters.len()
            && one
                .parameters
                .iter()
                .zip(&two.parameters)
                .all(|(a, b)| a == b || read(one, a) == read(two, b))
    }

    fn arguments<'t>(
        &self,
        place: Place,
        arguments: impl Iterator<Item = &'t str>,
    ) -> Vec<Option<Type>> {
        arguments
            .map(|argument| self.argument(place, argument, 0))
            .collect()
    }

    /// `Shelf__c.State__c` as a value is the description of the field.
    fn argument(&self, place: Place, text: &str, depth: usize) -> Option<Type> {
        let value = self.value(place, text, depth)?;
        let Type::Name(inner) = &value else {
            return Some(value);
        };
        let Type::Platform(path) = &**inner else {
            return None;
        };
        let (space, name) = path.rsplit_once('.')?;
        Some(match (space, name) {
            (_, "sobjecttype") => platform("sobjecttype"),
            ("label" | "system.label", _) => platform("string"),
            // A field, or a value of an enumeration of the platform: `fit` decides.
            _ => value,
        })
    }

    /// The methods that take the arguments best, and whether that is certain. `strict` for
    /// constructors that others of the platform stand beside.
    fn best(
        &self,
        methods: &[usize],
        arguments: &[Option<Type>],
        strict: bool,
    ) -> (Vec<usize>, bool) {
        let counted: Vec<usize> = methods
            .iter()
            .copied()
            .filter(|&at| self.methods[at].parameters.len() == arguments.len())
            .collect();
        // The code compiles, so the only one that takes the count is meant.
        if counted.len() == 1 && !strict {
            return (counted, true);
        }
        // Cost and whether a type on the way is not known.
        let mut fitting: Vec<(usize, u32, bool)> = Vec::new();
        for at in counted {
            let method = &self.methods[at];
            let place = (self.classes[method.class].file, Some(method.class));
            let (mut sum, mut unknown, mut fits) = (0, false, true);
            for (argument, parameter) in arguments.iter().zip(&method.parameters) {
                let fit = match (argument, self.read_type(place, parameter, 0)) {
                    (Some(argument), Some(parameter)) => self.fit(argument, &parameter, 0),
                    _ => Fit::Unknown,
                };
                match fit {
                    Fit::Costs(cost) => sum += cost,
                    Fit::Unknown => {
                        sum += 1;
                        unknown = true;
                    }
                    Fit::No => fits = false,
                }
            }
            if fits {
                fitting.push((at, sum, unknown));
            }
        }
        let least = fitting.iter().map(|(_, sum, _)| *sum).min();
        let open = fitting.iter().any(|(_, _, unknown)| *unknown);
        let best: Vec<usize> = fitting
            .iter()
            .filter(|(_, sum, _)| Some(*sum) == least)
            .map(|(at, _, _)| *at)
            .collect();
        // Nothing comes closer than the stated types themselves.
        (best, !open || least == Some(0))
    }

    fn fit(&self, value: &Type, wanted: &Type, depth: usize) -> Fit {
        if depth > DEPTH {
            return Fit::Unknown;
        }
        if value == wanted {
            return Fit::Costs(0);
        }
        let object = matches!(wanted, Type::Platform(name) if name == "object");
        match (value, wanted) {
            (Type::Null, _) => Fit::Costs(1),
            // `Shelf__c.State__c`, `DisplayType.STRING`, `Page.Shelves`, `Limits.x`
            (Type::Name(inner), _) => {
                let (Type::Platform(path), Type::Platform(two)) = (&**inner, wanted) else {
                    return Fit::Unknown;
                };
                let space = path.rsplit_once('.').map_or("", |(space, _)| space);
                let space = space
                    .strip_prefix("system.")
                    .or_else(|| space.strip_prefix("schema."))
                    .unwrap_or(space);
                match two.as_str() {
                    _ if space == two => Fit::Costs(0),
                    "object" => Fit::Costs(20),
                    "pagereference" if space == "page" => Fit::Costs(0),
                    "sobjectfield" if self.is_row(space) => Fit::Costs(0),
                    _ if self.is_row(space) || space == "page" => Fit::No,
                    _ => Fit::Unknown,
                }
            }
            (Type::Platform(one), Type::Platform(two)) => self.fit_platform(one, two),
            (Type::Class(one), Type::Class(two)) => {
                match self.chain(*one).iter().position(|class| class == two) {
                    Some(place) => Fit::Costs(place as u32),
                    None => Fit::No,
                }
            }
            _ if object => Fit::Costs(20),
            // `implements Queueable`, `extends Exception`: the platform declares the base.
            (Type::Class(one), Type::Platform(two)) => {
                let chain = self.chain(*one);
                let mut open = false;
                for &class in &chain {
                    let place = (self.classes[class].file, self.classes[class].outer);
                    for written in &self.classes[class].written {
                        let name = written.split('<').next().unwrap_or(written);
                        let name = name.strip_prefix("system.").unwrap_or(name);
                        if name == two {
                            return Fit::Costs(1);
                        }
                        open |= self.class_named(place, name).is_none() && !is_interface(name);
                    }
                }
                // A base that the tree does not declare can lead anywhere but to plain values.
                if (open || self.top.contains_key(two.as_str()))
                    && !is_plain(two)
                    && !self.is_row(two)
                {
                    Fit::Unknown
                } else {
                    Fit::No
                }
            }
            (Type::Query(row), Type::Generic(kind, inside)) if kind == "list" => {
                match inside.first().and_then(Option::as_ref) {
                    Some(wanted) => self.fit(&platform(row), wanted, depth + 1),
                    None => Fit::Unknown,
                }
            }
            // One row out of a query is the last choice.
            (Type::Query(row), Type::Platform(_)) => {
                match self.fit(&platform(row), wanted, depth + 1) {
                    Fit::Costs(cost) => Fit::Costs(cost + 10),
                    other => other,
                }
            }
            (Type::Generic(one, a), Type::Generic(two, b)) => {
                let iterates = two == "iterable" && matches!(one.as_str(), "list" | "set");
                if one != two && !iterates {
                    return Fit::No;
                }
                let mut sum = u32::from(iterates);
                let mut unknown = false;
                for (one, two) in a.iter().zip(b) {
                    let fit = match (one, two) {
                        (Some(one), Some(two)) => self.fit(one, two, depth + 1),
                        _ => Fit::Unknown,
                    };
                    match fit {
                        Fit::Costs(cost) => sum += cost,
                        Fit::Unknown => unknown = true,
                        Fit::No => return Fit::No,
                    }
                }
                if unknown {
                    Fit::Unknown
                } else {
                    Fit::Costs(sum)
                }
            }
            (Type::Platform(name), _) | (_, Type::Platform(name))
                if !is_plain(name) && !self.is_row(name) =>
            {
                Fit::Unknown
            }
            _ => Fit::No,
        }
    }

    fn fit_platform(&self, one: &str, two: &str) -> Fit {
        let rows = (self.is_row(one), self.is_row(two));
        match (number(one), number(two)) {
            (Some(a), Some(b)) if a < b => return Fit::Costs((b - a) as u32),
            // A decimal passes as a double.
            (Some(3), Some(2)) => return Fit::Costs(1),
            (Some(_), Some(_)) => return Fit::No,
            _ => {}
        }
        match (one, two) {
            ("id", "string") | ("string", "id") | ("date", "datetime") => Fit::Costs(1),
            (_, "object") => Fit::Costs(20),
            (_, "sobject") if rows.0 => Fit::Costs(2),
            ("sobject", _) if rows.1 => Fit::Costs(3),
            _ if rows.0 && rows.1 => Fit::No,
            _ if two == "exception" && one.ends_with("exception") => Fit::Costs(1),
            // Plain values and rows are nothing else.
            _ if is_plain(one) || is_plain(two) || rows.0 => Fit::No,
            _ if rows.1 && is_service(one) => Fit::No,
            _ => Fit::Unknown,
        }
    }

    /// Whether a type is an object with fields: described in the tree, custom or a standard one.
    fn is_row(&self, name: &str) -> bool {
        name == "sobject"
            || self.salesforce.object(name).is_some()
            || name.contains("__") && !name.contains('.')
            || OBJECTS.contains(&name)
    }

    fn chosen(
        &self,
        methods: &[usize],
        arguments: &[Option<Type>],
        below: bool,
    ) -> Option<Outcome> {
        let (best, certain) = self.best(methods, arguments, false);
        let symbols: Vec<u32> = best
            .iter()
            .filter_map(|&at| self.methods[at].symbol)
            .collect();
        match (best.as_slice(), symbols.as_slice()) {
            ([only], [symbol]) if certain => {
                let method = &self.methods[*only];
                let mut targets: Vec<(u32, Confidence)> = vec![(*symbol, Confidence::Exact)];
                if below && method.open {
                    let overrides = self.overrides(*only);
                    if overrides.len() <= SEVERAL {
                        targets.extend(
                            overrides
                                .into_iter()
                                .map(|symbol| (symbol, Confidence::Inferred)),
                        );
                    }
                }
                Some(Outcome::Targets(targets.into(), Confidence::Exact))
            }
            (_, []) => None,
            (_, several) if several.len() <= SEVERAL => Some(inferred(several.iter().copied())),
            _ => Some(Outcome::Ambiguous),
        }
    }

    /// The methods of classes below that take the place of one.
    fn overrides(&self, at: usize) -> Vec<u32> {
        let method = &self.methods[at];
        let mut found = Vec::new();
        let mut open = vec![method.class];
        let mut seen: HashSet<usize> = open.iter().copied().collect();
        while let Some(class) = open.pop() {
            for &child in self.children.get(&class).into_iter().flatten() {
                if !seen.insert(child) {
                    continue;
                }
                open.push(child);
                let own = self.classes[child]
                    .methods
                    .get(method.name)
                    .into_iter()
                    .flatten()
                    .find(|&&other| self.same_parameters(other, at));
                found.extend(own.and_then(|&own| self.methods[own].symbol));
                if found.len() > SEVERAL {
                    return found;
                }
            }
        }
        found.sort_unstable();
        found
    }

    /// `new Shop(1)`: the constructor, or the class if it writes none.
    fn created(&self, class: usize, arguments: &[Option<Type>]) -> Option<Outcome> {
        let constructors = self.constructors(class);
        if constructors.is_empty() {
            return self.classes[class].symbol.map(exact);
        }
        // An exception has constructors for a text and a cause beside the written ones.
        let exception = self.chain(class).iter().any(|&class| {
            let base = self.classes[class].extends;
            base.ends_with("exception") && self.classes[class].base.is_none()
        });
        if exception {
            let (best, certain) = self.best(&constructors, arguments, true);
            return match best.as_slice() {
                [only] if certain => self.methods[*only].symbol.map(exact),
                _ => self.classes[class].symbol.map(exact),
            };
        }
        self.chosen(&constructors, arguments, false)
            .or_else(|| self.classes[class].symbol.map(exact))
    }

    /// `System.enqueueJob(new CloseJob())` runs the methods of the job later.
    fn job(&self, callee: &str, arguments: &[Option<Type>]) -> Option<Outcome> {
        let (names, context, at): (&[&str], &str, usize) = match callee {
            "(. system enqueuejob)" => (&["execute"], "queueablecontext", 0),
            "(. database executebatch)" | "(. system schedulebatch)" => {
                (&["start", "execute", "finish"], "batchablecontext", 0)
            }
            "(. system schedule)" => (&["execute"], "schedulablecontext", 2),
            _ => return None,
        };
        let Type::Class(class) = arguments.get(at)?.as_ref()? else {
            return None;
        };
        let chain = self.chain(*class);
        let symbols: Vec<u32> = names
            .iter()
            .flat_map(|name| self.methods_in(&chain, name))
            .filter(|&method| {
                let parameters = &self.methods[method].parameters;
                parameters
                    .first()
                    .is_some_and(|first| first.ends_with(context))
            })
            .filter_map(|method| self.methods[method].symbol)
            .collect();
        (!symbols.is_empty()).then(|| inferred(symbols.into_iter()))
    }

    /// `Database.insert(rows)` fires the triggers of the object.
    fn changed(&self, callee: &str, arguments: &[Option<Type>]) -> Option<Outcome> {
        if callee == "(. eventbus publish)" {
            return self.fired(&object_of(arguments.first()?.as_ref()?)?, "insert");
        }
        let event = callee
            .strip_prefix("(. database ")?
            .strip_suffix(')')?
            .trim_end_matches("immediate")
            .trim_end_matches("async");
        if !matches!(
            event,
            "insert" | "update" | "upsert" | "delete" | "undelete" | "merge"
        ) {
            return None;
        }
        self.fired(&object_of(arguments.first()?.as_ref()?)?, event)
    }

    fn fired(&self, object: &str, event: &str) -> Option<Outcome> {
        let events: &[&str] = match event {
            "upsert" => &["insert", "update"],
            "merge" => &["delete", "update"],
            _ => &[event],
        };
        let symbols: Vec<u32> = self
            .triggers
            .get(object)?
            .iter()
            .filter(|trigger| trigger.events.split(',').any(|own| events.contains(&own)))
            .filter_map(|trigger| trigger.symbol)
            .collect();
        (!symbols.is_empty()).then(|| inferred(symbols.into_iter()))
    }
}

/// Types of plain values: nothing extends them.
fn is_plain(name: &str) -> bool {
    matches!(
        name,
        "string"
            | "id"
            | "integer"
            | "long"
            | "double"
            | "decimal"
            | "boolean"
            | "date"
            | "datetime"
            | "time"
            | "blob"
            | "type"
            | "sobjecttype"
            | "sobjectfield"
    )
}

/// Names of platform classes that are no objects with fields.
fn is_service(name: &str) -> bool {
    name.contains('.')
        || [
            "exception",
            "request",
            "response",
            "result",
            "context",
            "reference",
            "event",
        ]
        .iter()
        .any(|end| name.ends_with(end))
}

/// Interfaces and classes of the platform that lead to no further ones.
fn is_interface(name: &str) -> bool {
    name.ends_with("exception")
        || name.starts_with("database.")
        || name.starts_with("messaging.")
        || name.starts_with("auth.")
        || matches!(
            name,
            "comparable"
                | "comparator"
                | "callable"
                | "queueable"
                | "schedulable"
                | "finalizer"
                | "iterable"
                | "iterator"
                | "installhandler"
                | "uninstallhandler"
                | "httpcalloutmock"
                | "webservicemock"
                | "stubprovider"
        )
}

/// Standard objects.
const OBJECTS: [&str; 74] = [
    "account",
    "accountcontactrelation",
    "accountcontactrole",
    "accountteammember",
    "aggregateresult",
    "apexclass",
    "apexlog",
    "apextrigger",
    "asset",
    "asyncapexjob",
    "attachment",
    "businesshours",
    "campaign",
    "campaignmember",
    "case",
    "casecomment",
    "caseteammember",
    "contact",
    "contentdocument",
    "contentdocumentlink",
    "contentversion",
    "contentworkspace",
    "contract",
    "contractlineitem",
    "crontrigger",
    "cronjobdetail",
    "customobject",
    "customer",
    "dashboard",
    "document",
    "emailmessage",
    "emailtemplate",
    "entitlement",
    "entitydefinition",
    "event",
    "feedcomment",
    "feeditem",
    "fielddefinition",
    "folder",
    "group",
    "groupmember",
    "holiday",
    "idea",
    "individual",
    "knowledgearticle",
    "lead",
    "location",
    "network",
    "note",
    "opportunity",
    "opportunitycontactrole",
    "opportunitylineitem",
    "opportunityteammember",
    "order",
    "orderitem",
    "organization",
    "partner",
    "period",
    "permissionset",
    "permissionsetassignment",
    "pricebook2",
    "pricebookentry",
    "product2",
    "profile",
    "queuesobject",
    "quote",
    "quotelineitem",
    "recordtype",
    "report",
    "servicecontract",
    "solution",
    "staticresource",
    "task",
    "user",
];

/// What the methods of collections return.
fn collection(kind: &str, inside: &[Option<Type>], name: &str) -> Option<Type> {
    let one = |at: usize| inside.get(at).cloned().flatten();
    let own = || Some(Type::Generic(kind.to_owned(), inside.to_vec()));
    let of = |kind: &str, value: Option<Type>| Some(Type::Generic(kind.to_owned(), vec![value]));
    match (kind, name) {
        (_, "size") => Some(platform("integer")),
        (_, "contains" | "containskey" | "isempty" | "containsall" | "hasnext") => {
            Some(platform("boolean"))
        }
        (_, "clone" | "deepclone") => own(),
        ("list", "get" | "remove") | ("iterator", "next") => one(0),
        ("map", "get" | "put" | "remove") => one(1),
        ("map", "values") => of("list", one(1)),
        ("map", "keyset") => of("set", one(0)),
        ("list" | "set", "iterator") => of("iterator", one(0)),
        _ => None,
    }
}

fn platform_result(base: &str, name: &str) -> Option<Type> {
    Some(match name {
        _ if base == "string" => return string_result(name),
        "tostring"
        | "getname"
        | "getmessage"
        | "getstacktracestring"
        | "gettypename"
        | "format"
        | "formatgmt" => platform("string"),
        "getsobjecttype" => platform("sobjecttype"),
        "intvalue" | "year" | "month" | "day" | "hour" | "minute" | "second" => platform("integer"),
        "longvalue" | "gettime" => platform("long"),
        "adddays" | "addmonths" | "addyears" | "addhours" | "addminutes" | "addseconds" | "abs"
        | "setscale" | "clone" => platform(base),
        _ => return None,
    })
}

fn string_result(name: &str) -> Option<Type> {
    const TEXTS: [&str; 28] = [
        "abbreviate",
        "capitalize",
        "center",
        "difference",
        "format",
        "left",
        "leftpad",
        "mid",
        "normalizespace",
        "remove",
        "removeend",
        "removestart",
        "repeat",
        "replace",
        "replaceall",
        "replacefirst",
        "reverse",
        "right",
        "rightpad",
        "striphtmltags",
        "substring",
        "swapcase",
        "tolowercase",
        "touppercase",
        "tostring",
        "trim",
        "uncapitalize",
        "valueof",
    ];
    const FLAGS: [&str; 6] = [
        "is",
        "contains",
        "equals",
        "startswith",
        "endswith",
        "hassobject",
    ];
    Some(match name {
        "split" => Type::Generic("list".to_owned(), vec![Some(platform("string"))]),
        "length" | "indexof" | "lastindexof" | "compareto" | "countmatches" | "hashcode"
        | "charat" | "codepointat" => platform("integer"),
        _ if FLAGS.iter().any(|start| name.starts_with(start)) => platform("boolean"),
        _ if TEXTS.contains(&name)
            || [
                "escape",
                "unescape",
                "substring",
                "removeend",
                "removestart",
                "deletewhitespace",
            ]
            .iter()
            .any(|start| name.starts_with(start)) =>
        {
            platform("string")
        }
        _ => return None,
    })
}

/// `String.valueOf(1)`, `Integer.valueOf('1')`, `Database.query(..)`
fn static_result(base: &str, name: &str) -> Option<Type> {
    Some(match (base, name) {
        ("string", "isblank" | "isnotblank" | "isempty" | "isnotempty") => platform("boolean"),
        (
            "string",
            "valueof" | "valueofgmt" | "join" | "format" | "escapesinglequotes" | "fromchararray",
        ) => platform("string"),
        // `TriggerOperation.AFTER_UPDATE.name()`
        (value, "name") if value.contains('.') => platform("string"),
        (value, "ordinal") if value.contains('.') => platform("integer"),
        ("integer" | "long" | "double" | "decimal" | "date" | "datetime" | "id", "valueof") => {
            platform(base)
        }
        ("date", "today" | "newinstance") => platform("date"),
        ("datetime" | "system", "now") => platform("datetime"),
        ("system", "today") => platform("date"),
        ("userinfo", "getuserid") => platform("id"),
        ("userinfo", _) | ("json", "serialize" | "serializepretty") => platform("string"),
        ("database", "query") => Type::Generic("list".to_owned(), vec![Some(platform("sobject"))]),
        _ => return None,
    })
}
