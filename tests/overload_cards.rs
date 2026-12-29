//! Overloads of one method are one NAME for `show` and `impact`.

use crate::support;
use std::error::Error;
use std::fs;
use std::path::Path;

const BINARY: &str = env!("CARGO_BIN_EXE_silphscope");

fn ask(root: &Path, args: &[&str]) -> Result<(Option<i32>, String), Box<dyn Error>> {
    let output = support::command(BINARY, root)
        .args(args)
        .arg("-C")
        .arg(root)
        .output()?;
    Ok((output.status.code(), String::from_utf8(output.stdout)?))
}

#[test]
fn overloads_of_one_class_share_a_card() -> Result<(), Box<dyn Error>> {
    let root = support::exclusive_dir("overload-cards")?;
    fs::write(
        root.join("Store.cs"),
        "using System;\nnamespace Shop;\npublic class Row {}\npublic class Store {\n  /// <summary>Writes a name. More.</summary>\n  [Obsolete(\"Use the row\")]\n  public void Write(string name) {}\n#if NET8_0\n  public void Write(Row row) { Check(row); }\n#endif\n  public void Write(Row row, int count) { Check(row); }\n  void Check(Row row) {}\n  public void Alone() {}\n}\npublic class Other {\n  public void Write(string name) {}\n}\npublic class Use {\n  void Text(Store s) { s.Write(\"a\"); }\n  void Rows(Store s, Row r) { s.Write(r); s.Write(r, 2); }\n}\n",
    )?;
    let (code, card) = ask(&root, &["show", "Store.Write"])?;
    assert_eq!(code, Some(0), "{card}");
    let lines: Vec<&str> = card.lines().collect();
    assert_eq!(
        lines,
        [
            "Store.Write: 3 overloads",
            "m public void Write(string name) Store.cs:6",
            "m public void Write(Row row) :9",
            "m public void Write(Row row, int count) :11",
            "< Use.Text :19 m:6",
            "< Use.Rows :20 m:9",
            "< Use.Rows :20 m:11",
            "> Store.Check :12",
            "> Row :3 uses",
        ],
        "{card}"
    );
    let (_, json) = ask(&root, &["show", "Store.Write", "--json"])?;
    assert!(
        json.starts_with("{\"t\":\"overloads\",\"name\":\"Store.Write\",\"count\":3}\n"),
        "{json}"
    );
    assert!(json.contains("\"overload\":11"), "{json}");
    let (code, impact) = ask(&root, &["impact", "Store.Write"])?;
    assert_eq!(code, Some(0), "{impact}");
    assert!(
        impact.starts_with("~ Store.Write Store.cs:6,9,11\n"),
        "{impact}"
    );
    assert!(
        impact.contains("Use.Text") && impact.contains("Use.Rows"),
        "{impact}"
    );
    // One of them alone keeps its own card with the whole signature.
    let (_, one) = ask(&root, &["show", "Store.cs:7"])?;
    assert!(
        one.contains(
            "[Obsolete(\"Use the row\")] public void Write(string name)\n// Writes a name.\n"
        ),
        "{one}"
    );
    // Two classes with a method of the name stay a choice.
    let (code, choice) = ask(&root, &["show", "Write"])?;
    assert_eq!(code, Some(3), "{choice}");
    fs::remove_dir_all(root)?;
    Ok(())
}

/// A member that only a class above declares is found by the class below, overloads are ends of a
/// path, annotations stay off the list lines.
#[test]
fn names_reach_inherited_members_and_every_overload() -> Result<(), Box<dyn Error>> {
    let root = support::exclusive_dir("inherited-names")?;
    fs::write(
        root.join("Shop.java"),
        "package shop;\nclass Base {\n  @Deprecated void open(int a) {}\n  @SuppressWarnings(\"a (b)\") void open(String a) { close(); }\n  void close() {}\n}\nclass Middle extends Base {}\nclass Leaf extends Middle {\n  void run() { open(\"a\"); }\n}\nclass Other { void close() {} }\n",
    )?;
    let (code, card) = ask(&root, &["show", "Leaf.close"])?;
    assert_eq!(code, Some(0), "{card}");
    assert!(
        card.starts_with("Shop.java:5-5 method Base.close\n"),
        "{card}"
    );
    let (code, card) = ask(&root, &["show", "Leaf.open"])?;
    assert_eq!(code, Some(0), "{card}");
    assert!(
        card.starts_with(
            "Base.open: 2 overloads\nm void open(int a) Shop.java:3\nm void open(String a) :4\n"
        ),
        "{card}"
    );
    let (code, path) = ask(&root, &["path", "Leaf.run", "Base.open"])?;
    assert_eq!(code, Some(0), "{path}");
    assert!(path.contains("> Base.open :4 >9"), "{path}");
    let (code, _) = ask(&root, &["show", "Other.open"])?;
    assert_eq!(code, Some(4));
    fs::remove_dir_all(root)?;
    Ok(())
}

