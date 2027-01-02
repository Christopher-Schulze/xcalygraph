//! TypeScript forms that the grammar reads differently from the language: `!` behind an operand
//! and modules named in types.

use std::error::Error;
use std::fs;
use std::path::Path;

use super::support;

type TestResult = Result<(), Box<dyn Error>>;

const BINARY: &str = env!("CARGO_BIN_EXE_silphscope");

fn answer(root: &Path, arguments: &[&str]) -> Result<String, Box<dyn Error>> {
    let output = support::command(BINARY, root)
        .args(arguments)
        .arg("-C")
        .arg(root)
        .output()?;
    Ok(String::from_utf8(output.stdout)?)
}

const DISKS: &str = "export class Disk {\n  open(): Disk { return this; }\n  close(): void {}\n}\nexport class Tape {\n  open(): Tape { return this; }\n  close(): void {}\n}\n";

/// The receiver of `ready && disk!.close()` is `disk`, in both routes: `.tsx` takes the grammar.
#[test]
fn a_checked_operand_is_the_receiver_alone() -> TestResult {
    for extension in ["ts", "tsx"] {
        let root = support::exclusive_dir(&format!("ts-operand-{extension}"))?;
        fs::write(root.join("disks.ts"), DISKS)?;
        fs::write(
            root.join(format!("use.{extension}")),
            "import { Disk } from './disks';\nexport function both(ready: boolean, disk?: Disk) {\n  return ready && disk!.close();\n}\nexport function not(disk?: Disk) {\n  return !disk!.close();\n}\n",
        )?;
        let card = answer(&root, &["show", "Disk.close"])?;
        assert!(
            card.contains("< both ") && card.contains("< not "),
            "{card}"
        );
        let other = answer(&root, &["show", "Tape.close"])?;
        assert!(
            !other.contains("both") && !other.contains("not "),
            "{other}"
        );
        fs::remove_dir_all(root)?;
    }
    Ok(())
}

/// `import('./disks')` in a type loads nothing at run time, but a change there reaches the file.
#[test]
fn a_module_named_in_a_type_is_a_dependency() -> TestResult {
    let root = support::exclusive_dir("ts-module-type")?;
    fs::write(root.join("disks.ts"), DISKS)?;
    fs::write(
        root.join("a.ts"),
        "export type First = import('./disks').Disk;\n",
    )?;
    fs::write(
        root.join("b.ts"),
        "export let loaded: typeof import('./disks') | undefined;\n",
    )?;
    fs::write(
        root.join("c.ts"),
        "declare function load<T>(path: string): T;\nexport const page = load<typeof import('./disks')>('./disks');\n",
    )?;
    let impact = answer(&root, &["impact", "disks.ts"])?;
    for file in ["a.ts", "b.ts", "c.ts"] {
        assert!(impact.contains(file), "{file}: {impact}");
    }
    fs::remove_dir_all(root)?;
    Ok(())
}

/// The text of an element is no code: what stands behind an apostrophe or a lone `&` is read.
#[test]
fn the_text_of_an_element_hides_nothing() -> TestResult {
    let root = support::exclusive_dir("tsx-text")?;
    fs::write(root.join("disks.ts"), DISKS)?;
    fs::write(
        root.join("view.tsx"),
        "import { Disk } from './disks';\nexport function View() {\n  return <p title=\"a\">Don't stop & go {later()}</p>;\n}\nexport function later() {\n  const disk = new Disk();\n  return disk.close();\n}\nconst Bar = styled('a')<BarProps>({});\ninterface BarProps { open: boolean }\nexport const page = <View />;\n",
    )?;
    let card = answer(&root, &["show", "Disk.close"])?;
    assert!(card.contains("< later "), "{card}");
    assert!(!card.contains("coverage"), "{card}");
    let view = answer(&root, &["show", "View", "--all"])?;
    assert!(view.contains("view.tsx:11"), "{view}");
    let props = answer(&root, &["show", "BarProps", "--all"])?;
    assert!(props.contains("view.tsx:9"), "{props}");
    fs::remove_dir_all(root)?;
    Ok(())
}

