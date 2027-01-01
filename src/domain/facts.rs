//! Per-file facts produced by extraction (`docs/documentation.md`, Facts).

use crate::domain::name::Name;

/// Symbol kinds (`docs/documentation.md`, Facts).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[repr(u8)]
pub enum SymKind {
    Mod = 1,
    Struct,
    Class,
    Enum,
    Iface,
    Trait,
    Alias,
    Fn,
    Method,
    Const,
    Var,
    Macro,
    Heading,
    Table,
    View,
    Task,
    Svc,
    Op,
    Option,
}

pub const SYM_KINDS: [SymKind; 19] = [
    SymKind::Mod,
    SymKind::Struct,
    SymKind::Class,
    SymKind::Enum,
    SymKind::Iface,
    SymKind::Trait,
    SymKind::Alias,
    SymKind::Fn,
    SymKind::Method,
    SymKind::Const,
    SymKind::Var,
    SymKind::Macro,
    SymKind::Heading,
    SymKind::Table,
    SymKind::View,
    SymKind::Task,
    SymKind::Svc,
    SymKind::Op,
    SymKind::Option,
];

impl SymKind {
    pub fn from_u8(value: u8) -> Option<Self> {
        SYM_KINDS.into_iter().find(|kind| *kind as u8 == value)
    }

    pub fn from_id(id: &str) -> Option<Self> {
        SYM_KINDS.into_iter().find(|kind| kind.id() == id)
    }

    pub const fn id(self) -> &'static str {
        match self {
            Self::Mod => "mod",
            Self::Struct => "struct",
            Self::Class => "class",
            Self::Enum => "enum",
            Self::Iface => "iface",
            Self::Trait => "trait",
            Self::Alias => "alias",
            Self::Fn => "fn",
            Self::Method => "method",
            Self::Const => "const",
            Self::Var => "var",
            Self::Macro => "macro",
            Self::Heading => "heading",
            Self::Table => "table",
            Self::View => "view",
            Self::Task => "task",
            Self::Svc => "svc",
            Self::Op => "op",
            Self::Option => "option",
        }
    }

    /// Types that own methods and take part in member-call resolution.
    pub const fn is_type(self) -> bool {
        matches!(
            self,
            Self::Struct | Self::Class | Self::Enum | Self::Iface | Self::Trait | Self::Alias
        )
    }

    /// Abstract types whose methods dispatch to implementations (resolution step 6).
    pub const fn is_abstract(self) -> bool {
        matches!(self, Self::Iface | Self::Trait)
    }

    pub const fn is_callable(self) -> bool {
        matches!(self, Self::Fn | Self::Method | Self::Macro)
    }
}

pub const FLAG_TEST: u8 = 1;
pub const FLAG_ENTRY: u8 = 2;
pub const FLAG_GENERATED: u8 = 4;
/// A declaration without body (C prototype, C++ in-class method declaration): references prefer
/// the definition.
pub const FLAG_DECLARATION: u8 = 8;
/// A TypeScript interface whose complete relative module-augmentation evidence was captured.
pub const FLAG_TYPESCRIPT_AUGMENTATION: u8 = 16;
/// A Python method that subclasses fulfil: `@abstractmethod`, or a body of an optional docstring and
/// `raise NotImplementedError`.
pub const FLAG_PYTHON_ABSTRACT_STUB: u8 = 32;
/// Lua method on a different table than the file's literal return. The bit is language-local.
pub const FLAG_LUA_OTHER_TABLE: u8 = 32;
/// A Bash wrapper forwarding the first argument through the Bats run helper.
pub const FLAG_BASH_RUN_FORWARD: u8 = 16;
/// Number of initial argument positions with a distinct Bash wrapper flag.
pub const BASH_WRAPPED_POSITIONS: usize = 3;
/// A Bash function that runs its argument at `position` (0 to 2) as a command; the three bits are
/// shared with the Python and Rust flags below.
pub const fn bash_wrapper_flag(position: usize) -> u8 {
    32 << position
}
/// A Rust struct projected by a pin macro.
pub const FLAG_RUST_PIN_PROJECT: u8 = 16;
/// A Rust local item whose presence depends on the build.
pub const FLAG_RUST_CONDITIONAL_LOCAL: u8 = 32;
/// A Rust item directly gated to the Unix target family (`unix`, a Unix `target_os`).
pub const FLAG_RUST_CFG_UNIX: u8 = 64;
/// A decorated Python function; this bit is shared with Rust's language-specific Unix flag.
pub const FLAG_PYTHON_DECORATED: u8 = 64;
/// A Rust item directly gated outside the Unix family (`not(unix)`, `windows`, wasm).
pub const FLAG_RUST_CFG_NOT_UNIX: u8 = 128;
/// Two language-local bits encode four Python method roles without widening symbol records.
pub const PYTHON_GETTER: u8 = 16;
pub const PYTHON_SETTER: u8 = 128;
pub const PYTHON_PROPERTY_MASK: u8 = PYTHON_GETTER | PYTHON_SETTER;
pub const PYTHON_DELETER: u8 = PYTHON_PROPERTY_MASK;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Symbol {
    pub kind: Option<SymKind>,
    pub name: Name,
    /// Index of the enclosing symbol in the same file.
    pub parent: Option<u32>,
    /// Type a method belongs to when declared outside the type (Go receiver, Rust `impl`).
    pub owner: Name,
    pub line: u32,
    pub end_line: u32,
    /// One line, whitespace-normalized, body removed, max 160 chars (512 for Go callables).
    pub signature: Name,
    /// First sentence of the attached doc comment, max 120 chars.
    pub doc: Box<str>,
    /// Distinct search tokens of the body outside nested symbols (identifiers, strings,
    /// comments, markup text), normalized, space-separated, max [`BODY_TERMS`]; search only.
    pub terms: Box<str>,
    pub exported: bool,
    pub flags: u8,
}

/// Words kept per symbol body for search.
pub const BODY_TERMS: usize = 64;

impl Symbol {
    pub fn kind(&self) -> SymKind {
        self.kind.unwrap_or(SymKind::Fn)
    }
}

/// End of the signature of a Zig file that is a type itself.
pub const ZIG_FILE_TYPE: &str = "@This()";
/// What `Self` names in `pub const State = Self.State;` where the file says
/// `const Self = @This();`.
pub const ZIG_OWN_FILE: &str = "@This";

/// Qualifiers of Common Lisp uses: the class of `(make-instance 'row)`, the methods behind
/// `(defgeneric load ..)` and, with the package behind it, the function of `#'rows:load`.
pub const LISP_CLASS: &str = "silphscope:lisp-class";
pub const LISP_DISPATCH: &str = "silphscope:lisp-dispatch";
pub const LISP_FUNCTION: &str = "silphscope:lisp-function:";

/// What an SQL statement does with the object it names.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TableAccess {
    Read,
    Write,
    Call,
}

/// The schemas that a name without one means.
pub fn is_default_schema(schema: &str) -> bool {
    ["", "public", "dbo", "main"]
        .iter()
        .any(|name| schema.eq_ignore_ascii_case(name))
}

/// How SQL names a table, view or routine: the qualifier of a [`RefKind::Query`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct TableName<'a> {
    pub access: TableAccess,
    /// False in a text that is put together and run as SQL.
    pub sure: bool,
    pub schema: &'a str,
    /// False if the schema comes from the search path.
    pub stated: bool,
}

impl<'a> TableName<'a> {
    /// `w`, then `?` if unsure, then `~schema` or `.schema`; nothing for a plain read.
    pub fn encode(&self) -> Option<String> {
        if self.access == TableAccess::Read && self.sure && self.schema.is_empty() {
            return None;
        }
        let access = match self.access {
            TableAccess::Read => "r",
            TableAccess::Write => "w",
            TableAccess::Call => "c",
        };
        let sure = if self.sure { "" } else { "?" };
        let mark = match (self.schema.is_empty(), self.stated) {
            (true, _) => "",
            (false, true) => ".",
            (false, false) => "~",
        };
        Some(format!("{access}{sure}{mark}{}", self.schema))
    }

    pub fn decode(qualifier: Option<&'a str>) -> Self {
        let text = qualifier.unwrap_or("r");
        let access = match text.as_bytes().first() {
            Some(b'w') => TableAccess::Write,
            Some(b'c') => TableAccess::Call,
            _ => TableAccess::Read,
        };
        let rest = text.get(1..).unwrap_or_default();
        let (sure, rest) = rest
            .strip_prefix('?')
            .map_or((true, rest), |rest| (false, rest));
        Self {
            access,
            sure,
            schema: rest.trim_start_matches(['.', '~']),
            stated: !rest.starts_with('~'),
        }
    }
}

/// Qualifier of a name in the metadata of a Salesforce project; what it names stands behind it
/// (`src/extract/salesforce.rs`).
pub const SALESFORCE_NAME: &str = "silphscope:salesforce:";

/// Qualifiers of Terraform addresses in another directory: `var.cidr` that an argument of the module
/// with this source sets, `output.id` that this module block returns.
pub const MODULE_ARGUMENT: &str = "silphscope:module-argument:";
pub const MODULE_RESULT: &str = "silphscope:module-result:";

/// Qualifier of the call `List(1)` of a Java method that is named like a class, unlike `new List(1)`.
pub const JAVA_BARE: &str = "silphscope:bare";

/// Qualifier of an R call through a generic function: `UseMethod("format")`.
pub const R_DISPATCH: &str = "silphscope:r-dispatch";

