//! File types: languages and formats with their ids, depth and suffixes (`docs/documentation.md`, Corpus model).

/// Every language and non-code format the corpus model knows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[repr(u8)]
pub enum FileType {
    Go = 1,
    Rust,
    TypeScript,
    JavaScript,
    Vue,
    Svelte,
    Astro,
    Python,
    Java,
    Kotlin,
    Scala,
    Groovy,
    CSharp,
    VbNet,
    C,
    Cpp,
    ObjC,
    Swift,
    Ruby,
    Php,
    Lua,
    Zig,
    Elixir,
    Erlang,
    Dart,
    Julia,
    R,
    OCaml,
    Fortran,
    Pascal,
    Lisp,
    Solidity,
    PowerShell,
    Bash,
    Sql,
    Terraform,
    Robot,
    Apex,
    Razor,
    Blade,
    Ejs,
    Jinja,
    Cobol,
    Jcl,
    Cics,
    Xaml,
    Json,
    Yaml,
    Toml,
    Xml,
    Ini,
    Properties,
    Proto,
    GraphQl,
    Dockerfile,
    Make,
    EnvExample,
    Markdown,
    Text,
    Rst,
    Org,
    AsciiDoc,
    Tex,
    Html,
    Pdf,
    Docx,
    Xlsx,
    Pptx,
    OpenDocument,
    Rtf,
    LegacyOffice,
    Csv,
    Image,
    Svg,
    Video,
    Audio,
    Css,
}

/// What kind of content a file type holds; decides the default role.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Class {
    Deep,
    Config,
    Doc,
    Asset,
}

/// Suffixes that need content markers to pick a file type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ambiguous {
    /// `.h`: C, C++ or Objective-C.
    Header,
    /// `.m`: Objective-C, else unknown.
    M,
    /// `.inc`, `.pp`: Pascal, else unknown.
    PascalInclude,
    /// `.cl`: Common Lisp, else unknown.
    Cl,
    /// `.cls`: Apex, else unknown.
    Cls,
    /// `.dcl`, `.prc`, `.proc`, `.csd`: declarations of COBOL, JCL or CICS, a procedure of SQL,
    /// else unknown.
    Mainframe,
    /// `.cmp`, `.page`, `.component`: markup of Salesforce, else unknown.
    SalesforceMarkup,
}

/// Result of name-based detection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Detection {
    Known(FileType),
    Ambiguous(Ambiguous),
    /// File without an extension: [`shebang_type`] decides.
    Shebang,
    Unknown,
}

/// Every file type in discriminant order (1-based).
pub const ALL: [FileType; 77] = {
    use FileType::*;
    [
        Go,
        Rust,
        TypeScript,
        JavaScript,
        Vue,
        Svelte,
        Astro,
        Python,
        Java,
        Kotlin,
        Scala,
        Groovy,
        CSharp,
        VbNet,
        C,
        Cpp,
        ObjC,
        Swift,
        Ruby,
        Php,
        Lua,
        Zig,
        Elixir,
        Erlang,
        Dart,
        Julia,
        R,
        OCaml,
        Fortran,
        Pascal,
        Lisp,
        Solidity,
        PowerShell,
        Bash,
        Sql,
        Terraform,
        Robot,
        Apex,
        Razor,
        Blade,
        Ejs,
        Jinja,
        Cobol,
        Jcl,
        Cics,
        Xaml,
        Json,
        Yaml,
        Toml,
        Xml,
        Ini,
        Properties,
        Proto,
        GraphQl,
        Dockerfile,
        Make,
        EnvExample,
        Markdown,
        Text,
        Rst,
        Org,
        AsciiDoc,
        Tex,
        Html,
        Pdf,
        Docx,
        Xlsx,
        Pptx,
        OpenDocument,
        Rtf,
        LegacyOffice,
        Csv,
        Image,
        Svg,
        Video,
        Audio,
        Css,
    ]
};

impl FileType {
    /// Languages with common bindings share one representative.
    pub const fn family(self) -> Self {
        use FileType::*;
        match self {
            JavaScript | Vue | Svelte | Astro | Ejs => TypeScript,
            Cpp | ObjC => C,
            Kotlin | Scala | Groovy => Java,
            VbNet | Razor | Xaml => CSharp,
            Blade => Php,
            other => other,
        }
    }