/// `load<Row>(id)` is a call, and a file with a statement in a string uses the table.
#[test]
fn kotlin_generic_calls_and_statements_are_found() -> TestResult {
    let root = support::exclusive_dir("kotlin-generic-calls")?;
    fs::write(root.join("schema.sql"), "CREATE TABLE rows (id INT);\n")?;
    fs::write(
        root.join("Store.kt"),
        "package a\n\nclass Store {\n    /** Loads one. */\n    @OptIn(Inner::class)\n    fun <T> load(id: Int): T? = query(\"SELECT id FROM rows WHERE id = 1\")\n}\n\nfun first(store: Store) {\n    val row = store.load<Int>(1)\n}\n",
    )?;
    let card = answer(&root, &["show", "Store.load"])?;
    assert!(
        card.contains("< first ") && card.contains("Loads one."),
        "{card}"
    );
    let table = answer(&root, &["show", "rows", "--all"])?;
    assert!(table.contains("Store.kt:"), "{table}");
    fs::remove_dir_all(root)?;
    Ok(())
}

/// `store.load()` finds its function through the declared type of the property, and every name in
/// `case red, green` is a case.
#[test]
fn swift_properties_and_cases_are_found() -> TestResult {
    let root = support::exclusive_dir("swift-properties")?;
    fs::write(
        root.join("Store.swift"),
        "class Store {\n    func load() -> Int { return 1 }\n}\n\nclass Other {\n    func load() -> Int { return 2 }\n}\n\nenum Color {\n    /// Plain ones.\n    case red, green\n}\n",
    )?;
    fs::write(
        root.join("View.swift"),
        "class View {\n    let store: Store\n\n    func show() {\n        print(!store.load().isMultiple(of: 2))\n    }\n\n    func fetch() async throws {\n        let other = try await Other()\n        other.load()\n    }\n}\n",
    )?;
    let store = answer(&root, &["show", "Store.load"])?;
    assert!(
        store.contains("< View.show ") && !store.contains("View.fetch"),
        "{store}"
    );
    let other = answer(&root, &["show", "Other.load"])?;
    assert!(
        other.contains("< View.fetch ") && !other.contains("View.show"),
        "{other}"
    );
    let red = answer(&root, &["show", "Color.red"])?;
    assert!(red.contains("Plain ones."), "{red}");
    let green = answer(&root, &["show", "Color.green"])?;
    assert!(
        green.contains("case green") && green.contains("Plain ones."),
        "{green}"
    );
    fs::remove_dir_all(root)?;
    Ok(())
}

/// The first method of a class keeps its comment, a call in the lines of a text counts, and
/// names of a list, a `rescue` or a pattern are variables and no calls.
#[test]
fn ruby_comments_texts_and_names_are_read() -> TestResult {
    let root = support::exclusive_dir("ruby-forms")?;
    fs::write(
        root.join("store.rb"),
        "class Store\n  # Loads one row.\n  def load(id)\n    first, second = pair(id)\n    use(first)\n    sql = <<~SQL\n      SELECT #{limit(id)}\n    SQL\n    run(sql)\n  rescue KeyError => problem\n    use(problem)\n  end\n\n  def limit(id) = id\n  def first = 1\n  def problem = 2\n  def pair(id) = [id, id]\n  def use(row) = row\n  def run(sql) = sql\nend\n",
    )?;
    let card = answer(&root, &["show", "Store.load"])?;
    assert!(card.contains("Loads one row."), "{card}");
    let limit = answer(&root, &["show", "Store.limit"])?;
    assert!(
        limit.contains("< Store.load ") || limit.contains("< load "),
        "{limit}"
    );
    for name in ["Store.first", "Store.problem"] {
        let card = answer(&root, &["show", name])?;
        assert!(!card.contains("< "), "{card}");
    }
    fs::remove_dir_all(root)?;
    Ok(())
}

/// `Module:load()` calls a module that is known only when it runs, `?MODULE:load()` this one, and
/// a comment above `-spec` belongs to the function.
#[test]
fn erlang_modules_and_comments_are_read() -> TestResult {
    let root = support::exclusive_dir("erlang-modules")?;
    fs::write(
        root.join("shop.erl"),
        "-module(shop).\n-export([f/2, g/0, load/1]).\nf(Module, X) -> Module:load(X).\ng() -> ?MODULE:load($\").\n%% Loads one row.\n-spec load(integer()) -> ok.\nload(X) -> X.\n",
    )?;
    let card = answer(&root, &["show", "load"])?;
    assert!(card.contains("< g "), "{card}");
    assert!(!card.contains("< f "), "{card}");
    assert!(card.contains("Loads one row."), "{card}");
    fs::remove_dir_all(root)?;
    Ok(())
}