/// The imported name that stands for the whole value of `module.exports`.
pub const MODULE_VALUE: &str = "module.exports";

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Import {
    /// Module specifier as written (path, package, namespace).
    pub spec: Name,
    pub alias: Option<Name>,
    /// Explicitly imported names; empty for whole-module imports.
    pub names: Vec<Name>,
    pub line: u32,
    /// `pub use` and similar re-exports.
    pub reexport: bool,
    /// A TypeScript type-only import or source-proven Python TYPE_CHECKING import.
    pub type_only: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[repr(u8)]
pub enum RefKind {
    Call = 1,
    Type,
    Inherit,
    Implement,
    /// Task or script running a command, script, entrypoint or task (`runs`).
    Run,
    /// SQL object named in a string literal with an SQL keyword (`queries`).
    Query,
    /// Literal relative path to a file of the root (`references`).
    Path,
    /// Backticked identifier in a document (`mentions`).
    Mention,
    /// API operation id matched to its handler (contract `implements`).
    Contract,
    /// Identifier used as a value (callback argument, returned or assigned function, constant).
    Value,
    /// Method of an interface-annotated object literal (name is the interface).
    ImplementLiteral,
    /// Environment-like token in a document example, used only as named evidence.
    EnvMention,
    /// Attribute assignment target (`obj.field = ...`): resolves like a value
    /// reference, but a Python `@name.setter` companion wins over the getter.
    Write,
    /// Python attribute removal through a descriptor.
    Delete,
    /// Augmented attribute assignment reads the getter before writing the setter.
    ReadWrite,
}

pub const REF_KINDS: [RefKind; 15] = [
    RefKind::Call,
    RefKind::Type,
    RefKind::Inherit,
    RefKind::Implement,
    RefKind::Run,
    RefKind::Query,
    RefKind::Path,
    RefKind::Mention,
    RefKind::Contract,
    RefKind::Value,
    RefKind::ImplementLiteral,
    RefKind::EnvMention,
    RefKind::Write,
    RefKind::Delete,
    RefKind::ReadWrite,
];

impl RefKind {
    pub fn is_value_access(self) -> bool {
        matches!(
            self,
            Self::Value | Self::Write | Self::Delete | Self::ReadWrite
        )
    }

    pub fn from_u8(value: u8) -> Option<Self> {
        REF_KINDS.into_iter().find(|kind| *kind as u8 == value)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ref {
    pub kind: RefKind,
    /// Identifier, or the member of a member chain.
    pub name: Name,
    /// Receiver or qualifier of a member chain (`x` in `x.m()`, `pkg` in `pkg.F`).
    pub qualifier: Option<Name>,
    /// Enclosing symbol index in the same file.
    pub scope: Option<u32>,
    pub line: u32,
    /// Exact source byte offset, or [`NO_BYTE`] for a synthesized reference without one.
    pub byte: u32,
    /// Argument count of a call (overload selection); [`NO_ARITY`] otherwise.
    pub arity: u8,
}

/// Arity of references that are no calls or whose arguments were not counted.
pub const NO_ARITY: u8 = u8::MAX;
/// Arity of a Rust operator (`a + b` as a call of `add` on `a`): only a known operand type proves it.
pub const RUST_OPERATOR: u8 = 253;
/// Internal C++ operator= value-category markers (not argument counts).
pub const CXX_OPERATOR_LVALUE: u8 = 253;
pub const CXX_OPERATOR_RVALUE: u8 = 254;

/// Qualifier of a path literal below a computed base (`root / "src/main.rs"`): the same-named
/// repository file is an inference, a missing one proves nothing.
pub const COMPUTED_BASE: &str = "silphscope:computed-base";

/// Qualifiers of a path of the host that a service definition names: one that has to exist when
/// the service starts, and one that may be missing or that only the program reads.
pub const HOST_REQUIRED: &str = "silphscope:host";
pub const HOST_OPTIONAL: &str = "silphscope:host-optional";
/// Folders of a host that hold service definitions and server configuration.
const HOST_FOLDERS: [&str; 4] = [
    "etc/",
    "usr/lib/systemd/",
    "lib/systemd/",
    "var/spool/cron/",
];

/// The folder that stands for `/` of the host, proved by the place of a definition:
/// `image/etc/cron.d/app` puts `/opt` at `image/opt`.
pub fn host_root(path: &str) -> Option<&str> {
    HOST_FOLDERS.iter().find_map(|folder| {
        let at = path.find(folder)?;
        (at == 0 || path.as_bytes()[at - 1] == b'/').then(|| &path[..at])
    })
}

/// Qualifier of the name of a systemd unit.
pub const UNIT_NAME: &str = "silphscope:unit";

/// Import path prefix of a Bash `source` below a directory the script does not prove
/// (`"$LIB/log.sh"`): the single file of the root with that path end is an inference.
pub const COMPUTED_SOURCE: &str = "silphscope:computed-source/";

/// Qualifier prefix of a Bash word that names a function as an argument; the command follows
/// (`try parse` has `parse` with `silphscope:argument-of:try`), the position is the arity.
/// A space introduces the validated dispatch role (command, stage, bats_pipe or eval program).
pub const BASH_ARGUMENT: &str = "silphscope:argument-of:";
/// Marker qualifier on a macro-body call of one of the macro's parameters (`f(x)`).
pub const MACRO_BODY_PARAMETER: &str = "silphscope:macro-body-parameter";
/// Marker qualifier on an identifier argument passed to a call, keyed by call byte and position.
pub const MACRO_CALL_ARGUMENT: &str = "silphscope:macro-call-argument";
/// Prefix of qualifier payloads carrying bare identifier arguments of a call in a macro body.
pub const MACRO_BODY_ARGUMENTS: &str = "silphscope:macro-body-arguments:";

/// Qualifier of a C# call that creates an object: `new Row(1)` names a class.
pub const CONSTRUCTED: &str = "silphscope:new";

/// Binding type of a Swift parameter that takes a closure: the types of the closure's parameters,
/// `silphscope:closure:Formatter,Int` for `(Formatter, Int) -> Void`.
pub const CLOSURE_TYPES: &str = "silphscope:closure:";

/// Name of the binding that holds the type of a Swift `extension` over its body: a computed
/// property in it is no symbol. A keyword, so no value has the name.
pub const SWIFT_EXTENSION: &str = "extension";

/// Name in front of the binding of a constraint: `where Value` holds `Flagged` over the body of a
/// Swift `extension Flag where Value: Flagged`, `associatedtype Item` in a protocol holds what
/// `Item` has to be, nothing for one without a constraint.
pub const SWIFT_WHERE: &str = "where ";
pub const SWIFT_ASSOCIATED: &str = "associatedtype ";

/// Name in front of the binding of a property that a Swift `extension` adds, which is no symbol:
/// `property Row.cells` holds the type of `cells`.
pub const SWIFT_PROPERTY: &str = "property ";

/// Qualifier prefix of a Swift member without its type (`show(.long)`); the place that tells the
/// type follows: `type:Name`, `of:self.name`, `argument:show#label` or `result`; `item:` in front
/// of one that holds the list around the member.
pub const IMPLICIT_MEMBER: &str = "silphscope:implicit:";

/// Binding type of a name bound by a destructuring pattern: its value exists, its type is unknown.
pub const PATTERN_BINDING: &str = "pattern:";
/// Binding type of an untyped ECMAScript local that hides an import or outer variable.
pub const HIDING_BINDING: &str = "hides:";
/// Internal qualifier for lexical Lua uses. An empty payload shadows globals.
/// `#index` names a symbol in this file, `@spec/member` names a required member.
/// A qualified or plain identifier retains the lexical alias expression.
/// `(maker=Row)` is an object of the table `Row`; the function that made it can be missing. `~` in
/// front of the bracket marks what a method of such an object gave back. `[rows]` is any function
/// of the table `rows`. `&open,close` stands for a parameter: the methods that are called on it.
/// In front of a method call (`row:open()`) stands `:` and one of these, or `?` and the receiver as
/// written when the scopes do not know it.
pub const LUA_LOCAL_PREFIX: &str = "silphscope:lua-local:";
/// A leading separator marks conditional candidates, even for one known target.
pub const LUA_LOCAL_SEPARATOR: char = '\u{1f}';

/// Binding type of Kotlin's implicit receiver `this` inside `expr.apply { }` / `expr.run { }`;
/// the payload is the receiver expression.
pub const KOTLIN_RECEIVER_PREFIX: &str = "silphscope:kotlin-receiver:";
/// In front of the name of a property of PHP that code also gives a value of unknown type.
pub const UNSURE_PROPERTY: &str = "?";
/// In front of the call whose declaration states the receiver of its lambda.
#[cfg(feature = "lang-kotlin")]
pub const KOTLIN_RECEIVER_OF: &str = "?call:";

/// A synthesized fact without an exact source byte offset.
pub const NO_BYTE: u32 = u32::MAX;

/// Internal qualifier tag for Rust `#[path] mod` facts. The payload is two UTF-8 byte-length
/// prefixed fields: the declared logical module suffix and the inline path context.
pub const RUST_MODULE_PATH_REF_PREFIX: &str = "silphscope:rust-module-path:";

/// Qualifier source-text budget in characters; longer member-call chains are recorded as steps.
pub const QUALIFIER_TEXT_BUDGET: usize = 80;

/// Qualifier of a fixture that pytest runs for a test; also the mark of its value in
/// `python_values`.
pub const PYTEST_FIXTURE: &str = "%";

/// In front of a function in the place of a receiver: the call hands over its default values.
pub const HANDED_DEFAULT: char = '=';

/// Between the callee and the arguments of a call that a variable of TypeScript takes its value
/// from, where they may tell what the type parameters of the callee are: `pick\u{3}(rows)()`.
pub const ARGUMENTS_MARK: char = '\u{3}';

/// Internal qualifier tag for member-call chains that exceed [`QUALIFIER_TEXT_BUDGET`].
/// The payload is head-first steps joined by `,`: `name`, `name()` for calls and trailing
/// `?` per try operator. A Rust call that takes its result type from a callback or names it keeps
/// that: `map(Object::name)`, `get(::<Limits>)`. A Rust payload starting with `@byte:tries` shares
/// a preceding method reference and appends any intervening field steps.
pub const CHAIN_QUALIFIER_PREFIX: &str = "silphscope:chain:";
/// Longest value chain recorded for a Rust variable.
#[cfg(feature = "lang-rust")]
pub const VALUE_CHAIN_STEPS: usize = 16;
/// Standard Rust types whose values are reached through their arguments.
pub const RUST_CONTAINERS: [&str; 30] = [
    "Option",
    "Result",
    "Vec",
    "VecDeque",
    "BinaryHeap",
    "LinkedList",
    "SmallVec",
    "HashSet",
    "BTreeSet",
    "HashMap",
    "BTreeMap",
    "FxHashMap",
    "FxHashSet",
    "IndexMap",
    "IndexSet",
    "Iterator",
    "IntoIterator",
    "DoubleEndedIterator",
    "ExactSizeIterator",
    "Peekable",
    "Mutex",
    "RwLock",
    "MutexGuard",
    "RwLockReadGuard",
    "RwLockWriteGuard",
    "Weak",
    "OnceCell",
    "OnceLock",
    "Receiver",
    "JoinHandle",
];
/// Marks a declared Rust type kept with its arguments, because a standard container or tuple
/// says nothing without them (`type:Option<Store>`).
pub const FULL_TYPE_PREFIX: &str = "type:";
/// Non-leading result of one Go call (`go-result:1:load()`); slot zero is the call itself.
pub const GO_RESULT_PREFIX: &str = "go-result:";
/// Second variable of a Go range loop: an element of the ranged expression.
pub const GO_RANGE_PREFIX: &str = "range:";
/// Only variable of a Go range loop: a value of a channel or one-value iterator.
pub const GO_RANGE_FIRST_PREFIX: &str = "range-first:";
/// Identity of a call `spin()` that `const { spin } = host` turned into `host.spin()`.
pub const JS_PART_IDENTITY: &str = "js:part";
/// The same for a name that is also a symbol of its file, followed by that name.
pub const JS_PART_SYMBOL_IDENTITY: &str = "js:part:";
/// A binding takes the type of an expression (Objective-C `__typeof__`, Go field selection,
/// name taken out of a JavaScript object).
pub const TYPEOF_PREFIX: &str = "typeof:";
/// `handed:12:row.page()`: what starts with the parameter `row` of the function 12 of the file.
pub const HANDED_PREFIX: &str = "handed:";
/// Between a function that is handed over and what stands in front of its name, and between what
/// the code of Ruby says about a value and the class that a comment states for it:
/// `handed:12:row.page()` and `Row` of `@param [Row] row`.
pub const HANDED_MARK: char = '\u{2}';
/// What a Ruby method hands to the block of its call: `yield:store.open()`.
pub const YIELD_PREFIX: &str = "yield:";
/// Qualifier of a name alone in a Ruby block that runs on another object: `do:120:Shop::Row` has
/// the byte behind the start of the class that a block makes (0 for none) and the objects around,
/// innermost first and split by `<`: a class, or `&` and the method that takes the block:
/// `do:0:&row.each_cell<&get<Shop::Api`.
pub const RUBY_BLOCK_PREFIX: &str = "do:";

/// Binding of a file for each name that Ruby declares without a method of its own:
/// `attr_reader :rows`, `def_delegators :@rows, :size`.
pub const RUBY_OTHER_NAME: &str = "def ";
/// Binding of a file for a constant with a list of names, `NAMES = %i[get put]`: the constant
/// behind this prefix, the names as type.
pub const RUBY_NAME_LIST: &str = "def= ";
/// Binding of a class that makes a method for each name in a constant of another file: the
/// constant behind this prefix, [`RubyMade`] as type.
pub const RUBY_MADE: &str = "def@ ";
/// Binding of a class that makes a method for each method of another object: the class of that
/// object behind this prefix.
pub const RUBY_FORWARD: &str = "def* ";
/// Binding of a file for a module that `RSpec.configure` includes in every example.
pub const RUBY_TEST_HELPER: &str = "def+ ";
/// Binding of a method that takes a block: the methods that it hands the block to.
pub const RUBY_BLOCK_USE: &str = "&";
/// Ruby methods that run a block on the object they are called on, or as a method of it.
pub const RUBY_RUNS: [&str; 8] = [
    "instance_eval",
    "instance_exec",
    "class_eval",
    "class_exec",
    "module_eval",
    "module_exec",
    "define_method",
    "define_singleton_method",
];
/// Qualifier of a module that `Shop::Row.include(Rows)` mixes in: the class behind this prefix.
pub const RUBY_MIXED_INTO: &str = "into:";

/// Stands for the name in the head of a method that a text declares: `def #{name}(rows)`.
pub const RUBY_LISTED: &str = "#{}";

/// How a method gets its name from a list, as one line of text.
pub struct RubyMade<'t> {
    /// The text in front of the listed name and behind it.
    pub before: &'t str,
    pub behind: &'t str,
    /// A method of a text: `downcase`.
    pub change: &'t str,
    /// What the method does with a block, see [`RUBY_BLOCK_USE`].
    pub block: &'t str,
    pub signature: &'t str,
}

impl<'t> RubyMade<'t> {
    #[cfg(feature = "lang-ruby")]
    pub fn text(&self) -> String {
        let parts = [
            self.before,
            self.behind,
            self.change,
            self.block,
            self.signature,
        ];
        parts.join("\n")
    }

    pub fn read(text: &'t str) -> Option<Self> {
        let mut parts = text.splitn(5, '\n');
        Some(RubyMade {
            before: parts.next()?,
            behind: parts.next()?,
            change: parts.next()?,
            block: parts.next()?,
            signature: parts.next()?,
        })
    }

    /// The head of the method with this name.
    pub fn signature_of(&self, name: &str) -> String {
        self.signature.replacen(RUBY_LISTED, name, 1)
    }

    /// The name of the method for a name of the list.
    pub fn name(&self, listed: &str) -> Option<String> {
        let changed = ruby_changed(listed, self.change)?;
        Some(format!("{}{changed}{}", self.before, self.behind))
    }
}

/// `"GET".downcase`
pub fn ruby_changed(text: &str, change: &str) -> Option<String> {
    match change {
        "" | "to_sym" | "to_s" => Some(text.to_owned()),
        "downcase" => Some(text.to_ascii_lowercase()),
        "upcase" => Some(text.to_ascii_uppercase()),
        _ => None,
    }
}

/// The parts of a [`RUBY_BLOCK_PREFIX`] qualifier.
pub fn ruby_block(qualifier: &str) -> Option<(u32, &str)> {
    let (start, class) = qualifier.strip_prefix(RUBY_BLOCK_PREFIX)?.split_once(':')?;
    Some((start.parse().ok()?, class))
}

/// What a test of an ECMAScript name says about its type: `is isDisk` for `isDisk(x)`,
/// `is x.isDisk()`, `assertis assertDisk`, `of Disk` for `instanceof`, `eq kind 'disk'|'tape'`
/// for a member. A leading `!` marks a failed test, ` || ` joins alternatives.
#[cfg(any(feature = "lang-typescript", feature = "lang-javascript"))]
pub const NARROWED_PREFIX: &str = "narrowed:";
/// Result of a function or value of a constant without a declared type, as an expression that
/// names only what its module declares or imports. `new api.Store()`, `open().next` and
/// `{store:new Store();next:open();}` keep no arguments and no member without a value.
pub const VALUE_PREFIX: &str = "value:";
/// A type named in a JSDoc comment, which needs no import to name a class of the project.
pub const JSDOC_TYPE_PREFIX: &str = "jsdoc:";
/// Chain steps that are no member access: an item of a loop, an indexed element, the value inside
/// `Some` or `Ok`, the parameter N of a closure passed to the call before it, the tuple part N.
pub const STEP_ITEM: &str = "#item";
/// Last step of a path of C# in front of `+ n`: the value itself, if it is one of an enum.
#[cfg(any(
    feature = "lang-java",
    feature = "lang-csharp",
    feature = "lang-dart",
    feature = "lang-kotlin",
    feature = "lang-swift"
))]
pub const STEP_SHIFT: &str = "#shift";
/// Step of a path of C#: a part of a tuple, `#part1` for the second.
#[cfg(any(
    feature = "lang-java",
    feature = "lang-csharp",
    feature = "lang-dart",
    feature = "lang-kotlin",
    feature = "lang-swift",
    feature = "lang-c",
    feature = "lang-cpp",
    feature = "lang-objc"
))]
pub const STEP_PART: &str = "#part";
/// Name of what the lambda of a call gives back among the written locals, by the byte of the call.
#[cfg(any(
    feature = "lang-java",
    feature = "lang-csharp",
    feature = "lang-dart",
    feature = "lang-kotlin",
    feature = "lang-swift"
))]
pub const LAMBDA_RESULT: &str = "=>";