    pub const fn from_u8(value: u8) -> Option<Self> {
        if value == 0 || value as usize > ALL.len() {
            return None;
        }
        Some(ALL[value as usize - 1])
    }

    pub fn from_id(id: &str) -> Option<Self> {
        ALL.into_iter().find(|file_type| file_type.id() == id)
    }

    /// Stable id used in output and in the `-l` filter.
    /// Documents whose line numbers are pages, slides or paragraphs of a binary file, so their
    /// source cannot be quoted by line.
    pub const fn is_binary_document(self) -> bool {
        matches!(
            self,
            Self::Pdf
                | Self::Docx
                | Self::Xlsx
                | Self::Pptx
                | Self::OpenDocument
                | Self::Rtf
                | Self::LegacyOffice
        )
    }

    pub const fn id(self) -> &'static str {
        use FileType::*;
        match self {
            Go => "go",
            Rust => "rust",
            TypeScript => "typescript",
            JavaScript => "javascript",
            Vue => "vue",
            Svelte => "svelte",
            Astro => "astro",
            Python => "python",
            Java => "java",
            Kotlin => "kotlin",
            Scala => "scala",
            Groovy => "groovy",
            CSharp => "csharp",
            VbNet => "vbnet",
            C => "c",
            Cpp => "cpp",
            ObjC => "objc",
            Swift => "swift",
            Ruby => "ruby",
            Php => "php",
            Lua => "lua",
            Zig => "zig",
            Elixir => "elixir",
            Erlang => "erlang",
            Dart => "dart",
            Julia => "julia",
            R => "r",
            OCaml => "ocaml",
            Fortran => "fortran",
            Pascal => "pascal",
            Lisp => "lisp",
            Solidity => "solidity",
            PowerShell => "powershell",
            Bash => "bash",
            Sql => "sql",
            Terraform => "terraform",
            Robot => "robot",
            Apex => "apex",
            Razor => "razor",
            Blade => "blade",
            Ejs => "ejs",
            Jinja => "jinja",
            Cobol => "cobol",
            Jcl => "jcl",
            Cics => "cics",
            Xaml => "xaml",
            Json => "json",
            Yaml => "yaml",
            Toml => "toml",
            Xml => "xml",
            Ini => "ini",
            Properties => "properties",
            Proto => "proto",
            GraphQl => "graphql",
            Dockerfile => "dockerfile",
            Make => "make",
            EnvExample => "env",
            Markdown => "markdown",
            Text => "text",
            Rst => "rst",
            Org => "org",
            AsciiDoc => "asciidoc",
            Tex => "tex",
            Html => "html",
            Pdf => "pdf",
            Docx => "docx",
            Xlsx => "xlsx",
            Pptx => "pptx",
            OpenDocument => "opendocument",
            Rtf => "rtf",
            LegacyOffice => "legacy-office",
            Csv => "csv",
            Image => "image",
            Svg => "svg",
            Video => "video",
            Audio => "audio",
            Css => "css",
        }
    }

    pub const fn class(self) -> Class {
        use FileType::*;
        match self {
            Json | Yaml | Toml | Xml | Ini | Properties | Proto | GraphQl | Dockerfile | Make
            | EnvExample => Class::Config,
            Markdown | Text | Rst | Org | AsciiDoc | Tex | Html | Pdf | Docx | Xlsx | Pptx
            | OpenDocument | Rtf | LegacyOffice | Csv | Css => Class::Doc,
            Image | Svg | Video | Audio => Class::Asset,
            _ => Class::Deep,
        }
    }

    pub const fn is_code(self) -> bool {
        matches!(self.class(), Class::Deep)
    }
}

const BLADE_SUFFIX: &[u8] = b".blade.php";
/// Longer than every known extension.
const MAX_EXTENSION: usize = 32;