/// `x is Row` uses the type, and the receiver behind `??` is the last operand alone.
#[test]
fn csharp_type_tests_and_receivers_are_read() -> TestResult {
    let root = support::exclusive_dir("csharp-forms")?;
    fs::write(
        root.join("Shop.cs"),
        "class Row { }\nclass Store {\n  public string Load() { return null; }\n}\nclass Other {\n  public string Load() { return null; }\n}\nclass Shop {\n  bool Check(object o) { return o is Row; }\n  string Name(string old, Store store) { return old ?? store?.Load(); }\n}\n",
    )?;
    let card = answer(&root, &["show", "Row"])?;
    assert!(card.contains("< Shop.Check "), "{card}");
    let card = answer(&root, &["show", "Store.Load"])?;
    assert!(card.contains("< Shop.Name "), "{card}");
    let other = answer(&root, &["show", "Other.Load"])?;
    assert!(!other.contains("< Shop.Name "), "{other}");
    fs::remove_dir_all(root)?;
    Ok(())
}

/// A library that is loaded on demand is imported like any other.
#[test]
fn dart_deferred_imports_reach_their_library() -> TestResult {
    let root = support::exclusive_dir("dart-deferred")?;
    fs::write(root.join("rows.dart"), "void load() {}\n")?;
    fs::write(
        root.join("main.dart"),
        "import 'rows.dart' deferred as rows;\nFuture<void> open() async {\n  await rows.loadLibrary();\n  rows.load();\n}\n",
    )?;
    let card = answer(&root, &["show", "load"])?;
    assert!(card.contains("< open "), "{card}");
    fs::remove_dir_all(root)?;
    Ok(())
}

/// `var total: Size = first;` declares `total`, neither `Size` nor `first`.
#[test]
fn zig_declarations_keep_their_name() -> TestResult {
    let root = support::exclusive_dir("zig-names")?;
    fs::write(
        root.join("main.zig"),
        "const Size = u32;\nconst first: Size = 1;\nvar total: Size = first;\npub fn sum() Size {\n    return total;\n}\n",
    )?;
    let card = answer(&root, &["show", "total"])?;
    assert!(card.contains("main.zig:3"), "{card}");
    assert!(card.contains("< sum "), "{card}");
    fs::remove_dir_all(root)?;
    Ok(())
}

/// Luau exports values by a word of its own.
#[test]
fn luau_exports_are_symbols() -> TestResult {
    let root = support::exclusive_dir("luau-exports")?;
    fs::write(
        root.join("rows.luau"),
        "export const LIMIT: number = 5\nexport function open(id: number): number\n  if const row = id then return row + LIMIT end\n  return LIMIT\nend\n",
    )?;
    let card = answer(&root, &["show", "open"])?;
    assert!(card.contains("rows.luau:2"), "{card}");
    let card = answer(&root, &["show", "LIMIT"])?;
    assert!(card.contains("rows.luau:1"), "{card}");
    fs::remove_dir_all(root)?;
    Ok(())
}

/// `use Lib\{function load}` imports `load`, not a name with two words.
#[test]
fn php_group_imports_reach_their_function() -> TestResult {
    let root = support::exclusive_dir("php-group")?;
    fs::write(
        root.join("a.php"),
        "<?php\nnamespace App;\nuse Lib\\{function load, const MOST};\nfunction run() { return load(MOST); }\n",
    )?;
    fs::write(
        root.join("b.php"),
        "<?php\nnamespace Lib;\nconst MOST = 5;\nfunction load($a) { return $a; }\n",
    )?;
    let card = answer(&root, &["show", "load"])?;
    assert!(
        card.contains("< App.run ") || card.contains("< run "),
        "{card}"
    );
    fs::remove_dir_all(root)?;
    Ok(())
}