/// Beside [`LAMBDA_RESULT`] whether a lambda of C# gives a value: `1`, or `0` where it cannot.
#[cfg(any(
    feature = "lang-java",
    feature = "lang-csharp",
    feature = "lang-dart",
    feature = "lang-kotlin",
    feature = "lang-swift"
))]
pub const LAMBDA_GIVES: &str = "=>!";
/// Step of a path of C# that waits: `await store.Load()` gives the row of a `Task<Row>`.
#[cfg(any(
    feature = "lang-java",
    feature = "lang-csharp",
    feature = "lang-dart",
    feature = "lang-kotlin",
    feature = "lang-swift"
))]
pub const STEP_AWAIT: &str = "#await";
/// Step of a path of Swift that takes an enum apart: `#case:dog:0` for `.dog(let dog, _)`.
#[cfg(any(
    feature = "lang-java",
    feature = "lang-csharp",
    feature = "lang-dart",
    feature = "lang-kotlin",
    feature = "lang-swift"
))]
pub const STEP_CASE: &str = "#case:";
pub const STEP_INDEX: &str = "#index";
pub const STEP_INNER: &str = "#some";
pub const STEP_CLOSURE_PARAMETER: &str = "#arg";
pub const STEP_TUPLE_PART: &str = "#part";

pub fn rust_module_path_ref_qualifier(module_path: &str, inline_path: &str) -> String {
    let mut qualifier = String::with_capacity(
        RUST_MODULE_PATH_REF_PREFIX.len()
            + module_path.len()
            + inline_path.len()
            + 2 * usize::BITS as usize / 3,
    );
    qualifier.push_str(RUST_MODULE_PATH_REF_PREFIX);
    push_length_prefixed(&mut qualifier, module_path);
    push_length_prefixed(&mut qualifier, inline_path);
    qualifier
}