/// Detects the file type from the file name alone (lowercase suffix match, longest first).
pub fn detect(name: &str) -> Detection {
    use FileType::*;
    match name {
        "Dockerfile" | "dockerfile" | "Containerfile" => return Detection::Known(Dockerfile),
        "Makefile" | "makefile" | "GNUmakefile" => return Detection::Known(Make),
        "Rakefile" | "rakefile" | "Guardfile" | "Capfile" | "Vagrantfile" | "Fastfile"
        | "Podfile" | "Dangerfile" | "Brewfile" => return Detection::Known(Ruby),
        ".env.example" => return Detection::Known(EnvExample),
        _ => {}
    }
    let bytes = name.as_bytes();
    if bytes.len() >= BLADE_SUFFIX.len()
        && bytes[bytes.len() - BLADE_SUFFIX.len()..].eq_ignore_ascii_case(BLADE_SUFFIX)
    {
        return Detection::Known(Blade);
    }
    let Some(dot) = name.rfind('.') else {
        return Detection::Shebang;
    };
    if dot == 0 {
        return Detection::Unknown;
    }
    // Lowercase on the stack: called for each path-like literal of every configuration file.
    let mut buffer = [0; MAX_EXTENSION];
    let extension = bytes
        .get(dot + 1..)
        .filter(|extension| extension.len() <= MAX_EXTENSION)
        .and_then(|extension| {
            let lower = &mut buffer[..extension.len()];
            lower.copy_from_slice(extension);
            lower.make_ascii_lowercase();
            std::str::from_utf8(lower).ok()
        })
        .unwrap_or_default();
    let file_type = match extension {
        "go" => Go,
        "rs" => Rust,
        "ts" | "tsx" | "mts" | "cts" | "ets" => TypeScript,
        "js" | "jsx" | "mjs" | "cjs" => JavaScript,
        "vue" => Vue,
        "svelte" => Svelte,
        "astro" => Astro,
        "py" | "pyi" => Python,
        "java" => Java,
        "kt" | "kts" => Kotlin,
        "scala" => Scala,
        "groovy" | "gradle" => Groovy,
        "cs" => CSharp,
        "vb" => VbNet,
        "c" => C,
        "cpp" | "cc" | "cxx" | "hpp" | "hh" | "hxx" | "cu" | "cuh" | "metal" | "inl" | "ipp"
        | "tpp" | "tcc" | "txx" | "ixx" | "cppm" | "ino" => Cpp,
        "mm" => ObjC,
        "swift" => Swift,
        "rb" | "rake" | "ru" | "gemspec" => Ruby,
        "php" => Php,
        "lua" | "luau" | "toc" => Lua,
        "zig" => Zig,
        "ex" | "exs" => Elixir,
        "erl" | "hrl" | "escript" => Erlang,
        "dart" => Dart,
        "jl" => Julia,
        "r" => R,
        "ml" | "mli" => OCaml,
        "f" | "f90" | "f95" | "f03" | "f08" => Fortran,
        "pas" | "dpr" | "dpk" | "lpr" | "dfm" | "lfm" | "lpk" => Pascal,
        "lisp" | "lsp" | "asd" => Lisp,
        "sol" => Solidity,
        "ps1" | "psm1" | "psd1" => PowerShell,
        "sh" | "bash" | "bats" | "zsh" | "ksh" => Bash,
        "sql" | "ddl" => Sql,
        "tf" | "tfvars" | "hcl" => Terraform,
        "robot" | "resource" => Robot,
        // `.apex` is a script that runs once, without a class around it.
        "trigger" | "apex" => Apex,
        "razor" | "cshtml" => Razor,
        "ejs" => Ejs,
        "j2" | "jinja" | "jinja2" => Jinja,
        "cbl" | "cob" | "cobol" | "cpy" | "pco" | "sqb" | "cpb" | "dclgen" => Cobol,
        "jcl" => Jcl,
        "bms" => Cics,
        "xaml" | "axaml" => Xaml,
        "json" | "jsonc" => Json,
        "yaml" | "yml" => Yaml,
        "toml" => Toml,
        "xml" => Xml,
        "ini" => Ini,
        "properties" => Properties,
        "proto" => Proto,
        "graphql" | "gql" => GraphQl,
        "dockerfile" => Dockerfile,
        "mk" => Make,
        "md" | "mdx" | "qmd" | "markdown" | "skill" => Markdown,
        "txt" | "text" | "conf" | "cfg" | "cnf" | "config" | "service" | "socket" | "timer"
        | "rules" => Text,
        "rst" => Rst,
        "org" => Org,
        "adoc" => AsciiDoc,
        "tex" => Tex,
        "html" | "htm" => Html,
        "pdf" => Pdf,
        "docx" | "docm" | "dotx" => Docx,
        "xlsx" | "xlsm" => Xlsx,
        "pptx" | "pptm" | "potx" => Pptx,
        "odt" | "ods" | "odp" => OpenDocument,
        "rtf" => Rtf,
        "doc" | "xls" | "ppt" => LegacyOffice,
        "csv" | "tsv" => Csv,
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "ico" => Image,
        "svg" => Svg,
        "mp4" | "mov" | "webm" | "mkv" | "avi" | "m4v" => Video,
        "mp3" | "wav" | "m4a" | "ogg" => Audio,
        "css" | "scss" | "less" => Css,
        "h" => return Detection::Ambiguous(Ambiguous::Header),
        "m" => return Detection::Ambiguous(Ambiguous::M),
        "inc" | "pp" => return Detection::Ambiguous(Ambiguous::PascalInclude),
        "cl" => return Detection::Ambiguous(Ambiguous::Cl),
        "cls" => return Detection::Ambiguous(Ambiguous::Cls),
        "dcl" | "prc" | "proc" | "csd" => return Detection::Ambiguous(Ambiguous::Mainframe),
        "cmp" | "page" | "component" => {
            return Detection::Ambiguous(Ambiguous::SalesforceMarkup);
        }
        // Names written as a sentence (`Sourcing nvm.sh with --no-use`, `shows version 0.0.2`)
        // have no extension.
        _ if bytes.contains(&b' ') => return Detection::Shebang,
        _ => return Detection::Unknown,
    };
    Detection::Known(file_type)
}