/// Functions of zsh, also those without a name and with a `}` behind the last command.
#[test]
fn zsh_functions_are_found() -> TestResult {
    let root = support::exclusive_dir("zsh-functions")?;
    fs::write(
        root.join("rows.zsh"),
        "function load { print -r -- ${(q)1} }\n() { local a; load $a }\nopen() { for k v in $@; do load $k; done }\n",
    )?;
    let card = answer(&root, &["show", "load"])?;
    assert!(card.contains("rows.zsh:1"), "{card}");
    assert!(card.contains("< open "), "{card}");
    fs::remove_dir_all(root)?;
    Ok(())
}

/// A build file is a list of commands, and `def` in front of a type hides nothing.
#[test]
fn groovy_commands_and_closures_are_calls() -> TestResult {
    let root = support::exclusive_dir("groovy-commands")?;
    fs::write(
        root.join("Rows.groovy"),
        "class Rows {\n  def static List<String> load(int id) { [] }\n  def open(ids) { ids.each { id -> load id } }\n}\n",
    )?;
    let card = answer(&root, &["show", "Rows.load"])?;
    assert!(card.contains("< Rows.open "), "{card}");
    fs::remove_dir_all(root)?;
    Ok(())
}

/// The written type of a value says more than the function that makes it.
#[test]
fn scala_values_have_their_written_type() -> TestResult {
    let root = support::exclusive_dir("scala-types")?;
    fs::write(
        root.join("Rows.scala"),
        "trait Store:\n  def load(): Int\n\nobject Main:\n  def make() = null\n  def run(): Int =\n    val store: Store = make()\n    store.load()\n",
    )?;
    let card = answer(&root, &["show", "Store.load"])?;
    assert!(card.contains("< Main.run "), "{card}");
    fs::remove_dir_all(root)?;
    Ok(())
}

/// A variable is one in every branch of a condition, not only behind `#ifdef`.
#[test]
fn c_variables_in_branches_are_symbols() -> TestResult {
    let root = support::exclusive_dir("c-branches")?;
    fs::write(
        root.join("limits.c"),
        "#if defined(WIDE)\nstatic int limit = 64;\n#else\nstatic int narrow = 32;\n#endif\n\nint most(void) { return limit; }\n",
    )?;
    let card = answer(&root, &["show", "limit"])?;
    assert!(card.contains("limits.c:2"), "{card}");
    let card = answer(&root, &["show", "narrow"])?;
    assert!(card.contains("limits.c:4"), "{card}");
    fs::remove_dir_all(root)?;
    Ok(())
}

/// A comment over several lines of a macro does not end the macro.
#[test]
fn c_macros_go_on_behind_their_comments() -> TestResult {
    let root = support::exclusive_dir("c-macro-comment")?;
    fs::write(
        root.join("store.c"),
        "#define STORE(x) do { \\\n  /* Keeps \\\n   * it. */ \\\n  keep_##x(1); \\\n} while (0)\n\nvoid keep(int a) { }\n",
    )?;
    let card = answer(&root, &["show", "keep"])?;
    assert!(card.contains("store.c:7"), "{card}");
    assert!(!card.contains("parse errors"), "{card}");
    fs::remove_dir_all(root)?;
    Ok(())
}

/// A generated file that nests without end costs its own facts, never the run.
#[test]
fn deeply_nested_files_do_not_end_the_run() -> TestResult {
    let root = support::exclusive_dir("deep-nesting")?;
    let deep = 20_000;
    let nested = |open: &str, inner: &str, close: &str| {
        format!("{}{inner}{}", open.repeat(deep), close.repeat(deep))
    };
    let files = [
        ("a.ts", format!("const x = {};\n", nested("(", "1", ")"))),
        (
            "a.go",
            format!("package a\n\nvar x = {}\n", nested("(", "1", ")")),
        ),
        ("a.rs", nested("mod a { ", "", "}")),
        ("a.php", format!("<?php $x = {};\n", nested("(", "1", ")"))),
        ("a.py", format!("x = {}\n", nested("lambda: ", "1", ""))),
        ("a.ml", format!("let x = {}\n", nested("(", "1", ")"))),
        ("a.lisp", nested("(", "1", ")")),
        ("whole.py", "def kept():\n    return 1\n".to_owned()),
    ];
    for (name, text) in files {
        fs::write(root.join(name), text)?;
    }
    let card = answer(&root, &["show", "kept"])?;
    assert!(card.contains("whole.py:1"), "{card}");
    fs::remove_dir_all(root)?;
    Ok(())
}