pub fn rust_module_path_ref_context(qualifier: &str) -> Option<(&str, &str)> {
    let payload = qualifier.strip_prefix(RUST_MODULE_PATH_REF_PREFIX)?;
    let (module_path, payload) = take_length_prefixed(payload)?;
    let (inline_path, payload) = take_length_prefixed(payload)?;
    payload.is_empty().then_some((module_path, inline_path))
}

fn push_length_prefixed(target: &mut String, value: &str) {
    target.push_str(&value.len().to_string());
    target.push(':');
    target.push_str(value);
}

fn take_length_prefixed(source: &str) -> Option<(&str, &str)> {
    let (length, payload) = source.split_once(':')?;
    let length = length.parse::<usize>().ok()?;
    if length > payload.len() || !payload.is_char_boundary(length) {
        return None;
    }
    Some(payload.split_at(length))
}

/// Prefix of a complete TypeScript callable header identity stored on a symbol fact.
#[cfg(feature = "lang-typescript")]
pub const TYPESCRIPT_CALLABLE_IDENTITY_PREFIX: &str = "typescript_callable:v1:";

/// Prefix of a TypeScript union of source-resolved field type names.
#[cfg(feature = "lang-typescript")]
pub const TYPESCRIPT_UNION_FIELD_TYPE_PREFIX: &str = "typescript_union:v1:";
/// Arm of a recorded union whose field may be absent, so code checks it before a call.
#[cfg(feature = "lang-typescript")]
pub const TYPESCRIPT_ABSENT_ARM: &str = "undefined";
/// In front of a value that a variable is assigned behind its declaration: byte and line of the
/// assignment, as `@120.7 host.pick()`.
#[cfg(any(feature = "lang-typescript", feature = "lang-javascript"))]
pub const ASSIGNED_PREFIX: &str = "@";
/// Field name of the index signature that is the only member of an interface.
#[cfg(any(feature = "lang-typescript", feature = "lang-javascript"))]
pub const INDEX_SIGNATURE: &str = "[key]";
/// Field name of `new (): T` in an interface.
#[cfg(any(feature = "lang-typescript", feature = "lang-javascript"))]
pub const CONSTRUCT_SIGNATURE: &str = "new";
/// Step to the parameter at the position behind it, of a function type.
#[cfg(any(feature = "lang-typescript", feature = "lang-javascript"))]
pub const STEP_PARAMETER: &str = "#parameter";
/// Step to what a function gives, `#result`, and to the constructor of a class, `#new`.
#[cfg(any(feature = "lang-typescript", feature = "lang-javascript"))]
pub const STEP_RESULT: &str = "#result";
#[cfg(any(feature = "lang-typescript", feature = "lang-javascript"))]
pub const STEP_CONSTRUCTOR: &str = "#new";
/// Fields of an interface that hold its call signatures: `(id: number) => Row`.
#[cfg(any(feature = "lang-typescript", feature = "lang-javascript"))]
pub const CALL_SIGNATURES: [&str; 4] = ["()", "()1", "()2", "()3"];
/// Symbol identity of a union alias, followed by `A|B`.
pub const TYPESCRIPT_UNION_ALIAS_PREFIX: &str = "ts-union:";

/// Prefix of a TypeScript intersection of source-resolved field type names.
#[cfg(feature = "lang-typescript")]
pub const TYPESCRIPT_INTERSECTION_FIELD_TYPE_PREFIX: &str = "typescript_intersection:v1:";

/// Qualifier of the calls `Base(1), cv(mu)` in the initializer list of a C++ constructor, whose
/// names are those of a base or a member.
#[cfg(feature = "lang-cpp")]
pub const CPP_INITIALIZER: &str = "::initializer";
/// Kinds of the lines of [`SourceIdentityKind::CppFields`] that say no field: `kind, path, lines` for
/// a type written with its namespace, `kind, path, first line,last line` for `using`.
#[cfg(feature = "lang-cpp")]
pub const CPP_NAMED: &str = ":n";
/// In front of the type of a variable that only `rows[0]` needs.
#[cfg(feature = "lang-cpp")]
pub const CPP_PLAIN: char = '!';
/// In place of a name: a call behind `->` on a variable that is declared without a star.
#[cfg(feature = "lang-cpp")]
pub const CPP_ARROW: &str = "->";
#[cfg(feature = "lang-cpp")]
pub const CPP_USED_SPACE: &str = ":u";
#[cfg(feature = "lang-cpp")]
pub const CPP_USED_NAME: &str = ":d";

/// Qualifier of a path that names a route (`/api/posts/*`), followed by its purpose: a method,
/// `page` or nothing, with `?` where only a convention tells it.
pub const ROUTE_USE: &str = "silphscope:route:";

/// Purpose of a path that names a procedure of gRPC (`shop.CartService/AddItem`).
pub const PROCEDURE: &str = "RPC";
/// Purpose of a name that a generator took from `-- name: GetBook :one` of a `.sql` file.
pub const NAMED_QUERY: &str = "QUERY";

/// Qualifier of a key path read from an imported JSON file, followed by the name of the import.
pub const JSON_READ: &str = "silphscope:json:";
/// Qualifier of an object that a call hands to a framework: its class (`BanUser`), the method that
/// makes it (`BanUser::fromRequest`) or the variable that holds it (`$job`).
pub const MESSAGE: &str = "silphscope:message";
/// Qualifier of a string that is written like the key path of a configuration file.
pub const CONFIG_READ: &str = "silphscope:key";
/// Prefix of the way ASP.NET Core looks a Razor name up: `view`, `section`, `action:post:Home`
/// (`src/extract/razor.rs`).
pub const RAZOR_NAME: &str = "silphscope:razor:";
/// Prefix of the way Laravel looks a name up: `view`, `section`, `component`, `route`
/// (`src/extract/blade.rs`).
pub const BLADE_NAME: &str = "silphscope:blade:";
/// Prefix of the way EJS and Express look a name up: `view`, `include`, `layout`
/// (`src/extract/ejs.rs`).
pub const EJS_NAME: &str = "silphscope:ejs:";
/// Prefix of the way Jinja and Ansible look a name up: `extends`, `from:TEMPLATE`, `filter`,
/// `role` (`src/extract/jinja.rs`).
pub const JINJA_NAME: &str = "silphscope:jinja:";
/// Prefix of the way dbt looks a name up: `ref`, `ref:PACKAGE`, `source:GROUP`, `macro`,
/// `dispatch` (`src/extract/dbt.rs`).
pub const DBT_NAME: &str = "silphscope:dbt:";
/// Prefix of the way COBOL, JCL and CICS look a name up: `data.GROUP`, `label`, `call`, `copy`
/// (`src/extract/cobol.rs`).
pub const COBOL_NAME: &str = "silphscope:cobol:";
/// Prefix of the way a XAML framework looks a name up: `handler`, `resource`, `file`
/// (`src/extract/xaml.rs`).
pub const XAML_NAME: &str = "silphscope:xaml:";

/// Symbol identity of an item that only the block around it sees, followed by `start:end`.
pub const BLOCK_LOCAL: &str = "block:";

/// How a line of [`SourceIdentityKind::WrittenLocals`] of a Rust file takes its value apart.
#[cfg(feature = "lang-rust")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RustValueKind {
    /// `let PATTERN = VALUE`, an arm of a `match`.
    Value,
    /// `for PATTERN in VALUE`.
    Loop,
    /// `VALUE |PATTERNS| ..`: the value is the call up to the closure.
    Closure,
    /// `NAME = VALUE`: more of what a name holds.
    Held,
    /// `NAME.push(VALUE)`: an item of what a name holds.
    Item,
    /// `Shape::area(VALUE)`: the first argument of a call through a path, at its name. For
    /// `Default::default()` the pattern tells what is wanted.
    Given,
}

#[cfg(feature = "lang-rust")]
impl RustValueKind {
    const SIGNS: [(Self, &str); 6] = [
        (Self::Value, "="),
        (Self::Loop, "in"),
        (Self::Closure, "|"),
        (Self::Held, "+"),
        (Self::Item, "+["),
        (Self::Given, "("),
    ];

    pub fn sign(self) -> &'static str {
        Self::SIGNS
            .iter()
            .find(|(kind, _)| *kind == self)
            .map_or("", |(_, sign)| sign)
    }

    pub fn of(sign: &str) -> Option<Self> {
        let found = Self::SIGNS.iter().find(|(_, known)| *known == sign)?;
        Some(found.0)
    }
}