/// Words of a `.h` file that C does not have.
const CPP_WORDS: [&str; 7] = [
    "class",
    "namespace",
    "template",
    "constexpr",
    "noexcept",
    "typename",
    "static_cast",
];

/// `std::string load();`: C has no scopes. Comments of C name them, so their lines do not count.
fn names_a_scope(text: &str) -> bool {
    let word = |ch: char| ch.is_alphanumeric() || ch == '_';
    let mut code = text.lines().map(str::trim_start).filter(|line| {
        let comment = ["//", "/*", "*", "\\", "@"];
        !comment.iter().any(|sign| line.starts_with(sign))
    });
    code.any(|line| {
        let line = line.split("//").next().unwrap_or(line);
        let line = line.split("/*").next().unwrap_or(line);
        line.match_indices("::").any(|(at, _)| {
            let quoted = line[..at].matches('"').count() % 2 == 1;
            !quoted && line[..at].ends_with(word) && line[at + 2..].starts_with(word)
        })
    })
}

/// Decides an ambiguous suffix from the first 8 KiB; `cpp_sibling` is true when a C++ source
/// with the same stem exists next to a `.h` file.
pub fn resolve_ambiguous(ambiguous: Ambiguous, head: &[u8], cpp_sibling: bool) -> Option<FileType> {
    let text = String::from_utf8_lossy(head);
    let has_word = |word: &str| contains_word(&text, word);
    match ambiguous {
        Ambiguous::Header => {
            if text.contains("@interface") || text.contains("#import") {
                Some(FileType::ObjC)
            } else if cpp_sibling
                || CPP_WORDS.iter().any(|word| has_word(word))
                || names_a_scope(&text)
            {
                Some(FileType::Cpp)
            } else {
                Some(FileType::C)
            }
        }
        Ambiguous::M => (text.contains("#import")
            || text.contains("@interface")
            || text.contains("@implementation"))
        .then_some(FileType::ObjC),
        Ambiguous::PascalInclude => {
            let lower = text.to_ascii_lowercase();
            ["unit", "procedure", "function", "begin"]
                .iter()
                .any(|word| contains_word(&lower, word))
                .then_some(FileType::Pascal)
        }
        Ambiguous::Cl => text.trim_start().starts_with('(').then_some(FileType::Lisp),
        Ambiguous::Mainframe => {
            let upper = text.to_ascii_uppercase();
            let statement = |line: &str| line.starts_with("//") && !line.starts_with("///");
            if text
                .lines()
                .find(|line| !line.trim().is_empty())
                .is_some_and(statement)
            {
                Some(FileType::Jcl)
            } else if upper.contains("DEFINE ") && upper.contains("GROUP(") {
                Some(FileType::Cics)
            } else if upper.contains("CREATE ") && upper.contains("PROCEDURE") {
                Some(FileType::Sql)
            } else {
                let entry = upper.contains(" PIC ") || upper.contains("EXEC SQL");
                entry.then_some(FileType::Cobol)
            }
        }
        Ambiguous::Cls => declares_apex(&text).then_some(FileType::Apex),
        Ambiguous::SalesforceMarkup => {
            (text.contains("<aura:") || text.contains("<apex:")).then_some(FileType::Xml)
        }
    }
}