/// `cdecl` behind a field and conditions that cut a block in half leave a Pascal file whole.
#[test]
fn pascal_conditions_leave_a_file_whole() -> TestResult {
    let root = support::exclusive_dir("pascal-conditions")?;
    fs::write(
        root.join("shop.pas"),
        "unit Shop;\n\ninterface\n\ntype\n  TRow = class\n    Load: function(Id: Integer): Integer; cdecl;\n    procedure Store;\n  end;\n\nimplementation\n\nprocedure TRow.Store;\nbegin\n  {$ifdef FAST}\n  try\n  {$else}\n  begin\n  {$endif}\n    Kept := 1;\n  {$ifdef FAST}\n  finally\n  {$endif}\n    Kept := 2;\n  end;\nend;\n\nend.\n",
    )?;
    let card = answer(&root, &["show", "Store"])?;
    assert!(card.contains("shop.pas:13-26"), "{card}");
    assert!(!card.contains("parse errors"), "{card}");
    fs::remove_dir_all(root)?;
    Ok(())
}

/// `and first, second = ..` defines two names; the second one ended the extraction of the file.
#[test]
fn ocaml_pairs_behind_and_are_definitions() -> TestResult {
    let root = support::exclusive_dir("ocaml-pairs")?;
    fs::write(
        root.join("rows.ml"),
        "let load x = x\nand first, second = 1, 2\n\nlet total = first + second\n",
    )?;
    let card = answer(&root, &["show", "second"])?;
    assert!(card.contains("rows.ml:2"), "{card}");
    assert!(card.contains("total rows.ml:4"), "{card}");
    fs::remove_dir_all(root)?;
    Ok(())
}

/// `cl:defmacro` defines like `defmacro`.
#[test]
fn lisp_definitions_may_name_their_package() -> TestResult {
    let root = support::exclusive_dir("lisp-package")?;
    fs::write(
        root.join("bits.lisp"),
        "(cl:defmacro define-bits (type)\n  `(list ,type))\n",
    )?;
    let card = answer(&root, &["show", "define-bits"])?;
    assert!(card.contains("bits.lisp:1-2 macro define-bits"), "{card}");
    fs::remove_dir_all(root)?;
    Ok(())
}

/// `if __name__ == "__main__":` makes a file an entrypoint, `!=` does not.
#[test]
fn python_main_guards_are_entrypoints() -> TestResult {
    let root = support::exclusive_dir("python-entry")?;
    let source = "def run():\n    return 1\n\nif __name__ == \"__main__\":\n    run()\n";
    fs::write(root.join("tool.py"), source)?;
    fs::write(root.join("part.py"), source.replace("==", "!="))?;
    let map = answer(&root, &["map"])?;
    let entries = map.split("\nentry\n").nth(1).unwrap_or_default();
    let entries = entries.split("\nhubs\n").next().unwrap_or_default();
    assert!(entries.contains("tool.py"), "{map}");
    assert!(!entries.contains("part.py"), "{map}");
    fs::remove_dir_all(root)?;
    Ok(())
}

/// A call behind two scopes reaches its function.
#[test]
fn cpp_calls_behind_several_scopes_reach_their_function() -> TestResult {
    let root = support::exclusive_dir("cpp-scopes")?;
    fs::write(
        root.join("rows.cpp"),
        "namespace shop {\nnamespace rows {\nint load() { return 1; }\n}\n}\n\nint run() { return shop::rows::load(); }\n",
    )?;
    let card = answer(&root, &["show", "load"])?;
    assert!(card.contains("< run rows.cpp:7"), "{card}");
    fs::remove_dir_all(root)?;
    Ok(())
}