/// Kind of local fact with a complete source-backed identity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[repr(u8)]
pub enum SourceIdentityKind {
    Symbol = 1,
    Reference,
    /// Full TypeScript interface header, not a claim that declarations are merge-compatible.
    InterfaceHeader,
    /// Complete supported TypeScript interface member syntax for compatibility checks.
    InterfaceMembers,
    /// Verified same-file group, identified by its first local symbol index.
    InterfaceGroup,
    /// Source-proven concrete field types for generic bases of an interface group.
    InterfaceGenericFields,
    /// File-level TypeScript parsing and module-augmentation coverage.
    TypeScriptScope,
    /// Relative module specifier of a source-proven TypeScript interface augmentation.
    TypeScriptAugmentation,
    /// Export forms that do not directly mark the underlying declaration.
    TypeScriptComplexExports,
    /// TypeScript source-level module syntax, indexed by file at zero.
    TypeScriptModuleSyntax,
    /// Parsed project scope options from a `tsconfig.json`, indexed by file at zero.
    TypeScriptProject,
    /// File-level completeness of source-proven `declare global` evidence.
    TypeScriptGlobalAugmentationScope,
    /// Interface declaration inside a source-proven `declare global` block.
    TypeScriptGlobalAugmentation,
    /// `package.json` type setting relevant to TypeScript's Node module detection.
    TypeScriptPackageType,
    /// File-level static CommonJS callable export, local declaration or literal forwarding.
    CommonJsExport,
    /// Import-indexed proof of an unshadowed require and stable top-level module binding.
    CommonJsRequire,
    /// Import-indexed proof of a direct Python module-level import statement.
    PythonDirectImport,
    /// Import-indexed Python lexical owner and source range after the import.
    PythonImportScope,
    /// Reference-indexed proof that a Python import name is shadowed or rebound (`shadowed`) or
    /// that a local hides a definition of the file (`local`).
    PythonShadowedImport,
    /// Import-indexed continuation after a try whose exception handlers always exit.
    PythonImportAfterTry,
    /// Import-indexed continuation when each import failure binds the same name to None.
    PythonImportOptionalTry,
    /// Import-indexed proof that no non-definition module write targets its binding.
    PythonImportNoModuleWrite,
    /// Reference-indexed possible import and callable fallback, as two import indices.
    PythonCallableImportFallback,
    /// Symbol-indexed proof of a direct, unchanged Python module function definition.
    PythonDirectDefinition,
    /// Symbol-indexed source evidence for a standard-library Python context-manager decorator.
    PythonContextManager,
    /// Binding-indexed proof of the original context-manager call's source location.
    PythonContextBindingCall,
    /// Bash import and function visibility, indexed in the respective fact table.
    BashImportSite,
    BashDefinitionSite,
    /// File-level ordered key-to-binding pairs for a JavaScript default object.
    JavaScriptDefaultObject,
    /// Declaration inside `module "x"` (`module:x`) or `declare global` (`global`): the file around
    /// it does not see the first and prefers its imports to the second.
    TypeScriptAmbient,
    /// File-level `owner.key:value,` list of the top-level assignments `owner.key = value`.
    JavaScriptMemberValues,
    /// File-level results, fields, bases and variables of a Python file (`python_values`).
    PythonTypes,
    /// Values of the names inside the functions of a Python file, which no other file sees.
    PythonLocals,
    /// File-level lines `kind, scope, owner, member, function` of the functions that pointers of a
    /// C-family file hold (`src/extract/function_pointers.rs`).
    FunctionPointers,
    /// File-level lines `owner, member, type` of the templated members of C++ classes, and
    /// `name, start, end, type or value` of the variables, which no other file sees
    /// (`src/extract/cpp_types.rs`).
    CppFields,
    CppLocals,
    /// File-level lines `byte, forms` of the arguments of Java calls (`call_arguments`), which no
    /// other file sees.
    CallArguments,
    /// File-level lines of the types, bindings, interfaces and procedure arguments of a Fortran
    /// file (`src/extract/fortran_values.rs`).
    FortranDeclarations,
    /// The same for a Pascal unit (`src/extract/pascal_values.rs`).
    PascalDeclarations,
    /// File-level lines of the modules, values and opens of an OCaml file
    /// (`src/extract/ocaml_scopes.rs`).
    OcamlDeclarations,
    /// File-level lines of the contracts, types, functions and `using` directives of a Solidity
    /// file (`src/extract/solidity_types.rs`).
    SolidityDeclarations,
    /// File-level lines `line, mark, value` of the decorators that make keywords of Robot Framework
    /// in a Python file (`src/extract/robot.rs`).
    RobotLibrary,
    /// File-level lines of the classes, methods, fields and triggers of an Apex file
    /// (`src/extract/apex.rs`).
    ApexDeclarations,
    /// File-level lines of the scopes, functions, classes, variables and imports of a PowerShell
    /// file (`src/extract/powershell.rs`).
    PowerShellDeclarations,
    /// File-level name of the layout that a Razor view states, `-` for none or a computed one.
    RazorLayout,
    /// File-level lines of what a file states for Blade views (`src/extract/blade.rs`): layouts,
    /// aliases of components and the variables that a view gets.
    BladeData,
    /// File-level lines of what a file states for EJS views (`src/extract/ejs.rs`): folders,
    /// layouts, rendered and included views.
    EjsViews,
    /// File-level lines of what a template or Python states for Jinja (`src/extract/jinja.rs`):
    /// layouts, includes, imported names, registered filters and handed functions.
    JinjaNames,
    /// File-level lines of the copybooks that a COBOL source brings in (`src/extract/cobol.rs`):
    /// name, line, item around it and rules of `REPLACING`.
    CobolCopies,
    /// File-level lines of what a XAML file is for others (`src/extract/xaml.rs`): dictionaries that
    /// it merges, the application.
    XamlParts,
    /// Namespace of a C# type that does not stand in the main namespace of its file.
    OtherNamespace,
    /// File-level lines of the routers and command trees of a file
    /// (`src/extract/registrations.rs`).
    Registrations,
    /// File-level lines `start, end, first line, last line, class` of the bodies of anonymous
    /// classes in Java and Groovy (`src/extract/call_arguments.rs`), which no other file sees.
    AnonymousBodies,
    /// File-level lines `call, call before` of calls on the result of another one, by the byte of
    /// their names (`src/extract/call_arguments.rs`), which no other file sees.
    CallChains,
    /// File-level lines `returned, table, member, value` of Lua members that are functions of
    /// another name (`Map.keys = tablex.keys`); `returned` is `1` for the table that the file
    /// returns, the value has a form of [`LUA_LOCAL_PREFIX`] (`src/extract/lang/lua.rs`).
    LuaMembers,
    /// File-level lines `table, kind, value` of what a Lua file says about its tables: `r` the file
    /// returns it, `m` what made it (`Row = class(Base)`), `p` a table that was handed over with it
    /// and that its members can come from, `c` the object that a call of it gives back, `g` the object
    /// that a function of this name gives back.
    LuaTables,
    /// File-level lines `class, name, type` of fields of Java and C# whose type has arguments
    /// (`src/extract/written_types.rs`).
    WrittenFields,
    /// File-level lines `byte, name, type` of such local names, which no other file sees. Of a Rust
    /// file: lines `line, at, from, to, kind, pattern, value` (`src/extract/rust_values.rs`).
    WrittenLocals,
    /// The header of a method of Java, C#, Kotlin, Scala or Groovy whose signature had to be
    /// shortened (`src/extract/call_arguments.rs`), by the index of its symbol.
    Parameters,
    /// Lines `from, to` of the implicit conversions that a class of C# declares
    /// (`src/extract/call_arguments.rs`), by the index of its symbol.
    Conversions,
    /// File-level lines of the parameters without a type (`<, function, key, name`) and of what
    /// calls hand over (`>, scope, receiver, name, key=value ..`), `src/extract/handed.rs`.
    HandedArguments,
    /// Whitespace-separated trait names from direct Rust derive attributes, per type.
    RustDerives,
}

impl SourceIdentityKind {
    pub fn from_u8(value: u8) -> Option<Self> {
        match value {
            value if value == Self::Symbol as u8 => Some(Self::Symbol),
            value if value == Self::Reference as u8 => Some(Self::Reference),
            value if value == Self::InterfaceHeader as u8 => Some(Self::InterfaceHeader),
            value if value == Self::InterfaceMembers as u8 => Some(Self::InterfaceMembers),
            value if value == Self::InterfaceGroup as u8 => Some(Self::InterfaceGroup),
            value if value == Self::InterfaceGenericFields as u8 => {
                Some(Self::InterfaceGenericFields)
            }
            value if value == Self::TypeScriptScope as u8 => Some(Self::TypeScriptScope),
            value if value == Self::TypeScriptAugmentation as u8 => {
                Some(Self::TypeScriptAugmentation)
            }
            value if value == Self::TypeScriptComplexExports as u8 => {
                Some(Self::TypeScriptComplexExports)
            }
            value if value == Self::TypeScriptModuleSyntax as u8 => {
                Some(Self::TypeScriptModuleSyntax)
            }
            value if value == Self::TypeScriptProject as u8 => Some(Self::TypeScriptProject),
            value if value == Self::TypeScriptGlobalAugmentationScope as u8 => {
                Some(Self::TypeScriptGlobalAugmentationScope)
            }
            value if value == Self::TypeScriptGlobalAugmentation as u8 => {
                Some(Self::TypeScriptGlobalAugmentation)
            }
            value if value == Self::TypeScriptPackageType as u8 => {
                Some(Self::TypeScriptPackageType)
            }
            value if value == Self::CommonJsExport as u8 => Some(Self::CommonJsExport),
            value if value == Self::CommonJsRequire as u8 => Some(Self::CommonJsRequire),
            value if value == Self::PythonDirectImport as u8 => Some(Self::PythonDirectImport),
            value if value == Self::PythonImportScope as u8 => Some(Self::PythonImportScope),
            value if value == Self::PythonShadowedImport as u8 => Some(Self::PythonShadowedImport),
            value if value == Self::PythonImportAfterTry as u8 => Some(Self::PythonImportAfterTry),
            value if value == Self::PythonImportOptionalTry as u8 => {
                Some(Self::PythonImportOptionalTry)
            }
            value if value == Self::PythonImportNoModuleWrite as u8 => {
                Some(Self::PythonImportNoModuleWrite)
            }
            value if value == Self::PythonCallableImportFallback as u8 => {
                Some(Self::PythonCallableImportFallback)
            }
            value if value == Self::PythonDirectDefinition as u8 => {
                Some(Self::PythonDirectDefinition)
            }
            value if value == Self::PythonContextManager as u8 => Some(Self::PythonContextManager),
            value if value == Self::PythonContextBindingCall as u8 => {
                Some(Self::PythonContextBindingCall)
            }
            value if value == Self::BashImportSite as u8 => Some(Self::BashImportSite),
            value if value == Self::BashDefinitionSite as u8 => Some(Self::BashDefinitionSite),
            value if value == Self::TypeScriptAmbient as u8 => Some(Self::TypeScriptAmbient),
            value if value == Self::JavaScriptMemberValues as u8 => {
                Some(Self::JavaScriptMemberValues)
            }
            value if value == Self::PythonTypes as u8 => Some(Self::PythonTypes),
            value if value == Self::PythonLocals as u8 => Some(Self::PythonLocals),
            value if value == Self::FunctionPointers as u8 => Some(Self::FunctionPointers),
            value if value == Self::CppFields as u8 => Some(Self::CppFields),
            value if value == Self::CppLocals as u8 => Some(Self::CppLocals),
            value if value == Self::CallArguments as u8 => Some(Self::CallArguments),
            value if value == Self::FortranDeclarations as u8 => Some(Self::FortranDeclarations),
            value if value == Self::PascalDeclarations as u8 => Some(Self::PascalDeclarations),
            value if value == Self::OcamlDeclarations as u8 => Some(Self::OcamlDeclarations),
            value if value == Self::SolidityDeclarations as u8 => Some(Self::SolidityDeclarations),
            value if value == Self::RobotLibrary as u8 => Some(Self::RobotLibrary),
            value if value == Self::ApexDeclarations as u8 => Some(Self::ApexDeclarations),
            value if value == Self::RazorLayout as u8 => Some(Self::RazorLayout),
            value if value == Self::BladeData as u8 => Some(Self::BladeData),
            value if value == Self::EjsViews as u8 => Some(Self::EjsViews),
            value if value == Self::JinjaNames as u8 => Some(Self::JinjaNames),
            value if value == Self::CobolCopies as u8 => Some(Self::CobolCopies),
            value if value == Self::XamlParts as u8 => Some(Self::XamlParts),
            value if value == Self::OtherNamespace as u8 => Some(Self::OtherNamespace),
            value if value == Self::Registrations as u8 => Some(Self::Registrations),
            value if value == Self::AnonymousBodies as u8 => Some(Self::AnonymousBodies),
            value if value == Self::CallChains as u8 => Some(Self::CallChains),
            value if value == Self::LuaMembers as u8 => Some(Self::LuaMembers),
            value if value == Self::LuaTables as u8 => Some(Self::LuaTables),
            value if value == Self::WrittenFields as u8 => Some(Self::WrittenFields),
            value if value == Self::WrittenLocals as u8 => Some(Self::WrittenLocals),
            value if value == Self::Parameters as u8 => Some(Self::Parameters),
            value if value == Self::Conversions as u8 => Some(Self::Conversions),
            value if value == Self::HandedArguments as u8 => Some(Self::HandedArguments),
            value if value == Self::RustDerives as u8 => Some(Self::RustDerives),
            value if value == Self::PowerShellDeclarations as u8 => {
                Some(Self::PowerShellDeclarations)
            }
            value if value == Self::JavaScriptDefaultObject as u8 => {
                Some(Self::JavaScriptDefaultObject)
            }
            _ => None,
        }
    }
}