/// A workflow or a shortened library that is not read says nothing about a missing name of code,
/// and a benchmark that repeats a name stands behind the code.
#[test]
fn notices_and_ranks_are_about_the_code() -> Result<(), Box<dyn Error>> {
    let root = support::exclusive_dir("code-notices")?;
    fs::create_dir_all(root.join("benchmarks/src"))?;
    fs::create_dir_all(root.join("src"))?;
    let calls = "b(1,2)+".repeat(900);
    fs::write(
        root.join("jquery.min.js"),
        format!("function f(){{return 1}}var a={calls}1;"),
    )?;
    fs::write(root.join("ci.yml"), "a: [1\nb: {\n")?;
    let router =
        |name: &str| format!("export class {name} {{\n  matchPath(path) {{ return path; }}\n}}\n");
    fs::write(root.join("src/router.js"), router("Router"))?;
    for name in ["A", "B", "C"] {
        fs::write(
            root.join(format!("benchmarks/src/{name}.js")),
            router(&format!("{name}Router")),
        )?;
    }
    let output = support::command(BINARY, &root)
        .args(["show", "missingName", "-C"])
        .arg(&root)
        .output()?;
    let error = String::from_utf8(output.stderr)?;
    assert_eq!(output.status.code(), Some(4), "{error}");
    assert!(!error.contains("coverage"), "{error}");
    let (_, hits) = ask(&root, &["find", "router match path"])?;
    let first = hits.lines().find(|line| line.contains(".js"));
    assert_eq!(first, Some("src/router.js"), "{hits}");
    fs::remove_dir_all(root)?;
    Ok(())
}

/// A prototype in a header and its definition are one function, two sets of parameters are two.
#[test]
fn a_prototype_and_its_definition_are_one() -> Result<(), Box<dyn Error>> {
    let root = support::exclusive_dir("c-prototypes")?;
    fs::write(
        root.join("gc.h"),
        "typedef struct State State;\n#define API extern\nAPI void gc_step (State *L);\nint only_here(int a);\n",
    )?;
    fs::write(
        root.join("gc.c"),
        "#include \"gc.h\"\nvoid gc_step (State *L) {\n  (void)L;\n}\nvoid run (State *state) { gc_step(state); }\n",
    )?;
    let (code, card) = ask(&root, &["show", "gc_step"])?;
    assert_eq!(code, Some(0), "{card}");
    assert!(card.starts_with("gc.c:2-4 fn gc_step\n"), "{card}");
    let (code, card) = ask(&root, &["show", "only_here"])?;
    assert_eq!(code, Some(0), "{card}");
    fs::remove_dir_all(root)?;
    Ok(())
}

/// ASP.NET reads the environment through its configuration; several deployments define one name.
#[test]
fn settings_of_a_service_join_their_deployments() -> Result<(), Box<dyn Error>> {
    let root = support::exclusive_dir("service-settings")?;
    fs::create_dir_all(root.join("k8s"))?;
    let manifest = |name: &str| {
        format!(
            "apiVersion: apps/v1\nkind: Deployment\nmetadata:\n  name: {name}\nspec:\n  template:\n    spec:\n      containers:\n        - name: app\n          env:\n            - name: REDIS_ADDR\n              value: \"redis:6379\"\n"
        )
    };
    fs::write(root.join("k8s/a.yaml"), manifest("a"))?;
    fs::write(root.join("k8s/b.yaml"), manifest("b"))?;
    fs::write(
        root.join("Startup.cs"),
        "public class Startup {\n  void Run() {\n    var a = Configuration[\"REDIS_ADDR\"];\n    var b = _config.GetValue<string>(\"CART_TTL\");\n    var c = Configuration[\"Logging:Level\"];\n    var d = rows[\"NOT_THIS\"];\n  }\n}\n",
    )?;
    let (code, card) = ask(&root, &["show", "REDIS_ADDR"])?;
    assert_eq!(code, Some(0), "{card}");
    assert!(
        card.contains("<definition? k8s/a.yaml:11 +1 <read Startup.cs:3"),
        "{card}"
    );
    assert!(card.contains("e REDIS_ADDR Startup.cs:3 "), "{card}");
    let (code, card) = ask(&root, &["show", "CART_TTL"])?;
    assert_eq!(code, Some(0), "{card}");
    for other in ["Logging:Level", "NOT_THIS"] {
        assert_eq!(ask(&root, &["show", other])?.0, Some(4), "{other}");
    }
    fs::remove_dir_all(root)?;
    Ok(())
}