/// Every name of a C declaration is a symbol or a member, whatever stands around it.
#[test]
fn c_declarators_name_everything() -> TestResult {
    let root = support::exclusive_dir("c-declarators")?;
    fs::write(
        root.join("rows.c"),
        "typedef struct row row_t, *row_p;\ntypedef void (*done_f)(row_t *);\n/* All rows. */\nstruct row { row_t *kids[4]; int width, height; } first;\nextern int shared;\nint shared = 1;\nstatic const char *const title = \"a\";\nint use(row_p row, done_f done) {\n  done(row->kids[0]);\n  return row->width + shared + title[0];\n}\n",
    )?;
    for (name, expected) in [
        ("row_t", "alias row_t\ntypedef struct row row_t\n"),
        ("row_p", "typedef struct row *row_p\n< use rows.c:8 uses"),
        ("done_f", "< use rows.c:8 uses"),
        (
            "title",
            "var title\nstatic const char *const title = \"a\"\n< use rows.c:10 uses",
        ),
        ("row.width", "field row.width"),
        ("row.kids", "r use rows.c:9"),
        ("row", "struct row\nstruct row\n// All rows."),
    ] {
        let card = answer(&root, &["show", name])?;
        assert!(card.contains(expected), "{name}: {card}");
    }
    // A read means the definition, not the line with `extern`.
    let card = answer(&root, &["show", "use"])?;
    assert!(card.contains("> shared :6 uses"), "{card}");
    fs::remove_dir_all(root)?;
    Ok(())
}

/// Members behind a reference or in an array, and parameters with a default, have their type.
#[test]
fn cpp_receivers_have_their_declared_type() -> TestResult {
    let root = support::exclusive_dir("cpp-receivers")?;
    fs::write(
        root.join("rows.cpp"),
        "struct Row { void run(); void stop(); void load(); void move(); };\nstruct Tape { void run(); void stop(); void load(); void move(); };\nstruct Table {\n  Row& up_;\n  Row list_[3];\n  ~Table() { up_.run(); }\n  void go() { list_[0].stop(); for (Row& row : list_) { row.load(); } }\n};\nvoid use(Row& row = kNone, int limit = static_cast<int>(3)) { row.move(); }\n",
    )?;
    for (name, caller) in [
        ("Row.run", "< Table::~Table rows.cpp:6"),
        ("Row.stop", "< Table::go rows.cpp:7"),
        ("Row.load", "< Table::go rows.cpp:7"),
        ("Row.move", "< use rows.cpp:9"),
    ] {
        let card = answer(&root, &["show", name])?;
        assert!(card.contains(caller), "{name}: {card}");
    }
    let card = answer(&root, &["show", "Tape.run"])?;
    assert!(!card.contains("< "), "{card}");
    // The arguments of a template are no further names of the type.
    fs::write(
        root.join("pick.cpp"),
        "using Key = Pick<(kMax <= 32), Row,\n  std::string>;\ntypedef Pick<(kMax <= 32), Row, std::string> Name;\n",
    )?;
    let card = answer(&root, &["show", "std"])?;
    assert!(!card.contains("pick.cpp"), "{card}");
    fs::remove_dir_all(root)?;
    Ok(())
}

/// Both branches of a condition may be meant; a class of the own file hides one of another file.
#[test]
fn c_branches_and_own_classes_are_told_apart() -> TestResult {
    let root = support::exclusive_dir("c-branch-types")?;
    fs::write(
        root.join("net.c"),
        "#ifdef WIN\nstruct conn { int handle; };\n#else\nstruct conn { int fd; };\n#endif\nint use(struct conn *c) { return c->fd; }\n",
    )?;
    let limiter =
        "class Limiter { public: static int Max(); };\nint Limiter::Max() { return 1; }\n";
    fs::write(
        root.join("posix.cc"),
        format!("{limiter}int posix() {{ return Limiter::Max(); }}\n"),
    )?;
    fs::write(
        root.join("windows.cc"),
        format!("{limiter}int windows() {{ return Limiter::Max(); }}\n"),
    )?;
    let card = answer(&root, &["show", "use"])?;
    assert!(card.contains("> conn net.c:2 uses?"), "{card}");
    assert!(card.contains("> conn :4 uses?"), "{card}");
    let card = answer(&root, &["show", "posix"])?;
    assert!(card.contains("> Limiter::Max posix.cc:2\n"), "{card}");
    assert!(!card.contains("windows.cc"), "{card}");
    fs::remove_dir_all(root)?;
    Ok(())
}