/// Source order and the enclosing shell in which a binding can be observed.
/// A finite end isolates substitutions and subshells. An activation is a
/// direct file-level call of the enclosing function.
#[derive(Clone, Copy, Debug, Default)]
pub struct BashSite {
    pub byte: u32,
    pub owner: Option<u32>,
    pub end: Option<u32>,
    pub conditional: bool,
    pub activation: Option<(u32, u32)>,
}

impl BashSite {
    #[cfg(feature = "lang-bash")]
    pub fn encode(self) -> String {
        let (line, byte) = self.activation.unwrap_or_default();
        format!(
            "{}:{}:{}:{}:{line}:{byte}",
            self.byte,
            self.owner.map_or(0, |i| i + 1),
            self.end.unwrap_or(0),
            u8::from(self.conditional)
        )
    }

    pub fn decode(text: &str) -> Option<Self> {
        let mut values = text.split(':').map(|v| v.parse::<u32>().ok());
        let byte = values.next()??;
        let owner = values.next()??.checked_sub(1);
        let end = values.next()??;
        let conditional = values.next()??;
        let line = values.next()??;
        let activation = values.next()??;
        if values.next().is_some()
            || conditional > 1
            || (end != 0 && end <= byte)
            || (line == 0) != (activation == 0)
            || (line != 0 && (activation <= byte || owner.is_none() || end != 0))
        {
            return None;
        }
        Some(Self {
            byte,
            owner,
            end: (end != 0).then_some(end),
            conditional: conditional == 1,
            activation: (activation != 0).then_some((line, activation)),
        })
    }
}

/// Decodes a Python import's enclosing symbol and its containing block's remaining byte range.
pub fn python_import_scope(identity: &str) -> Option<(Option<u32>, std::ops::Range<u32>)> {
    let mut fields = identity.split(':');
    let owner = fields.next()?.parse::<u32>().ok()?.checked_sub(1);
    let start = fields.next()?.parse::<u32>().ok()?;
    let end = fields.next()?.parse::<u32>().ok()?;
    if fields.next().is_some() || start >= end {
        return None;
    }
    Some((owner, start..end))
}

/// Source-backed `tsconfig.json` options needed to prove script membership and module scope.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypeScriptProjectConfig {
    pub files: Option<Vec<String>>,
    pub include: Option<Vec<String>>,
    pub exclude: Option<Vec<String>>,
    pub out_dir: Option<String>,
    pub module_detection: Option<String>,
    pub module: Option<String>,
    pub jsx: Option<String>,
}

/// Stable identity for a supported TypeScript project configuration.
pub fn typescript_project_identity(config: &TypeScriptProjectConfig) -> String {
    let mut identity = String::from("typescript_project:v1:");
    push_optional_strings(&mut identity, config.files.as_deref());
    push_optional_strings(&mut identity, config.include.as_deref());
    push_optional_strings(&mut identity, config.exclude.as_deref());
    push_optional_string(&mut identity, config.out_dir.as_deref());
    push_optional_string(&mut identity, config.module_detection.as_deref());
    push_optional_string(&mut identity, config.module.as_deref());
    push_optional_string(&mut identity, config.jsx.as_deref());
    identity
}

/// Decodes a project identity, rejecting unsupported or malformed settings.
pub fn typescript_project_config(identity: &str) -> Option<TypeScriptProjectConfig> {
    if identity == "unproven" {
        return None;
    }
    let mut rest = identity.strip_prefix("typescript_project:v1:")?;
    let (files, next) = take_optional_strings(rest)?;
    rest = next;
    let (include, next) = take_optional_strings(rest)?;
    rest = next;
    let (exclude, next) = take_optional_strings(rest)?;
    rest = next;
    let (out_dir, next) = take_optional_string(rest)?;
    rest = next;
    let (module_detection, next) = take_optional_string(rest)?;
    rest = next;
    let (module, next) = take_optional_string(rest)?;
    let (jsx, rest) = take_optional_string(next)?;
    if !rest.is_empty()
        || module_detection
            .as_deref()
            .is_some_and(|value| !matches!(value, "auto" | "legacy" | "force"))
        || module.as_deref().is_some_and(|value| {
            !matches!(
                value,
                "commonjs"
                    | "es6"
                    | "es2015"
                    | "es2020"
                    | "es2022"
                    | "esnext"
                    | "node16"
                    | "node18"
                    | "node20"
                    | "nodenext"
                    | "preserve"
            )
        })
        || jsx.as_deref().is_some_and(|value| {
            !matches!(
                value,
                "preserve" | "react-native" | "react-jsx" | "react-jsxdev" | "react"
            )
        })
        || out_dir
            .as_deref()
            .is_some_and(|value| !valid_typescript_project_path(value))
        || files
            .iter()
            .chain(include.iter())
            .chain(exclude.iter())
            .flatten()
            .any(|value| !valid_typescript_project_path(value))
    {
        return None;
    }
    Some(TypeScriptProjectConfig {
        files,
        include,
        exclude,
        out_dir,
        module_detection,
        module,
        jsx,
    })
}

pub(crate) fn valid_typescript_project_path(value: &str) -> bool {
    !value.is_empty()
        && !value.starts_with('/')
        && !value.as_bytes().get(1).is_some_and(|byte| *byte == b':')
        && !value.contains('\\')
        && !value.chars().any(char::is_control)
}

/// Decodes a source-backed `package.json` type setting used by TypeScript module detection.
pub fn typescript_package_type(identity: &str) -> Option<&str> {
    match identity {
        "typescript_package:v1:module" => Some("module"),
        "typescript_package:v1:commonjs" => Some("commonjs"),
        "typescript_package:v1:absent" => Some("absent"),
        _ => None,
    }
}

fn push_optional_strings(target: &mut String, values: Option<&[String]>) {
    let Some(values) = values else {
        target.push('0');
        return;
    };
    target.push('1');
    push_length_prefixed(target, &values.len().to_string());
    for value in values {
        push_length_prefixed(target, value);
    }
}

fn take_optional_strings(source: &str) -> Option<(Option<Vec<String>>, &str)> {
    match source.as_bytes().first().copied()? {
        b'0' => Some((None, &source[1..])),
        b'1' => {
            let (count, mut rest) = take_length_prefixed(&source[1..])?;
            let count = count.parse::<usize>().ok()?;
            if count > rest.len() / 2 {
                return None;
            }
            let mut values = Vec::with_capacity(count);
            for _ in 0..count {
                let (value, tail) = take_length_prefixed(rest)?;
                if !valid_typescript_project_path(value) {
                    return None;
                }
                values.push(value.to_owned());
                rest = tail;
            }
            Some((Some(values), rest))
        }
        _ => None,
    }
}

fn push_optional_string(target: &mut String, value: Option<&str>) {
    match value {
        Some(value) => {
            target.push('1');
            push_length_prefixed(target, value);
        }
        None => target.push('0'),
    }
}

fn take_optional_string(source: &str) -> Option<(Option<String>, &str)> {
    match source.as_bytes().first().copied()? {
        b'0' => Some((None, &source[1..])),
        b'1' => {
            let (value, rest) = take_length_prefixed(&source[1..])?;
            if value.is_empty() || value.chars().any(char::is_control) {
                return None;
            }
            Some((Some(value.to_owned()), rest))
        }
        _ => None,
    }
}