/// The text behind blanks and comments; nothing where a comment does not end.
fn behind_comments(text: &str) -> Option<&str> {
    let mut rest = text.trim_start();
    loop {
        rest = if let Some(comment) = rest.strip_prefix("/*") {
            comment[comment.find("*/")? + 2..].trim_start()
        } else if rest.starts_with("//") {
            rest[rest.find('\n')?..].trim_start()
        } else {
            return Some(rest);
        };
    }
}

/// The text behind the bracket that closes the one at the start.
fn behind_brackets(text: &str) -> Option<&str> {
    let (mut depth, mut quoted) = (0usize, false);
    for (at, ch) in text.char_indices() {
        match ch {
            '\'' => quoted = !quoted,
            '(' if !quoted => depth += 1,
            ')' if !quoted => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some(&text[at + 1..]);
                }
            }
            _ => {}
        }
    }
    None
}

/// Whether a `.cls` file starts with a class, interface or enumeration of Apex behind comments,
/// annotations and modifiers. Classes of LaTeX, Visual Basic, ObjectScript and OpenEdge do not.
fn declares_apex(text: &str) -> bool {
    // The head of a file can end in its first comment.
    let cut = text.len() >= 8000;
    let mut rest = text.trim_start_matches('\u{feff}');
    let (mut declared, mut words) = (false, 0);
    loop {
        let Some(next) = behind_comments(rest) else {
            return cut && (rest.trim_start().starts_with("/*") || declared);
        };
        rest = next;
        if let Some(annotation) = rest.strip_prefix('@') {
            let name = annotation
                .find(|ch: char| !ch.is_ascii_alphanumeric())
                .unwrap_or(annotation.len());
            rest = &annotation[name..];
            let bracket = rest.trim_start();
            if bracket.starts_with('(') {
                let Some(next) = behind_brackets(bracket) else {
                    return false;
                };
                rest = next;
            }
            continue;
        }
        let end = rest
            .find(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '_'))
            .unwrap_or(rest.len());
        let word = rest[..end].to_ascii_lowercase();
        if declared {
            // Behind the name.
            let Some(next) = behind_comments(&rest[end..]) else {
                return true;
            };
            let base = |word: &str| {
                let start = next.get(..word.len())?;
                let own = start.eq_ignore_ascii_case(word);
                own.then(|| next[word.len()..].trim_start())
            };
            let extends = base("extends ")
                .or_else(|| base("implements "))
                .is_some_and(|base| base.starts_with(|ch: char| ch.is_ascii_alphabetic()));
            return word.starts_with(|ch: char| ch.is_ascii_alphabetic())
                && (next.starts_with('{') || extends || cut && next.is_empty());
        }
        match word.as_str() {
            "class" | "interface" | "enum" => declared = true,
            "public" | "private" | "protected" | "global" | "virtual" | "abstract" | "with"
            | "without" | "inherited" | "sharing" | "static"
                if words < 8 => {}
            _ => return false,
        }
        words += 1;
        rest = &rest[end..];
    }
}