/// A class of Scala and its companion object are one name: `show` and `impact` answer for both.
#[test]
fn a_scala_class_and_its_object_answer_together() -> Result<(), Box<dyn Error>> {
    let root = support::exclusive_dir("scala-companions")?;
    fs::write(
        root.join("Store.scala"),
        "package shop\n\nobject Store {\n  def open(): Store = new Store(1)\n}\n\nclass Store(size: Int) {\n  def load(): Int = size\n}\n\nobject Use {\n  def run(): Int = Store.open().load()\n}\n",
    )?;
    fs::write(root.join("Other.scala"), "package other\n\nclass Twice\n")?;
    fs::write(root.join("More.scala"), "package more\n\nclass Twice\n")?;
    let (code, card) = ask(&root, &["show", "Store"])?;
    assert_eq!(code, Some(0), "{card}");
    for part in ["object Store", "class Store", "def open", "def load"] {
        assert!(card.contains(part), "{part}: {card}");
    }
    let (code, impact) = ask(&root, &["impact", "Store"])?;
    assert_eq!(code, Some(0), "{impact}");
    assert!(impact.contains("Use.run"), "{impact}");
    // Two classes of one name in two packages stay a question.
    let (code, _) = ask(&root, &["show", "Twice"])?;
    assert_eq!(code, Some(3));
    fs::remove_dir_all(root)?;
    Ok(())
}

/// The parts of a class of Objective-C are one answer, and a method that the interface declares
/// and the implementation writes stands once.
#[test]
fn the_parts_of_an_objective_c_class_answer_together() -> Result<(), Box<dyn Error>> {
    let root = support::exclusive_dir("objc-parts")?;
    fs::write(
        root.join("Row.h"),
        "#import <Foundation/Foundation.h>\n\n@interface Row : NSObject\n- (void)open:(NSString *)path with:(int)mode;\n- (void)close;\n@end\n",
    )?;
    fs::write(
        root.join("Row.m"),
        "#import \"Row.h\"\n\n@interface Row ()\n@property int size;\n@end\n\n@implementation Row\n- (void)open:(NSString *)name with:(int)mode {}\n- (void)hide {}\n@end\n",
    )?;
    for folder in ["one", "two"] {
        fs::create_dir(root.join(folder))?;
        fs::write(
            root.join(folder).join("App.h"),
            "#import <Foundation/Foundation.h>\n\n@interface App : NSObject\n@end\n",
        )?;
    }
    let (code, card) = ask(&root, &["show", "Row"])?;
    assert_eq!(code, Some(0), "{card}");
    assert_eq!(card.matches("open:").count(), 1, "{card}");
    for part in ["Row.m:8", "close", "hide", "size"] {
        assert!(card.contains(part), "{part}: {card}");
    }
    let (code, _) = ask(&root, &["show", "App"])?;
    assert_eq!(code, Some(3));
    fs::remove_dir_all(root)?;
    Ok(())
}

/// A class of C++ is meant, not its constructor behind the class.
#[test]
fn a_cpp_class_comes_before_its_constructor() -> Result<(), Box<dyn Error>> {
    let root = support::exclusive_dir("cpp-constructor")?;
    fs::write(
        root.join("row.h"),
        "namespace shop {\nclass Row {\n public:\n  explicit Row(int size);\n  int size_;\n};\n}\n",
    )?;
    fs::write(
        root.join("row.cc"),
        "#include \"row.h\"\nnamespace shop {\nRow::Row(int size) : size_(size) {}\n}\n",
    )?;
    let (code, card) = ask(&root, &["show", "Row"])?;
    assert_eq!(code, Some(0), "{card}");
    assert!(card.starts_with("row.h:2"), "{card}");
    fs::remove_dir_all(root)?;
    Ok(())
}

/// Nested types of one name have their own members only.
#[test]
fn nested_types_of_one_name_keep_their_members() -> Result<(), Box<dyn Error>> {
    let root = support::exclusive_dir("nested-members")?;
    for (class, method) in [("Row", "first"), ("Cell", "second")] {
        fs::write(
            root.join(format!("{class}.java")),
            format!(
                "package shop;\n\nclass {class} {{\n  static class Builder {{\n    void {method}() {{}}\n  }}\n}}\n"
            ),
        )?;
    }
    let (_, card) = ask(&root, &["show", "Row.Builder"])?;
    assert!(card.contains("first") && !card.contains("second"), "{card}");
    fs::remove_dir_all(root)?;
    Ok(())
}