/// Encode `(base symbol, field name, concrete type)` triples in sorted, unambiguous form.
#[cfg(any(feature = "lang-typescript", test))]
pub fn interface_generic_fields_identity(fields: &[(u32, &str, &str)]) -> String {
    let mut identity = String::from("generic_fields:");
    for &(base, name, concrete) in fields {
        push_length_prefixed(&mut identity, &base.to_string());
        push_length_prefixed(&mut identity, name);
        push_length_prefixed(&mut identity, concrete);
    }
    identity
}

/// Decode generic-field evidence, rejecting malformed, duplicate or unsorted entries.
pub fn interface_generic_fields(identity: &str) -> Option<Vec<(u32, &str, &str)>> {
    let mut rest = identity.strip_prefix("generic_fields:")?;
    let mut fields = Vec::new();
    let mut previous = None;
    while !rest.is_empty() {
        let (base, tail) = take_length_prefixed(rest)?;
        let base = base.parse::<u32>().ok()?;
        let (name, tail) = take_length_prefixed(tail)?;
        let (concrete, tail) = take_length_prefixed(tail)?;
        if name.is_empty() || concrete.is_empty() || previous.is_some_and(|key| key >= (base, name))
        {
            return None;
        }
        fields.push((base, name, concrete));
        previous = Some((base, name));
        rest = tail;
    }
    (!fields.is_empty()).then_some(fields)
}

/// Sparse exact source identity, indexed into the local symbol or reference vector.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceIdentity {
    pub kind: SourceIdentityKind,
    pub index: u32,
    pub identity: String,
}

/// Declared or constructed type of a name in a scope, for receiver typing (resolution step 5).
/// An empty type retains a lexical shadow or a write of unknown type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Binding {
    pub scope: Option<u32>,
    pub name: Name,
    pub type_name: Name,
    pub line: u32,
    /// Half-open byte range in which the binding is active, when source-proven.
    pub visibility: Option<std::ops::Range<u32>>,
    /// Source byte of the declaration, used to resolve its RHS before activation.
    pub value_byte: u32,
    /// True for declared types; false for factory or constructor results.
    pub declared: bool,
}

/// Simple Julia variable argument of a call, indexed into [`Facts::refs`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JuliaCallArgument {
    pub reference: u32,
    pub position: u8,
    pub binding: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[repr(u8)]
pub enum EnvAccess {
    Read = 0,
    Write = 1,
    /// Assignment in a test suite's setup callback; its scope is the suite.
    SetupWrite = 2,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnvRead {
    pub name: String,
    pub scope: Option<u32>,
    pub line: u32,
    pub access: EnvAccess,
}

/// A field key, including JavaScript strings that cannot be represented as UTF-8.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FieldName {
    Text(String),
    Utf16(Vec<u16>),
}

impl FieldName {
    pub fn text(&self) -> Option<&str> {
        match self {
            Self::Text(value) => Some(value),
            Self::Utf16(_) => None,
        }
    }

    /// Unambiguous token in a comma-separated field list, before transport escaping.
    pub fn token(&self) -> String {
        use std::fmt::Write as _;

        if let Self::Text(value) = self
            && !value.is_empty()
            && !value
                .chars()
                .any(|ch| ch.is_whitespace() || ch.is_control() || matches!(ch, ',' | '"' | '\\'))
        {
            return value.clone();
        }
        let units: Vec<u16> = match self {
            Self::Text(value) => value.encode_utf16().collect(),
            Self::Utf16(value) => value.clone(),
        };
        let mut result = String::from("\"");
        for item in char::decode_utf16(units) {
            match item {
                Ok('"') => result.push_str("\\\""),
                Ok('\\') => result.push_str("\\\\"),
                Ok(ch) if (ch as u32) < 0x20 => {
                    let _ = write!(result, "\\u{:04x}", ch as u32);
                }
                Ok(ch) => result.push(ch),
                Err(error) => {
                    let _ = write!(result, "\\u{:04x}", error.unpaired_surrogate());
                }
            }
        }
        result.push('"');
        result
    }
}

/// Field names of a type: card content only, no graph nodes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fields {
    pub owner: u32,
    pub names: Vec<FieldName>,
    /// Declared type per field (empty when unknown), parallel to `names`.
    pub types: Vec<String>,
}

/// One tuple field of one enum variant: `Variant(T0, T1)` yields two entries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VariantField {
    pub owner: u32,
    pub variant: Name,
    pub index: u32,
    pub type_name: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum EnvSource {
    EnvExample = 1,
    Compose,
    Dockerfile,
    Ci,
    Kubernetes,
}

impl EnvSource {
    pub fn from_u8(value: u8) -> Option<Self> {
        [
            Self::EnvExample,
            Self::Compose,
            Self::Dockerfile,
            Self::Ci,
            Self::Kubernetes,
        ]
        .into_iter()
        .find(|source| *source as u8 == value)
    }