/// Language of an extensionless script by its `#!` interpreter: shells, Python, Node, Ruby and Lua.
pub fn shebang_type(head: &[u8]) -> Option<FileType> {
    let Some(rest) = head.strip_prefix(b"#!") else {
        return is_cobol_member(head).then_some(FileType::Cobol);
    };
    let line_end = rest
        .iter()
        .position(|&byte| byte == b'\n')
        .unwrap_or(rest.len());
    let line = String::from_utf8_lossy(&rest[..line_end]);
    let mut words = line.split_whitespace();
    let program = words.next()?;
    let program = program.rsplit('/').next().unwrap_or(program);
    let interpreter = if program == "env" {
        words.find(|word| !word.starts_with('-')).unwrap_or("")
    } else {
        program
    };
    let base = interpreter.trim_end_matches(|ch: char| ch.is_ascii_digit() || ch == '.');
    match base {
        "sh" | "bash" | "zsh" | "dash" | "ksh" | "bats" => Some(FileType::Bash),
        "lua" | "luajit" => Some(FileType::Lua),
        "python" => Some(FileType::Python),
        "node" | "nodejs" | "bun" => Some(FileType::JavaScript),
        "ruby" => Some(FileType::Ruby),
        _ => None,
    }
}

/// Whether a file without an extension is a copybook of COBOL as libraries of a mainframe hold it:
/// behind comments a data entry with its level in column 8 or later, and a picture.
fn is_cobol_member(head: &[u8]) -> bool {
    let mut lines = head.split(|&byte| byte == b'\n').filter(|line| {
        !line.iter().all(u8::is_ascii_whitespace) && !matches!(line.get(6), Some(b'*' | b'/'))
    });
    let entry = lines.next().is_some_and(|line| {
        let margin = line
            .iter()
            .take(7)
            .all(|&byte| byte == b' ' || byte.is_ascii_digit());
        let code = line.get(7..).unwrap_or_default().trim_ascii_start();
        let level = code.iter().take_while(|byte| byte.is_ascii_digit()).count();
        margin
            && (1..3).contains(&level)
            && code.get(level) == Some(&b' ')
            && code[level..]
                .trim_ascii_start()
                .first()
                .is_some_and(|byte| byte.is_ascii_alphabetic() || *byte == b':')
    });
    entry && memchr::memmem::find(&head.to_ascii_uppercase(), b" PIC").is_some()
}