/// One message is one call, with its whole selector; what C has between the methods is no member.
#[test]
fn objective_c_members_and_messages_are_whole() -> TestResult {
    let root = support::exclusive_dir("objc-members")?;
    fs::write(
        root.join("Row.m"),
        "static NSString *const kName = @\"x\";\ntypedef void (^Done)(int);\n@implementation Tape\n- (void)save { }\n@end\n@implementation Row {\n  Row *_next;\n}\nstatic int helper(int a) { return a; }\n- (void)add:(Row *)row\n         to:(int)place {\n  [_next save];\n}\n- (void)to:(int)place { }\n- (void)save { }\n- (void)run { [self add:self to:helper(1)]; [self log:kName, self, nil]; Done done; }\n- (void)log:(NSString *)text, ... { }\n@end\n",
    )?;
    for (name, expected) in [
        (
            "add",
            "- (void)add:(Row *)row to:(int)place\n< Row.run Row.m:16",
        ),
        ("log", "< Row.run Row.m:16"),
        (
            "helper",
            "fn helper\nstatic int helper(int a)\n< Row.run Row.m:16",
        ),
        ("kName", "< Row.run Row.m:16 uses"),
        ("Done", "< Row.run Row.m:16 uses"),
        ("Row._next", "field Row._next"),
        ("Row.save", "< Row.add Row.m:12"),
    ] {
        let card = answer(&root, &["show", name])?;
        assert!(card.contains(expected), "{name}: {card}");
    }
    let card = answer(&root, &["show", "to"])?;
    assert!(!card.contains("< Row.run"), "{card}");
    fs::remove_dir_all(root)?;
    Ok(())
}

/// A macro may end in a value, stand in front of `friend` or hide in a block that no build reads.
#[test]
fn cpp_macros_around_declarations_leave_a_file_whole() -> TestResult {
    let root = support::exclusive_dir("cpp-macro-rests")?;
    for (name, text) in [
        (
            "flag.cpp",
            "FLAG(int, limit, 0) + Verify();\nint kept_flag() { return 1; }\n",
        ),
        (
            "friend.cpp",
            "class V {\n  API friend bool operator==(V a, V b) { return true; }\n};\nint kept_friend() { return 1; }\n",
        ),
        (
            "guard.cpp",
            "INIT Row* rows\n    GUARDED_BY(Lock())\n        PT_GUARDED_BY(Lock()){nullptr};\nint kept_guard() { return 1; }\n",
        ),
        (
            "dead.cpp",
            "#if 0\nclass A { };\nTEST(A, b) {\n  ...\n}\n#endif\nint kept_dead() { return 1; }\n",
        ),
        (
            "format.c",
            "static inline const char * FORMAT_ARG(3)\nkept_format(int width) {\n  return 0;\n}\n",
        ),
        (
            "call.c",
            "static UINT __stdcall kept_call(void *arg) {\n  return 1;\n}\n",
        ),
    ] {
        fs::write(root.join(name), text)?;
        let stem = name.split('.').next().unwrap_or_default();
        let card = answer(&root, &["show", &format!("kept_{stem}")])?;
        assert!(card.contains(name), "{card}");
        assert!(!card.contains("parse errors"), "{card}");
    }
    fs::remove_dir_all(root)?;
    Ok(())
}

/// `import fs = require(..)` loads a module, `declare module` holds what it declares.
#[test]
fn typescript_import_equals_and_ambient_modules_are_read() -> TestResult {
    let root = support::exclusive_dir("ts-import-equals")?;
    fs::write(root.join("disk.ts"), "export function open(): void {}\n")?;
    fs::write(
        root.join("run.ts"),
        "import disk = require(\"./disk\");\nexport function start() { disk.open(); }\ndeclare module \"shop\" {\n  export function load(key: string): void;\n}\n",
    )?;
    let card = answer(&root, &["show", "open"])?;
    assert!(card.contains("< start run.ts:2"), "{card}");
    let card = answer(&root, &["show", "load"])?;
    assert!(card.contains("run.ts:4"), "{card}");
    assert!(!card.contains("parse errors"), "{card}");
    fs::remove_dir_all(root)?;
    Ok(())
}