    pub const fn id(self) -> &'static str {
        match self {
            Self::EnvExample => ".env.example",
            Self::Compose => "compose",
            Self::Dockerfile => "dockerfile",
            Self::Ci => "ci",
            Self::Kubernetes => "k8s",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnvDef {
    pub name: String,
    pub source: EnvSource,
    pub line: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigKey {
    /// Dotted key path, max depth 6; values are never stored.
    pub path: String,
    pub kind: ValueKind,
    pub line: u32,
}

/// Kind of a config value; the value itself is never stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[repr(u8)]
pub enum ValueKind {
    Object = 1,
    Array,
    String,
    Number,
    Bool,
    Null,
}

impl ValueKind {
    pub fn from_u8(value: u8) -> Option<Self> {
        [
            Self::Object,
            Self::Array,
            Self::String,
            Self::Number,
            Self::Bool,
            Self::Null,
        ]
        .into_iter()
        .find(|kind| *kind as u8 == value)
    }

    #[cfg(test)]
    pub fn id(self) -> &'static str {
        match self {
            Self::Object => "object",
            Self::Array => "array",
            Self::String => "string",
            Self::Number => "number",
            Self::Bool => "bool",
            Self::Null => "null",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextSegment {
    pub heading: String,
    /// Page, sheet or line where the segment starts.
    pub locator: u32,
    pub text: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AssetMeta {
    pub format: String,
    pub width: u32,
    pub height: u32,
    pub duration_ms: u32,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Manifest {
    pub module: Option<String>,
    /// Dependency name and version requirement.
    pub deps: Vec<(String, String)>,
    pub members: Vec<String>,
    pub source_roots: Vec<String>,
    pub include_dirs: Vec<String>,
    pub entrypoints: Vec<String>,
    /// Cargo crate roots with library identity retained for module resolution.
    pub rust_target_roots: Vec<RustTargetRoot>,
    /// TypeScript project scope and Deno remapping evidence encoded as tagged strings.
    pub project_links: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RustTargetRoot {
    /// Path relative to `Cargo.toml`.
    pub path: String,
    pub is_library: bool,
}

/// One source-backed Go embed pattern, before filesystem resolution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GoEmbed {
    pub symbol: u32,
    pub line: u32,
    pub pattern: Vec<u8>,
}

/// Everything extracted from one file.
/// How completely a file was analyzed; ordered by how much of the file's facts may be missing.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum Coverage {
    #[default]
    Complete = 0,
    /// The parser recovered from syntax errors; facts outside the error regions stand.
    ParseErrors = 1,
    /// The query match limit cut extraction short; later matches are missing.
    MatchLimit = 2,
    /// A deep language without an available grammar or query in this build.
    NoGrammar = 3,
    /// The parser failed or panicked; the file contributes no facts.
    Failed = 4,
    /// The source could not be read; the file contributes no facts.
    Unreadable = 5,
    /// Code kept by path only: a minified bundle or a file above the read limit.
    NotParsed = 6,
}

impl Coverage {
    pub const fn from_u8(value: u8) -> Option<Self> {
        match value {
            0 => Some(Self::Complete),
            1 => Some(Self::ParseErrors),
            2 => Some(Self::MatchLimit),
            3 => Some(Self::NoGrammar),
            4 => Some(Self::Failed),
            5 => Some(Self::Unreadable),
            6 => Some(Self::NotParsed),
            _ => None,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Complete => "complete",
            Self::ParseErrors => "parse errors",
            Self::MatchLimit => "match limit",
            Self::NoGrammar => "no grammar",
            Self::Failed => "failed",
            Self::Unreadable => "unreadable",
            Self::NotParsed => "not parsed",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Facts {
    /// Declared package, namespace or module name (Go package, Java package, C# namespace).
    pub package: Option<String>,
    pub symbols: Vec<Symbol>,
    pub imports: Vec<Import>,
    pub refs: Vec<Ref>,
    pub go_embeds: Vec<GoEmbed>,
    /// Unqualified builtins retained so cross-file Julia Base extensions can be dispatched.
    pub julia_builtin_calls: Vec<u32>,
    /// Sparse simple-variable arguments for Julia calls, sorted by reference and position.
    pub julia_call_arguments: Vec<JuliaCallArgument>,
    /// Exact language-level callable identities, stored only for labeled declarations/calls.
    pub source_identities: Option<Box<[SourceIdentity]>>,
    pub bindings: Vec<Binding>,
    pub envs: Vec<EnvRead>,
    pub fields: Vec<Fields>,
    pub variant_fields: Vec<VariantField>,
    pub env_defs: Vec<EnvDef>,
    pub config_keys: Vec<ConfigKey>,
    pub texts: Vec<TextSegment>,
    pub asset: Option<AssetMeta>,
    pub manifest: Option<Manifest>,
    /// Number of lines of the file.
    pub lines: u32,
    /// Leading comment of the file (module or package documentation), whitespace-normalized,
    /// max 400 chars.
    pub doc: String,
    /// Distinct words of top-level code outside every symbol, as [`Symbol::terms`].
    pub terms: String,
    /// The file is an executable entrypoint (shebang, `__main__` block).
    pub entry: bool,
    pub coverage: Coverage,
}

impl Facts {
    pub fn is_julia_builtin_call(&self, reference: u32) -> bool {
        self.julia_builtin_calls.binary_search(&reference).is_ok()
    }

    pub fn call_arguments_for(&self, reference: u32) -> &[JuliaCallArgument] {
        let start = self
            .julia_call_arguments
            .partition_point(|argument| argument.reference < reference);
        let end = start
            + self.julia_call_arguments[start..]
                .partition_point(|argument| argument.reference == reference);
        &self.julia_call_arguments[start..end]
    }

    pub fn source_identity(&self, kind: SourceIdentityKind, index: u32) -> Option<&str> {
        let identities = self.source_identities.as_deref()?;
        let position = identities
            .binary_search_by_key(&(kind, index), |item| (item.kind, item.index))
            .ok()?;
        Some(identities[position].identity.as_str())
    }

    /// The call before a call on its result (`SourceIdentityKind::CallChains`), both by byte.
    pub fn call_chains(&self) -> crate::domain::hash::FastMap<u32, u32> {
        self.source_identity(SourceIdentityKind::CallChains, 0)
            .unwrap_or_default()
            .lines()
            .filter_map(|line| {
                let (call, before) = line.split_once('\t')?;
                Some((call.parse().ok()?, before.parse().ok()?))
            })
            .collect()
    }

    /// Forms of the arguments (`SourceIdentityKind::CallArguments`) per byte of the call.
    pub fn call_arguments(&self) -> crate::domain::hash::FastMap<u32, &str> {
        self.source_identity(SourceIdentityKind::CallArguments, 0)
            .unwrap_or_default()
            .lines()
            .filter_map(|line| {
                let (byte, forms) = line.split_once('\t')?;
                Some((byte.parse().ok()?, forms))
            })
            .collect()
    }
}

impl Facts {
    /// Returns growth slack to the allocator: the facts of every file stay in memory until the
    /// resolver is done.
    pub fn shrink_to_fit(&mut self) {
        self.symbols.shrink_to_fit();
        self.imports.shrink_to_fit();
        self.refs.shrink_to_fit();
        self.go_embeds.shrink_to_fit();
        self.julia_builtin_calls.shrink_to_fit();
        self.julia_call_arguments.shrink_to_fit();
        self.bindings.shrink_to_fit();
        self.envs.shrink_to_fit();
        self.fields.shrink_to_fit();
        self.env_defs.shrink_to_fit();
        self.config_keys.shrink_to_fit();
        self.texts.shrink_to_fit();
        self.doc.shrink_to_fit();
        self.terms.shrink_to_fit();
    }
}

/// Truncates to at most `max` characters, appending `…` when shortened.
pub fn clip(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let mut clipped: String = text.chars().take(max.saturating_sub(1)).collect();
    clipped.push('…');
    clipped
}

/// A receiver that is too long: `new Builder().add(new Row() { ... }).build()` keeps its steps
/// and loses what stands inside of brackets, which no receiver needs. What is left leads on only as
/// a whole, so a chain of names and calls may be [`CHAIN_FACTOR`] times as long.
pub fn clip_receiver(text: &str, max: usize) -> String {
    if text.len() <= max || text.chars().nth(max).is_none() {
        return clip_space(text, max);
    }
    // The name of a class leads to its members only as a whole.
    let part = |byte: u8| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'$' | b'.');
    if text.bytes().all(part) {
        return text.to_owned();
    }
    let mut short = String::new();
    let mut open: Vec<char> = Vec::new();
    let mut chars = text.chars();
    while let Some(ch) = chars.next() {
        match ch {
            '"' | '\'' => {
                while let Some(inside) = chars.next() {
                    if inside == '\\' {
                        chars.next();
                    } else if inside == ch {
                        break;
                    }
                }
                if open.is_empty() {
                    short.push(ch);
                    short.push(ch);
                }
            }
            '(' | '[' | '{' => {
                if open.is_empty() && ch != '{' {
                    short.push(ch);
                }
                open.push(ch);
            }
            ')' | ']' | '}' => {
                open.pop();
                if open.is_empty() && ch != '}' {
                    short.push(ch);
                }
            }
            _ if open.is_empty() => short.push(ch),
            _ => {}
        }
    }
    if !open.is_empty() {
        return clip_space(text, max);
    }
    // Fluent calls stand on lines of their own.
    let mut chain = String::with_capacity(short.len());
    for word in short.split_whitespace() {
        let joined = chain.is_empty() || word.starts_with(['.', '?', '!']) || chain.ends_with('.');
        if !joined {
            chain.push(' ');
        }
        chain.push_str(word);
    }
    let step = |byte: u8| part(byte) || matches!(byte, b'(' | b')' | b'[' | b']' | b'?' | b'!');
    let made = chain.strip_prefix("new ").unwrap_or(&chain);
    let whole = made.bytes().all(step) && !made.contains("??");
    clip_space(&chain, if whole { max * CHAIN_FACTOR } else { max })
}

/// How many times the limit a chain without arguments may take.
const CHAIN_FACTOR: usize = 4;

/// [`normalize_space`] then [`clip`], with one string unless the text is too long.
pub fn clip_space(text: &str, max: usize) -> String {
    let normalized = normalize_space(text);
    if normalized.len() <= max && normalized.is_ascii() {
        return normalized;
    }
    if normalized.chars().count() <= max {
        return normalized;
    }
    clip(&normalized, max)
}

/// Collapses whitespace runs to one space and trims.
pub fn normalize_space(text: &str) -> String {
    // Fast path: already-normalized ASCII text (no leading, trailing, or
    // repeated whitespace and no other ASCII whitespace) is returned as is.
    if text.is_ascii() {
        let bytes = text.as_bytes();
        let mut prev_space = true;
        let mut normalized = true;
        for (index, &byte) in bytes.iter().enumerate() {
            if byte == b' ' {
                if prev_space || index + 1 == bytes.len() {
                    normalized = false;
                    break;
                }
                prev_space = true;
            } else if byte.is_ascii_whitespace() {
                normalized = false;
                break;
            } else {
                prev_space = false;
            }
        }
        if normalized {
            return text.to_owned();
        }
    }
    let mut out = String::with_capacity(text.len());
    for word in text.split_whitespace() {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(word);
    }
    out
}

/// First sentence of a comment text, max 120 chars. `<summary>` of C# is no part of it.
pub fn first_sentence(text: &str) -> String {
    let text = normalize_space(text);
    let text = text
        .strip_prefix("<summary>")
        .map_or(&*text, str::trim_start);
    let text = text.split("</summary>").next().unwrap_or(text).trim_end();
    let end = text
        .char_indices()
        .find(|&(index, ch)| {
            ch == '.'
                && text[index + 1..]
                    .chars()
                    .next()
                    .is_none_or(char::is_whitespace)
        })
        .map_or(text.len(), |(index, _)| index + 1);
    clip(&text[..end], 120)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_chain_keeps_its_steps() {
        let lines = "new LoggerConfiguration()\n        .MinimumLevel.Verbose()\n        .Enrich.WithProperty(\"Logger\", \"logger1\")\n        .WriteTo";
        assert_eq!(
            clip_receiver(lines, 80),
            "new LoggerConfiguration().MinimumLevel.Verbose().Enrich.WithProperty().WriteTo"
        );
        let long = format!("rows{}", "\n  .filter { it.isReady }".repeat(12));
        assert_eq!(
            clip_receiver(&long, 80),
            format!("rows{}", ".filter".repeat(12))
        );
        // No chain: an expression is cut as before.
        let sum = format!("({} + 1)", "a".repeat(100));
        assert_eq!(clip_receiver(&sum, 80).chars().count(), 2);
        let words = format!("a ?? {}", "b".repeat(100));
        assert_eq!(clip_receiver(&words, 80).chars().count(), 80);
    }

    #[test]
    fn field_tokens_distinguish_separators_empty_and_surrogates() {
        assert_eq!(FieldName::Text("a".to_owned()).token(), "a");
        assert_eq!(FieldName::Text("a,b".to_owned()).token(), "\"a,b\"");
        assert_eq!(FieldName::Text(String::new()).token(), "\"\"");
        assert_eq!(FieldName::Utf16(vec![0xd800]).token(), "\"\\ud800\"");
        assert_eq!(
            FieldName::Text("\\ud800".to_owned()).token(),
            "\"\\\\ud800\""
        );
        assert_eq!(FieldName::Text("a\nb".to_owned()).token(), "\"a\\u000ab\"");
    }

    #[test]
    fn kind_ids_round_trip() {
        for kind in SYM_KINDS {
            assert_eq!(SymKind::from_id(kind.id()), Some(kind));
            assert_eq!(SymKind::from_u8(kind as u8), Some(kind));
        }
        for kind in REF_KINDS {
            assert_eq!(RefKind::from_u8(kind as u8), Some(kind));
        }
        assert_eq!(EnvSource::from_u8(EnvSource::Ci as u8), Some(EnvSource::Ci));
    }

    #[test]
    fn text_helpers_normalize_clip_and_cut_sentences() {
        assert_eq!(normalize_space("  fn  a(\n  b )  "), "fn a( b )");
        assert_eq!(clip("abcdef", 4), "abc…");
        assert_eq!(clip("abc", 4), "abc");
        assert_eq!(first_sentence("Parses input. Then more."), "Parses input.");
        assert_eq!(
            first_sentence("Uses v1.2 format\nfor x"),
            "Uses v1.2 format for x"
        );
    }

    #[test]
    fn rust_module_path_qualifiers_round_trip_paths_without_delimiter_assumptions() {
        let qualifier = rust_module_path_ref_qualifier("inventory::r#type", "thread_files/naïve");
        assert_eq!(
            rust_module_path_ref_context(&qualifier),
            Some(("inventory::r#type", "thread_files/naïve"))
        );
        assert_eq!(rust_module_path_ref_context("receiver"), None);
        assert_eq!(
            rust_module_path_ref_context("silphscope:rust-module-path:99:x"),
            None
        );
    }
}