/// Whole-word containment over ASCII identifier boundaries.
pub fn contains_word(text: &str, word: &str) -> bool {
    let bytes = text.as_bytes();
    let is_ident = |byte: u8| byte.is_ascii_alphanumeric() || byte == b'_';
    text.match_indices(word).any(|(start, _)| {
        let end = start + word.len();
        (start == 0 || !is_ident(bytes[start - 1])) && (end == bytes.len() || !is_ident(bytes[end]))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_round_trip_for_every_file_type() {
        for file_type in ALL {
            assert_eq!(FileType::from_id(file_type.id()), Some(file_type));
            assert_eq!(FileType::from_u8(file_type as u8), Some(file_type));
        }
        assert_eq!(FileType::from_u8(0), None);
        assert_eq!(FileType::from_u8(ALL.len() as u8 + 1), None);
    }

    #[test]
    fn detect_uses_longest_suffix_and_special_names() {
        let cases = [
            ("main.go", Detection::Known(FileType::Go)),
            ("View.blade.php", Detection::Known(FileType::Blade)),
            ("index.php", Detection::Known(FileType::Php)),
            ("App.TSX", Detection::Known(FileType::TypeScript)),
            ("analysis.R", Detection::Known(FileType::R)),
            ("solver.F90", Detection::Known(FileType::Fortran)),
            ("Dockerfile", Detection::Known(FileType::Dockerfile)),
            ("api.dockerfile", Detection::Known(FileType::Dockerfile)),
            ("Makefile", Detection::Known(FileType::Make)),
            ("rules.mk", Detection::Known(FileType::Make)),
            (".env.example", Detection::Known(FileType::EnvExample)),
            ("lib.h", Detection::Ambiguous(Ambiguous::Header)),
            ("x.cls", Detection::Ambiguous(Ambiguous::Cls)),
            ("setup.apex", Detection::Known(FileType::Apex)),
            ("run", Detection::Shebang),
            (".gitignore", Detection::Unknown),
            ("archive.zip", Detection::Unknown),
            ("styles.module.css", Detection::Known(FileType::Css)),
        ];
        for (name, want) in cases {
            assert_eq!(detect(name), want, "{name}");
        }
    }

    #[test]
    fn ambiguous_suffixes_follow_content_markers() {
        use Ambiguous::*;
        let cases: [(Ambiguous, &str, bool, Option<FileType>); 23] = [
            (
                Header,
                "#import <Foundation/Foundation.h>",
                false,
                Some(FileType::ObjC),
            ),
            (Header, "namespace app { }", false, Some(FileType::Cpp)),
            (Header, "int add(int a);", true, Some(FileType::Cpp)),
            (
                Header,
                "struct A { static constexpr int kMax = 5; };",
                false,
                Some(FileType::Cpp),
            ),
            (Header, "int add(int a);", false, Some(FileType::C)),
            (Header, "int classify(int a);", false, Some(FileType::C)),
            (M, "@implementation Foo\n@end", false, Some(FileType::ObjC)),
            (M, "x = [1 2 3];", false, None),
            (
                PascalInclude,
                "procedure Run; begin end;",
                false,
                Some(FileType::Pascal),
            ),
            (Cl, "  (defun f ())", false, Some(FileType::Lisp)),
            (
                Cls,
                "public with sharing class Account {}",
                false,
                Some(FileType::Apex),
            ),
            (Cls, "\\documentclass{article}", false, None),
            (
                Cls,
                "/* class A { */\n@IsTest(SeeAllData=true)\n// b\nclass Shop_Test{",
                false,
                Some(FileType::Apex),
            ),
            (Cls, "public enum State { ON }", false, Some(FileType::Apex)),
            (Cls, "\\ProvidesClass{a} % class b {", false, None),
            (
                Cls,
                "VERSION 1.0 CLASS\nBEGIN\n  MultiUse = -1\nEND\nPublic Enum A\nEnd Enum",
                false,
                None,
            ),
            (
                Cls,
                "Class Shop.Row Extends %Persistent\n{\nProperty A;\n}",
                false,
                None,
            ),
            (Cls, "/* never closed", false, None),
            (
                Cls,
                "@RestResource(urlMapping='/a(b)/*') global class Shop// note\n{",
                false,
                Some(FileType::Apex),
            ),
            (
                Cls,
                "public /* x */ class Shop extends Base {",
                false,
                Some(FileType::Apex),
            ),
            (
                Cls,
                "CLASS Order INHERITS Base:\n  {include.i}\nEND CLASS.",
                false,
                None,
            ),
            (
                SalesforceMarkup,
                "<aura:component controller=\"Shop\">",
                false,
                Some(FileType::Xml),
            ),
            (SalesforceMarkup, "page one", false, None),
        ];
        for (ambiguous, head, sibling, want) in cases {
            assert_eq!(
                resolve_ambiguous(ambiguous, head.as_bytes(), sibling),
                want,
                "{head}"
            );
        }
    }

    #[test]
    fn shell_shebangs_are_recognized() {
        assert_eq!(shebang_type(b"#!/bin/sh\necho"), Some(FileType::Bash));
        assert_eq!(shebang_type(b"#!/usr/bin/env bash\n"), Some(FileType::Bash));
        assert_eq!(
            shebang_type(b"#!/usr/bin/env -S zsh -f\n"),
            Some(FileType::Bash)
        );
        assert_eq!(
            shebang_type(b"#!/usr/bin/env python3\n"),
            Some(FileType::Python)
        );
        assert_eq!(
            shebang_type(b"#!/usr/local/bin/python3.12\n"),
            Some(FileType::Python)
        );
        assert_eq!(shebang_type(b"#!/usr/bin/perl\n"), None);
        assert_eq!(shebang_type(b"#!/usr/bin/env bats\n"), Some(FileType::Bash));
        assert_eq!(
            shebang_type(b"#!/usr/bin/env lua5.4\n"),
            Some(FileType::Lua)
        );
        assert_eq!(detect("Sourcing nvm.sh with --no-use"), Detection::Shebang);
        assert_eq!(detect("shows only version 0.0.2"), Detection::Shebang);
        assert_eq!(detect("a b.sh"), Detection::Known(FileType::Bash));
        assert_eq!(detect("notes.draft"), Detection::Unknown);
        assert_eq!(shebang_type(b"echo hi"), None);
        assert_eq!(
            shebang_type(b"000100* NOTE\n000200 01  :T:-CODE.\n           05 A PIC X.\n"),
            Some(FileType::Cobol)
        );
        assert_eq!(shebang_type(b"       1  first\n       2  second\n"), None);
    }
}
